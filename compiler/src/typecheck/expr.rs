//! Typing expressions.

use super::*;
use crate::codes::Code;
use crate::token::Punct;

impl<'p> Checker<'p> {
    // ---- Coercion ---------------------------------------------------------------------------

    fn peel_option(&self, t: Ty) -> Ty {
        match self.tt.kind_of(t) {
            TyKind::Option(inner) => *inner,
            _ => t,
        }
    }

    /// May a value of type `found` be used where `expected` is wanted? (TC2: a value to an
    /// option of its type, an `obj` to its base, `never` to anything, `string` to a `str` view.)
    pub(crate) fn try_coerce(&mut self, found: Ty, expected: Ty) -> bool {
        if self.tt.unify(found, expected) {
            return true;
        }
        let f = self.tt.shallow(found);
        let e = self.tt.shallow(expected);
        match (self.tt.kind(f).clone(), self.tt.kind(e).clone()) {
            (TyKind::Never, _) => true,
            (_, TyKind::Option(inner)) => self.try_coerce(f, inner),
            (TyKind::String, TyKind::Str) => true,
            // A list, an array or another window may stand where a window is wanted, and a window where a
            // read-only list is wanted (a `let` parameter cannot grow it). `inout` is checked at the call.
            (TyKind::List(x) | TyKind::Array(x, _) | TyKind::Slice(x), TyKind::Slice(y))
            | (TyKind::Slice(x), TyKind::List(y)) => self.tt.unify(x, y),
            (_, TyKind::Any(i)) => self.provides(f, i),
            (TyKind::Adt(d1, a1), TyKind::Adt(d2, a2)) => self.is_subtype(d1, &a1, d2, &a2),
            // a many-call function may stand where a one-call function is wanted
            (TyKind::Fn(ps, r, false), TyKind::Fn(_, _, true)) => {
                let once = self.tt.mk(TyKind::Fn(ps, r, true));
                self.tt.unify(once, e)
            }
            _ => false,
        }
    }

    /// Is the type `d1<a1>` an `obj` that extends `d2<a2>`?
    pub(crate) fn is_subtype(&mut self, d1: DefId, a1: &[Ty], d2: DefId, a2: &[Ty]) -> bool {
        if d1 == d2 {
            return false; // equal types were unified already
        }
        let bases = self.bases_of(d1);
        let gens = self.adt_generics(d1);
        let map: HashMap<DefId, Ty> = gens.iter().copied().zip(a1.iter().copied()).collect();
        for b in bases {
            let b = self.tt.subst(b, &map);
            if let TyKind::Adt(bd, ba) = self.tt.kind(b).clone() {
                if bd == d2 {
                    return a2.len() == ba.len()
                        && ba.iter().zip(a2.iter()).all(|(x, y)| self.tt.unify(*x, *y));
                }
                if self.is_subtype(bd, &ba, d2, a2) {
                    return true;
                }
            }
        }
        false
    }

    /// Coerces and reports a mismatch.
    pub(crate) fn coerce_at(&mut self, found: Ty, expected: Ty, span: Span, what: &str) -> bool {
        if self.try_coerce(found, expected) {
            return true;
        }
        if !self.tt.is_unknown(found) && !self.tt.is_unknown(expected) {
            let (f, e) = (self.show(found), self.show(expected));
            let hint = self.mismatch_hint(found, expected);
            self.err(
                Code::TypeMismatch,
                span,
                format!("{what} has type `{f}`, but `{e}` is expected{hint}"),
            );
        }
        false
    }

    fn mismatch_hint(&self, found: Ty, expected: Ty) -> String {
        let f = self.tt.kind_of(found);
        let e = self.tt.kind_of(expected);
        if let TyKind::Any(i) = e {
            let (fname, iname) = (self.show(found), self.def(*i).name.clone());
            return format!("; `{fname}` does not provide `{iname}`");
        }
        let numeric = |k: &TyKind| matches!(k, TyKind::Int(_) | TyKind::Float(_));
        if numeric(f) && numeric(e) {
            return "; convert with `to`".to_string();
        }
        if let TyKind::Option(inner) = f {
            if self.tt.kind_of(*inner) == e {
                return "; the value may be `none`: use `??` or `guard`".to_string();
            }
        }
        String::new()
    }

    /// Checks `e` against `expected` and coerces. Returns `expected` when it fits.
    pub(crate) fn check_coerce(&mut self, e: &'p Expr, expected: Ty) -> Ty {
        let found = self.check_expr(e, Exp::Is(expected));
        if self.coerce_at(found, expected, e.span, "this") {
            expected
        } else {
            found
        }
    }

    /// Combines the types of branches (`if`, `switch`, ternary).
    pub(crate) fn join(&mut self, branches: &[(Ty, Span)], exp: Exp, what: &str) -> Ty {
        let all_never = branches
            .iter()
            .all(|(t, _)| matches!(self.tt.kind_of(*t), TyKind::Never));
        match exp {
            Exp::Discard => {
                if all_never && !branches.is_empty() {
                    self.tt.never
                } else {
                    self.tt.void
                }
            }
            Exp::Is(want) => {
                for (t, span) in branches {
                    self.coerce_at(*t, want, *span, what);
                }
                if all_never && !branches.is_empty() {
                    self.tt.never
                } else {
                    want
                }
            }
            Exp::Any => {
                let first = branches
                    .iter()
                    .find(|(t, _)| !matches!(self.tt.kind_of(*t), TyKind::Never));
                let Some(&(first_ty, _)) = first else {
                    return self.tt.never;
                };
                for (t, span) in branches {
                    if !self.try_coerce(*t, first_ty)
                        && !self.tt.is_unknown(*t)
                        && !self.tt.is_unknown(first_ty)
                    {
                        let (a, b) = (self.show(*t), self.show(first_ty));
                        self.err(
                            Code::TypeMismatch,
                            *span,
                            format!("{what} have different types: `{b}` and `{a}`"),
                        );
                    }
                }
                first_ty
            }
        }
    }

    /// An unsolved variable that is not a number literal: we do not know anything yet.
    pub(crate) fn open_var(&self, t: Ty) -> bool {
        matches!(self.tt.kind_of(t), TyKind::Var(_))
            && self
                .tt
                .var_info(t)
                .is_none_or(|(k, _)| k == VarKind::General)
    }

    pub(crate) fn is_numeric(&self, t: Ty) -> bool {
        match self.tt.kind_of(t) {
            TyKind::Int(_) | TyKind::Float(_) | TyKind::Unknown => true,
            TyKind::Var(_) => self
                .tt
                .var_info(t)
                .is_some_and(|(k, _)| matches!(k, VarKind::Int | VarKind::Float)),
            _ => false,
        }
    }

    pub(crate) fn is_integer(&self, t: Ty) -> bool {
        match self.tt.kind_of(t) {
            TyKind::Int(_) | TyKind::Unknown => true,
            TyKind::Var(_) => self.tt.var_info(t).is_some_and(|(k, _)| k == VarKind::Int),
            _ => false,
        }
    }

    /// A type parameter bounded by `integer`: it takes the bit operators, shifts, `+%` `-%` `*%` and `to`
    /// like any integer, because every instance is one.
    fn is_int_param(&self, t: Ty) -> bool {
        matches!(self.tt.kind_of(t), TyKind::Param(d) if self.tt.int_params.contains(d))
    }

    /// An integer, or a type parameter that only integers fit.
    fn is_int_like(&self, t: Ty) -> bool {
        self.is_integer(t) || self.is_int_param(t)
    }

    fn int_range_ty(&mut self) -> Ty {
        let i = self.tt.int;
        self.tt.mk(TyKind::Range(i))
    }

    // ---- Entry --------------------------------------------------------------------------------

    pub(crate) fn check_expr(&mut self, e: &'p Expr, exp: Exp) -> Ty {
        let t = self.check_expr_inner(e, exp);
        self.record(e, t);
        t
    }

    fn operand_exp(&self, exp: Exp) -> Exp {
        match exp {
            Exp::Is(t) => {
                let t = self.peel_option(t);
                if self.is_numeric(t) && !self.tt.is_unknown(t) {
                    Exp::Is(t)
                } else {
                    Exp::Any
                }
            }
            _ => Exp::Any,
        }
    }

    /// What a format after `:` asks must make sense for the value's type.
    /// Runs when every type is known: a literal's type may be settled only later.
    pub(crate) fn flush_formats(&mut self) {
        for (file, t, spec) in std::mem::take(&mut self.formats) {
            self.file = file;
            self.check_format(t, spec);
        }
    }

    fn check_format(&mut self, t: Ty, spec: FmtSpec) {
        if spec.debug && (spec.plus || spec.zero || spec.precision.is_some()) {
            self.err(
                Code::BadFormatSpec,
                spec.span,
                "`?` takes only a fill, an alignment and a width",
            );
            return;
        }
        if spec.debug {
            if let Some(i) = self.core_iface("debug") {
                if !self.provides(t, i) {
                    let s = self.show(t);
                    self.err(
                        Code::NotInterpolable,
                        spec.span,
                        format!(
                            "`?` needs `debug`, which `{s}` does not provide; add `@derive(debug)`"
                        ),
                    );
                }
            }
        }
        let t = self.tt.shallow(t);
        let (int, float, text, open) = match self.tt.kind(t) {
            TyKind::Int(_) => (true, false, false, false),
            TyKind::Float(_) => (false, true, false, false),
            TyKind::String | TyKind::Str => (false, false, true, false),
            TyKind::Var(_) => match self.tt.var_info(t) {
                Some((VarKind::Int, _)) => (true, false, false, false),
                Some((VarKind::Float, _)) => (false, true, false, false),
                _ => (false, false, false, true),
            },
            TyKind::Unknown | TyKind::Error => (false, false, false, true),
            _ => (false, false, false, false),
        };
        if open {
            return;
        }
        if spec.radix.is_some() && !int {
            self.err(
                Code::BadFormatSpec,
                spec.span,
                "`x`, `X`, `o` and `b` are for whole numbers",
            );
        }
        if spec.precision.is_some() && !(float || text) {
            self.err(
                Code::BadFormatSpec,
                spec.span,
                "`.precision` is for floats and text",
            );
        }
        if (spec.plus || spec.zero) && !(int || float) {
            self.err(
                Code::BadFormatSpec,
                spec.span,
                "`+` and `0` are for numbers",
            );
        }
    }

