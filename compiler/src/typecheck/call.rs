//! Calls, methods, constructors, fields and struct literals.

use super::*;
use crate::codes::Code;

/// A method found for a receiver.
pub(crate) struct Method {
    /// The function that was found.
    pub def: DefId,
    pub sig: FnSig,
    /// Owner / impl generics → their values for this receiver.
    pub map: HashMap<DefId, Ty>,
}

impl<'p> Checker<'p> {
    // ---- Method lookup ----------------------------------------------------------------------------

    fn adt_map(&mut self, def: DefId, args: &[Ty]) -> HashMap<DefId, Ty> {
        let gens = self.adt_generics(def);
        gens.iter().copied().zip(args.iter().copied()).collect()
    }

    fn find_adt_method(&mut self, def: DefId, args: &[Ty], name: &str) -> Option<Method> {
        if let Some(m) = self.res.member(def, name) {
            if self.def(m).kind == DefKind::Fn {
                let sig = self.fn_sig(m)?;
                let map = self.adt_map(def, args);
                return Some(Method { def: m, sig, map });
            }
        }
        // An `obj` inherits the methods of its base.
        let map = self.adt_map(def, args);
        for b in self.bases_of(def) {
            let b = self.tt.subst(b, &map);
            if let TyKind::Adt(bd, ba) = self.kind_of(b) {
                if let Some(m) = self.find_adt_method(bd, &ba, name) {
                    return Some(m);
                }
            }
        }
        None
    }

    /// A number literal whose type is still open takes its default before a method is looked up.
    pub(crate) fn settle_literal(&mut self, t: Ty) {
        match self.tt.var_info(t) {
            Some((VarKind::Int, _)) => {
                let i = self.tt.int;
                self.tt.unify(t, i);
            }
            Some((VarKind::Float, _)) => {
                let f = self.tt.float;
                self.tt.unify(t, f);
            }
            _ => {
                if let TyKind::Box(inner) = self.kind_of(t) {
                    self.settle_literal(inner);
                }
            }
        }
    }

    pub(crate) fn lookup_method(&mut self, recv: Ty, name: &str, span: Span) -> Option<Method> {
        if let Some(m) = self.find_own_method(recv, name, span) {
            return Some(m);
        }
        // Promised and default methods of the interfaces the type provides.
        let r = self.tt.shallow(recv);
        if let Some(m) = self.iface_method(r, name) {
            return Some(m);
        }
        self.core_glue_method(r, name)
    }

    /// `eq`, `cmp`, `hash` and `clone` as method calls on a type that provides the interface
    /// without writing code for it (a number, text, a list, a derived struct or obj).
    fn core_glue_method(&mut self, r: Ty, name: &str) -> Option<Method> {
        let iface_name = match name {
            "eq" => "eq",
            "cmp" => "order",
            "hash" => "hash",
            "clone" => "clone",
            _ => return None,
        };
        if matches!(
            self.kind_of(r),
            TyKind::Unknown | TyKind::Var(_) | TyKind::Param(_) | TyKind::Any(_)
        ) {
            return None;
        }
        let i = self.core_iface(iface_name)?;
        if !self.provides(r, i) {
            return None;
        }
        let m = self.res.member(i, name)?;
        let sig = self.fn_sig(m)?;
        let mut map = HashMap::new();
        map.insert(i, r);
        Some(Method { def: m, sig, map })
    }

    /// A method the type itself has: in its declaration, its `obj` bases or an `impl` block.
    pub(crate) fn find_own_method(&mut self, recv: Ty, name: &str, span: Span) -> Option<Method> {
        self.settle_literal(recv);
        let r = self.tt.shallow(recv);
        if let TyKind::Adt(def, args) = self.kind_of(r) {
            if let Some(m) = self.find_adt_method(def, &args, name) {
                return Some(m);
            }
        }
        if let Some(h) = self.head_of(r) {
            let candidates = self.impl_by_head.get(&h).cloned().unwrap_or_default();
            for idx in candidates {
                let found = self.impls[idx].methods.get(name).copied().or_else(|| {
                    let alt = crate::naming::other_style(name)?;
                    self.impls[idx].methods.get(&alt).copied()
                });
                let Some(mdef) = found else {
                    continue;
                };
                // A braid impl is written for one cycle length; skip the others before making fresh variables.
                if let (TyKind::AltTuple(a, _), TyKind::AltTuple(b, _)) =
                    (self.kind_of(r), self.kind_of(self.impls[idx].self_ty))
                {
                    if a.len() != b.len() {
                        continue;
                    }
                }
                let gens = self.impls[idx].generics.clone();
                let map = self.fresh_map(&gens, span);
                let inst = self.tt.subst(self.impls[idx].self_ty, &map);
                let mark = self.tt.snapshot();
                if self.tt.unify(inst, r) {
                    let sig = self.fn_sig(mdef)?;
                    return Some(Method {
                        def: mdef,
                        sig,
                        map,
                    });
                }
                self.tt.rollback(mark);
            }
        }
        match self.kind_of(r) {
            TyKind::String => {
                let s = self.tt.str_;
                self.lookup_method(s, name, span)
            }
            TyKind::Array(e, _) | TyKind::Slice(e) => {
                let l = self.tt.list(e);
                self.lookup_method(l, name, span)
            }
            TyKind::Box(inner) => self.lookup_method(inner, name, span),
            _ => None,
        }
    }

    // ---- Fields -------------------------------------------------------------------------------------

    /// A field of a struct or obj (including its bases): its type, with type arguments filled in.
    pub(super) fn find_field(
        &mut self,
        def: DefId,
        args: &[Ty],
        name: &str,
        span: Span,
    ) -> Option<Ty> {
        if let Some(f) = self.res.member(def, name) {
            if self.def(f).kind == DefKind::Field {
                let d = self.def(f);
                if let Some(owner_scope) = d.module {
                    if !self.res.visible(d.vis, owner_scope, self.scope) {
                        let tn = self.def(def).name.clone();
                        self.err(
                            Code::PrivateMember,
                            span,
                            format!("the field `{name}` of `{tn}` is private"),
                        );
                    }
                }
                self.note_member(span, f);
                let ft = self.field_ty(f);
                let map = self.adt_map(def, args);
                return Some(self.tt.subst(ft, &map));
            }
        }
        let map = self.adt_map(def, args);
        for b in self.bases_of(def) {
            let b = self.tt.subst(b, &map);
            if let TyKind::Adt(bd, ba) = self.kind_of(b) {
                if let Some(t) = self.find_field(bd, &ba, name, span) {
                    return Some(t);
                }
            }
        }
        None
    }

    /// Every field of a struct or obj, bases first, with its type for these type arguments.
    pub(crate) fn collect_fields(&mut self, def: DefId, args: &[Ty]) -> Vec<(DefId, Ty)> {
        let map = self.adt_map(def, args);
        let mut out = Vec::new();
        for b in self.bases_of(def) {
            let b = self.tt.subst(b, &map);
            if let TyKind::Adt(bd, ba) = self.kind_of(b) {
                if matches!(self.def(bd).kind, DefKind::Obj | DefKind::Struct) {
                    out.extend(self.collect_fields(bd, &ba));
                }
            }
        }
        let members: Vec<DefId> = self.def(def).members.clone();
        for m in members {
            if self.def(m).kind == DefKind::Field {
                let ft = self.field_ty(m);
                let ft = self.tt.subst(ft, &map);
                out.push((m, ft));
            }
        }
        out
    }