    fn check_expr_inner(&mut self, e: &'p Expr, exp: Exp) -> Ty {
        match &e.kind {
            ExprKind::Int => self.int_literal(e, exp, false),
            ExprKind::Float => self.float_literal_ty_at(exp, e.span),
            ExprKind::Char => self.tt.char_,
            ExprKind::Bool(_) => self.tt.bool_,
            ExprKind::None => match exp.ty().map(|t| self.tt.shallow(t)) {
                Some(t) if matches!(self.tt.kind(t), TyKind::Option(_)) => t,
                _ => {
                    let inner = self.var(e.span);
                    self.tt.option(inner)
                }
            },
            ExprKind::Str(parts) => {
                for p in parts {
                    if let StrPart::Interp(inner, spec) = p {
                        let t = self.check_expr(inner, Exp::Any);
                        if let Some(spec) = spec {
                            self.formats.push((self.file, t, *spec));
                        }
                    }
                }
                self.tt.string
            }
            ExprKind::Name(id) => match self.used(id) {
                Some(def) => self.value_of_def(def, e.span, exp),
                None => self.tt.unknown,
            },
            ExprKind::SelfValue => {
                let own = match self.res.use_at(self.file, e.span.start) {
                    Some(d) => self.local_tys.get(&d).copied().unwrap_or(self.tt.unknown),
                    None => self.tt.unknown,
                };
                let src = &self.program.module(self.file).src;
                if &src[e.span.start as usize..e.span.end as usize] != "super" {
                    own
                } else {
                    match self.tt.kind(own).clone() {
                        TyKind::Adt(d, _) => match self.adt_base_ty(d) {
                            Some(b) => b,
                            None => {
                                self.err(
                                    Code::SelfOutsideType,
                                    e.span,
                                    "`super` needs an `obj` that extends another `obj`",
                                );
                                self.tt.unknown
                            }
                        },
                        _ => {
                            self.err(
                                Code::SelfOutsideType,
                                e.span,
                                "`super` is only available in a method of an `obj`",
                            );
                            self.tt.unknown
                        }
                    }
                }
            }
            ExprKind::SelfType => self.tt.unknown,
            ExprKind::Underscore => self.tt.unknown,
            ExprKind::DotName(name) => self.dot_name(e, name, exp),
            ExprKind::Paren(inner) => self.check_expr(inner, exp),
            ExprKind::Tuple(items) => self.tuple_expr(e, items, exp),
            ExprKind::BraidRepeat { items, count } => self.braid_repeat_expr(e, items, count, exp),
            ExprKind::List(items) => self.list_expr(e, items, exp),
            ExprKind::Soa(items) => self.soa_expr(e, items, exp),
            ExprKind::Set(items) => self.set_expr(e, items, exp),
            ExprKind::Repeat { value, count } => self.repeat_expr(value, count, exp),
            ExprKind::Map(items) => self.map_expr(e, items, exp),
            ExprKind::Builder(b) => self.builder_expr(e, b, exp),
            ExprKind::StructLit { ty, fields } => self.struct_lit(e, ty, fields, exp),
            ExprKind::Field {
                base,
                name,
                optional,
            } => self.field_expr(e, base, name, *optional, exp),
            ExprKind::TupleIndex { base, index } => self.tuple_index(e, base, *index),
            ExprKind::Index { base, index } => self.index_expr(e, base, index),
            ExprKind::Call { callee, args, mark } => self.call_expr(e, callee, args, *mark, exp),
            ExprKind::TypeApply { base, args } => self.type_apply(e, base, args),
            ExprKind::Unary { op, operand } => self.unary(e, *op, operand, exp),
            ExprKind::Copy(inner) => {
                let t = self.check_expr(inner, exp);
                // Copying a window makes the list it covers.
                if let TyKind::Slice(el) = self.kind_of(t) {
                    return self.tt.list(el);
                }
                // A type parameter may always be copied: each instance knows its type and copies the right way.
                let generic =
                    matches!(self.kind_of(t), TyKind::Param(g) if !self.linear.contains(&g));
                if let Some(i) = self.core_iface("clone") {
                    if !generic && !self.provides(t, i) {
                        let s = self.show(t);
                        self.err(Code::NotCopyable,
                            e.span,
                            format!("`copy` needs a type that can be copied, but `{s}` cannot; an `obj` must provide `clone` (`impl clone for ...`)"),
                        );
                    }
                }
                t
            }
            ExprKind::Binary { op, lhs, rhs } => self.binary(e, *op, lhs, rhs, exp),
            ExprKind::In { lhs, rhs } => self.in_expr(lhs, rhs),
            ExprKind::Assign { op, lhs, rhs } => self.assign(e, *op, lhs, rhs),
            ExprKind::IncDec { operand, .. } => {
                let t = self.check_expr(operand, Exp::Any);
                if !self.is_numeric(t) {
                    let s = self.show(t);
                    self.err(
                        Code::OperatorNotSupported,
                        operand.span,
                        format!("`++` and `--` need a number, not `{s}`"),
                    );
                }
                self.tt.void
            }
            ExprKind::Range {
                start, end, step, ..
            } => self.range_expr(e, start, end, step, exp),
            ExprKind::Ternary { cond, then, else_ } => {
                self.check_coerce(cond, self.tt.bool_);
                let a = self.check_expr(then, exp);
                let b = self.check_expr(else_, exp);
                self.join(
                    &[(a, then.span), (b, else_.span)],
                    exp,
                    "the two sides of `? :`",
                )
            }
            ExprKind::Try(inner) => self.try_expr(e, inner),
            ExprKind::Is { value, pattern } => {
                let vt = self.check_expr(value, Exp::Any);
                self.check_pattern(pattern, vt);
                self.tt.bool_
            }
            ExprKind::Convert { value, ty, checked } => self.convert(e, value, ty, *checked),
            ExprKind::Closure(c) => {
                let t = self.closure(e, c, exp);
                self.no_scalable_captures(e.span, c);
                t
            }
            ExprKind::If(i) => self.if_expr(i, exp, false),
            ExprKind::Unless(i) => self.if_expr(i, exp, true),
            ExprKind::MetaIf(i) => {
                let src = &self.program.module(self.file).src;
                if crate::meta::chooses_then(i, src, &self.program.target) {
                    self.check_block(&i.then, exp)
                } else {
                    match &i.else_ {
                        Some(el) => self.check_expr(el, exp),
                        None => self.tt.void,
                    }
                }
            }
            ExprKind::Switch(s) => self.switch_expr(e, s, exp),
            ExprKind::Select(arms) => self.select_expr(arms, exp),
            ExprKind::Scope { name, body } => {
                // The handle `s` is a library value, so `s.spawn(...)` is an ordinary method call.
                let handle = (0..self.res.defs.len() as u32).map(DefId).find(|d| {
                    let def = self.def(*d);
                    def.kind == DefKind::Struct
                        && def.name == "scope_handle"
                        && self.is_core_def(*d)
                });
                let decl = self.res.decls.get(&(self.file, name.span.start)).copied();
                if let (Some(h), Some(d)) = (handle, decl) {
                    let ht = self.own_adt_ty(h);
                    self.local_tys.insert(d, ht);
                }
                let t = self.check_block(body, Exp::Discard);
                let _ = t;
                self.tt.void
            }
            ExprKind::Block(b) => self.check_block(b, exp),
            ExprKind::Unsafe(b) => {
                self.unsafe_depth += 1;
                let t = self.check_block(b, exp);
                self.unsafe_depth -= 1;
                t
            }
            ExprKind::Loop(b) => self.loop_expr(None, b, exp),
            ExprKind::While { cond, body } => {
                self.check_coerce(cond, self.tt.bool_);
                self.looped(None, false, |c| {
                    c.check_block(body, Exp::Discard);
                });
                self.tt.void
            }
            ExprKind::DoWhile { body, cond } => {
                self.looped(None, false, |c| {
                    c.check_block(body, Exp::Discard);
                });
                self.check_coerce(cond, self.tt.bool_);
                self.tt.void
            }
            ExprKind::For(f) => self.for_expr(f),
            ExprKind::Guard { cond, else_ } => {
                self.check_coerce(cond, self.tt.bool_);
                let t = self.check_block(else_, Exp::Discard);
                if !matches!(self.kind_of(t), TyKind::Never) {
                    self.err(Code::GuardFallsThrough,
                        else_.span,
                        "the `else` block of a `guard` must leave: end it with `return`, `break`, `continue` or a call that does not return",
                    );
                }
                self.tt.void
            }
            ExprKind::Return(v) => self.return_expr(e, v),
            ExprKind::Yield(v) => self.yield_expr(e, v),
            ExprKind::Break { label, value } => {
                self.break_expr(e, label.as_ref(), value.as_deref())
            }
            ExprKind::Continue { .. } => self.tt.never,
            ExprKind::Become(call) => self.become_expr(e, call),
            ExprKind::Defer(inner) => {
                let t = self.check_expr(inner, Exp::Discard);
                if matches!(self.kind_of(t), TyKind::Result(..)) {
                    self.err(Code::BadDefer,
                        inner.span,
                        "this returns a result, and `defer` has nowhere to send the error; handle it inside the deferred code",
                    );
                }
                self.tt.void
            }
            ExprKind::Meta(inner) => {
                self.meta_depth += 1;
                let t = self.check_expr(inner, exp);
                self.meta_depth -= 1;
                t
            }
            ExprKind::Labeled { label, body } => self.labeled(label, body, exp),
            ExprKind::Asm(a) => self.asm_expr(e, a),
            ExprKind::Error => self.tt.unknown,
        }
    }

    // ---- Literals ------------------------------------------------------------------------------

    pub(crate) fn int_literal(&mut self, e: &'p Expr, exp: Exp, negative: bool) -> Ty {
        let src = &self.program.module(self.file).src;
        let text = &src[e.span.start as usize..e.span.end as usize];
        let value = literal_value(text);
        let ty = match exp.ty().map(|t| self.peel_option(t)) {
            Some(t)
                if matches!(self.tt.kind_of(t), TyKind::Int(_))
                    || self.tt.var_info(t).is_some_and(|(k, _)| k == VarKind::Int) =>
            {
                t
            }
            _ => self.tt.fresh(VarKind::Int, e.span),
        };
        match value {
            Some(v) => self.lits.push(LitCheck {
                ty,
                magnitude: v,
                big: None,
                negative,
                file: self.file,
                span: e.span,
            }),
            None => match crate::typecheck::literal_words(text) {
                Some(w) => self.lits.push(LitCheck {
                    ty,
                    magnitude: u128::MAX,
                    big: Some(w),
                    negative,
                    file: self.file,
                    span: e.span,
                }),
                None => self.err(Code::NumberTooLarge, e.span, "this number is too large"),
            },
        }
        self.record(e, ty);
        ty
    }

    /// The type of a float literal (or a literal constant) where `exp` is expected: that type when it is
    /// a float type or a float literal variable, else a fresh float literal variable (`float` by default).
    fn float_literal_ty_at(&mut self, exp: Exp, span: Span) -> Ty {
        let target = exp.ty().map(|t| self.peel_option(t));
        if let Some(t) = target {
            if matches!(self.tt.kind_of(t), TyKind::Float(_))
                || self
                    .tt
                    .var_info(t)
                    .is_some_and(|(k, _)| k == VarKind::Float)
            {
                return t;
            }
        }
        self.tt.fresh(VarKind::Float, span)
    }

    fn float_literal_ty(&mut self, exp: Exp) -> Ty {
        self.float_literal_ty_at(exp, Span::new(0, 0))
    }

    /// Is this a module-level `const` with no type annotation whose value is a bare float literal?
    pub(crate) fn is_literal_const(&self, def: DefId) -> bool {
        matches!(
            self.nodes.get(&def),
            Some(Node::Global { decl, .. })
                if decl.kind == DeclKind::Const
                    && decl.ty.is_none()
                    && matches!(decl.init.as_ref().map(|i| &i.kind), Some(ExprKind::Float))
        )
    }

    // ---- Names ----------------------------------------------------------------------------------

    pub(crate) fn value_of_def(&mut self, def: DefId, span: Span, exp: Exp) -> Ty {
        let d = self.def(def);
        match d.kind {
            DefKind::Local | DefKind::Param => {
                self.local_tys.get(&def).copied().unwrap_or(self.tt.unknown)
            }
            DefKind::Const | DefKind::Var => match self.nodes.get(&def) {
                Some(Node::Global { .. }) => {
                    if self.meta_depth > 0 && d.kind == DefKind::Var {
                        let name = d.name.clone();
                        self.err(
                            Code::NotAtCompileTime,
                            span,
                            format!("`{name}` is a `var`; compile-time code cannot read it"),
                        );
                    }
                    self.check_unsafe_var(span, def);
                    let declared = self.global_ty(def);
                    // A module-level `const` with no type and a float literal as its value is a
                    // literal constant: each use takes the type its context asks for, like the
                    // literal written there (`const p: float256 = math.pi`).
                    if self.is_literal_const(def) {
                        return self.float_literal_ty(exp);
                    }
                    declared
                }
                _ => self.local_tys.get(&def).copied().unwrap_or(self.tt.unknown),
            },
            DefKind::Fn => {
                self.check_core_internal(span, def);
                match self
                    .c_fn_value(def, span, exp)
                    .or_else(|| self.fn_value(def, span))
                {
                    Some(t) => t,
                    None => self.tt.unknown,
                }
            }
            DefKind::Variant => self.variant_value(def, exp),
            DefKind::Field => self.tt.unknown,
            // A `meta N: int` parameter used as a value in the body.
            DefKind::GenericParam if self.meta_params.contains(&def) => self.tt.int,
            DefKind::GenericParam => {
                let name = d.name.clone();
                self.err(
                    Code::NotAValue,
                    span,
                    format!("`{name}` is a type, not a value"),
                );
                self.tt.unknown
            }
            DefKind::BuiltinFn => {
                let name = d.name.clone();
                self.err(
                    Code::MethodNotCalled,
                    span,
                    format!("`{name}` is not a value; call it: `{name}(...)`"),
                );
                self.tt.unknown
            }
            DefKind::Struct
            | DefKind::Obj
            | DefKind::Enum
            | DefKind::Interface
            | DefKind::TypeAlias
            | DefKind::BuiltinType => {
                let name = d.name.clone();
                self.err(
                    Code::NotAValue,
                    span,
                    format!("`{name}` is a type, not a value"),
                );
                self.tt.unknown
            }
            _ => self.tt.unknown,
        }
    }

    /// A function used as a value: `fn(params) -> ret`, generics instantiated.
    /// The name of a top-level function where a C function pointer is wanted: the address C can call.
    fn c_fn_value(&mut self, def: DefId, span: Span, exp: Exp) -> Option<Ty> {
        let Exp::Is(want) = exp else {
            return None;
        };
        let want = self.peel_option(want);
        let TyKind::CFn(ps, r) = self.kind_of(want) else {
            return None;
        };
        let sig = self.fn_sig(def)?;
        let plain = sig.generics.is_empty()
            && !sig.has_self
            && !self.async_fns_decl.contains(&def)
            && !self.foreign_fns.contains(&def)
            && sig.params.len() == ps.len()
            && sig
                .params
                .iter()
                .all(|p| matches!(p.mode, None | Some(Mode::Let)));
        let matches = plain
            && sig
                .params
                .iter()
                .zip(&ps)
                .all(|(p, w)| self.tt.unify(p.ty, *w))
            && self.tt.unify(sig.ret, r);
        if !matches {
            let (name, t) = (self.def(def).name.clone(), self.show(want));
            self.err(Code::TypeMismatch,
                span,
                format!("`{name}` cannot be a `{t}`: only a top-level Pelago function with the same parameters and result can (no method, generic or `async fn`, no `inout` or `sink`)"),
            );
        }
        Some(want)
    }

    pub(crate) fn fn_value(&mut self, def: DefId, span: Span) -> Option<Ty> {
        let sig = self.fn_sig(def)?;
        if sig.has_self {
            let name = self.def(def).name.clone();
            self.err(
                Code::MethodNotCalled,
                span,
                format!("`{name}` is a method; call it on a value: `value.{name}(...)`"),
            );
            return Some(self.tt.unknown);
        }
        let map = self.fresh_map(&sig.generics, span);
        self.note_call(span, def, &map);
        let params: Vec<ParamTy> = sig
            .params
            .iter()
            .map(|p| ParamTy {
                mode: p.mode,
                ty: self.tt.subst(p.ty, &map),
            })
            .collect();
        let ret = self.tt.subst(sig.ret, &map);
        Some(self.tt.mk(TyKind::Fn(params, ret, false)))
    }

    pub(crate) fn fresh_map(&mut self, generics: &[DefId], span: Span) -> HashMap<DefId, Ty> {
        let tys: Vec<Ty> = generics.iter().map(|_| self.var(span)).collect();
        self.queue_bounds(generics, &tys, span);
        generics.iter().copied().zip(tys).collect()
    }

    /// An enum case used as a value: a constant for `empty`, a function for `circle(r)`.
    fn variant_value(&mut self, variant: DefId, exp: Exp) -> Ty {
        let Some(owner) = self.def(variant).parent else {
            return self.tt.unknown;
        };
        let fields = self.variant_fields(variant);
        let gens = self.adt_generics(owner);
        let span = self.def(variant).span;
        let map = self.fresh_map(&gens, span);
        let args: Vec<Ty> = gens.iter().map(|g| map[g]).collect();
        let enum_ty = self.tt.mk(TyKind::Adt(owner, args));
        if let Exp::Is(want) = exp {
            self.tt.unify(enum_ty, want);
        }
        if fields.is_empty() {
            return enum_ty;
        }
        let params: Vec<ParamTy> = fields
            .iter()
            .map(|(_, t)| ParamTy {
                mode: None,
                ty: self.tt.subst(*t, &map),
            })
            .collect();
        self.tt.mk(TyKind::Fn(params, enum_ty, false))
    }

    /// `.circle` where the enum comes from the expected type.
    fn dot_name(&mut self, e: &'p Expr, name: &Ident, exp: Exp) -> Ty {
        let want = exp.ty().map(|t| self.peel_option(t));
        let Some(want) = want else {
            self.err(
                Code::CannotInferEnum,
                e.span,
                "cannot tell which enum this case belongs to; write `type.case` or give a type",
            );
            return self.tt.unknown;
        };
        let TyKind::Adt(def, _) = self.kind_of(want) else {
            if !self.tt.is_unknown(want) {
                let s = self.show(want);
                self.err(
                    Code::TypeMismatch,
                    e.span,
                    format!(
                        "`.{}` needs an enum, but `{s}` is expected here",
                        self.text(name)
                    ),
                );
            }
            return self.tt.unknown;
        };
        let n = self.text(name);
        match self.res.member(def, n) {
            Some(v) if self.def(v).kind == DefKind::Variant => {
                self.note_member(name.span, v);
                self.variant_value(v, Exp::Is(want))
            }
            _ => {
                let tn = self.def(def).name.clone();
                self.err(
                    Code::UnknownCase,
                    name.span,
                    format!("`{tn}` has no case `{n}`"),
                );
                self.tt.unknown
            }
        }
    }

    // ---- Collections ------------------------------------------------------------------------------

    /// The slot types and the length of the braid type that is expected here, when the length is known.
    fn expected_braid(&mut self, exp: Exp) -> Option<(Vec<Ty>, u64)> {
        let t = exp.ty()?;
        match self.kind_of(t) {
            TyKind::AltTuple(ts, ArrayLen::Known(n)) => Some((ts, n)),
            _ => None,
        }
    }

    /// A parenthesised list where the type says it is a braid: one item per slot, item `i` of the type of
    /// slot `i mod k` (rule L1 of the alternating types).
    fn braid_literal(&mut self, e: &'p Expr, items: &'p [Expr], ts: Vec<Ty>, n: u64) -> Ty {
        if items.len() as u64 != n {
            self.err(
                Code::BadBraid,
                e.span,
                format!(
                    "this braid has {n} slots but the list has {} items; slot {} has no value",
                    items.len(),
                    items.len().min(n as usize)
                ),
            );
        }
        for (i, x) in items.iter().enumerate() {
            let want = ts[i % ts.len().max(1)];
            let t = self.check_expr(x, Exp::Is(want));
            if !self.try_coerce(t, want) {
                let (a, b) = (self.show(want), self.show(t));
                self.err(
                    Code::TypeMismatch,
                    x.span,
                    format!("slot {i} of this braid is `{a}`, but this is `{b}`"),
                );
            }
        }
        self.tt.mk(TyKind::AltTuple(ts, ArrayLen::Known(n)))
    }