    /// Names of the methods a receiver has, for "did you mean".
    fn candidate_methods(&mut self, recv: Ty) -> Vec<String> {
        let mut names: Vec<String> = Vec::new();
        let r = self.tt.shallow(recv);
        let mut heads = vec![self.head_of(r)];
        if matches!(self.kind_of(r), TyKind::String) {
            heads.push(Some(Head::Str));
        }
        if let TyKind::Adt(def, _) = self.kind_of(r) {
            names.extend(
                self.def(def)
                    .members
                    .iter()
                    .map(|m| self.def(*m).name.clone()),
            );
        }
        for h in heads.into_iter().flatten() {
            for idx in self.impl_by_head.get(&h).cloned().unwrap_or_default() {
                names.extend(self.impls[idx].methods.keys().cloned());
            }
        }
        names
    }

    /// A window (`xs[1..3]`, or a `[T..]` value) may not go where a list that can grow is changed: the callee
    /// could push to a buffer it does not own. Such a parameter is written `[T..]`.
    fn window_to_changing_list(&mut self, mode: Option<Mode>, arg: &'p Expr, found: Ty, want: Ty) {
        if mode != Some(Mode::Inout) || !matches!(self.kind_of(want), TyKind::List(_)) {
            return;
        }
        let mut inner = arg;
        while let ExprKind::Paren(i) = &inner.kind {
            inner = i;
        }
        let range = matches!(&inner.kind, ExprKind::Index { index, .. } if matches!(index.kind, ExprKind::Range { .. }));
        if range || matches!(self.kind_of(found), TyKind::Slice(_)) {
            self.err(Code::MissingCallMark,
                arg.span,
                "a window is only a view of part of a list, so it cannot go to a parameter that may change the list's length; declare the parameter as `[T..]`, or pass the whole list",
            );
        }
    }