    /// `(a, b; 6)`: the cycle `a, b` repeated up to the length (rule L2).
    fn braid_repeat_expr(
        &mut self,
        e: &'p Expr,
        items: &'p [Expr],
        count: &'p Expr,
        exp: Exp,
    ) -> Ty {
        let len = self.len_of(count);
        self.check_expr(count, Exp::Is(self.tt.int));
        let ArrayLen::Known(n) = len else {
            self.err(
                Code::BadBraid,
                count.span,
                "the length of a braid must be a constant number",
            );
            for x in items {
                self.check_expr(x, Exp::Any);
            }
            return self.tt.unknown;
        };
        let want = self.expected_braid(exp);
        let tys: Vec<Ty> = items
            .iter()
            .enumerate()
            .map(|(i, x)| match &want {
                Some((w, _)) if w.len() == items.len() => {
                    let t = self.check_expr(x, Exp::Is(w[i]));
                    if self.try_coerce(t, w[i]) {
                        w[i]
                    } else {
                        t
                    }
                }
                _ => self.check_expr(x, Exp::Any),
            })
            .collect();
        if items.len() < 2 {
            self.err(
                Code::BadBraid,
                e.span,
                "a braid cycle needs at least two types: `(a, b; 6)`",
            );
        }
        self.tt.mk(TyKind::AltTuple(tys, ArrayLen::Known(n)))
    }

    fn tuple_expr(&mut self, e: &'p Expr, items: &'p [Expr], exp: Exp) -> Ty {
        if items.is_empty() {
            return self.tt.void;
        }
        // The annotation decides: a list where a braid is expected is a braid (rule L3).
        if let Some((ts, n)) = self.expected_braid(exp) {
            return self.braid_literal(e, items, ts, n);
        }
        let want: Option<Vec<Ty>> = match exp.ty().map(|t| self.kind_of(t)) {
            Some(TyKind::Tuple(ts)) if ts.len() == items.len() => Some(ts),
            _ => None,
        };
        let tys: Vec<Ty> = items
            .iter()
            .enumerate()
            .map(|(i, x)| match &want {
                Some(w) => {
                    let t = self.check_expr(x, Exp::Is(w[i]));
                    if self.try_coerce(t, w[i]) {
                        w[i]
                    } else {
                        t
                    }
                }
                None => self.check_expr(x, Exp::Any),
            })
            .collect();
        self.tt.tuple(tys)
    }

    /// The element type a list-like literal should have, from the expected type.
    fn expected_elem(&self, exp: Exp) -> Option<Ty> {
        let t = exp.ty()?;
        match self.tt.kind_of(self.peel_option(t)) {
            TyKind::List(e)
            | TyKind::Array(e, _)
            | TyKind::Set(e)
            | TyKind::Iter(e)
            | TyKind::Soa(e, _) => Some(*e),
            _ => None,
        }
    }

    fn elements(&mut self, items: &'p [ListItem], want: Option<Ty>, span: Span) -> Ty {
        let elem = match want {
            Some(w) => w,
            None => self.var(span),
        };
        for it in items {
            if it.spread {
                let t = self.check_expr(&it.value, Exp::Any);
                match self.kind_of(t) {
                    TyKind::List(e)
                    | TyKind::Slice(e)
                    | TyKind::Array(e, _)
                    | TyKind::Set(e)
                    | TyKind::Iter(e)
                    | TyKind::Range(e) => {
                        self.coerce_at(e, elem, it.value.span, "the spread items");
                    }
                    TyKind::Unknown => {}
                    _ => {
                        let s = self.show(t);
                        self.err(
                            Code::NotAList,
                            it.value.span,
                            format!("`...` needs a list, but this is `{s}`"),
                        );
                    }
                }
            } else {
                let t = self.check_expr(&it.value, Exp::Is(elem));
                self.coerce_at(t, elem, it.value.span, "this item");
            }
        }
        elem
    }

    fn list_expr(&mut self, e: &'p Expr, items: &'p [ListItem], exp: Exp) -> Ty {
        // A literal where lanes are expected is those lanes.
        if let Some(t) = exp.ty() {
            if let Some(array) = self.lanes_array(t) {
                if self.is_scalable(t) {
                    let s = self.show(t);
                    self.err(
                        Code::BadLanes,
                        e.span,
                        format!("`{s}` has no literal, since its number of lanes is the machine's: make it with `splat`, `counting` or a load"),
                    );
                }
                if !items.iter().any(|i| i.spread) {
                    self.list_expr(e, items, Exp::Is(array));
                    return t;
                }
            }
        }
        let want = self.expected_elem(exp);
        let elem = self.elements(items, want, e.span);
        // A literal where a fixed array is expected is that array.
        if let Some(t) = exp.ty() {
            if let TyKind::Array(_, len) = self.kind_of(self.peel_option(t)) {
                if !items.iter().any(|i| i.spread) {
                    let n = items.len() as u64;
                    let ok = match len {
                        ArrayLen::Known(k) => k == n,
                        _ => true,
                    };
                    if !ok {
                        self.err(
                            Code::TypeMismatch,
                            e.span,
                            format!(
                                "this array has {n} items, but {} are expected",
                                match len {
                                    ArrayLen::Known(k) => k,
                                    _ => n,
                                }
                            ),
                        );
                    }
                    return self.tt.mk(TyKind::Array(elem, ArrayLen::Known(n)));
                }
            }
        }
        self.tt.list(elem)
    }

    /// `soa [a, b]`: the element type comes from the expected type or from the items.
    fn soa_expr(&mut self, e: &'p Expr, items: &'p [ListItem], exp: Exp) -> Ty {
        let want = exp
            .ty()
            .and_then(|t| match self.kind_of(self.peel_option(t)) {
                TyKind::Soa(el, _) => Some(el),
                _ => None,
            });
        let elem = self.elements(items, want, e.span);
        self.soa_elem_ok(elem, e.span);
        let len = match exp.ty().map(|t| self.kind_of(self.peel_option(t))) {
            Some(TyKind::Soa(_, n)) => n,
            _ => ArrayLen::Unknown,
        };
        self.tt.mk(TyKind::Soa(elem, len))
    }

    fn set_expr(&mut self, e: &'p Expr, items: &'p [ListItem], exp: Exp) -> Ty {
        let want = self.expected_elem(exp);
        let elem = self.elements(items, want, e.span);
        self.tt.mk(TyKind::Set(elem))
    }

    fn repeat_expr(&mut self, value: &'p Expr, count: &'p Expr, exp: Exp) -> Ty {
        let want = self.expected_elem(exp);
        let t = match want {
            Some(w) => self.check_coerce(value, w),
            None => self.check_expr(value, Exp::Any),
        };
        self.check_coerce(count, self.tt.int);
        // A length known at compile time makes a fixed array; any other count makes a list.
        match self.len_of(count) {
            ArrayLen::Unknown => self.tt.mk(TyKind::List(t)),
            len => self.tt.mk(TyKind::Array(t, len)),
        }
    }

    fn map_expr(&mut self, e: &'p Expr, items: &'p [MapItem], exp: Exp) -> Ty {
        let (wk, wv) = match exp.ty().map(|t| self.kind_of(self.peel_option(t))) {
            Some(TyKind::Map(k, v)) => (Some(k), Some(v)),
            _ => (None, None),
        };
        let k = match wk {
            Some(k) => k,
            None => self.var(e.span),
        };
        let v = match wv {
            Some(v) => v,
            None => self.var(e.span),
        };
        for it in items {
            match it {
                MapItem::Pair(key, val) => {
                    let kt = self.check_expr(key, Exp::Is(k));
                    self.coerce_at(kt, k, key.span, "this key");
                    let vt = self.check_expr(val, Exp::Is(v));
                    self.coerce_at(vt, v, val.span, "this value");
                }
                MapItem::Spread(x) => {
                    let t = self.check_expr(x, Exp::Any);
                    let want = self.tt.mk(TyKind::Map(k, v));
                    self.coerce_at(t, want, x.span, "the spread map");
                }
            }
        }
        self.tt.mk(TyKind::Map(k, v))
    }

    /// The types bound by the patterns of `for pats of/in source`.
    pub(crate) fn iteration_types(
        &mut self,
        source: Ty,
        pats: usize,
        over_keys: bool,
        span: Span,
    ) -> Vec<Ty> {
        let k = self.kind_of(source);
        let unknown = vec![self.tt.unknown; pats.max(1)];
        let one = |c: &mut Self, e: Ty| -> Vec<Ty> {
            match pats {
                1 => vec![e],
                2 => vec![c.tt.int, e],
                _ => vec![e; pats],
            }
        };
        // A strand view (`core.braid`) is walked in place by the lowering, so it needs no `iter` call (which would
        // also be recorded at the span of the expression being looped over and hide the call that makes the view).
        if let TyKind::Adt(d, args) = &k {
            if args.len() == 1 && matches!(self.def(*d).name.as_str(), "strand" | "strand_mut") {
                return one(self, args[0]);
            }
        }
        if matches!(k, TyKind::Adt(..)) {
            if let Some(m) = self.lookup_method(source, "iter", span) {
                let r = self.tt.subst(m.sig.ret, &m.map);
                if let TyKind::Iter(e) = self.kind_of(r) {
                    self.note_call(span, m.def, &m.map);
                    return one(self, e);
                }
            }
        }
        match k {
            TyKind::List(e)
            | TyKind::Slice(e)
            | TyKind::Array(e, _)
            | TyKind::Soa(e, _)
            | TyKind::Iter(e)
            | TyKind::Set(e)
            | TyKind::Range(e) => one(self, e),
            TyKind::Map(key, val) => {
                if over_keys {
                    vec![key]
                } else {
                    match pats {
                        1 => vec![self.tt.tuple(vec![key, val])],
                        _ => vec![key, val],
                    }
                }
            }
            TyKind::Str | TyKind::String => {
                self.err(
                    Code::NotIterable,
                    span,
                    "text is not a list; use `.chars()` to loop over characters",
                );
                unknown
            }
            _ if self.open_var(source) || self.tt.is_unknown(source) => unknown,
            _ => {
                let s = self.show(source);
                self.err(Code::NotIterable, span, format!("cannot loop over `{s}`"));
                unknown
            }
        }
    }

    fn builder_expr(&mut self, e: &'p Expr, b: &'p Builder, exp: Exp) -> Ty {
        let mut first_elem: Option<Ty> = None;
        for c in &b.clauses {
            match c {
                Clause::Of { pats, source } => {
                    let st = self.check_expr(source, Exp::Any);
                    let tys = self.iteration_types(st, pats.len(), false, source.span);
                    for (p, t) in pats.iter().zip(tys.iter()) {
                        self.check_irrefutable(p, *t);
                    }
                    if first_elem.is_none() {
                        first_elem = tys.last().copied();
                    }
                }
                Clause::If(cond) => {
                    self.check_coerce(cond, self.tt.bool_);
                }
            }
        }
        let want_elem = self.expected_elem(exp);
        let item = match &b.result {
            Some(r) => match want_elem {
                Some(w) if b.kind != BuilderKind::Map => self.check_coerce(r, w),
                _ => self.check_expr(r, Exp::Any),
            },
            None => first_elem.unwrap_or(self.tt.unknown),
        };
        match b.kind {
            BuilderKind::List => self.tt.list(item),
            BuilderKind::Set => self.tt.mk(TyKind::Set(item)),
            BuilderKind::Stream => self.tt.mk(TyKind::Iter(item)),
            BuilderKind::Map => {
                let v = match &b.value {
                    Some(v) => self.check_expr(v, Exp::Any),
                    None => self.var(e.span),
                };
                self.tt.mk(TyKind::Map(item, v))
            }
        }
    }

    // ---- Field access and indexing ---------------------------------------------------------------------

    fn tuple_index(&mut self, e: &'p Expr, base: &'p Expr, index: Span) -> Ty {
        let bt = self.check_expr(base, Exp::Any);
        let text = &self.program.module(self.file).src[index.start as usize..index.end as usize];
        let i: usize = text.parse().unwrap_or(usize::MAX);
        match self.kind_of(bt) {
            TyKind::Tuple(ts) => match ts.get(i) {
                Some(t) => *t,
                None => {
                    self.err(
                        Code::OutOfRange,
                        e.span,
                        format!(
                            "this tuple has {} items; there is no position {i}",
                            ts.len()
                        ),
                    );
                    self.tt.unknown
                }
            },
            TyKind::AltTuple(ts, n) => {
                if let ArrayLen::Known(n) = n {
                    if i as u64 >= n {
                        self.err(
                            Code::OutOfRange,
                            e.span,
                            format!("this braid has {n} slots; there is no slot {i}"),
                        );
                        return self.tt.unknown;
                    }
                }
                ts.get(i % ts.len().max(1))
                    .copied()
                    .unwrap_or(self.tt.unknown)
            }
            TyKind::Unknown | TyKind::Var(_) => self.tt.unknown,
            _ => {
                let s = self.show(bt);
                self.err(Code::NotIndexable, e.span, format!("`{s}` is not a tuple"));
                self.tt.unknown
            }
        }
    }

    fn index_expr(&mut self, e: &'p Expr, base: &'p Expr, index: &'p Expr) -> Ty {
        let bt = self.check_expr(base, Exp::Any);
        let mut bt = self.peel_boxes(bt);
        if let Some(a) = self.lanes_array(bt) {
            bt = a;
        }
        let k = self.kind_of(bt);
        match k {
            TyKind::List(elem) | TyKind::Array(elem, _) | TyKind::Slice(elem) => {
                if matches!(index.kind, ExprKind::Range { .. }) {
                    let r = self.int_range_ty();
                    self.check_expr(index, Exp::Is(r));
                    if matches!(k, TyKind::Slice(_)) {
                        return self.tt.mk(TyKind::Slice(elem));
                    }
                    return self.tt.list(elem);
                }
                self.check_coerce(index, self.tt.int);
                if let TyKind::Array(_, ArrayLen::Known(len)) = k {
                    self.check_constant_index(e, index, len);
                }
                elem
            }
            TyKind::Soa(elem, _) => {
                self.check_coerce(index, self.tt.int);
                elem
            }
            TyKind::AltTuple(ts, n) => self.braid_index(e, index, ts, n),
            TyKind::Map(key, val) => {
                self.check_coerce(index, key);
                val
            }
            TyKind::String | TyKind::Str => {
                if matches!(index.kind, ExprKind::Range { .. }) {
                    let r = self.int_range_ty();
                    self.check_expr(index, Exp::Is(r));
                    return self.tt.str_;
                }
                self.check_expr(index, Exp::Any);
                self.err(
                    Code::NotIndexable,
                    e.span,
                    "text cannot be indexed by position; use a range like `s[0..3]` or `.chars()`",
                );
                self.tt.unknown
            }
            TyKind::Unknown | TyKind::Var(_) => {
                self.check_expr(index, Exp::Any);
                self.tt.unknown
            }
            _ => {
                self.check_expr(index, Exp::Any);
                let s = self.show(bt);
                self.err(
                    Code::NotIndexable,
                    e.span,
                    format!("`{s}` cannot be indexed"),
                );
                self.tt.unknown
            }
        }
    }

    /// An array's length is part of its type, so a constant position outside it is known to be wrong here.
    fn check_constant_index(&mut self, e: &'p Expr, index: &'p Expr, len: u64) {
        let (number, negative) = match &index.kind {
            ExprKind::Unary { op, operand } if *op == Punct::Minus => (operand.as_ref(), true),
            _ => (index, false),
        };
        if !matches!(number.kind, ExprKind::Int) {
            return;
        }
        let src = &self.program.module(self.file).src;
        let Some(value) = literal_value(&src[number.span.start as usize..number.span.end as usize])
        else {
            return;
        };
        if value >= u128::from(len) || (negative && value > 0) {
            let sign = if negative { "-" } else { "" };
            self.err(
                Code::OutOfRange,
                e.span,
                format!("this array has {len} elements; there is no element {sign}{value}"),
            );
        }
    }

    /// `x[3]` on a braid: a constant position has the type of its slot (rule A1); a position known only at
    /// run time has a type only when every type of the cycle is the same (rule A2).
    fn braid_index(&mut self, e: &'p Expr, index: &'p Expr, ts: Vec<Ty>, n: ArrayLen) -> Ty {
        let k = ts.len().max(1);
        if matches!(index.kind, ExprKind::Int) {
            self.check_coerce(index, self.tt.int);
            let text = self.program.module(self.file).src
                [index.span.start as usize..index.span.end as usize]
                .replace('_', "");
            let i: u64 = text.parse().unwrap_or(u64::MAX);
            if let ArrayLen::Known(len) = n {
                if i >= len {
                    self.err(
                        Code::OutOfRange,
                        e.span,
                        format!("this braid has {len} slots; there is no slot {i}"),
                    );
                    return self.tt.unknown;
                }
            }
            return ts.get(i as usize % k).copied().unwrap_or(self.tt.unknown);
        }
        self.check_coerce(index, self.tt.int);
        let first = ts.first().copied().unwrap_or(self.tt.unknown);
        let first = self.tt.zonk(first);
        let same = ts.iter().all(|t| self.tt.zonk(*t) == first);
        if same {
            return first;
        }
        self.err(Code::BadBraid,
            e.span,
            "the type of this slot depends on the position; use `.first(p)` and `.second(p)` for pair `p`, or a constant position like `x[3]`",
        );
        self.tt.unknown
    }

    fn range_expr(
        &mut self,
        e: &'p Expr,
        start: &'p Option<Box<Expr>>,
        end: &'p Option<Box<Expr>>,
        step: &'p Option<Box<Expr>>,
        exp: Exp,
    ) -> Ty {
        let want = match exp.ty().map(|t| self.kind_of(t)) {
            Some(TyKind::Range(t)) => Some(t),
            _ => None,
        };
        let operand = match want {
            Some(w) => Exp::Is(w),
            None => Exp::Any,
        };
        let mut elem: Option<Ty> = None;
        for part in [start, end].into_iter().flatten() {
            let t = self.check_expr(part, operand);
            match elem {
                None => elem = Some(t),
                Some(prev) => {
                    if !self.try_coerce(t, prev) {
                        let (a, b) = (self.show(prev), self.show(t));
                        self.err(
                            Code::TypeMismatch,
                            part.span,
                            format!(
                                "the two ends of a range must have the same type: `{a}` and `{b}`"
                            ),
                        );
                    }
                }
            }
        }
        let elem = match elem {
            Some(t) => t,
            None => want.unwrap_or_else(|| self.tt.fresh(VarKind::Int, e.span)),
        };
        if let Some(s) = step {
            self.check_coerce(s, elem);
        }
        self.tt.mk(TyKind::Range(elem))
    }

    // ---- Operators -------------------------------------------------------------------------------------------