    /// Is this expression something that can be changed or moved out of (a place)?
    fn is_place_expr(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Name(_)
            | ExprKind::SelfValue
            | ExprKind::TupleIndex { .. }
            | ExprKind::Index { .. } => true,
            ExprKind::Field { .. } => true,
            ExprKind::Paren(inner) => Self::is_place_expr(inner),
            _ => false,
        }
    }

    /// The call site repeats `inout` and `sink` for places; temporaries need no `sink`.
    fn check_arg_mode(&mut self, want: Option<Mode>, a: &'p Arg, what: &str) {
        // `tree.leaf` names a case, not a variable: nothing to move out of.
        let path =
            matches!(&a.value.kind, ExprKind::Field { name, .. } if self.used(name).is_some());
        let place = Self::is_place_expr(&a.value) && !path;
        match (want, a.mode) {
            (Some(Mode::Inout), Some(Mode::Inout)) => {
                // Whether it names a bit field is known once the argument has been checked.
                self.pending_inouts.push((self.file, a.value.span));
                if !place {
                    self.err(Code::NotAPlace, a.value.span, format!("{what} is changed in place, so it must be a variable, not a temporary value"));
                }
            }
            (Some(Mode::Sink), Some(Mode::Sink)) => {
                self.given
                    .insert((self.file, a.value.span.start, a.value.span.end));
            }
            (Some(Mode::Inout), _) => self.err(
                Code::MissingCallMark,
                a.value.span,
                format!("{what} is changed in place; write `inout ...` at the call"),
            ),
            (Some(Mode::Sink), None) => {
                // Plain values are copied, so only a value that owns something needs the mark.
                if place {
                    self.pending_sinks
                        .push((self.file, a.value.span, what.to_string()));
                }
            }
            (_, Some(m)) => self.err(
                Code::ExtraCallMark,
                a.value.span,
                format!("{what} only reads; remove `{}`", m.as_str()),
            ),
            _ => {}
        }
    }

    pub(crate) fn field_expr(
        &mut self,
        e: &'p Expr,
        base: &'p Expr,
        name: &'p Ident,
        optional: bool,
        exp: Exp,
    ) -> Ty {
        // A constant of a built-in number type: `int.MAX`, `float.EPSILON`.
        if let ExprKind::Name(id) = &base.kind {
            if let Some(bdef) = self
                .used(id)
                .filter(|d| self.def(*d).kind == DefKind::BuiltinType)
            {
                let tyname = self.def(bdef).name.clone();
                let field = self.text(name).to_string();
                if let Some(c) = crate::typeconst::lookup(&tyname, &field) {
                    self.record(base, self.tt.unknown);
                    return match c {
                        crate::typeconst::TypeConst::Int(_)
                        | crate::typeconst::TypeConst::Wide { .. } => {
                            self.builtin_type(&tyname, &[], name.span)
                        }
                        crate::typeconst::TypeConst::Bits(_) => self.tt.int,
                        crate::typeconst::TypeConst::Float(_) => self.tt.float,
                    };
                }
                let known = crate::typeconst::names(&tyname);
                if !known.is_empty() {
                    self.err(
                        Code::UnknownMember,
                        name.span,
                        format!(
                            "`{tyname}` has no constant `{field}`; it has {}",
                            known.join(", ")
                        ),
                    );
                    return self.tt.unknown;
                }
            }
        }
        // A path through a module or a type: the resolver already knows the target.
        if let Some(def) = self.used(name) {
            self.record(base, self.tt.unknown);
            return self.value_of_def(def, e.span, exp);
        }
        let bt = self.check_expr(base, Exp::Any);
        let (recv, wrap) = if optional {
            match self.kind_of(bt) {
                TyKind::Option(inner) => (inner, true),
                TyKind::Unknown | TyKind::Var(_) => (self.tt.unknown, false),
                _ => {
                    let s = self.show(bt);
                    self.err(
                        Code::NotAnOption,
                        base.span,
                        format!("`?.` needs an option on the left, but this is `{s}`"),
                    );
                    (self.tt.unknown, false)
                }
            }
        } else {
            (bt, false)
        };
        let recv = self.peel_boxes(recv);
        let n = self.text(name);
        let t = match self.kind_of(recv) {
            TyKind::Adt(def, args) => match self.find_field(def, &args, n, name.span) {
                Some(t) => {
                    if self.is_bit_member(def, n) {
                        self.bit_exprs.insert((self.file, e.span.start, e.span.end));
                    }
                    t
                }
                None => {
                    if self.lookup_method(recv, n, name.span).is_some() {
                        self.err(
                            Code::MethodNotCalled,
                            name.span,
                            format!("`{n}` is a method; call it with parentheses: `{n}(...)`"),
                        );
                    } else {
                        let tn = self.def(def).name.clone();
                        let cands: Vec<String> = self
                            .def(def)
                            .members
                            .iter()
                            .map(|m| self.def(*m).name.clone())
                            .collect();
                        let mut msg = format!("`{tn}` has no field or method `{n}`");
                        let near = self.closest(n, cands.iter().map(|s| s.as_str()));
                        if let Some(s) = &near {
                            msg.push_str(&format!("; did you mean `{s}`?"));
                        }
                        let from = self.diags.len();
                        self.err(Code::UnknownMethod, name.span, msg);
                        if let Some(s) = near {
                            Diagnostic::amend(&mut self.diags, from, |d| d.did_you_mean(&s));
                        }
                    }
                    self.tt.unknown
                }
            },
            // `points.x`: the whole column of one field, as a list.
            TyKind::Soa(elem, _) if self.lookup_method(recv, n, name.span).is_none() => {
                match self.kind_of(elem) {
                    TyKind::Adt(def, args) => match self.find_field(def, &args, n, name.span) {
                        Some(ft) => self.tt.list(ft),
                        None => {
                            let tn = self.def(def).name.clone();
                            self.err(
                                Code::UnknownField,
                                name.span,
                                format!("`{tn}` has no field `{n}`"),
                            );
                            self.tt.unknown
                        }
                    },
                    _ => self.tt.unknown,
                }
            }
            TyKind::Unknown | TyKind::Var(_) => self.tt.unknown,
            _ => {
                if self.lookup_method(recv, n, name.span).is_some() {
                    self.err(
                        Code::MethodNotCalled,
                        name.span,
                        format!("`{n}` is a method; call it with parentheses: `{n}(...)`"),
                    );
                } else {
                    let s = self.show(recv);
                    self.err(
                        Code::UnknownMethod,
                        name.span,
                        format!("`{s}` has no field or method `{n}`"),
                    );
                }
                self.tt.unknown
            }
        };
        if wrap {
            // `a?.b` where `b` is already an option stays one option.
            if matches!(self.kind_of(t), TyKind::Option(_)) {
                t
            } else {
                self.tt.option(t)
            }
        } else {
            t
        }
    }

    // ---- Struct literals -------------------------------------------------------------------------------

    pub(crate) fn struct_lit(
        &mut self,
        e: &'p Expr,
        ty: &'p Type,
        fields: &'p [StructInit],
        exp: Exp,
    ) -> Ty {
        // Lower the written type, but let missing type arguments be inferred.
        let TypeKind::Path { path, args } = &ty.kind else {
            for f in fields {
                if let StructInit::Field(FieldInit { value: Some(v), .. }) | StructInit::Spread(v) =
                    f
                {
                    self.check_expr(v, Exp::Any);
                }
            }
            return self.tt.unknown;
        };
        let mut def = path.segments.last().and_then(|l| self.used(l));
        // Through a `type` alias: the struct it names, with the type arguments it fixes.
        let mut fixed: Option<Vec<Ty>> = None;
        if let Some(alias) = def.filter(|d| self.def(*d).kind == DefKind::TypeAlias) {
            let written = self.lower_generic_args(args);
            let t = self.alias_instance(alias, written, e.span);
            if let TyKind::Adt(d, targs) = self.kind_of(t) {
                def = Some(d);
                fixed = Some(targs);
            }
        }
        let Some(def) = def.filter(|d| matches!(self.def(*d).kind, DefKind::Struct | DefKind::Obj))
        else {
            for f in fields {
                match f {
                    StructInit::Field(FieldInit { value: Some(v), .. }) | StructInit::Spread(v) => {
                        self.check_expr(v, Exp::Any);
                    }
                    _ => {}
                }
            }
            return self.tt.unknown;
        };
        if self.obj_items.get(&def).is_some_and(|i| i.mods.is_abstract) {
            let name = self.def(def).name.clone();
            self.err(
                Code::AbstractInstance,
                e.span,
                format!("`{name}` is `abstract`: create one of its derived objs instead"),
            );
        }
        let gens = self.adt_generics(def);
        let map: HashMap<DefId, Ty> = if let Some(targs) = fixed {
            gens.iter().copied().zip(targs).collect()
        } else if args.is_empty() {
            self.fresh_map(&gens, e.span)
        } else {
            let lowered = self.lower_generic_args(args);
            gens.iter().copied().zip(lowered).collect()
        };
        let targs: Vec<Ty> = gens
            .iter()
            .map(|g| map.get(g).copied().unwrap_or(self.tt.unknown))
            .collect();
        let st = self.tt.mk(TyKind::Adt(def, targs));
        if let Exp::Is(want) = exp {
            self.tt.unify(st, want);
        }
        let fields_all = {
            let a = match self.kind_of(st) {
                TyKind::Adt(_, a) => a,
                _ => Vec::new(),
            };
            self.collect_fields(def, &a)
        };
        let all: Vec<DefId> = fields_all.iter().map(|(d, _)| *d).collect();
        // The literal form needs every field to be visible here.
        for f in &all {
            let d = self.def(*f);
            if let Some(owner_scope) = d.module {
                if !self.res.visible(d.vis, owner_scope, self.scope) {
                    let tn = self.def(def).name.clone();
                    self.err(Code::PrivateMember, e.span, format!("`{tn}` has private fields, so it cannot be built with `{{ }}` here; use its `init`"));
                    break;
                }
            }
        }
        let mut given: Vec<DefId> = Vec::new();
        let mut spread = false;
        for f in fields {
            match f {
                StructInit::Field(fi) => {
                    let fname = self.text(&fi.name);
                    let found = fields_all
                        .iter()
                        .find(|(d, _)| self.def(*d).name == fname)
                        .copied();
                    match found {
                        Some((fd, ft)) => {
                            given.push(fd);
                            if fi.value.is_some() {
                                self.note_member(fi.name.span, fd);
                            }
                            let from = self.diags.len();
                            match &fi.value {
                                Some(v) => {
                                    self.check_coerce(v, ft);
                                }
                                None => {
                                    // Shorthand: the variable of the same name.
                                    let vt = match self.used(&fi.name) {
                                        Some(d) => self.value_of_def(d, fi.name.span, Exp::Is(ft)),
                                        None => self.tt.unknown,
                                    };
                                    self.coerce_at(vt, ft, fi.name.span, "this field");
                                }
                            }
                            let at = fi.value.as_ref().map_or(fi.name.span, |v| v.span);
                            self.declared_at(from, fd, fname, |found| {
                                found.code == Some(Code::TypeMismatch) && found.span() == at
                            });
                        }
                        None => {
                            if let Some(v) = &fi.value {
                                self.check_expr(v, Exp::Any);
                            }
                            let tn = self.def(def).name.clone();
                            let cands: Vec<String> =
                                all.iter().map(|m| self.def(*m).name.clone()).collect();
                            let mut msg = format!("`{tn}` has no field `{fname}`");
                            let near = self.closest(fname, cands.iter().map(|s| s.as_str()));
                            if let Some(s) = &near {
                                msg.push_str(&format!("; did you mean `{s}`?"));
                            }
                            let from = self.diags.len();
                            self.err(Code::UnknownField, fi.name.span, msg);
                            if let Some(s) = near {
                                Diagnostic::amend(&mut self.diags, from, |d| d.did_you_mean(&s));
                            }
                        }
                    }
                }
                StructInit::Spread(v) => {
                    spread = true;
                    let vt = self.check_expr(v, Exp::Is(st));
                    self.coerce_at(vt, st, v.span, "the spread value");
                }
            }
        }
        if self.c_layouts.get(&def).is_some_and(|l| l.union) {
            if given.len() != 1 || spread {
                let tn = self.def(def).name.clone();
                self.err(
                    Code::CannotConstruct,
                    e.span,
                    format!("`{tn}` is a `@union`: give exactly one of its fields"),
                );
            }
        } else if !spread {
            let missing: Vec<String> = all
                .iter()
                .filter(|f| !given.contains(f))
                .filter(|f| !self.field_has_default(**f))
                .map(|f| format!("`{}`", self.def(*f).name))
                .collect();
            if !missing.is_empty() {
                let tn = self.def(def).name.clone();
                self.err(
                    Code::MissingField,
                    e.span,
                    format!("`{tn}` needs {}", missing.join(", ")),
                );
            }
        }
        st
    }

    fn field_has_default(&self, field: DefId) -> bool {
        matches!(self.nodes.get(&field), Some(Node::Field { f, .. }) if f.default.is_some())
    }

    // ---- Calls ---------------------------------------------------------------------------------------------

    /// Matches arguments to parameters (by position and by name) and checks each one.
    fn match_args(
        &mut self,
        params: &[ParamSig],
        map: &HashMap<DefId, Ty>,
        args: &'p [Arg],
        call: Span,
        name: &str,
        decl: Option<DefId>,
    ) {
        let from = self.diags.len();
        let ptys: Vec<Ty> = params.iter().map(|p| self.tt.subst(p.ty, map)).collect();
        let mut filled = vec![false; params.len()];
        let mut next = 0usize;
        // The type parameters still open, and the argument that settles each one.
        let mut open: Vec<(DefId, Ty)> = map.iter().map(|(g, t)| (*g, *t)).collect();
        open.sort_by_key(|(g, _)| *g);
        open.retain(|(_, t)| matches!(self.kind_of(*t), TyKind::Var(_)));
        // How an open one reads; an integer literal settles it as `{integer}`, still a variable.
        let unsettled: Vec<String> = open.iter().map(|(_, t)| self.show(*t)).collect();
        let mut open: Vec<((DefId, Ty), String)> = open.into_iter().zip(unsettled).collect();
        let mut chosen: Vec<(DefId, Ty, Span)> = Vec::new();
        for a in args {
            let idx = match &a.label {
                Some(l) => {
                    let n = self.text(l);
                    match params.iter().position(|p| p.name == n) {
                        Some(i) => Some(i),
                        None => {
                            let mut msg = format!("`{name}` has no parameter named `{n}`");
                            let near = self.closest(n, params.iter().map(|p| p.name.as_str()));
                            if let Some(s) = &near {
                                msg.push_str(&format!("; did you mean `{s}`?"));
                            }
                            let from = self.diags.len();
                            self.err(Code::BadArgumentName, l.span, msg);
                            if let Some(s) = near {
                                Diagnostic::amend(&mut self.diags, from, |d| d.did_you_mean(&s));
                            }
                            None
                        }
                    }
                }
                None => {
                    while next < params.len() && filled[next] && !params[next].variadic {
                        next += 1;
                    }
                    if next < params.len() {
                        Some(next)
                    } else {
                        None
                    }
                }
            };
            let Some(i) = idx else {
                if a.label.is_none() {
                    self.err(
                        Code::WrongArgumentCount,
                        a.value.span,
                        format!(
                            "`{name}` takes {} argument{}, but more were given",
                            params.len(),
                            if params.len() == 1 { "" } else { "s" }
                        ),
                    );
                }
                self.check_expr(&a.value, Exp::Any);
                continue;
            };
            let p = &params[i];
            let what = format!("the argument `{}`", p.name);
            self.check_arg_mode(p.mode, a, &what);
            if p.variadic {
                if a.spread {
                    let want = self.tt.list(ptys[i]);
                    let t = self.check_expr(&a.value, Exp::Is(want));
                    if !self.try_coerce(t, want) {
                        let arr = self.kind_of(t);
                        if !matches!(arr, TyKind::Array(..) | TyKind::Unknown) {
                            let s = self.show(t);
                            self.err(
                                Code::NotAList,
                                a.value.span,
                                format!("`...` here needs a list, but this is `{s}`"),
                            );
                        }
                    }
                } else {
                    self.check_coerce(&a.value, ptys[i]);
                }
                filled[i] = true;
            } else {
                if a.spread {
                    self.err(
                        Code::NotAList,
                        a.value.span,
                        format!("`{}` is not variadic, so `...` does not apply", p.name),
                    );
                }
                if filled[i] {
                    self.err(
                        Code::BadArgumentName,
                        a.value.span,
                        format!("the argument `{}` is given twice", p.name),
                    );
                }
                filled[i] = true;
                let before = self.diags.len();
                let found = self.check_expr(&a.value, Exp::Is(ptys[i]));
                self.coerce_at(found, ptys[i], a.value.span, "this");
                self.window_to_changing_list(p.mode, &a.value, found, ptys[i]);
                self.chosen_elsewhere(before, a.value.span, p.ty, &chosen);
            }
            open.retain(|((g, t), before)| {
                let still = self.show(*t) == *before;
                if !still {
                    chosen.push((*g, *t, a.value.span));
                }
                still
            });
        }
        let missing: Vec<String> = params
            .iter()
            .enumerate()
            .filter(|(i, p)| !filled[*i] && !p.has_default && !p.variadic)
            .map(|(_, p)| format!("`{}`", p.name))
            .collect();
        if !missing.is_empty() {
            self.err(
                Code::WrongArgumentCount,
                call,
                format!("`{name}` is missing {}", missing.join(", ")),
            );
        }
        if !chosen.is_empty() {
            self.chosen_at.insert((self.file, call.start), chosen);
        }
        if let Some(d) = decl {
            let spans: Vec<Span> = args.iter().map(|a| a.value.span).collect();
            self.declared_at(from, d, name, |found| match found.code {
                Some(Code::TypeMismatch) => spans.contains(&found.span()),
                Some(Code::WrongArgumentCount | Code::BadArgumentName) => true,
                _ => false,
            });
        }
    }

    /// Under a mismatch at `at`, names the argument that chose a type parameter which the parameter
    /// type `wanted` uses.
    fn chosen_elsewhere(
        &mut self,
        from: usize,
        at: Span,
        wanted: Ty,
        chosen: &[(DefId, Ty, Span)],
    ) {
        if self.diags.len() == from {
            return;
        }
        let file = self.file;
        for &(g, ty, by) in chosen {
            let unknown = self.tt.unknown;
            if self.tt.subst(wanted, &HashMap::from([(g, unknown)])) == wanted {
                continue;
            }
            let text = self.chosen_text(g, ty);
            Diagnostic::amend(&mut self.diags, from, |d| {
                if d.code == Some(Code::TypeMismatch) && d.span() == at {
                    d.note_at(file, by, text.clone())
                } else {
                    d
                }
            });
        }
    }

    pub(crate) fn chosen_text(&mut self, param: DefId, ty: Ty) -> String {
        let (name, ty) = (self.def(param).name.clone(), self.show(ty));
        format!("`{name}` is `{ty}` in this call, chosen by this argument")
    }

    /// Calls a function value (`f(1, 2)` where `f` has a `fn` type).
    fn call_value(&mut self, e: &'p Expr, ft: Ty, args: &'p [Arg]) -> Ty {
        match self.kind_of(ft) {
            TyKind::CFn(ps, ret) => {
                if self.unsafe_depth == 0 {
                    self.err(Code::UnsafeNeeded,
                        e.span,
                        "calling a C function pointer needs `unsafe { ... }`: nothing checks what is there",
                    );
                }
                if ps.len() != args.len() {
                    self.err(
                        Code::WrongArgumentCount,
                        e.span,
                        format!(
                            "this function takes {} argument(s), but {} given",
                            ps.len(),
                            args.len()
                        ),
                    );
                }
                for (i, a) in args.iter().enumerate() {
                    if a.label.is_some() || a.spread {
                        self.err(
                            Code::BadArgumentName,
                            a.value.span,
                            "arguments of a function pointer are given one by one, without names",
                        );
                    }
                    match ps.get(i) {
                        Some(p) => {
                            let found = self.check_expr(&a.value, Exp::Is(*p));
                            self.coerce_at(found, *p, a.value.span, "this");
                        }
                        None => {
                            self.check_expr(&a.value, Exp::Any);
                        }
                    }
                }
                ret
            }
            TyKind::Fn(ps, ret, once) => {
                let mark = match &e.kind {
                    ExprKind::Call { mark, .. } => *mark,
                    _ => CallMark::None,
                };
                if once && mark != CallMark::Consumes {
                    self.err(Code::MissingCallMark,
                        e.span,
                        "this function can be called only once, and the call consumes it; write `f!!(...)`",
                    );
                } else if !once && mark == CallMark::Consumes {
                    self.err(
                        Code::ExtraCallMark,
                        e.span,
                        "this function only reads; remove the `!!`",
                    );
                }
                if ps.len() != args.len() {
                    self.err(
                        Code::WrongArgumentCount,
                        e.span,
                        format!(
                            "this function takes {} argument{}, but {} {} given",
                            ps.len(),
                            if ps.len() == 1 { "" } else { "s" },
                            args.len(),
                            if args.len() == 1 { "was" } else { "were" }
                        ),
                    );
                }
                for (i, a) in args.iter().enumerate() {
                    if a.label.is_some() {
                        self.err(
                            Code::BadArgumentName,
                            a.value.span,
                            "arguments of a function value cannot be named",
                        );
                    }
                    match ps.get(i) {
                        Some(p) => {
                            self.check_arg_mode(p.mode, a, "this argument");
                            self.check_coerce(&a.value, p.ty);
                        }
                        None => {
                            self.check_expr(&a.value, Exp::Any);
                        }
                    }
                }
                ret
            }
            TyKind::Unknown | TyKind::Var(_) => {
                for a in args {
                    self.check_expr(&a.value, Exp::Any);
                }
                self.tt.unknown
            }
            _ => {
                let s = self.show(ft);
                self.err(Code::NotCallable, e.span, format!("`{s}` cannot be called"));
                for a in args {
                    self.check_expr(&a.value, Exp::Any);
                }
                self.tt.unknown
            }
        }
    }

    pub(crate) fn call_expr(
        &mut self,
        e: &'p Expr,
        callee: &'p Expr,
        args: &'p [Arg],
        mark: CallMark,
        exp: Exp,
    ) -> Ty {
        match &callee.kind {
            ExprKind::Field {
                base,
                name,
                optional,
            } => {
                if let Some(def) = self.used(name) {
                    self.record(callee, self.tt.unknown);
                    return self.call_def(e, def, args, exp, None);
                }
                if !*optional {
                    if let Some(ty) = self.named_type(base) {
                        self.record(callee, self.tt.unknown);
                        return self.type_call(e, ty, name, args, mark, exp);
                    }
                }
                self.method_call(e, callee, base, name, *optional, args, mark)
            }
            ExprKind::Name(id) => match self.used(id) {
                Some(def) => {
                    self.record(callee, self.tt.unknown);
                    self.call_def(e, def, args, exp, None)
                }
                None => {
                    for a in args {
                        self.check_expr(&a.value, Exp::Any);
                    }
                    self.tt.unknown
                }
            },
            ExprKind::DotName(name) => self.dot_call(e, name, args, exp),
            ExprKind::TypeApply { base, args: gargs } => {
                let def = match &base.kind {
                    ExprKind::Name(id) => self.used(id),
                    ExprKind::Field { name, .. } => self.used(name),
                    _ => None,
                };
                match def {
                    Some(d) => self.call_def(e, d, args, exp, Some(gargs)),
                    None => {
                        for a in args {
                            self.check_expr(&a.value, Exp::Any);
                        }
                        self.tt.unknown
                    }
                }
            }
            _ => {
                let ft = self.check_expr(callee, Exp::Any);
                self.call_value(e, ft, args)
            }
        }
    }

    /// The type a base of `T.f(...)` or `T<A>.f(...)` names: a struct, obj, enum, built-in type, alias or type
    /// parameter. Type arguments left out are left to be inferred. `None` when the base is a value.
    fn named_type(&mut self, base: &'p Expr) -> Option<Ty> {
        let (head, gargs): (_, &'p [GenericArg]) = match &base.kind {
            ExprKind::TypeApply { base, args } => (&**base, &args[..]),
            _ => (base, &[]),
        };
        let name = match &head.kind {
            ExprKind::Name(id) => id,
            ExprKind::Field { name, .. } => name,
            _ => return None,
        };
        let def = self.used(name)?;
        let d = self.def(def);
        match d.kind {
            DefKind::Struct | DefKind::Obj | DefKind::Enum => {
                let generics = self.adt_generics(def);
                let written = (!gargs.is_empty()).then_some(gargs);
                let map = match written {
                    // `lanes<T>.f()`: the scalable vector's count is not written.
                    Some(one)
                        if one.len() == 1 && generics.len() == 2 && self.is_std_lanes(def) =>
                    {
                        let lanes = self.lower_generic_args(one);
                        let of = lanes.first().copied().unwrap_or(self.tt.unknown);
                        let n = self.tt.const_op(crate::types::SCALABLE, of, of);
                        generics.iter().copied().zip([of, n]).collect()
                    }
                    _ => self.generic_map(&generics, written, base.span),
                };
                let targs: Vec<Ty> = generics.iter().map(|g| map[g]).collect();
                Some(self.tt.mk(TyKind::Adt(def, targs)))
            }
            DefKind::BuiltinType => Some(self.builtin_type(&d.name, gargs, base.span)),
            DefKind::TypeAlias => {
                let lowered = self.lower_generic_args(gargs);
                Some(self.alias_instance(def, lowered, base.span))
            }
            // Not a `meta N: int`, which is a value.
            DefKind::GenericParam if !self.meta_params.contains(&def) => {
                Some(self.tt.mk(TyKind::Param(def)))
            }
            _ => None,
        }
    }

    /// A call on a type, of a function in its `impl` block that takes no `self`: `point.origin()`,
    /// `lanes<int32, 4>.load(xs, 0)`. Type arguments left out are inferred from the call and its context.
    /// The order of a `shuffle` of lanes is a list of constants, each naming a lane there is.
    fn check_shuffle(&mut self, recv: Ty, name: &str, args: &'p [Arg], span: Span) {
        let Some(n) = self.lane_count(recv) else {
            return;
        };
        let (at, below) = if name == "shuffle2" {
            (1, 2 * n)
        } else {
            (0, n)
        };
        let Some(order) = args.get(at) else {
            return;
        };
        let ok = match &order.value.kind {
            ExprKind::List(items) => {
                items.len() as u64 == n
                    && items.iter().all(|i| {
                        !i.spread
                            && matches!(self.len_of(&i.value), ArrayLen::Known(k) if k < below)
                    })
            }
            _ => false,
        };
        if !ok {
            self.err(
                Code::BadLanes,
                span,
                format!("a shuffle takes {n} constant indices below {below}"),
            );
        }
    }

    fn type_call(
        &mut self,
        e: &'p Expr,
        ty: Ty,
        name: &'p Ident,
        args: &'p [Arg],
        mark: CallMark,
        exp: Exp,
    ) -> Ty {
        let n = self.text(name);
        self.check_lanes(ty, name.span);
        let Some(m) = self.lookup_method(ty, n, name.span) else {
            for a in args {
                self.check_expr(&a.value, Exp::Any);
            }
            let s = self.show(ty);
            self.err(
                Code::UnknownMethod,
                name.span,
                format!("`{s}` has no function `{n}`"),
            );
            return self.tt.unknown;
        };
        self.check_unsafe_call(e.span, m.def);
        self.note_member(name.span, m.def);
        if m.sig.has_self {
            self.err(
                Code::MethodNotCalled,
                name.span,
                format!("`{n}` is a method; call it on a value: `value.{n}(...)`"),
            );
        }
        if mark != CallMark::None {
            self.err(
                Code::ExtraCallMark,
                name.span,
                format!("`{n}` changes no value; remove the mark"),
            );
        }
        let mut map = m.map.clone();
        let own = self.fresh_map(&m.sig.generics, e.span);
        map.extend(own);
        self.note_call(e.span, m.def, &map);
        let ret = self.tt.subst(m.sig.ret, &map);
        if let Exp::Is(want) = exp {
            // Before the arguments, so that literals take their type from the result's.
            let mark = self.tt.snapshot();
            if !self.tt.unify(ret, want) {
                self.tt.rollback(mark);
            }
        }
        self.match_args(&m.sig.params, &map, args, e.span, n, Some(m.def));
        ret
    }

    /// Calls something a name was resolved to.
    fn call_def(
        &mut self,
        e: &'p Expr,
        def: DefId,
        args: &'p [Arg],
        exp: Exp,
        explicit: Option<&'p [GenericArg]>,
    ) -> Ty {
        let d = self.def(def);
        match d.kind {
            DefKind::Fn => {
                self.check_meta_call(e, def);
                self.check_unsafe_call(e.span, def);
                self.check_callback_args(def, args);
                let Some(sig) = self.fn_sig(def) else {
                    for a in args {
                        self.check_expr(&a.value, Exp::Any);
                    }
                    return self.tt.unknown;
                };
                if sig.has_self {
                    let n = d.name.clone();
                    self.err(
                        Code::MethodNotCalled,
                        e.span,
                        format!("`{n}` is a method; call it on a value: `value.{n}(...)`"),
                    );
                }
                let map = self.generic_map(&sig.generics, explicit, e.span);
                self.note_call(e.span, def, &map);
                let name = d.name.clone();
                if name == "offsetOf" && self.is_ffi_def(def) {
                    let of = sig.generics.first().and_then(|g| map.get(g).copied());
                    self.note_offset_of(e, of);
                }
                self.match_args(&sig.params, &map, args, e.span, &name, Some(def));
                let ret = self.tt.subst(sig.ret, &map);
                if let Exp::Is(want) = exp {
                    // Let the expected type help generic results (`const xs: [int] = empty()`).
                    let mark = self.tt.snapshot();
                    if !self.tt.unify(ret, want) {
                        self.tt.rollback(mark);
                    }
                }
                ret
            }
            DefKind::Struct | DefKind::Obj => self.construct(e, def, args, exp, explicit),
            DefKind::Variant => self.variant_call(e, def, args, exp),
            DefKind::BuiltinType if d.name == "box" => self.box_ctor(e, args, exp, explicit),
            DefKind::BuiltinFn if d.name == "ok" || d.name == "err" => {
                let name = d.name.clone();
                self.result_ctor(e, &name, args, exp)
            }
            DefKind::Local | DefKind::Param | DefKind::Const | DefKind::Var => {
                let ft = self.value_of_def(def, e.span, Exp::Any);
                if let ExprKind::Call { callee, .. } = &e.kind {
                    self.record(callee, ft);
                }
                self.call_value(e, ft, args)
            }
            _ => {
                let n = d.name.clone();
                self.err(Code::NotCallable, e.span, format!("`{n}` cannot be called"));
                for a in args {
                    self.check_expr(&a.value, Exp::Any);
                }
                self.tt.unknown
            }
        }
    }

    /// `meta fn` only inside `meta`; and inside `meta`: no output, no outside functions.
    fn check_meta_call(&mut self, e: &'p Expr, def: DefId) {
        let name = self.def(def).name.clone();
        if self.meta_fns.contains(&def) && self.meta_depth == 0 {
            self.err(
                Code::NotAtCompileTime,
                e.span,
                format!("`{name}` is a `meta fn`; it can only be called inside `meta`"),
            );
        }
        if let Some(kind) = crate::embedfile::Kind::of(&name) {
            if self.is_core_def(def) {
                self.check_embed(e, &name, kind);
            }
        }
        if self.meta_depth == 0 {
            return;
        }
        let core = self.is_core_def(def);
        if core && name == "print" {
            self.err(
                Code::NotAtCompileTime,
                e.span,
                "`print` is not available at compile time; use `metaNote(\"...\")`",
            );
        }
        let outside = matches!(
            self.nodes.get(&def),
            Some(Node::Fn { f, .. }) if matches!(f.body, FnBody::None)
        );
        if outside && !core && !(name == "offsetOf" && self.is_ffi_def(def)) {
            self.err(
                Code::NotAtCompileTime,
                e.span,
                format!(
                    "`{name}` is defined outside the language, so it cannot run at compile time"
                ),
            );
        }
    }

    /// An `embed` call: it must be compile-time code and name its path outright; the file is read now.
    fn check_embed(&mut self, e: &'p Expr, name: &str, kind: crate::embedfile::Kind) {
        if self.meta_depth == 0 {
            self.err(
                Code::NotAtCompileTime,
                e.span,
                format!("`{name}` runs while compiling; write `meta {name}(...)`"),
            );
            return;
        }
        let key = (self.file, e.span.start, e.span.end);
        if self.embeds.contains_key(&key) {
            return;
        }
        let src = &self.program.module(self.file).src;
        let path = match &e.kind {
            ExprKind::Call { args, .. } => match args.first().map(|a| &a.value.kind) {
                Some(ExprKind::Str(parts)) => match parts.as_slice() {
                    [] => Some((e.span, String::new())),
                    [StrPart::Text(s)] => Some((
                        args[0].value.span,
                        src[s.start as usize..s.end as usize].to_string(),
                    )),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        };
        let Some((at, path)) = path else {
            self.err(
                Code::BadEmbed,
                e.span,
                format!("`{name}` takes its path as a plain text literal"),
            );
            return;
        };
        match crate::embedfile::load(self.program, self.file, kind, &path) {
            Ok(found) => {
                self.embedded += found.data.len();
                if self.embedded > crate::embedfile::TOTAL_LIMIT {
                    self.err(
                        Code::BadEmbed,
                        at,
                        "the embedded files are over the 1 GiB limit of one program",
                    );
                    return;
                }
                self.embeds.insert(key, std::sync::Arc::new(found));
            }
            Err(message) => self.err(Code::BadEmbed, at, message),
        }
    }

    fn generic_map(
        &mut self,
        generics: &[DefId],
        explicit: Option<&'p [GenericArg]>,
        span: Span,
    ) -> HashMap<DefId, Ty> {
        match explicit {
            Some(gargs) => {
                let lowered = self.lower_generic_args(gargs);
                if lowered.len() != generics.len() {
                    self.err(
                        Code::BadTypeArguments,
                        span,
                        format!(
                            "this function takes {} type argument{}",
                            generics.len(),
                            if generics.len() == 1 { "" } else { "s" }
                        ),
                    );
                    return self.fresh_map(generics, span);
                }
                generics.iter().copied().zip(lowered).collect()
            }
            None => self.fresh_map(generics, span),
        }
    }

    /// `point(x: 1)` runs the type's `init`. `explicit` are the type's arguments, as in `stack<int>()`.
    fn construct(
        &mut self,
        e: &'p Expr,
        def: DefId,
        args: &'p [Arg],
        exp: Exp,
        explicit: Option<&'p [GenericArg]>,
    ) -> Ty {
        let tn = self.def(def).name.clone();
        let Some(init) = self
            .res
            .member(def, "init")
            .filter(|m| self.def(*m).kind == DefKind::Fn)
        else {
            self.err(
                Code::CannotConstruct,
                e.span,
                format!("`{tn}` has no `init`; build it with `{tn} {{ ... }}`"),
            );
            for a in args {
                self.check_expr(&a.value, Exp::Any);
            }
            return self.tt.unknown;
        };
        let Some(sig) = self.fn_sig(init) else {
            return self.tt.unknown;
        };
        let gens = self.adt_generics(def);
        let mut map = match explicit {
            Some(gargs) => {
                let lowered = self.lower_generic_args(gargs);
                if lowered.len() != gens.len() {
                    let s = if gens.len() == 1 { "" } else { "s" };
                    self.err(
                        Code::BadTypeArguments,
                        e.span,
                        format!("`{tn}` takes {} type argument{s}", gens.len()),
                    );
                    self.fresh_map(&gens, e.span)
                } else {
                    gens.iter().copied().zip(lowered).collect()
                }
            }
            None => self.fresh_map(&gens, e.span),
        };
        let own = self.fresh_map(&sig.generics, e.span);
        map.extend(own);
        self.note_call(e.span, init, &map);
        self.match_args(&sig.params, &map, args, e.span, &tn, Some(init));
        // `init` returns `Self`, or `Self ! error`.
        let ret = if self.tt.kind_of(sig.ret) == &TyKind::Void {
            self.own_adt_ty(def)
        } else {
            sig.ret
        };
        let ret = self.tt.subst(ret, &map);
        if let Exp::Is(want) = exp {
            let mark = self.tt.snapshot();
            if !self.tt.unify(ret, want) {
                self.tt.rollback(mark);
            }
        }
        ret
    }

    /// `shape.circle(r: 1.0)`
    fn variant_call(&mut self, e: &'p Expr, variant: DefId, args: &'p [Arg], exp: Exp) -> Ty {
        let Some(owner) = self.def(variant).parent else {
            return self.tt.unknown;
        };
        let fields = self.variant_fields(variant);
        let gens = self.adt_generics(owner);
        let map = self.fresh_map(&gens, e.span);
        let targs: Vec<Ty> = gens.iter().map(|g| map[g]).collect();
        let et = self.tt.mk(TyKind::Adt(owner, targs));
        if let Exp::Is(want) = exp {
            let mark = self.tt.snapshot();
            let w = match self.kind_of(want) {
                TyKind::Option(inner) => inner,
                _ => want,
            };
            if !self.tt.unify(et, w) {
                self.tt.rollback(mark);
            }
        }
        let params: Vec<ParamSig> = fields
            .iter()
            .enumerate()
            .map(|(i, (l, t))| ParamSig {
                name: l.clone().unwrap_or_else(|| format!("#{i}")),
                mode: None,
                ty: *t,
                has_default: false,
                variadic: false,
            })
            .collect();
        let n = self.def(variant).name.clone();
        self.match_args(&params, &map, args, e.span, &n, Some(variant));
        et
    }

    /// `.circle(r: 1.0)`: the enum comes from the expected type.
    fn dot_call(&mut self, e: &'p Expr, name: &'p Ident, args: &'p [Arg], exp: Exp) -> Ty {
        let want = exp.ty().map(|t| match self.kind_of(t) {
            TyKind::Option(inner) => inner,
            _ => t,
        });
        let Some(want) = want else {
            self.err(Code::CannotInferEnum, e.span, "cannot tell which enum this case belongs to; write `type.case(...)` or give a type");
            for a in args {
                self.check_expr(&a.value, Exp::Any);
            }
            return self.tt.unknown;
        };
        let n = self.text(name);
        match self.kind_of(want) {
            TyKind::Adt(def, _) => match self
                .res
                .member(def, n)
                .filter(|m| self.def(*m).kind == DefKind::Variant)
            {
                Some(v) => {
                    self.note_member(name.span, v);
                    self.variant_call(e, v, args, Exp::Is(want))
                }
                None => {
                    let tn = self.def(def).name.clone();
                    self.err(
                        Code::UnknownCase,
                        name.span,
                        format!("`{tn}` has no case `{n}`"),
                    );
                    for a in args {
                        self.check_expr(&a.value, Exp::Any);
                    }
                    self.tt.unknown
                }
            },
            _ => {
                for a in args {
                    self.check_expr(&a.value, Exp::Any);
                }
                if !self.tt.is_unknown(want) {
                    let s = self.show(want);
                    self.err(
                        Code::TypeMismatch,
                        e.span,
                        format!("`.{n}(...)` needs an enum, but `{s}` is expected here"),
                    );
                }
                self.tt.unknown
            }
        }
    }

    /// `ok(x)` and `err(e)`.
    fn result_ctor(&mut self, e: &'p Expr, name: &str, args: &'p [Arg], exp: Exp) -> Ty {
        if args.len() != 1 {
            self.err(
                Code::WrongArgumentCount,
                e.span,
                format!("`{name}` takes one value"),
            );
            for a in args {
                self.check_expr(&a.value, Exp::Any);
            }
            return self.tt.unknown;
        }
        let (mut okt, mut errt) = match exp.ty().map(|t| self.kind_of(t)) {
            Some(TyKind::Result(a, b)) => (a, b),
            Some(TyKind::Option(inner)) => match self.kind_of(inner) {
                TyKind::Result(a, b) => (a, b),
                _ => (self.var(e.span), self.var(e.span)),
            },
            _ => (self.var(e.span), self.var(e.span)),
        };
        let is_ok = name == "ok";
        let arg = &args[0].value;
        let target = if is_ok { okt } else { errt };
        let t = self.check_expr(arg, Exp::Is(target));
        if self.try_coerce(t, target) {
            // keep the expected type
        } else if !self.tt.is_unknown(t) && !self.tt.is_unknown(target) {
            let (a, b) = (self.show(t), self.show(target));
            self.err(
                Code::TypeMismatch,
                arg.span,
                format!("`{name}` carries `{a}`, but `{b}` is expected"),
            );
        }
        if is_ok {
            okt = target;
        } else {
            errt = target;
        }
        self.tt.result(okt, errt)
    }

    /// `box(value)`: calls the library function `rtBoxNew`, which fixes the type to `box<T>`.
    fn box_ctor(
        &mut self,
        e: &'p Expr,
        args: &'p [Arg],
        exp: Exp,
        explicit: Option<&'p [GenericArg]>,
    ) -> Ty {
        let found = (0..self.res.defs.len() as u32).map(DefId).find(|d| {
            let def = self.def(*d);
            def.kind == DefKind::Fn && def.name == "rtBoxNew" && self.is_core_def(*d)
        });
        match found {
            Some(def) => {
                let exp = match exp.ty().map(|t| self.kind_of(t)) {
                    Some(TyKind::Box(_)) => exp,
                    _ => Exp::Any,
                };
                self.call_def(e, def, args, exp, explicit)
            }
            None => {
                for a in args {
                    self.check_expr(&a.value, Exp::Any);
                }
                self.tt.unknown
            }
        }
    }

    /// The type behind any number of boxes: fields, methods and indexing go through them.
    pub(crate) fn peel_boxes(&mut self, mut t: Ty) -> Ty {
        while let TyKind::Box(inner) = self.kind_of(t) {
            t = inner;
        }
        t
    }

    /// `value.method(args)`
    #[allow(clippy::too_many_arguments)]
    fn method_call(
        &mut self,
        e: &'p Expr,
        callee: &'p Expr,
        base: &'p Expr,
        name: &'p Ident,
        optional: bool,
        args: &'p [Arg],
        mark: CallMark,
    ) -> Ty {
        let bt = self.check_expr(base, Exp::Any);
        if mark == CallMark::Consumes {
            self.given
                .insert((self.file, base.span.start, base.span.end));
        }
        let (recv, wrap) = if optional {
            match self.kind_of(bt) {
                TyKind::Option(inner) => (inner, true),
                _ => (bt, false),
            }
        } else {
            (bt, false)
        };
        // `await x` was read as `x.await()`: the library method is `wait`.
        let n = match self.text(name) {
            "await" => "wait",
            other => other,
        };
        self.record(callee, self.tt.unknown);
        self.settle_literal(recv);
        let rk = self.kind_of(recv);
        if matches!(rk, TyKind::Unknown | TyKind::Var(_)) {
            for a in args {
                self.check_expr(&a.value, Exp::Any);
            }
            return self.tt.unknown;
        }
        if matches!(n, "shuffle" | "shuffle2") {
            self.check_shuffle(recv, n, args, e.span);
        }
        let Some(m) = self.lookup_method(recv, n, name.span) else {
            // A field that holds a function: `self.callback(x)`.
            if let TyKind::Adt(def, targs) = &rk {
                if let Some(ft) = self.find_field(*def, targs, n, name.span) {
                    if matches!(self.kind_of(ft), TyKind::Fn(..) | TyKind::CFn(..)) {
                        if let ExprKind::Call { callee, .. } = &e.kind {
                            self.record(callee, ft);
                        }
                        return self.call_value(e, ft, args);
                    }
                }
            }
            for a in args {
                self.check_expr(&a.value, Exp::Any);
            }
            let s = self.show(recv);
            let mut msg = format!("`{s}` has no method `{n}`");
            if let TyKind::AltTuple(ts, _) = &rk {
                if ts.len() != 2 && BRAID_METHODS.contains(&n) {
                    msg = format!(
                        "`{s}` has a cycle of {} types; `{n}` is written for a cycle of two. Use `first(r)`, `second(r)`, ... for rounds, or a constant position like `x[3]`",
                        ts.len()
                    );
                } else if ts.len() == 2 && n == "toArray" {
                    msg = format!("`toArray` needs every slot to have one type, but `{s}` has two; use `split()` or `evens()`");
                }
            }
            let cands = self.candidate_methods(recv);
            let near = self.closest(n, cands.iter().map(|s| s.as_str()));
            if let Some(s) = &near {
                msg.push_str(&format!("; did you mean `{s}`?"));
            }
            let from = self.diags.len();
            self.err(Code::UnknownMethod, name.span, msg);
            if let Some(s) = near {
                Diagnostic::amend(&mut self.diags, from, |d| d.did_you_mean(&s));
            }
            return self.tt.unknown;
        };
        self.check_unsafe_call(e.span, m.def);
        self.note_member(name.span, m.def);
        if m.sig.self_mode == Some(Mode::Inout) && self.is_bit_field(base) {
            self.err(
                Code::BadBitField,
                base.span,
                "a bit field has no address, so no method can change it in place",
            );
        }
        if !m.sig.has_self {
            let s = self.show(recv);
            self.err(
                Code::MethodNotCalled,
                name.span,
                format!("`{n}` has no `self`; call it on the type: `{s}.{n}(...)`"),
            );
        }
        // The call site shows whether the receiver changes or is consumed.
        let wanted = match m.sig.self_mode {
            Some(Mode::Inout) => CallMark::Changes,
            Some(Mode::Sink) => CallMark::Consumes,
            _ => CallMark::None,
        };
        if wanted != mark {
            let msg = match (wanted, mark) {
                (CallMark::Changes, _) => {
                    format!("`{n}` changes the value it is called on; write `.{n}!(...)`")
                }
                (CallMark::Consumes, _) => {
                    format!("`{n}` consumes the value it is called on; write `.{n}!!(...)`")
                }
                (CallMark::None, CallMark::Changes) => format!("`{n}` only reads; remove the `!`"),
                (CallMark::None, _) => format!("`{n}` only reads; remove the `!!`"),
            };
            let code = match wanted {
                CallMark::None => Code::ExtraCallMark,
                _ => Code::MissingCallMark,
            };
            self.err(code, name.span, msg);
        }
        let mut map = m.map.clone();
        let own = self.fresh_map(&m.sig.generics, e.span);
        map.extend(own);
        self.note_call(e.span, m.def, &map);
        self.match_args(&m.sig.params, &map, args, e.span, n, Some(m.def));
        let ret = self.tt.subst(m.sig.ret, &map);
        self.braid_rules(e, recv, n, args, ret);
        if wrap {
            if matches!(self.kind_of(ret), TyKind::Option(_)) {
                ret
            } else {
                self.tt.option(ret)
            }
        } else {
            ret
        }
    }

    /// What a braid method's signature cannot say: `tail` needs an
    /// odd length, `swap` an even one, `mapPairs` keeps the tail so its type may not change, and a pair number
    /// written as a constant must be inside the braid.
    fn braid_rules(&mut self, e: &'p Expr, recv: Ty, name: &str, args: &'p [Arg], ret: Ty) {
        let TyKind::AltTuple(ts, ArrayLen::Known(n)) = self.kind_of(recv) else {
            return;
        };
        if ts.len() != 2 {
            return;
        }
        match name {
            "tail" if n % 2 == 0 => self.err(Code::BadBraid,
                e.span,
                format!("a braid of {n} slots has no tail: every slot belongs to a pair; `tail()` needs an odd length"),
            ),
            "swap" if n % 2 == 1 => self.err(Code::BadBraid,
                e.span,
                format!("`swap` needs an even length, but this braid has {n} slots; the last slot would have no partner"),
            ),
            "asPairs" if n % 2 == 1 => self.err(Code::BadBraid,
                e.span,
                format!("`asPairs` needs an even length, but this braid has {n} slots; the last slot would have no partner (use `split` or `tail`)"),
            ),
            "mapPairs" if n % 2 == 1 => {
                let r = self.tt.zonk(ret);
                if let TyKind::AltTuple(rs, _) = self.kind_of(r) {
                    let a = self.tt.zonk(ts[0]);
                    if rs.first().map(|c| self.tt.zonk(*c)) != Some(a) {
                        let s = self.show(a);
                        self.err(Code::BadBraid,
                            e.span,
                            format!("this braid has {n} slots, so its last slot is kept as it is and must stay `{s}`; `mapPairs` has to return a `{s}` first"),
                        );
                    }
                }
            }
            "first" | "second" | "setFirst" | "setSecond" => {
                if let Some(p) = args.first() {
                    if matches!(p.value.kind, ExprKind::Int) {
                        let text = self.program.module(self.file).src
                            [p.value.span.start as usize..p.value.span.end as usize]
                            .replace('_', "");
                        if let Ok(p) = text.parse::<u64>() {
                            if p >= n / 2 {
                                self.err(Code::OutOfRange,
                                    p_span(&args[0]),
                                    format!("pair {p} is out of range: this braid has {} pairs", n / 2),
                                );
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(crate) fn type_apply(
        &mut self,
        e: &'p Expr,
        base: &'p Expr,
        gargs: &'p [GenericArg],
    ) -> Ty {
        let def = match &base.kind {
            ExprKind::Name(id) => self.used(id),
            ExprKind::Field { name, .. } => self.used(name),
            _ => None,
        };
        let Some(def) = def else {
            return self.tt.unknown;
        };
        if self.def(def).kind != DefKind::Fn {
            return self.tt.unknown;
        }
        let Some(sig) = self.fn_sig(def) else {
            return self.tt.unknown;
        };
        let map = self.generic_map(&sig.generics, Some(gargs), e.span);
        let params: Vec<ParamTy> = sig
            .params
            .iter()
            .map(|p| ParamTy {
                mode: p.mode,
                ty: self.tt.subst(p.ty, &map),
            })
            .collect();
        let ret = self.tt.subst(sig.ret, &map);
        self.tt.mk(TyKind::Fn(params, ret, false))
    }
}

/// The methods the library writes for a braid with a cycle of two types.
const BRAID_METHODS: &[&str] = &[
    "first",
    "second",
    "setFirst",
    "setSecond",
    "tail",
    "pairs",
    "pairIter",
    "evens",
    "odds",
    "strands",
    "split",
    "unbraid",
    "mapPairs",
    "mapEvens",
    "mapOdds",
    "swap",
    "asPairs",
    "firstStrand",
    "secondStrand",
];

fn p_span(a: &Arg) -> Span {
    a.value.span
}