    fn unary(&mut self, e: &'p Expr, op: Punct, operand: &'p Expr, exp: Exp) -> Ty {
        match op {
            Punct::Minus => {
                let t = if matches!(operand.kind, ExprKind::Int) {
                    let ex = self.operand_exp(exp);
                    self.int_literal(operand, ex, true)
                } else {
                    let ex = self.operand_exp(exp);
                    self.check_expr(operand, ex)
                };
                let k = self.kind_of(t);
                let ok = match k {
                    TyKind::Int(ik) => ik.signed(),
                    TyKind::Float(_) | TyKind::Unknown => true,
                    TyKind::Var(_) => self.is_numeric(t),
                    _ => false,
                };
                if matches!(k, TyKind::Adt(..) | TyKind::Param(_) | TyKind::Any(_)) {
                    return match self.lookup_method(t, "neg", e.span) {
                        Some(m) => {
                            self.note_call(e.span, m.def, &m.map);
                            self.tt.subst(m.sig.ret, &m.map)
                        }
                        None => {
                            let s = self.show(t);
                            self.err(Code::OperatorNotSupported,
                                e.span,
                                format!("cannot negate `{s}`: it does not provide `neg`; write `impl neg for {s}`"),
                            );
                            self.tt.unknown
                        }
                    };
                }
                if !ok {
                    let s = self.show(t);
                    self.err(
                        Code::OperatorNotSupported,
                        e.span,
                        format!("cannot negate `{s}`"),
                    );
                }
                t
            }
            Punct::Bang => {
                let t = self.check_expr(operand, Exp::Is(self.tt.bool_));
                if self.lanes_array(t).is_some() {
                    return self.lanes_method(e, t, "not", None);
                }
                self.coerce_at(t, self.tt.bool_, operand.span, "the operand of `!`");
                self.tt.bool_
            }
            _ => {
                let t = self.check_expr(operand, self.operand_exp(exp));
                if !self.is_int_like(t) {
                    let s = self.show(t);
                    self.err(
                        Code::OperatorNotSupported,
                        e.span,
                        format!("`~` needs an integer, not `{s}`"),
                    );
                }
                t
            }
        }
    }

    fn describe_op(op: Punct) -> &'static str {
        op.as_str()
    }

    fn binary(&mut self, e: &'p Expr, op: Punct, lhs: &'p Expr, rhs: &'p Expr, exp: Exp) -> Ty {
        match op {
            Punct::AndAnd | Punct::OrOr => {
                self.check_coerce(lhs, self.tt.bool_);
                self.check_coerce(rhs, self.tt.bool_);
                self.tt.bool_
            }
            Punct::EqEq | Punct::NotEq | Punct::Lt | Punct::Gt | Punct::LtEq | Punct::GtEq => {
                self.comparison(e, op, lhs, rhs)
            }
            Punct::QuestionQuestion => {
                let lt = self.check_expr(lhs, Exp::Any);
                let inner = match self.kind_of(lt) {
                    TyKind::Option(i) => i,
                    TyKind::Unknown => self.tt.unknown,
                    _ => {
                        let s = self.show(lt);
                        self.err(
                            Code::NotAnOption,
                            lhs.span,
                            format!("`??` needs an option on the left, but this is `{s}`"),
                        );
                        self.tt.unknown
                    }
                };
                let rt = self.check_expr(rhs, Exp::Is(inner));
                if self.try_coerce(rt, inner) {
                    inner
                } else {
                    // `a ?? b` where `b` is an option too.
                    let opt = self.tt.option(inner);
                    self.coerce_at(rt, opt, rhs.span, "the default");
                    opt
                }
            }
            Punct::PipeGt => self.pipe(e, lhs, rhs),
            Punct::Shl | Punct::Shr => {
                let lt = self.check_expr(lhs, self.operand_exp(exp));
                if let Some(t) = self.lanes_binary(e, op, lt, rhs) {
                    return t;
                }
                let rt = self.check_expr(rhs, Exp::Any);
                if !self.is_int_like(lt) || !self.is_int_like(rt) {
                    self.err(
                        Code::OperatorNotSupported,
                        e.span,
                        "shifts work on integers",
                    );
                }
                lt
            }
            Punct::Plus
            | Punct::Minus
            | Punct::Star
            | Punct::Slash
            | Punct::Percent
            | Punct::StarStar
            | Punct::PlusPercent
            | Punct::MinusPercent
            | Punct::StarPercent
            | Punct::Amp
            | Punct::Pipe
            | Punct::Caret => self.arith(e, op, lhs, rhs, exp),
            _ => self.tt.unknown,
        }
    }

    /// `p + n` and `p - n` move an address by `n` bytes, like `ffi.offset`; `p - q` is the bytes between two.
    /// Nothing checks that the result is inside a block, so all of them need `unsafe`.
    fn ptr_arith(&mut self, e: &'p Expr, op: Punct, rhs: &'p Expr) -> Ty {
        if self.unsafe_depth == 0 {
            self.err(
                Code::UnsafeNeeded,
                e.span,
                "nothing checks pointer arithmetic: do it inside `unsafe { ... }`, or in an `unsafe fn`",
            );
        }
        let int = self.tt.int;
        let rt = self.check_expr(rhs, Exp::Is(int));
        if op == Punct::Minus && matches!(self.kind_of(rt), TyKind::Ptr) {
            return int;
        }
        self.coerce_at(rt, int, rhs.span, "the number of bytes");
        self.tt.mk(TyKind::Ptr)
    }

    /// `& | ^ << >> +% -% *%`: only integers have them.
    fn is_int_only(op: Punct) -> bool {
        matches!(
            op,
            Punct::Amp
                | Punct::Pipe
                | Punct::Caret
                | Punct::Shl
                | Punct::Shr
                | Punct::PlusPercent
                | Punct::MinusPercent
                | Punct::StarPercent
        )
    }

    fn arith(&mut self, e: &'p Expr, op: Punct, lhs: &'p Expr, rhs: &'p Expr, exp: Exp) -> Ty {
        let operand = self.operand_exp(exp);
        let lt = self.check_expr(lhs, operand);
        if self.lanes_array(lt).is_some() {
            if let Some(t) = self.lanes_binary(e, op, lt, rhs) {
                return t;
            }
        }
        // On a `T: integer`, the operators that no interface names are the integers' own.
        let builtin = Self::is_int_only(op) && self.is_int_param(lt);
        if !builtin
            && matches!(
                self.kind_of(lt),
                TyKind::Adt(..) | TyKind::Param(_) | TyKind::Any(_)
            )
        {
            return self.user_binary(e, op, lt, rhs);
        }
        if matches!(op, Punct::Plus | Punct::Minus) && matches!(self.kind_of(lt), TyKind::Ptr) {
            return self.ptr_arith(e, op, rhs);
        }
        // Text: `+` joins.
        if op == Punct::Plus && matches!(self.kind_of(lt), TyKind::String | TyKind::Str) {
            let rt = self.check_expr(rhs, Exp::Is(self.tt.str_));
            if !self.try_coerce(rt, self.tt.str_) {
                let s = self.show(rt);
                self.err(
                    Code::OperatorNotSupported,
                    rhs.span,
                    format!("`+` joins text with text, but this is `{s}`"),
                );
            }
            return self.tt.string;
        }
        let rt = self.check_expr(rhs, Exp::Is(lt));
        if !self.tt.unify(lt, rt) {
            if let Some(t) = self.scalar_then_lanes(e, op, lt, rt) {
                return t;
            }
            let (a, b) = (self.show(lt), self.show(rt));
            if !self.tt.is_unknown(lt) && !self.tt.is_unknown(rt) {
                let hint = self.mismatch_hint(rt, lt);
                self.err(
                    Code::OperatorNotSupported,
                    e.span,
                    format!(
                        "cannot use `{}` on `{a}` and `{b}`{hint}",
                        Self::describe_op(op)
                    ),
                );
            }
            return lt;
        }
        let bitwise = matches!(op, Punct::Amp | Punct::Pipe | Punct::Caret);
        let wrapping = matches!(
            op,
            Punct::PlusPercent | Punct::MinusPercent | Punct::StarPercent
        );
        let ok = if bitwise || wrapping {
            self.is_int_like(lt)
        } else {
            self.is_numeric(lt)
        };
        let skip = self.tt.is_unknown(lt)
            || self.open_var(lt)
            || matches!(self.kind_of(lt), TyKind::Adt(..) | TyKind::Param(_));
        if !ok && !skip {
            let s = self.show(lt);
            let what = if bitwise || wrapping {
                "needs integers"
            } else {
                "needs numbers"
            };
            self.err(
                Code::OperatorNotSupported,
                e.span,
                format!("`{}` {what}, but this is `{s}`", Self::describe_op(op)),
            );
        }
        lt
    }

    /// Calls the method `name` of the lanes type `lt` for the operator at `e`.
    /// A closure's environment has a layout, so it cannot hold a `lanes<T>` from outside.
    fn no_scalable_captures(&mut self, span: Span, c: &'p Closure) {
        let mut names = Names(Vec::new());
        crate::visit::Visitor::visit_expr(&mut names, &c.body);
        for (start, at) in names.0 {
            let Some(d) = self.res.use_at(self.file, start) else {
                continue;
            };
            let at_def = self.def(d).span;
            let inside = at_def.start >= span.start && at_def.end <= span.end;
            if let Some(&t) = self.local_tys.get(&d) {
                if !inside {
                    self.not_stored(t, at, "captured by a closure");
                }
            }
        }
    }

    fn lanes_method(&mut self, e: &'p Expr, lt: Ty, name: &str, rhs: Option<&'p Expr>) -> Ty {
        let Some(m) = self.lookup_method(lt, name, e.span) else {
            let s = self.show(lt);
            self.err(
                Code::OperatorNotSupported,
                e.span,
                format!("this operator cannot be used on `{s}`"),
            );
            return self.tt.unknown;
        };
        self.note_call(e.span, m.def, &m.map);
        if let (Some(rhs), Some(p)) = (rhs, m.sig.params.first()) {
            let want = self.tt.subst(p.ty, &m.map);
            self.check_coerce(rhs, want);
        }
        self.tt.subst(m.sig.ret, &m.map)
    }

    /// `& | ^` on masks and bits, and a number on the right of `+ - * /` on lanes. `None` leaves the operator to
    /// the usual rules.
    fn lanes_binary(&mut self, e: &'p Expr, op: Punct, lt: Ty, rhs: &'p Expr) -> Option<Ty> {
        let array = self.lanes_array(lt)?;
        let TyKind::Array(elem, _) = self.kind_of(array) else {
            return None;
        };
        let mask = matches!(self.kind_of(elem), TyKind::Bool);
        let bits = matches!(
            op,
            Punct::Amp
                | Punct::Pipe
                | Punct::Caret
                | Punct::Shl
                | Punct::Shr
                | Punct::PlusPercent
                | Punct::MinusPercent
                | Punct::StarPercent
        );
        if bits && matches!(self.kind_of(elem), TyKind::Float(_)) {
            self.check_expr(rhs, Exp::Any);
            self.err(
                Code::BadLanes,
                e.span,
                format!("float lanes have no `{}`", Self::describe_op(op)),
            );
            return Some(lt);
        }
        let name = match op {
            Punct::Amp if mask => "and",
            Punct::Pipe if mask => "or",
            Punct::Caret if mask => "xor",
            Punct::Amp => "bitAnd",
            Punct::Pipe => "bitOr",
            Punct::Caret => "bitXor",
            Punct::Shl => "shiftLeft",
            Punct::Shr => "shiftRight",
            Punct::PlusPercent => "wrappingAdd",
            Punct::MinusPercent => "wrappingSub",
            Punct::StarPercent => "wrappingMul",
            Punct::Plus | Punct::Minus | Punct::Star | Punct::Slash => {
                let scalar = match &rhs.kind {
                    ExprKind::Int | ExprKind::Float => true,
                    ExprKind::List(_) => false,
                    _ => {
                        let rt = self.check_expr(rhs, Exp::Is(lt));
                        if let Some(other) = self.lanes_array(rt) {
                            if !self.tt.unify(array, other) {
                                let (a, b) = (self.show(lt), self.show(rt));
                                self.err(
                                    Code::BadLanes,
                                    e.span,
                                    format!("`{a}` and `{b}` do not match"),
                                );
                                return Some(lt);
                            }
                        }
                        self.lanes_array(rt).is_none()
                            && !matches!(self.kind_of(rt), TyKind::Adt(..))
                    }
                };
                if !scalar {
                    return None;
                }
                let name = match op {
                    Punct::Plus => "plus",
                    Punct::Minus => "minus",
                    Punct::Star => "times",
                    _ => "over",
                };
                return Some(self.lanes_method(e, lt, name, Some(rhs)));
            }
            _ => return None,
        };
        Some(self.lanes_method(e, lt, name, Some(rhs)))
    }

    /// A number on the left of lanes: `x + v` calls `v.plus(x)`, `x - v` `v.minusFrom(x)` and so on.
    fn scalar_then_lanes(&mut self, e: &'p Expr, op: Punct, lt: Ty, rt: Ty) -> Option<Ty> {
        let array = self.lanes_array(rt)?;
        let TyKind::Array(elem, _) = self.kind_of(array) else {
            return None;
        };
        let name = match op {
            Punct::Plus => "plus",
            Punct::Minus => "minusFrom",
            Punct::Star => "times",
            Punct::Slash => "under",
            _ => return None,
        };
        if !self.tt.unify(lt, elem) {
            return None;
        }
        Some(self.lanes_method(e, rt, name, None))
    }

    fn comparison(&mut self, e: &'p Expr, op: Punct, lhs: &'p Expr, rhs: &'p Expr) -> Ty {
        let lt = self.check_expr(lhs, Exp::Any);
        let rt = self.check_expr(rhs, Exp::Is(lt));
        let text = |c: &Self, t: Ty| matches!(c.kind_of(t), TyKind::String | TyKind::Str);
        if !(text(self, lt) && text(self, rt))
            && !self.try_coerce(rt, lt)
            && !self.try_coerce(lt, rt)
        {
            if !self.tt.is_unknown(lt) && !self.tt.is_unknown(rt) {
                let (a, b) = (self.show(lt), self.show(rt));
                let hint = self.mismatch_hint(rt, lt);
                self.err(
                    Code::NotComparable,
                    e.span,
                    format!("cannot compare `{a}` with `{b}`{hint}"),
                );
            }
            return self.tt.bool_;
        }
        let ordering = !matches!(op, Punct::EqEq | Punct::NotEq);
        self.settle_literal(lt);
        let k = self.kind_of(lt);
        let against_none = matches!(rhs.kind, ExprKind::None) || matches!(lhs.kind, ExprKind::None);
        if !against_none
            && matches!(
                k,
                TyKind::Adt(..)
                    | TyKind::Param(_)
                    | TyKind::Any(_)
                    | TyKind::List(_)
                    | TyKind::Array(..)
                    | TyKind::Tuple(_)
                    | TyKind::AltTuple(..)
                    | TyKind::Option(_)
                    | TyKind::Result(..)
                    | TyKind::Map(..)
                    | TyKind::Set(_)
                    | TyKind::Box(_)
            )
        {
            if ordering && matches!(k, TyKind::Any(_)) {
                let s = self.show(lt);
                self.err(Code::NotComparable,
                    e.span,
                    format!("`{s}` cannot be ordered: values of different types behind `any` have no order"),
                );
                return self.tt.bool_;
            }
            let need = if ordering { "order" } else { "eq" };
            if let Some(i) = self.core_iface(need) {
                if !self.provides(lt, i) {
                    let s = self.show(lt);
                    let hint = self.provide_hint(lt, i);
                    let what = if ordering { "ordered" } else { "compared" };
                    self.err(
                        Code::NotComparable,
                        e.span,
                        format!(
                            "`{s}` cannot be {what} with `{}`: it does not provide `{need}`{hint}",
                            op.as_str()
                        ),
                    );
                    return self.tt.bool_;
                }
            }
        }
        if matches!(k, TyKind::Fn(..)) {
            self.err(Code::NotComparable, e.span, "functions cannot be compared");
        } else if ordering
            && !matches!(
                k,
                TyKind::Int(_)
                    | TyKind::Float(_)
                    | TyKind::Char
                    | TyKind::String
                    | TyKind::Str
                    | TyKind::Var(_)
                    | TyKind::Unknown
                    | TyKind::Adt(..)
                    | TyKind::Param(_)
                    | TyKind::List(_)
                    | TyKind::Tuple(_)
                    | TyKind::AltTuple(..)
                    | TyKind::Box(_)
            )
        {
            let s = self.show(lt);
            self.err(
                Code::NotComparable,
                e.span,
                format!("`{s}` cannot be ordered with `{}`", op.as_str()),
            );
        }
        self.tt.bool_
    }

    fn in_expr(&mut self, lhs: &'p Expr, rhs: &'p Expr) -> Ty {
        let rt = self.check_expr(rhs, Exp::Any);
        let lt = self.check_expr(lhs, Exp::Any);
        let elem = match self.kind_of(rt) {
            TyKind::Range(e)
            | TyKind::List(e)
            | TyKind::Slice(e)
            | TyKind::Array(e, _)
            | TyKind::Set(e)
            | TyKind::Iter(e) => Some(e),
            TyKind::Map(k, _) => Some(k),
            TyKind::Str | TyKind::String => {
                self.coerce_at(lt, self.tt.str_, lhs.span, "the part");
                None
            }
            TyKind::Unknown | TyKind::Var(_) => None,
            _ => {
                let s = self.show(rt);
                self.err(
                    Code::OperatorNotSupported,
                    rhs.span,
                    format!("`in` needs a range, list, set or map, not `{s}`"),
                );
                None
            }
        };
        if let Some(e) = elem {
            self.coerce_at(lt, e, lhs.span, "the value");
        }
        self.tt.bool_
    }

    fn pipe(&mut self, e: &'p Expr, lhs: &'p Expr, rhs: &'p Expr) -> Ty {
        let lt = self.check_expr(lhs, Exp::Any);
        let ft = self.check_expr(rhs, Exp::Any);
        match self.kind_of(ft) {
            TyKind::Fn(params, ret, _) if params.len() == 1 => {
                self.coerce_at(lt, params[0].ty, lhs.span, "the piped value");
                ret
            }
            TyKind::Fn(params, ..) => {
                self.err(
                    Code::NotCallable,
                    e.span,
                    format!(
                        "`|>` needs a function with one parameter, but this takes {}",
                        params.len()
                    ),
                );
                self.tt.unknown
            }
            TyKind::Unknown | TyKind::Var(_) => self.tt.unknown,
            _ => {
                let s = self.show(ft);
                self.err(
                    Code::NotCallable,
                    rhs.span,
                    format!("`|>` needs a function on the right, not `{s}`"),
                );
                self.tt.unknown
            }
        }
    }

    fn assign(&mut self, e: &'p Expr, op: Punct, lhs: &'p Expr, rhs: &'p Expr) -> Ty {
        // `_ = value` throws the value away.
        if matches!(lhs.kind, ExprKind::Underscore) {
            self.check_expr(rhs, Exp::Any);
            return self.tt.void;
        }
        let lt = self.check_expr(lhs, Exp::Any);
        match op {
            Punct::Eq => {
                self.check_coerce(rhs, lt);
            }
            Punct::QuestionQuestionEq => {
                let inner = match self.kind_of(lt) {
                    TyKind::Option(i) => i,
                    TyKind::Unknown => self.tt.unknown,
                    _ => {
                        let s = self.show(lt);
                        self.err(
                            Code::NotAnOption,
                            lhs.span,
                            format!("`??=` needs an option on the left, but this is `{s}`"),
                        );
                        self.tt.unknown
                    }
                };
                self.check_coerce(rhs, inner);
            }
            _ => {
                // `a += b` is `a = a + b`.
                let base = match op {
                    Punct::PlusEq => Punct::Plus,
                    Punct::MinusEq => Punct::Minus,
                    Punct::StarEq => Punct::Star,
                    Punct::SlashEq => Punct::Slash,
                    Punct::PercentEq => Punct::Percent,
                    Punct::AmpEq => Punct::Amp,
                    Punct::PipeEq => Punct::Pipe,
                    Punct::CaretEq => Punct::Caret,
                    Punct::ShlEq => Punct::Shl,
                    Punct::ShrEq => Punct::Shr,
                    Punct::PlusPercentEq => Punct::PlusPercent,
                    Punct::MinusPercentEq => Punct::MinusPercent,
                    _ => Punct::StarPercent,
                };
                let builtin = Self::is_int_only(base) && self.is_int_param(lt);
                if self.lanes_array(lt).is_some() {
                    if self.lanes_binary(e, base, lt, rhs).is_none() {
                        self.user_binary(e, base, lt, rhs);
                    }
                } else if !builtin
                    && matches!(
                        self.kind_of(lt),
                        TyKind::Adt(..) | TyKind::Param(_) | TyKind::Any(_)
                    )
                {
                    self.user_binary(e, base, lt, rhs);
                } else if matches!(base, Punct::Plus | Punct::Minus)
                    && matches!(self.kind_of(lt), TyKind::Ptr)
                {
                    let moved = self.ptr_arith(e, base, rhs);
                    if !matches!(self.kind_of(moved), TyKind::Ptr) {
                        self.err(
                            Code::OperatorNotSupported,
                            e.span,
                            "`-=` moves a pointer by a number of bytes, not by another pointer",
                        );
                    }
                } else if base == Punct::Plus && matches!(self.kind_of(lt), TyKind::String) {
                    self.check_coerce(rhs, self.tt.str_);
                } else if matches!(base, Punct::Shl | Punct::Shr) {
                    let rt = self.check_expr(rhs, Exp::Any);
                    if !self.is_int_like(rt) || !self.is_int_like(lt) {
                        self.err(
                            Code::OperatorNotSupported,
                            e.span,
                            "shifts work on integers",
                        );
                    }
                } else {
                    let rt = self.check_expr(rhs, Exp::Is(lt));
                    if !self.tt.unify(lt, rt) && !self.tt.is_unknown(lt) && !self.tt.is_unknown(rt)
                    {
                        let (a, b) = (self.show(lt), self.show(rt));
                        let hint = self.mismatch_hint(rt, lt);
                        self.err(
                            Code::OperatorNotSupported,
                            e.span,
                            format!("cannot use `{}` on `{a}` and `{b}`{hint}", op.as_str()),
                        );
                    } else {
                        let bitwise = matches!(
                            base,
                            Punct::Amp
                                | Punct::Pipe
                                | Punct::Caret
                                | Punct::PlusPercent
                                | Punct::MinusPercent
                                | Punct::StarPercent
                        );
                        let ok = if bitwise {
                            self.is_int_like(lt)
                        } else {
                            self.is_numeric(lt)
                        };
                        if !ok
                            && matches!(
                                self.kind_of(lt),
                                TyKind::Bool
                                    | TyKind::Char
                                    | TyKind::String
                                    | TyKind::Str
                                    | TyKind::List(_)
                                    | TyKind::Option(_)
                            )
                        {
                            let s = self.show(lt);
                            self.err(
                                Code::OperatorNotSupported,
                                e.span,
                                format!("`{}` does not work on `{s}`", op.as_str()),
                            );
                        }
                    }
                }
            }
        }
        self.tt.void
    }

    // ---- `?`, conversions ----------------------------------------------------------------------------------

    fn try_expr(&mut self, e: &'p Expr, inner: &'p Expr) -> Ty {
        let it = self.check_expr(inner, Exp::Any);
        let ret = self.fn_ctx.last().map(|c| c.ret).unwrap_or(self.tt.void);
        match self.kind_of(it) {
            TyKind::Result(ok, err) => {
                match self.kind_of(ret) {
                    TyKind::Result(_, ret_err) => {
                        // The error may widen into `error` (or, later, through `converts`).
                        let to_catch_all = matches!(self.kind_of(ret_err), TyKind::Error);
                        let direct = to_catch_all || self.tt.unify(err, ret_err);
                        let via = if direct {
                            None
                        } else {
                            self.converts_with(err, ret_err)
                        };
                        if let Some((m, map)) = &via {
                            self.note_call(e.span, *m, map);
                        }
                        if !direct && via.is_none() {
                            let (a, b) = (self.show(err), self.show(ret_err));
                            self.err(Code::BadTryTarget,
                                e.span,
                                format!("`?` would return an error of type `{a}`, but this function returns `{b}`; write `impl converts<{b}> for {a}` or return `error`"),
                            );
                        }
                    }
                    TyKind::Unknown | TyKind::Var(_) => {}
                    _ => {
                        let s = self.show(ret);
                        self.err(Code::BadTryTarget, e.span, format!("`?` passes an error upward, but this function returns `{s}`, not a result"));
                    }
                }
                ok
            }
            TyKind::Option(inner_ty) => {
                match self.kind_of(ret) {
                    TyKind::Option(_) | TyKind::Unknown | TyKind::Var(_) => {}
                    _ => {
                        let s = self.show(ret);
                        self.err(Code::BadTryTarget, e.span, format!("`?` returns `none` upward, but this function returns `{s}`, not an option"));
                    }
                }
                inner_ty
            }
            _ if self.open_var(it) || self.tt.is_unknown(it) => self.tt.unknown,
            _ => {
                let s = self.show(it);
                self.err(
                    Code::NotAnOption,
                    e.span,
                    format!("`?` needs a result or an option, but this is `{s}`"),
                );
                self.tt.unknown
            }
        }
    }

    /// 'i' for integers, 'f' for floats (including literal variables), 'o' for the rest.
    fn num_class(&self, t: Ty) -> char {
        match self.tt.kind_of(t) {
            TyKind::Int(_) => 'i',
            TyKind::Float(_) => 'f',
            TyKind::Var(_) => match self.tt.var_info(t) {
                Some((VarKind::Int, _)) => 'i',
                Some((VarKind::Float, _)) => 'f',
                _ => 'o',
            },
            _ => 'o',
        }
    }

    fn convert(&mut self, e: &'p Expr, value: &'p Expr, ty: &'p Type, checked: bool) -> Ty {
        let target = self.lower_type(ty);
        let want = match self.kind_of(target) {
            TyKind::CFn(..) => Exp::Is(target),
            _ => Exp::Any,
        };
        let vt = self.check_expr(value, want);
        if checked {
            // `a to? dog`: a downcast, giving an option. Only an object, or an `any` value,
            // carries the kind that is tested at run time.
            let has_kind = match self.kind_of(vt) {
                TyKind::Adt(d, _) => self.def(d).kind == DefKind::Obj,
                TyKind::Any(_) | TyKind::Param(_) | TyKind::Unknown | TyKind::Error => true,
                _ => false,
            };
            if !has_kind {
                let a = self.show(vt);
                self.err(
                    Code::BadConversion,
                    e.span,
                    format!(
                        "`to?` asks which kind of object a value is, and `{a}` is not an object"
                    ),
                );
                return self.tt.option(target);
            }
            if let (TyKind::Adt(from, fa), TyKind::Adt(to, ta)) =
                (self.kind_of(vt), self.kind_of(target))
            {
                if !self.is_subtype(to, &ta, from, &fa) && from != to {
                    let (a, b) = (self.show(vt), self.show(target));
                    self.err(
                        Code::BadConversion,
                        e.span,
                        format!("`{b}` is not a kind of `{a}`, so this can never succeed"),
                    );
                }
            }
            // `a to? sq` on an `any shape`: `sq` has to provide `shape`.
            if let TyKind::Any(iface) = self.kind_of(vt) {
                if !matches!(self.kind_of(target), TyKind::Unknown | TyKind::Error)
                    && !self.provides(target, iface)
                {
                    let (a, b) = (self.show(vt), self.show(target));
                    self.err(Code::BadConversion,
                        e.span,
                        format!("`{b}` does not provide the interface of `{a}`, so this can never succeed"),
                    );
                }
            }
            return self.tt.option(target);
        }
        if self.tt.unify(vt, target) {
            return target;
        }
        let ok = match (self.kind_of(vt), self.kind_of(target)) {
            (TyKind::Int(a), TyKind::Int(b)) => {
                (a.signed() == b.signed() && b.bits() >= a.bits())
                    || (!a.signed() && b.signed() && b.bits() > a.bits())
            }
            (TyKind::Var(_), TyKind::Int(_)) => self.is_integer(vt),
            (TyKind::Var(_), TyKind::Float(_)) => self.is_numeric(vt),
            (TyKind::Int(_), TyKind::Float(_)) => true,
            (TyKind::Int(_), TyKind::Param(d)) => {
                self.tt.float_params.contains(&d) || self.tt.int_params.contains(&d)
            }
            // Between a generic integer and another integer, the widths are known only in each
            // instance, which stops when the value does not fit (`lower/fit.rs`).
            (TyKind::Param(_), TyKind::Int(_) | TyKind::Float(_)) => self.is_int_param(vt),
            (TyKind::Param(_), TyKind::Param(d)) => {
                self.is_int_param(vt)
                    && (self.tt.int_params.contains(&d) || self.tt.float_params.contains(&d))
            }
            (TyKind::Var(_), TyKind::Param(_)) => self.is_integer(vt) && self.is_int_param(target),
            (TyKind::Float(a), TyKind::Float(b)) => a.bits() <= b.bits(),
            (TyKind::Char, TyKind::Int(b)) => b.bits() >= 32,
            (TyKind::Bool, TyKind::Int(_)) => true,
            (TyKind::CFn(..), TyKind::Ptr) => true,
            (TyKind::Ptr, TyKind::CFn(..)) => {
                if self.unsafe_depth == 0 {
                    self.err(Code::UnsafeNeeded,
                        e.span,
                        "nothing checks that an address is a function of this type: convert it inside `unsafe { ... }`",
                    );
                }
                true
            }
            (TyKind::Str, TyKind::String) | (TyKind::String, TyKind::Str) => true,
            (_, TyKind::String) => true, // anything printable becomes text
            (TyKind::Adt(..), TyKind::Adt(..)) | (TyKind::Adt(..), TyKind::Any(_)) => {
                self.try_coerce(vt, target)
            }
            (TyKind::Unknown, _) | (_, TyKind::Unknown) => true,
            _ => false,
        };
        if !ok {
            if let Some((m, map)) = self.converts_with(vt, target) {
                self.note_call(e.span, m, &map);
                return target;
            }
        }
        if !ok {
            let (a, b) = (self.show(vt), self.show(target));
            let vk = self.num_class(vt);
            let tk = self.num_class(target);
            let lossy = matches!((vk, tk), ('f', 'i') | ('i', 'i'))
                || (vk == 'i' && matches!(self.kind_of(target), TyKind::Char));
            let hint = if lossy {
                "; this can lose information, so `to` does not allow it"
            } else {
                ""
            };
            self.err(
                Code::BadConversion,
                e.span,
                format!("cannot convert `{a}` to `{b}` with `to`{hint}"),
            );
        }
        target
    }
}

/// Every name an expression reads, with where.
struct Names(Vec<(u32, Span)>);

impl crate::visit::Visitor for Names {
    fn visit_expr(&mut self, e: &Expr) {
        if let ExprKind::Name(id) = &e.kind {
            self.0.push((id.span.start, id.span));
        }
        crate::visit::walk_expr(self, e);
    }
}
