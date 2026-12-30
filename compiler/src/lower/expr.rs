//! Expressions: values, places, operators and control flow.
//!
//! Three ways to evaluate an expression:
//!
//! - [`Lowerer::expr`] gives a scalar value, or for a memory type the *address* of the value (a place
//!   is read where it is; anything else is built in a temporary that is dropped at the end of the
//!   statement). Nothing is moved.
//! - [`Lowerer::into`] builds an owned value at an address. A place is copied there, and when the type
//!   owns something the variable's flag is cleared (the value moved).
//! - [`Lowerer::place`] gives the address of something that can be assigned to.

use super::*;
use crate::typecheck::literal_value;

/// What a `for` runs on each turn.
/// Whether the end of a range is part of it.
#[derive(Clone, Copy)]
pub(crate) enum Incl {
    /// Known where the loop is written.
    Static(bool),
    /// A flag read from a range kept in a variable.
    Dynamic(Value),
}

pub(crate) enum LoopBody<'a, 'b> {
    Block(&'a Block),
    Code(&'b mut dyn FnMut(&mut Lowerer<'a>) -> Res),
}

impl<'a> Lowerer<'a> {
    // ---- Small helpers --------------------------------------------------------------------------------

    pub(crate) fn src_text(&self, span: Span) -> &'a str {
        let m = self.program.module(self.f.file);
        &m.src[span.start as usize..span.end as usize]
    }

    /// `int.MAX`, `float.EPSILON`: a constant of a built-in number type.
    pub(crate) fn type_const(&self, e: &Expr) -> Option<crate::typeconst::TypeConst> {
        let ExprKind::Field {
            base,
            name,
            optional: false,
        } = &e.kind
        else {
            return None;
        };
        let ExprKind::Name(id) = &base.kind else {
            return None;
        };
        let def = self.res.use_at(self.f.file, id.span.start)?;
        if self.res.def(def).kind != DefKind::BuiltinType {
            return None;
        }
        crate::typeconst::lookup(&self.res.def(def).name, self.src_text(name.span))
    }

    fn type_const_value(&mut self, e: &'a Expr) -> Res {
        use crate::typeconst::TypeConst;
        let Some(c) = self.type_const(e) else {
            return self.unsupported(e.span, "this constant");
        };
        let Some(t) = self.ty_of(e) else {
            return self.unsupported(e.span, "a constant of unknown type");
        };
        if self.wide_of(t).is_some() {
            return self.rvalue_expr(e);
        }
        let Some(ty) = self.scalar_of(t) else {
            return self.unsupported(e.span, "a constant of this type");
        };
        Res::Val(match c {
            TypeConst::Int(v) => self.konst(ty, Const::Int(v), e.span),
            TypeConst::Bits(v) => self.konst(ty, Const::Int(v as i128), e.span),
            TypeConst::Float(v) => self.konst(ty, Const::Float(v), e.span),
            TypeConst::Wide { .. } => return self.rvalue_expr(e),
        })
    }

    /// The (concrete) type of an expression.
    pub(crate) fn ty_of(&mut self, e: &Expr) -> Option<Ty> {
        let key = (self.f.file, e.span.start, e.span.end);
        let t = match self.lit_override {
            Some((f, a, b, t)) if (f, a, b) == key => t,
            _ => self.typed.tys.get(&key).copied()?,
        };
        let t = self.conc(t);
        match self.kind(t) {
            TyKind::Unknown | TyKind::Var(_) | TyKind::Param(_) => None,
            _ => Some(t),
        }
    }

    pub(crate) fn scalar_ty_of(&mut self, e: &Expr) -> Option<IrTy> {
        let t = self.ty_of(e)?;
        self.scalar_of(t)
    }

    pub(crate) fn is_signed(&mut self, t: Ty) -> bool {
        matches!(self.kind(t), TyKind::Int(k) if k.signed())
    }

    pub(crate) fn signed_of(&mut self, e: &Expr) -> bool {
        match self.ty_of(e) {
            Some(t) => self.is_signed(t),
            None => false,
        }
    }

    pub(crate) fn scalar(&mut self, e: &'a Expr) -> Option<Value> {
        match self.expr(e) {
            Res::Val(v) => Some(v),
            Res::Unit => {
                self.unsupported(e.span, "a value-less operand");
                None
            }
            Res::Never => None,
        }
    }

    pub(crate) fn wrap(&mut self, op: Op, ty: IrTy, span: Span) -> Res {
        match self.emit(op, Some(ty), span) {
            Some(v) => Res::Val(v),
            None => Res::Never,
        }
    }

    // ---- The three entry points ----------------------------------------------------------------------------

    /// Evaluates for use: a scalar, or the address of a memory value. Does not move.
    pub(crate) fn expr(&mut self, e: &'a Expr) -> Res {
        if self.f.cur.is_none() || self.failed() {
            return Res::Never;
        }
        // What stops inside this expression says where it is; the outer expression's place comes back after.
        let saved = self.f.loc;
        self.f.loc = self.loc_of(e.span);
        let key = (self.f.file, e.span.start, e.span.end);
        let r = if self.typed.passed_errors.contains(&key) && self.f.passing != Some(key) {
            let outer = self.f.passing.replace(key);
            let r = self.try_expr(e, e, None);
            self.f.passing = outer;
            r
        } else {
            self.expr_kind(e)
        };
        self.f.loc = saved;
        r
    }

    #[inline(never)]
    fn expr_kind(&mut self, e: &'a Expr) -> Res {
        match &e.kind {
            ExprKind::Int => self.int_literal(e),
            ExprKind::Float => {
                if self.ty_of(e).is_some_and(|t| self.soft_of(t).is_some()) {
                    return self.rvalue_expr(e);
                }
                let Some(ty) = self.scalar_ty_of(e) else {
                    return self.unsupported(e.span, "a float of this type");
                };
                let x: f64 = self
                    .src_text(e.span)
                    .replace('_', "")
                    .parse()
                    .unwrap_or(0.0);
                Res::Val(self.konst(ty, Const::Float(x), e.span))
            }
            ExprKind::Char => {
                let c = self.char_value(e.span);
                Res::Val(self.konst(IrTy::Int(32), Const::Int(c as i128), e.span))
            }
            ExprKind::Bool(b) => Res::Val(self.konst(IrTy::Bool, Const::Bool(*b), e.span)),
            ExprKind::Paren(i) => self.expr(i),
            ExprKind::Name(id) => self.name_expr(e, id),
            ExprKind::SelfValue => self.self_expr(e),
            ExprKind::Unary { op, operand } => self.unary(e, *op, operand),
            ExprKind::Binary { op, lhs, rhs } => self.binary(e, *op, lhs, rhs),
            ExprKind::Assign { op, lhs, rhs } => self.assign(e, *op, lhs, rhs),
            ExprKind::IncDec { op, operand } => self.incdec(e, *op, operand),
            ExprKind::While { cond, body } => self.own_temporaries(|s| s.while_loop(cond, body)),
            ExprKind::DoWhile { body, cond } => self.do_while_loop(cond, body),
            ExprKind::For(f) => self.own_temporaries(|s| s.for_loop(e, f)),
            ExprKind::Labeled { label, body } => {
                let name = self.src_text(label.span).to_string();
                if let ExprKind::Block(b) = &body.kind {
                    return self.labeled_block(e, name, b, None);
                }
                self.f.pending_label = Some(name);
                let r = self.expr(body);
                self.f.pending_label = None;
                r
            }
            ExprKind::Break { label, value } => {
                self.break_expr(e, label.as_ref(), value.as_deref())
            }
            ExprKind::Continue { label } => self.continue_expr(e, label.as_ref()),
            ExprKind::Return(v) => self.return_expr(e, v.as_deref()),
            ExprKind::Yield(Some(v)) => self.yield_expr(e, v),
            // A tail call: here it is a call followed by `return`.
            ExprKind::Select(arms) => self.select_expr(e, arms),
            ExprKind::Become(call) => self.become_expr(e, call),
            ExprKind::Scope { name, body } => {
                let mut handle = None;
                if let Some(d) = self.res.decls.get(&(self.f.file, name.span.start)).copied() {
                    if let Some(ht) = self.typed.local_tys.get(&d).copied() {
                        let ht = self.conc(ht);
                        let ptr = self.slot_for(ht);
                        let Some(id) = self.call_core("rtScopeEnter", Vec::new()) else {
                            return Res::Never;
                        };
                        self.store_scalar_ty(ptr, id);
                        handle = Some(ptr);
                        self.bind_local(
                            d,
                            Local::Slot {
                                ptr,
                                ty: ht,
                                flag: None,
                            },
                        );
                    }
                }
                let void = self.types.void;
                // Every task started in the scope is finished when it ends, however it ends.
                self.f.join_next = handle;
                self.block(body, None, void)
            }
            ExprKind::Defer(inner) => {
                if let Some(s) = self.f.scopes.last_mut() {
                    s.push(ScopeItem::Defer(inner));
                }
                Res::Unit
            }
            ExprKind::Convert {
                value,
                checked: false,
                ..
            } => self.convert(e, value),
            ExprKind::Is { value, pattern } => self.is_expr(e, value, pattern),
            ExprKind::In { lhs, rhs } => self.in_expr(e, lhs, rhs),
            ExprKind::Field { .. } if self.type_const(e).is_some() => self.type_const_value(e),
            ExprKind::Field { .. } | ExprKind::TupleIndex { .. } | ExprKind::Index { .. } => {
                self.place_expr(e)
            }
            ExprKind::Call { .. } if self.box_get_base(e).is_some() => self.place_expr(e),
            // A call the checker could not give a type (`s.spawn(...)` in a `scope`).
            ExprKind::Call { callee, args, mark } if self.ty_of(e).is_none() => {
                self.call(e, callee, args, *mark, None)
            }
            _ => self.rvalue_expr(e),
        }
    }

    /// An expression that makes a new value: scalars come back directly, memory values are built in a
    /// temporary owned by the current scope.
    pub(crate) fn rvalue_expr(&mut self, e: &'a Expr) -> Res {
        let Some(t) = self.ty_of(e) else {
            return self.unsupported(e.span, "an expression of unknown type");
        };
        match self.repr(t) {
            Repr::Mem(_) => {
                let slot = self.slot_for(t);
                match self.into(e, slot, t) {
                    Res::Never => Res::Never,
                    _ => {
                        self.own(slot, t, false);
                        Res::Val(slot)
                    }
                }
            }
            _ => self.value_expr(e, None, t),
        }
    }

    /// Builds the value of `e` at `dst`, taking ownership. `want` is the type the destination holds:
    /// a value is wrapped into an `option` there, a `string` becomes a `str` view, and so on.
    pub(crate) fn into(&mut self, e: &'a Expr, dst: Value, want: Ty) -> Res {
        if self.f.cur.is_none() || self.failed() {
            return Res::Never;
        }
        let Some(have) = self.ty_of(e) else {
            return self.unsupported(e.span, "an expression of unknown type");
        };
        let want = self.conc(want);
        if have != want {
            if let Some(r) = self.coerce_into(e, have, dst, want) {
                return r;
            }
        }
        self.into_exact(e, dst, have)
    }

    /// The address of `e`'s value for a use that only reads it (a lookup key). A value that stays where
    /// it is (a variable, a field, an element) is not moved out of it: nothing here may drop it, or it
    /// would be dropped twice. Anything else is a temporary, which the current scope owns.
    pub(crate) fn unowned(&mut self, e: &'a Expr, want: Ty) -> Option<Value> {
        let want = self.conc(want);
        if is_place(e) && self.ty_of(e).map(|t| self.conc(t)) == Some(want) {
            if matches!(self.repr(want), Repr::Scalar(_)) {
                let v = self.scalar(e)?;
                let slot = self.slot_for(want);
                self.store_scalar_ty(slot, v);
                return Some(slot);
            }
            if let Some(p) = self.place(e) {
                return Some(p);
            }
            if self.failed() {
                return None;
            }
        }
        let slot = self.slot_for(want);
        if let Res::Never = self.into(e, slot, want) {
            return None;
        }
        self.own(slot, want, false);
        Some(slot)
    }

    /// `into` when the destination holds exactly the expression's type.
    #[allow(clippy::wrong_self_convention)]
    pub(crate) fn into_exact(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        // The returned local already lies in the result.
        if let (Some(def), ExprKind::Name(id)) = (self.f.ret_local, &strip_parens(e).kind) {
            if self.f.sret == Some(dst) && self.res.use_at(self.f.file, id.span.start) == Some(def)
            {
                return Res::Unit;
            }
        }
        match self.repr(t) {
            Repr::Zst => self.expr(e),
            Repr::Scalar(_) => {
                let v = match self.consume_scalar(e) {
                    Some(v) => v,
                    None => return Res::Never,
                };
                self.store_scalar_ty(dst, v);
                Res::Unit
            }
            Repr::Mem(_) => match &e.kind {
                ExprKind::Paren(i) => self.into_exact(i, dst, t),
                ExprKind::Name(_)
                | ExprKind::SelfValue
                | ExprKind::Field { .. }
                | ExprKind::TupleIndex { .. } => self.into_from_place(e, dst, t),
                ExprKind::Index { index, .. } if !matches!(index.kind, ExprKind::Range { .. }) => {
                    self.into_from_place(e, dst, t)
                }
                ExprKind::Call { .. } if self.box_get_base(e).is_some() => {
                    self.into_from_place(e, dst, t)
                }
                _ => self.build_mem(e, dst, t),
            },
        }
    }

    /// Copies (or moves) the value in a place to `dst`.
    #[allow(clippy::wrong_self_convention)]
    fn into_from_place(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        let Some(p) = self.place(e) else {
            if self.failed() {
                return Res::Never;
            }
            // A name that is not a variable (a unit case of an enum, ...).
            return self.build_mem(e, dst, t);
        };
        if self.copies_this(e, t) {
            self.clone_into(p, dst, t);
            return Res::Unit;
        }
        // A branch's result is dropped by whoever takes it, so unless the name is given away it is a copy.
        let at = (self.f.file, e.span.start, e.span.end);
        if self.branch_places.contains(&at)
            && !self.typed.moved_names.lock().is_ok_and(|m| m.contains(&at))
            && self.needs_drop(t)
            && !self.one_owner(t, 0)
        {
            self.clone_into(p, dst, t);
            return Res::Unit;
        }
        self.copy_mem(dst, p, t);
        if self.needs_drop(t) {
            self.mark_moved(e);
        }
        Res::Unit
    }

    /// Notes the places `e` hands out as the value of a branch.
    pub(crate) fn mark_branch(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Paren(i) => self.mark_branch(i),
            ExprKind::Block(b) | ExprKind::Unsafe(b) => {
                if let Some(t) = &b.tail {
                    self.mark_branch(t);
                }
            }
            ExprKind::Name(_)
            | ExprKind::Field { .. }
            | ExprKind::Index { .. }
            | ExprKind::TupleIndex { .. } => {
                self.branch_places
                    .insert((self.f.file, e.span.start, e.span.end));
            }
            _ => {}
        }
    }

    /// The value of an owning place has moved: its flag is cleared.
    pub(crate) fn mark_moved(&mut self, e: &Expr) {
        let e = strip_parens(e);
        let def = match &e.kind {
            ExprKind::Name(id) => self.res.use_at(self.f.file, id.span.start),
            ExprKind::SelfValue => self.res.use_at(self.f.file, e.span.start),
            _ => None,
        };
        if let Some(d) = def {
            if let Some(Local::Slot { flag: Some(f), .. }) = self.f.locals.get(&d).copied() {
                self.clear_flag(f);
            }
        }
    }

    /// Is taking the value of `e` a counted copy, leaving `e` as it was?
    fn copies_this(&self, e: &Expr, t: Ty) -> bool {
        self.copies_by_clone(t)
            && !self
                .typed
                .given
                .contains(&(self.f.file, e.span.start, e.span.end))
    }

    /// A scalar value that is handed to a new owner (a box moves; a number is just copied).
    pub(crate) fn consume_scalar(&mut self, e: &'a Expr) -> Option<Value> {
        let t = self.ty_of(e)?;
        let v = self.scalar(e)?;
        if self.copies_this(e, t) && is_place(e) {
            let from = self.slot_for(t);
            self.store_scalar_ty(from, v);
            let to = self.slot_for(t);
            self.clone_into(from, to, t);
            let Repr::Scalar(s) = self.repr(t) else {
                return Some(v);
            };
            return Some(self.load_at(to, 0, s));
        }
        if self.needs_drop(t) {
            self.mark_moved(e);
            self.settle(v);
        }
        Some(v)
    }

    // ---- Scalar expressions that can also be reached through `into` ----------------------------------------

    /// `meta if`: only the branch the target selects is lowered.
    fn meta_if(&mut self, i: &'a IfExpr, dst: Option<Value>, want: Ty) -> Res {
        let src = &self.program.module(self.f.file).src;
        if crate::meta::chooses_then(i, src, &self.program.target) {
            return self.block(&i.then, dst, want);
        }
        match (&i.else_, dst) {
            (Some(el), Some(d)) => self.into(el, d, want),
            (Some(el), None) => self.expr(el),
            (None, _) => Res::Unit,
        }
    }

    /// Evaluates an expression of a scalar or zero-sized type that is not a place.
    pub(crate) fn value_expr(&mut self, e: &'a Expr, dst: Option<Value>, want: Ty) -> Res {
        let _ = (dst, want);
        match &e.kind {
            ExprKind::Block(b) => self.block(b, None, want),
            ExprKind::Unsafe(b) => self.block(b, None, want),
            ExprKind::Asm(a) => self.asm_expr(e, a),
            ExprKind::If(i) => self.if_expr(e, i, false, None, want),
            ExprKind::MetaIf(i) => self.meta_if(i, None, want),
            ExprKind::Meta(inner) => self.meta_expr(e, inner, None),
            ExprKind::Unless(i) => self.if_expr(e, i, true, None, want),
            ExprKind::Ternary { cond, then, else_ } => {
                self.ternary(e, cond, then, else_, None, want)
            }
            ExprKind::Loop(body) => self.own_temporaries(|s| s.loop_expr(e, body, None, want)),
            ExprKind::Switch(s) => self.switch_expr(e, s, None, want),
            ExprKind::Call { callee, args, mark } => self.call(e, callee, args, *mark, None),
            ExprKind::Guard { cond, else_ } => self.guard_expr(cond, else_),
            ExprKind::StructLit { fields, .. } if self.obj_def(want).is_some() => {
                self.obj_literal_value(e, fields, want)
            }
            ExprKind::Try(inner) => self.try_expr(e, inner, None),
            ExprKind::Copy(inner) => self.copy_expr(e, inner, None),
            ExprKind::Binary {
                op: Punct::QuestionQuestion,
                lhs,
                rhs,
            } => self.default_expr(e, lhs, rhs, None, want),
            ExprKind::Binary { .. } | ExprKind::Unary { .. } => self.expr(e),
            _ => self.unsupported(e.span, "this kind of expression"),
        }
    }

    /// Builds a new value of a memory type at `dst`.
    pub(crate) fn build_mem(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        match &e.kind {
            ExprKind::Block(b) | ExprKind::Unsafe(b) => {
                self.mark_branch(e);
                self.block(b, Some(dst), t)
            }
            ExprKind::If(i) => self.if_expr(e, i, false, Some(dst), t),
            ExprKind::MetaIf(i) => self.meta_if(i, Some(dst), t),
            ExprKind::Meta(inner) => self.meta_expr(e, inner, Some(dst)),
            ExprKind::Unless(i) => self.if_expr(e, i, true, Some(dst), t),
            ExprKind::Ternary { cond, then, else_ } => {
                self.ternary(e, cond, then, else_, Some(dst), t)
            }
            ExprKind::Loop(body) => self.own_temporaries(|s| s.loop_expr(e, body, Some(dst), t)),
            ExprKind::Labeled { label, body } if matches!(body.kind, ExprKind::Block(_)) => {
                let name = self.src_text(label.span).to_string();
                let ExprKind::Block(b) = &body.kind else {
                    unreachable!()
                };
                self.labeled_block(e, name, b, Some(dst))
            }
            ExprKind::Switch(s) => self.switch_expr(e, s, Some(dst), t),
            ExprKind::Call { callee, args, mark } => self.call(e, callee, args, *mark, Some(dst)),
            ExprKind::Try(inner) => self.try_expr(e, inner, Some(dst)),
            ExprKind::Copy(inner) => self.copy_expr(e, inner, Some(dst)),
            ExprKind::Tuple(es) => self.tuple_lit(e, es, dst, t),
            ExprKind::BraidRepeat { items, .. } => self.braid_repeat_lit(e, items, dst, t),
            ExprKind::StructLit { fields, .. } => self.struct_lit(e, fields, dst, t),
            ExprKind::Str(parts) => self.string_lit(e, parts, dst, t),
            ExprKind::List(items) => self.list_lit(e, items, dst, t),
            ExprKind::Soa(items) => self.soa_lit(e, items, dst, t),
            ExprKind::None => self.none_lit(e, dst, t),
            ExprKind::Field {
                base,
                name,
                optional: true,
            } if self.res.use_at(self.f.file, name.span.start).is_none() => {
                self.opt_field(e, base, name, dst, t)
            }
            ExprKind::Field { .. } if self.type_const(e).is_some() => self.wide_const(e, dst, t),
            ExprKind::Name(_) | ExprKind::DotName(_) | ExprKind::Field { .. } => {
                self.variant_value(e, dst, t)
            }
            ExprKind::Index { .. } => self.slice_expr(e, dst, t),
            ExprKind::Binary {
                op: Punct::QuestionQuestion,
                lhs,
                rhs,
            } => self.default_expr(e, lhs, rhs, Some(dst), t),
            ExprKind::Closure(c) => self.closure_value(e, c, dst, t),
            ExprKind::Convert { value, checked, .. } => {
                self.convert_mem(e, value, *checked, dst, t)
            }
            ExprKind::Builder(b) => self.builder_expr(e, b, dst, t),
            ExprKind::Map(items) => self.map_lit(e, items, dst, t),
            ExprKind::Set(items) => self.set_lit(e, items, dst, t),
            ExprKind::Repeat { value, count } => self.repeat_lit(e, value, count, dst, t),
            ExprKind::Binary { .. } => self.binary_mem(e, dst, t),
            ExprKind::Int | ExprKind::Float => match (self.wide_of(t), self.soft_of(t)) {
                (Some((n, _)), _) => self.wide_int_literal(e, dst, n),
                (_, Some(k)) => self.soft_literal(e, dst, k),
                _ => self.unsupported(e.span, "a number of this type"),
            },
            ExprKind::Unary { op, operand } => match self.soft_of(t) {
                Some(k) => self.soft_unary(e, *op, operand, dst, k),
                None => self.wide_unary(e, *op, operand, dst, t),
            },
            ExprKind::Range { .. } => self.range_value(e, dst, t),
            ExprKind::Guard { .. }
            | ExprKind::Return(_)
            | ExprKind::Break { .. }
            | ExprKind::Continue { .. } => self.expr(e),
            _ => self.unsupported(e.span, "this kind of expression"),
        }
    }

    // ---- Literals -----------------------------------------------------------------------------------------

    fn int_literal(&mut self, e: &'a Expr) -> Res {
        if self.ty_of(e).is_some_and(|t| self.wide_of(t).is_some()) {
            return self.rvalue_expr(e);
        }
        let Some(ty) = self.scalar_ty_of(e) else {
            return self.unsupported(e.span, "an integer of this type");
        };
        let n = literal_value(self.src_text(e.span)).unwrap_or(0);
        if ty.is_float() {
            return Res::Val(self.konst(ty, Const::Float(n as f64), e.span));
        }
        Res::Val(self.konst(ty, Const::Int(n as i128), e.span))
    }

    /// The code point of a character literal such as `'a'` or `'\n'`.
    fn char_value(&self, span: Span) -> u32 {
        let t = self.src_text(span);
        // One quote from each end: the character itself may be a quote (`'\''`).
        let inner = t.strip_prefix('\'').unwrap_or(t);
        let inner = inner.strip_suffix('\'').unwrap_or(inner);
        let mut cs = inner.chars();
        match cs.next() {
            Some('\\') => match cs.next() {
                Some('n') => 10,
                Some('t') => 9,
                Some('r') => 13,
                Some('0') => 0,
                Some('\\') => 92,
                Some('\'') => 39,
                Some('"') => 34,
                Some('u') => {
                    let hex: String = cs.filter(|c| c.is_ascii_hexdigit()).collect();
                    u32::from_str_radix(&hex, 16).unwrap_or(0)
                }
                Some(c) => c as u32,
                None => 0,
            },
            Some(c) => c as u32,
            None => 0,
        }
    }

    // ---- Names and places ---------------------------------------------------------------------------------------

    fn name_expr(&mut self, e: &'a Expr, id: &Ident) -> Res {
        let Some(def) = self.res.use_at(self.f.file, id.span.start) else {
            return self.unsupported(e.span, "an unresolved name");
        };
        self.local_value(e, def)
    }

    fn self_expr(&mut self, e: &'a Expr) -> Res {
        let Some(def) = self.res.use_at(self.f.file, e.span.start) else {
            return self.unsupported(e.span, "`self` here");
        };
        self.local_value(e, def)
    }

    fn local_value(&mut self, e: &'a Expr, def: DefId) -> Res {
        match self.f.locals.get(&def).copied() {
            Some(Local::Val(v)) => Res::Val(v),
            Some(Local::Slot { ptr, ty, .. }) => match self.repr(ty) {
                Repr::Scalar(s) => match self.emit(Op::Load(s, ptr), Some(s), e.span) {
                    Some(v) => Res::Val(v),
                    None => Res::Never,
                },
                Repr::Mem(_) => Res::Val(ptr),
                Repr::Zst => Res::Unit,
            },
            None => {
                // A variable with no value in it (type `void`) was never given a place.
                if matches!(self.res.def(def).kind, DefKind::Local | DefKind::Param) {
                    if let Some(t) = self.typed.local_tys.get(&def).copied() {
                        let t = self.conc(t);
                        if matches!(self.repr(t), Repr::Zst) {
                            return Res::Unit;
                        }
                    }
                }
                self.global_value(e, def)
            }
        }
    }

    /// The address of a place, or `None` when the expression is not one (or lowering failed).
    pub(crate) fn place(&mut self, e: &'a Expr) -> Option<Value> {
        if self.f.cur.is_none() || self.failed() {
            return None;
        }
        match &e.kind {
            ExprKind::Paren(i) => self.place(i),
            ExprKind::Call { .. } => {
                let base = self.box_get_base(e)?;
                self.scalar(base)
            }
            ExprKind::Name(id) => {
                let def = self.res.use_at(self.f.file, id.span.start)?;
                if let Some(p) = self.local_place(def) {
                    return Some(p);
                }
                if self.is_global_var(def) && self.stored_once(def) {
                    return self.global_place(def, e.span);
                }
                None
            }
            ExprKind::SelfValue => {
                let def = self.res.use_at(self.f.file, e.span.start)?;
                self.local_place(def)
            }
            ExprKind::Field {
                base,
                name,
                optional,
            } => {
                if *optional || self.res.use_at(self.f.file, name.span.start).is_some() {
                    return None;
                }
                self.field_place(e, base, name)
            }
            ExprKind::TupleIndex { base, index } => {
                let i: usize = self.src_text(*index).parse().ok()?;
                let bt = self.ty_of(base)?;
                let p = self.base_address(base, bt)?;
                let inner = self.peel_box(bt);
                let fs = self.struct_fields(inner);
                let f = fs.get(i)?;
                Some(self.field_at(p, f))
            }
            ExprKind::Index { base, index } => {
                if matches!(index.kind, ExprKind::Range { .. }) {
                    // A window of a list or array that the callee may change: a list header that owns
                    // nothing, in a temporary, pointing into the original elements.
                    let bt = self.ty_of(base)?;
                    let bt = self.peel_box(bt);
                    if !matches!(self.kind(bt), TyKind::List(_) | TyKind::Array(..)) {
                        return None;
                    }
                    let t = self.ty_of(e)?;
                    let tmp = self.slot_for(t);
                    return match self.slice_expr(e, tmp, t) {
                        Res::Never => None,
                        _ => Some(tmp),
                    };
                }
                self.index_place(e, base, index)
            }
            _ => None,
        }
    }

    fn local_place(&mut self, def: DefId) -> Option<Value> {
        match self.f.locals.get(&def).copied() {
            Some(Local::Slot { ptr, .. }) => Some(ptr),
            _ => None,
        }
    }

    /// A place or a plain value used as an operand: its value (scalar) or address (memory).
    fn place_expr(&mut self, e: &'a Expr) -> Res {
        if let ExprKind::Index { index, .. } = &e.kind {
            if matches!(index.kind, ExprKind::Range { .. }) {
                return self.rvalue_expr(e);
            }
        }
        if let ExprKind::Field { name, optional, .. } = &e.kind {
            if self.res.use_at(self.f.file, name.span.start).is_some() {
                // A path such as `shape.empty` or `util.limit`.
                return self.global_or_variant(e);
            }
            if *optional {
                return self.rvalue_expr(e);
            }
        }
        let Some(t) = self.ty_of(e) else {
            return self.unsupported(e.span, "a field of unknown type");
        };
        let Some(p) = self.place(e) else {
            if self.failed() {
                return Res::Never;
            }
            return self.unsupported(e.span, "this kind of place");
        };
        self.read_place(p, t, e.span)
    }

    /// The value at an address: loaded when it is a scalar, the address itself when it is memory.
    pub(crate) fn read_place(&mut self, p: Value, t: Ty, span: Span) -> Res {
        match self.repr(t) {
            Repr::Scalar(s) => match self.emit(Op::Load(s, p), Some(s), span) {
                Some(v) => Res::Val(v),
                None => Res::Never,
            },
            Repr::Mem(_) => Res::Val(p),
            Repr::Zst => Res::Unit,
        }
    }

    /// `b.get()` on a box: the base `b`.
    pub(crate) fn box_get_base(&mut self, e: &'a Expr) -> Option<&'a Expr> {
        let ExprKind::Call { callee, args, .. } = &e.kind else {
            return None;
        };
        let ExprKind::Field {
            base,
            name,
            optional: false,
        } = &strip_parens(callee).kind
        else {
            return None;
        };
        if !args.is_empty() || self.src_text(name.span) != "get" {
            return None;
        }
        let bt = self.ty_of(base)?;
        matches!(self.kind(bt), TyKind::Box(_)).then_some(&**base)
    }

    /// `box<T>` and `obj` values are addresses: fields are reached through them.
    pub(crate) fn peel_box(&mut self, t: Ty) -> Ty {
        match self.kind(t) {
            TyKind::Box(inner) => inner,
            _ => t,
        }
    }

    /// The address where the fields of a base expression start.
    fn base_address(&mut self, base: &'a Expr, bt: Ty) -> Option<Value> {
        match self.kind(bt) {
            TyKind::Box(_) => {
                let v = self.scalar(base)?;
                Some(v)
            }
            TyKind::Adt(d, _) if self.res.def(d).kind == DefKind::Obj => {
                // An object: its fields follow the table pointer.
                let v = self.scalar(base)?;
                Some(self.addr(v, 8))
            }
            _ => match self.expr(base) {
                Res::Val(p) => Some(p),
                _ => None,
            },
        }
    }

    /// The index of a field in the element struct of a `soa`.
    fn soa_field_index(&mut self, elem: Ty, name: &Ident) -> Option<usize> {
        let TyKind::Adt(d, _) = self.kind(elem) else {
            return None;
        };
        let fname = self.src_text(name.span);
        self.typed
            .adts
            .get(&d)?
            .fields
            .iter()
            .position(|(fd, _)| self.res.def(*fd).name == fname)
    }

    /// `points.x` (a whole column) and `points[i].x` (one value in it).
    fn soa_field_place(&mut self, base: &'a Expr, name: &Ident) -> Option<Option<Value>> {
        let bt = self.ty_of(base)?;
        if let TyKind::Soa(elem, _) = self.kind(bt) {
            let k = self.soa_field_index(elem, name)?;
            let Res::Val(h) = self.expr(base) else {
                return Some(None);
            };
            return Some(Some(self.soa_col(h, k)));
        }
        let ExprKind::Index { base: sb, index } = &strip_parens(base).kind else {
            return None;
        };
        let st = self.ty_of(sb)?;
        let TyKind::Soa(elem, _) = self.kind(st) else {
            return None;
        };
        let k = self.soa_field_index(elem, name)?;
        let fields = self.soa_fields(elem);
        let ft = fields.get(k)?.1;
        let Res::Val(h) = self.expr(sb) else {
            return Some(None);
        };
        let Some(i) = self.scalar(index) else {
            return Some(None);
        };
        Some(self.soa_field_addr(h, i, k, ft))
    }

    /// Is this `points[i]` on a `soa`? (Its element exists only as a copy.)
    pub(crate) fn is_soa_index(&mut self, e: &'a Expr) -> bool {
        let ExprKind::Index { base, index } = &strip_parens(e).kind else {
            return false;
        };
        if matches!(index.kind, ExprKind::Range { .. }) {
            return false;
        }
        match self.ty_of(base) {
            Some(t) => matches!(self.kind(t), TyKind::Soa(..)),
            None => false,
        }
    }

    fn field_place(&mut self, e: &'a Expr, base: &'a Expr, name: &Ident) -> Option<Value> {
        let _ = e;
        if let Some(r) = self.soa_field_place(base, name) {
            return r;
        }
        let bt = self.ty_of(base)?;
        let p = self.base_address(base, bt)?;
        let inner = self.peel_box(bt);
        let fname = self.src_text(name.span);
        let TyKind::Adt(d, _) = self.kind(inner) else {
            self.unsupported(name.span, "a field of this kind of value");
            return None;
        };
        let info = self.typed.adts.get(&d)?;
        let idx = info
            .fields
            .iter()
            .position(|(fd, _)| self.res.def(*fd).name == fname)?;
        let f = *self.struct_fields(inner).get(idx)?;
        let at = self.field_at(p, &f);
        if let Some(bits) = f.bits {
            self.f.last_bit = Some((at, p, bits));
        }
        Some(at)
    }

    fn index_place(&mut self, e: &'a Expr, base: &'a Expr, index: &'a Expr) -> Option<Value> {
        let mut bt = self.ty_of(base)?;
        // Indexing goes through boxes: the block holds the list, array or map itself.
        let mut inside: Option<Value> = None;
        if matches!(self.kind(bt), TyKind::Box(_)) {
            let mut p = self.scalar(base)?;
            let mut t = self.peel_box(bt);
            while let TyKind::Box(inner) = self.kind(t) {
                p = self.load_at(p, 0, IrTy::Ptr);
                t = inner;
            }
            bt = t;
            inside = Some(p);
        }
        bt = self.through_lanes(bt);
        let et = self.ty_of(e)?;
        let size = self.layout(et).size;
        match self.kind(bt) {
            TyKind::List(_) | TyKind::Iter(_) => {
                let hdr = match inside {
                    Some(p) => p,
                    None => match self.expr(base) {
                        Res::Val(p) => p,
                        _ => return None,
                    },
                };
                let i = self.scalar(index)?;
                let ptr_ty = IrTy::Ptr;
                let len = self.load_at(hdr, 8, IrTy::I64);
                let bad = self.emit(Op::Cmp(CmpOp::UGe, i, len), Some(IrTy::Bool), e.span)?;
                self.stop_if(bad, "index out of range");
                let data = self.load_at(hdr, 0, ptr_ty);
                let sz = self.i64c(size as i64);
                let off = self.emit(Op::Bin(BinOp::Mul, i, sz), Some(IrTy::I64), e.span)?;
                self.emit(Op::PtrAdd(data, off), Some(IrTy::Ptr), e.span)
            }
            // A braid: a constant position is the field of that slot; a run-time position is only
            // accepted by the checker when every slot has one type, so the slots lie like an array.
            TyKind::AltTuple(_, len) => {
                let p = match inside {
                    Some(p) => p,
                    None => match self.expr(base) {
                        Res::Val(p) => p,
                        _ => return None,
                    },
                };
                if matches!(index.kind, ExprKind::Int) {
                    let text = self.src_text(index.span).replace('_', "");
                    let i: usize = text.parse().ok()?;
                    let fs = self.struct_fields(bt);
                    let f = fs.get(i)?;
                    return Some(self.field_at(p, f));
                }
                let i = self.scalar(index)?;
                let n = self.array_len(len);
                let len = self.i64c(n);
                let bad = self.emit(Op::Cmp(CmpOp::UGe, i, len), Some(IrTy::Bool), e.span)?;
                self.stop_if(bad, "index out of range");
                let sz = self.i64c(size as i64);
                let off = self.emit(Op::Bin(BinOp::Mul, i, sz), Some(IrTy::I64), e.span)?;
                self.emit(Op::PtrAdd(p, off), Some(IrTy::Ptr), e.span)
            }
            TyKind::Array(_, len) => {
                let p = match inside {
                    Some(p) => p,
                    None => match self.expr(base) {
                        Res::Val(p) => p,
                        _ => return None,
                    },
                };
                let i = self.scalar(index)?;
                let n = match len {
                    crate::types::ArrayLen::Known(n) => n as i64,
                    _ => 0,
                };
                let len = self.i64c(n);
                let bad = self.emit(Op::Cmp(CmpOp::UGe, i, len), Some(IrTy::Bool), e.span)?;
                self.stop_if(bad, "index out of range");
                let sz = self.i64c(size as i64);
                let off = self.emit(Op::Bin(BinOp::Mul, i, sz), Some(IrTy::I64), e.span)?;
                self.emit(Op::PtrAdd(p, off), Some(IrTy::Ptr), e.span)
            }
            TyKind::Soa(elem, _) => {
                // The element exists only as a copy gathered from the columns.
                let h = match inside {
                    Some(p) => p,
                    None => match self.expr(base) {
                        Res::Val(p) => p,
                        _ => return None,
                    },
                };
                let i = self.scalar(index)?;
                let tmp = self.slot_for(elem);
                self.soa_gather(h, i, tmp, elem)?;
                Some(tmp)
            }
            TyKind::Map(k, v) => {
                let hdr = match inside {
                    Some(p) => p,
                    None => match self.expr(base) {
                        Res::Val(p) => p,
                        _ => return None,
                    },
                };
                let ks = self.unowned(index, k)?;
                self.call_core_g("rtMapAt", &[k, v], vec![hdr, ks])
            }
            _ => {
                self.unsupported(e.span, "indexing this kind of value");
                None
            }
        }
    }

    // ---- Operators -------------------------------------------------------------------------------------------------

    fn unary(&mut self, e: &'a Expr, op: Punct, operand: &'a Expr) -> Res {
        if let Some(r) = self.user_operator(e, e.span) {
            return r;
        }
        if self
            .ty_of(e)
            .is_some_and(|t| self.wide_of(t).is_some() || self.soft_of(t).is_some())
        {
            return self.rvalue_expr(e);
        }
        let Some(ty) = self.scalar_ty_of(e) else {
            return self.unsupported(e.span, "this operand type");
        };
        match op {
            Punct::Minus => {
                if matches!(operand.kind, ExprKind::Int) {
                    let n = literal_value(self.src_text(operand.span)).unwrap_or(0) as i128;
                    return Res::Val(if ty.is_float() {
                        self.konst(ty, Const::Float(-(n as f64)), e.span)
                    } else {
                        self.konst(ty, Const::Int(-n), e.span)
                    });
                }
                let Some(v) = self.scalar(operand) else {
                    return Res::Never;
                };
                if ty.is_float() {
                    return self.wrap(Op::Neg(v), ty, e.span);
                }
                let zero = self.konst(ty, Const::Int(0), e.span);
                self.wrap(Op::Checked(BinOp::Sub, true, zero, v), ty, e.span)
            }
            Punct::Bang | Punct::Tilde => {
                let Some(v) = self.scalar(operand) else {
                    return Res::Never;
                };
                self.wrap(Op::Not(v), ty, e.span)
            }
            _ => self.unsupported(e.span, "this operator"),
        }
    }

    fn binary(&mut self, e: &'a Expr, op: Punct, lhs: &'a Expr, rhs: &'a Expr) -> Res {
        match op {
            Punct::AndAnd | Punct::OrOr => {
                return self.short_circuit(e, op == Punct::AndAnd, lhs, rhs);
            }
            Punct::EqEq | Punct::NotEq | Punct::Lt | Punct::Gt | Punct::LtEq | Punct::GtEq => {
                return self.compare(e, op, lhs, rhs);
            }
            Punct::QuestionQuestion => return self.rvalue_expr(e),
            Punct::PipeGt => {
                let srcs = vec![super::call::ArgSource::Expr(lhs)];
                return self.call_value_with(e, rhs, srcs, None);
            }
            _ => {}
        }
        if let Some(r) = self.user_operator(e, e.span) {
            return r;
        }
        // Text and other memory results.
        if let Some(t) = self.ty_of(e) {
            if self.is_mem(t) {
                return self.rvalue_expr(e);
            }
        }
        if self
            .ty_of(lhs)
            .is_some_and(|t| matches!(self.kind(t), TyKind::Ptr))
        {
            let Some(a) = self.scalar(lhs) else {
                return Res::Never;
            };
            return self.ptr_arith(e.span, op, a, rhs);
        }
        let Some(ty) = self.scalar_ty_of(e) else {
            return self.unsupported(e.span, "this operand type");
        };
        let signed = self.signed_of(e);
        let Some(a) = self.scalar(lhs) else {
            return Res::Never;
        };
        let b = if matches!(op, Punct::Shl | Punct::Shr) {
            self.shift_count(rhs, ty)
        } else {
            self.scalar(rhs)
        };
        let Some(b) = b else {
            return Res::Never;
        };
        self.arith(e.span, op, ty, signed, a, b)
    }

    /// `p + n`, `p - n` (bytes) and `p - q` (the bytes between). Addresses wrap, as in `ffi.offset`.
    fn ptr_arith(&mut self, span: Span, op: Punct, p: Value, rhs: &'a Expr) -> Res {
        let other_is_ptr = self
            .ty_of(rhs)
            .is_some_and(|t| matches!(self.kind(t), TyKind::Ptr));
        let Some(b) = self.scalar(rhs) else {
            return Res::Never;
        };
        if other_is_ptr {
            let int = IrTy::I64;
            let (Some(a), Some(b)) = (
                self.emit(Op::Cast(CastKind::PtrToInt, p, int), Some(int), span),
                self.emit(Op::Cast(CastKind::PtrToInt, b, int), Some(int), span),
            ) else {
                return Res::Never;
            };
            return self.arith(span, Punct::MinusPercent, int, true, a, b);
        }
        let mut n = b;
        if op == Punct::Minus {
            let zero = self.konst(IrTy::I64, Const::Int(0), span);
            match self.arith(span, Punct::MinusPercent, IrTy::I64, true, zero, n) {
                Res::Val(v) => n = v,
                other => return other,
            }
        }
        self.wrap(Op::PtrAdd(p, n), IrTy::Ptr, span)
    }

    /// Operators on memory types: joining text.
    fn binary_mem(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        if let ExprKind::Binary { op, lhs, rhs } = &e.kind {
            if self.wide_of(t).is_some() && self.operator_target(e).is_none() {
                return self.wide_binary(e, *op, lhs, rhs, dst, t);
            }
            if let (Some(k), true) = (self.soft_of(t), self.operator_target(e).is_none()) {
                return self.soft_binary(e, *op, lhs, rhs, dst, k);
            }
        }
        if let ExprKind::Binary {
            op: Punct::Plus,
            lhs,
            rhs,
        } = &e.kind
        {
            if matches!(self.kind(t), TyKind::String) {
                return self.concat(e, lhs, rhs, dst);
            }
        }
        if let ExprKind::Binary {
            op: Punct::PipeGt,
            lhs,
            rhs,
        } = &e.kind
        {
            let srcs = vec![super::call::ArgSource::Expr(lhs)];
            return self.call_value_with(e, rhs, srcs, Some(dst));
        }
        if let Some(r) = self.user_operator_into(e, dst) {
            return r;
        }
        self.unsupported(e.span, "this operator on this type")
    }

    /// `a op b` on two values of type `ty`.
    pub(crate) fn arith(
        &mut self,
        span: Span,
        op: Punct,
        ty: IrTy,
        signed: bool,
        a: Value,
        b: Value,
    ) -> Res {
        if op == Punct::StarStar {
            // `a ** b` is the library's power function: `pow` on floats, `powInt` on `int`.
            let r = match ty {
                IrTy::F64 => self.call_core("rtPowFloat", vec![a, b]),
                IrTy::Int(64) if signed => self.call_core("powInt", vec![a, b]),
                IrTy::Int(64) => self.call_core("rtPowU64", vec![a, b]),
                // A narrower integer: work in 64 bits, then stop if the result does not fit the type.
                IrTy::Int(bits) => {
                    let (a64, b64) = (
                        self.resize(a, IrTy::I64, signed, span),
                        self.resize(b, IrTy::I64, signed, span),
                    );
                    let Some(r) = self.call_core("powInt", vec![a64, b64]) else {
                        return Res::Never;
                    };
                    let (lo, hi) = if signed {
                        (-(1i64 << (bits - 1)), (1i64 << (bits - 1)) - 1)
                    } else {
                        (0, (1i64 << bits) - 1)
                    };
                    let (lo, hi) = (self.i64c(lo), self.i64c(hi));
                    if let Some(bad) = self.emit(Op::Cmp(CmpOp::Lt, r, lo), Some(IrTy::Bool), span)
                    {
                        self.stop_if(bad, "arithmetic overflow");
                    }
                    if let Some(bad) = self.emit(Op::Cmp(CmpOp::Gt, r, hi), Some(IrTy::Bool), span)
                    {
                        self.stop_if(bad, "arithmetic overflow");
                    }
                    Some(self.resize(r, ty, signed, span))
                }
                _ => return self.unsupported(span, "`**` on this type"),
            };
            return match r {
                Some(v) => Res::Val(v),
                None => Res::Never,
            };
        }
        if ty.is_float() {
            let o = match op {
                Punct::Plus => BinOp::Add,
                Punct::Minus => BinOp::Sub,
                Punct::Star => BinOp::Mul,
                Punct::Slash => BinOp::Div,
                Punct::Percent => BinOp::Rem,
                _ => return self.unsupported(span, "this float operator"),
            };
            return self.wrap(Op::Bin(o, a, b), ty, span);
        }
        if !ty.is_int() {
            return self.unsupported(span, "this operand type");
        }
        let bits = if let IrTy::Int(b) = ty { b as i128 } else { 64 };
        match op {
            Punct::Plus => self.wrap(Op::Checked(BinOp::Add, signed, a, b), ty, span),
            Punct::Minus => self.wrap(Op::Checked(BinOp::Sub, signed, a, b), ty, span),
            Punct::Star => self.wrap(Op::Checked(BinOp::Mul, signed, a, b), ty, span),
            Punct::PlusPercent => self.wrap(Op::Bin(BinOp::Add, a, b), ty, span),
            Punct::MinusPercent => self.wrap(Op::Bin(BinOp::Sub, a, b), ty, span),
            Punct::StarPercent => self.wrap(Op::Bin(BinOp::Mul, a, b), ty, span),
            Punct::Amp => self.wrap(Op::Bin(BinOp::And, a, b), ty, span),
            Punct::Pipe => self.wrap(Op::Bin(BinOp::Or, a, b), ty, span),
            Punct::Caret => self.wrap(Op::Bin(BinOp::Xor, a, b), ty, span),
            Punct::Slash | Punct::Percent => {
                let zero = self.konst(ty, Const::Int(0), span);
                if let Some(z) = self.emit(Op::Cmp(CmpOp::Eq, b, zero), Some(IrTy::Bool), span) {
                    self.stop_if(z, "division by zero");
                }
                if signed {
                    // `MIN / -1` and `MIN % -1` overflow, like every other integer overflow.
                    let neg1 = self.konst(ty, Const::Int(-1), span);
                    let is_neg1 = self.emit(Op::Cmp(CmpOp::Eq, b, neg1), Some(IrTy::Bool), span);
                    if let Some(n) = is_neg1 {
                        let (check, go) = (self.new_block(&[]), self.new_block(&[]));
                        self.branch(n, check, go);
                        self.start(check);
                        let min = self.konst(ty, Const::Int(-(1i128 << (bits - 1))), span);
                        if let Some(m) =
                            self.emit(Op::Cmp(CmpOp::Eq, a, min), Some(IrTy::Bool), span)
                        {
                            let stop = self.stop_block("arithmetic overflow");
                            self.branch(m, stop, go);
                        }
                        self.start(go);
                    }
                }
                let o = match (op, signed) {
                    (Punct::Slash, true) => BinOp::Div,
                    (Punct::Slash, false) => BinOp::UDiv,
                    (_, true) => BinOp::Rem,
                    (_, false) => BinOp::URem,
                };
                self.wrap(Op::Bin(o, a, b), ty, span)
            }
            Punct::Shl | Punct::Shr => {
                // The count may still be wider than the value (`shift_count`): test it before cutting it down.
                let limit = self.konst(self.vty(b), Const::Int(bits), span);
                if let Some(t) = self.emit(Op::Cmp(CmpOp::UGe, b, limit), Some(IrTy::Bool), span) {
                    self.stop_if(t, "shifted by the width or more");
                }
                let b = self.resize(b, ty, false, span);
                let o = match (op, signed) {
                    (Punct::Shl, _) => BinOp::Shl,
                    (_, true) => BinOp::Shr,
                    (_, false) => BinOp::UShr,
                };
                self.wrap(Op::Bin(o, a, b), ty, span)
            }
            _ => self.unsupported(span, "this operator"),
        }
    }

    fn compare(&mut self, e: &'a Expr, op: Punct, lhs: &'a Expr, rhs: &'a Expr) -> Res {
        let Some(lt) = self.ty_of(lhs) else {
            return self.unsupported(e.span, "comparing values of unknown type");
        };
        if self.wide_of(lt).is_some() && self.operator_target(e).is_none() {
            return self.wide_compare(e, op, lhs, rhs, lt);
        }
        if let (Some(k), true) = (self.soft_of(lt), self.operator_target(e).is_none()) {
            return self.soft_compare(e, op, lhs, rhs, k);
        }
        let is_obj =
            matches!(self.kind(lt), TyKind::Adt(d, _) if self.res.def(d).kind == DefKind::Obj);
        if !self.is_scalar(lt) || matches!(self.kind(lt), TyKind::Box(_)) || is_obj {
            return self.compare_mem(e, op, lhs, rhs, lt);
        }
        let signed = self.is_signed(lt);
        let Some(a) = self.scalar(lhs) else {
            return Res::Never;
        };
        let Some(b) = self.scalar(rhs) else {
            return Res::Never;
        };
        let float = self.vty(a).is_float();
        let o = match (op, signed || float) {
            (Punct::EqEq, _) => CmpOp::Eq,
            (Punct::NotEq, _) => CmpOp::Ne,
            (Punct::Lt, true) => CmpOp::Lt,
            (Punct::LtEq, true) => CmpOp::Le,
            (Punct::Gt, true) => CmpOp::Gt,
            (Punct::GtEq, true) => CmpOp::Ge,
            (Punct::Lt, false) => CmpOp::ULt,
            (Punct::LtEq, false) => CmpOp::ULe,
            (Punct::Gt, false) => CmpOp::UGt,
            _ => CmpOp::UGe,
        };
        self.wrap(Op::Cmp(o, a, b), IrTy::Bool, e.span)
    }

    /// The value of a number or character literal, when `e` is one.
    fn literal_int(&self, e: &Expr) -> Option<i128> {
        match &strip_parens(e).kind {
            ExprKind::Int => literal_value(self.src_text(strip_parens(e).span)).map(|n| n as i128),
            ExprKind::Char => Some(self.char_value(strip_parens(e).span) as i128),
            _ => None,
        }
    }

    /// `x >= lo && x <= hi` with literal bounds on one variable: a single test, `(x - lo) <= (hi - lo)` read
    /// as unsigned. It has no side effect and cannot trap, so it is the same answer as the two compares
    /// (a character class such as `c >= 'a' && c <= 'z'` is the typical use).
    fn range_test(&mut self, lhs: &'a Expr, rhs: &'a Expr) -> Option<Res> {
        let (
            ExprKind::Binary {
                op: Punct::GtEq,
                lhs: x1,
                rhs: lo,
            },
            ExprKind::Binary {
                op: Punct::LtEq,
                lhs: x2,
                rhs: hi,
            },
        ) = (&strip_parens(lhs).kind, &strip_parens(rhs).kind)
        else {
            return None;
        };
        let (ExprKind::Name(a), ExprKind::Name(b)) =
            (&strip_parens(x1).kind, &strip_parens(x2).kind)
        else {
            return None;
        };
        let d1 = self.res.use_at(self.f.file, a.span.start)?;
        let d2 = self.res.use_at(self.f.file, b.span.start)?;
        let t = self.ty_of(x1)?;
        if d1 != d2 || !matches!(self.kind(t), TyKind::Int(_) | TyKind::Char) {
            return None;
        }
        let (lo, hi) = (self.literal_int(lo)?, self.literal_int(hi)?);
        if lo > hi || hi - lo > i32::MAX as i128 {
            return None;
        }
        let ty = self.scalar_of(t)?;
        let x = self.scalar(x1)?;
        let span = strip_parens(lhs).span;
        let lo_v = self.konst(ty, Const::Int(lo), span);
        let width = self.konst(ty, Const::Int(hi - lo), span);
        let d = self.emit(Op::Bin(BinOp::Sub, x, lo_v), Some(ty), span)?;
        Some(self.wrap(Op::Cmp(CmpOp::ULe, d, width), IrTy::Bool, span))
    }

    fn short_circuit(&mut self, e: &'a Expr, and: bool, lhs: &'a Expr, rhs: &'a Expr) -> Res {
        let _ = e;
        if and {
            if let Some(r) = self.range_test(lhs, rhs) {
                return r;
            }
        }
        let eval_rhs = self.new_block(&[]);
        let join = self.new_block(&[IrTy::Bool]);
        let a = match self.scalar(lhs) {
            Some(a) => a,
            None => return Res::Never,
        };
        let skip = Target {
            block: join,
            args: vec![a],
        };
        let go = Target {
            block: eval_rhs,
            args: vec![],
        };
        // `a && b`: when `a` is false the result is `a`. `a || b`: when `a` is true the result is `a`.
        if and {
            self.terminate(Term::Branch(a, go, skip));
        } else {
            self.terminate(Term::Branch(a, skip, go));
        }
        self.start(eval_rhs);
        self.push_scope();
        let b = self.scalar(rhs);
        if let Some(b) = b {
            self.pop_scope();
            self.jump(join, vec![b]);
        } else {
            self.f.scopes.pop();
        }
        self.start(join);
        Res::Val(self.f.func.block_params(join)[0])
    }

    // ---- Assignment -----------------------------------------------------------------------------------------------

    fn assign(&mut self, e: &'a Expr, op: Punct, lhs: &'a Expr, rhs: &'a Expr) -> Res {
        if matches!(lhs.kind, ExprKind::Underscore) {
            // `_ = x` throws the value away (and drops it).
            return self.discard(rhs);
        }
        if op != Punct::Eq && self.user_operator(e, e.span).is_some() {
            return Res::Unit;
        }
        let Some(lt) = self.ty_of(lhs) else {
            return self.unsupported(e.span, "assigning to a place of unknown type");
        };
        if op == Punct::Eq && self.is_soa_index(lhs) {
            // `points[i] = value`: the old fields are dropped and the new ones written.
            let ExprKind::Index { base, index } = &strip_parens(lhs).kind else {
                return Res::Never;
            };
            let bt = self.ty_of(base).unwrap_or(lt);
            let TyKind::Soa(elem, _) = self.kind(bt) else {
                return Res::Never;
            };
            let tmp = self.slot_for(elem);
            if let Res::Never = self.into(rhs, tmp, elem) {
                return Res::Never;
            }
            let Res::Val(h) = self.expr(base) else {
                return Res::Never;
            };
            let Some(i) = self.scalar(index) else {
                return Res::Never;
            };
            self.soa_set(h, i, tmp, elem);
            return Res::Unit;
        }
        self.f.last_bit = None;
        let Some(p) = self.place(lhs) else {
            if self.failed() {
                return Res::Never;
            }
            return self.unsupported(e.span, "assigning to this kind of place");
        };
        // A bit field is changed in the temporary that `place` made, then put back.
        match self.f.last_bit.take() {
            Some((tmp, base, bits)) if tmp == p => {
                let done = self.assign_at(e, op, lhs, rhs, lt, p);
                if !matches!(done, Res::Never) {
                    if let Repr::Scalar(s) = self.repr(lt) {
                        let v = self.load_at(p, 0, s);
                        self.write_bits(base, bits, v, lt);
                    }
                }
                done
            }
            _ => self.assign_at(e, op, lhs, rhs, lt, p),
        }
    }

    fn assign_at(
        &mut self,
        e: &'a Expr,
        op: Punct,
        lhs: &'a Expr,
        rhs: &'a Expr,
        lt: Ty,
        p: Value,
    ) -> Res {
        if op == Punct::Eq {
            if let Some(r) = self.append_chain(p, lhs, rhs, lt) {
                return r;
            }
            return self.store_new(p, lt, rhs, lhs);
        }
        if op == Punct::QuestionQuestionEq {
            let Some(info) = self.enum_info(lt) else {
                return self.unsupported(e.span, "`??=` on this type");
            };
            let tag = self.load_at(p, 0, info.tag);
            let zero = self.konst(info.tag, Const::Int(0), e.span);
            let Some(is_none) = self.emit(Op::Cmp(CmpOp::Eq, tag, zero), Some(IrTy::Bool), e.span)
            else {
                return Res::Never;
            };
            let none_b = self.new_block(&[]);
            let join = self.new_block(&[]);
            self.branch(is_none, none_b, join);
            self.start(none_b);
            self.push_scope();
            let r = self.store_new(p, lt, rhs, lhs);
            if matches!(r, Res::Never) {
                self.f.scopes.pop();
            } else {
                self.pop_scope();
                self.jump(join, vec![]);
            }
            self.start(join);
            return Res::Unit;
        }
        // `a op= b`: numbers (and text for `+=`).
        if self.wide_of(lt).is_some() || self.soft_of(lt).is_some() {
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
                Punct::StarPercentEq => Punct::StarPercent,
                _ => return self.unsupported(e.span, "this assignment operator"),
            };
            if self.soft_of(lt).is_some() {
                return self.soft_assign(e, base, p, lt, rhs);
            }
            return self.wide_assign(e, base, p, lt, rhs);
        }
        let Repr::Scalar(ty) = self.repr(lt) else {
            return self.append_assign(e, op, p, lt, rhs);
        };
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
            Punct::StarPercentEq => Punct::StarPercent,
            _ => return self.unsupported(e.span, "this assignment operator"),
        };
        if matches!(self.kind(lt), TyKind::Ptr) {
            let Some(cur) = self.emit(Op::Load(ty, p), Some(ty), e.span) else {
                return Res::Never;
            };
            return match self.ptr_arith(e.span, base, cur, rhs) {
                Res::Val(v) => {
                    self.emit(Op::Store(p, v), None, e.span);
                    Res::Unit
                }
                other => other,
            };
        }
        let signed = self.is_signed(lt);
        let rv = if matches!(base, Punct::Shl | Punct::Shr) {
            self.shift_count(rhs, ty)
        } else {
            self.scalar(rhs)
        };
        let Some(rv) = rv else {
            return Res::Never;
        };
        let Some(cur) = self.emit(Op::Load(ty, p), Some(ty), e.span) else {
            return Res::Never;
        };
        match self.arith(e.span, base, ty, signed, cur, rv) {
            Res::Val(v) => {
                self.emit(Op::Store(p, v), None, e.span);
                Res::Unit
            }
            other => other,
        }
    }

    /// Replaces the value at `p` (of type `t`) by the value of `rhs`, dropping the old one.
    pub(crate) fn store_new(&mut self, p: Value, t: Ty, rhs: &'a Expr, lhs: &'a Expr) -> Res {
        match self.repr(t) {
            Repr::Zst => self.expr(rhs),
            Repr::Scalar(_) if !self.needs_drop(t) => {
                let Some(v) = self.scalar(rhs) else {
                    return Res::Never;
                };
                self.emit(Op::Store(p, v), None, rhs.span);
                Res::Unit
            }
            _ => {
                // Build the new value first (it may read the old one), then drop the old one.
                let tmp = self.slot_for(t);
                if let Res::Never = self.into(rhs, tmp, t) {
                    return Res::Never;
                }
                let flag = self.local_flag(lhs);
                self.emit_drop(p, t, flag);
                self.copy_mem(p, tmp, t);
                if let Some(f) = flag {
                    let one = self.konst(IrTy::Bool, Const::Bool(true), Span::new(0, 0));
                    self.emit(Op::Store(f, one), None, Span::new(0, 0));
                }
                Res::Unit
            }
        }
    }

    /// The ownership flag of a variable, when `e` names one that has it.
    pub(crate) fn local_flag(&mut self, e: &Expr) -> Option<Value> {
        let e = strip_parens(e);
        if let ExprKind::Field { base, name, .. } = &e.kind {
            let base = strip_parens(base);
            let (this, flags) = self.f.init_fields.as_ref()?;
            let is_self = matches!(base.kind, ExprKind::SelfValue)
                && self.res.use_at(self.f.file, base.span.start) == Some(*this);
            return if is_self {
                flags.get(self.src_text(name.span)).copied()
            } else {
                None
            };
        }
        let def = match &e.kind {
            ExprKind::Name(id) => self.res.use_at(self.f.file, id.span.start)?,
            ExprKind::SelfValue => self.res.use_at(self.f.file, e.span.start)?,
            _ => return None,
        };
        match self.f.locals.get(&def).copied() {
            Some(Local::Slot { flag, .. }) => flag,
            _ => None,
        }
    }

    /// Evaluates an expression and drops its value (`_ = x`).
    fn discard(&mut self, rhs: &'a Expr) -> Res {
        let Some(t) = self.ty_of(rhs) else {
            return self.unsupported(rhs.span, "discarding a value of unknown type");
        };
        if self.is_mem(t) || (self.is_scalar(t) && self.needs_drop(t)) {
            let slot = self.slot_for(t);
            if let Res::Never = self.into(rhs, slot, t) {
                return Res::Never;
            }
            self.emit_drop(slot, t, None);
            return Res::Unit;
        }
        self.expr(rhs);
        Res::Unit
    }

    /// Changes an integer to the width of `ty`.
    pub(crate) fn resize(&mut self, v: Value, ty: IrTy, signed: bool, span: Span) -> Value {
        let from = self.vty(v);
        if from == ty {
            return v;
        }
        let (IrTy::Int(a), IrTy::Int(b)) = (from, ty) else {
            return v;
        };
        let kind = if b > a {
            if signed {
                CastKind::SExt
            } else {
                CastKind::ZExt
            }
        } else {
            CastKind::Trunc
        };
        self.emit(Op::Cast(kind, v, ty), Some(ty), span)
            .unwrap_or(v)
    }

    fn incdec(&mut self, e: &'a Expr, op: Punct, operand: &'a Expr) -> Res {
        let Some(t) = self.ty_of(operand) else {
            return self.unsupported(e.span, "`++` on a value of unknown type");
        };
        if self.wide_of(t).is_some() {
            let Some(p) = self.place(operand) else {
                return self.unsupported(e.span, "`++` on this kind of place");
            };
            return self.wide_incdec(e, op, p, t);
        }
        let Some(ty) = self.scalar_of(t) else {
            return self.unsupported(e.span, "`++` on this type");
        };
        let Some(p) = self.place(operand) else {
            return self.unsupported(e.span, "`++` on this kind of place");
        };
        let signed = self.is_signed(t);
        let Some(cur) = self.emit(Op::Load(ty, p), Some(ty), e.span) else {
            return Res::Never;
        };
        let one = self.konst(ty, Const::Int(1), e.span);
        let o = if op == Punct::PlusPlus {
            Punct::Plus
        } else {
            Punct::Minus
        };
        if let Res::Val(v) = self.arith(e.span, o, ty, signed, cur, one) {
            self.emit(Op::Store(p, v), None, e.span);
        }
        Res::Unit
    }

    fn convert(&mut self, e: &'a Expr, value: &'a Expr) -> Res {
        let (Some(from), Some(to)) = (self.ty_of(value), self.ty_of(e)) else {
            return self.unsupported(e.span, "this conversion");
        };
        if self.is_scalar(to) {
            if let Some(r) = self.user_convert(e, value, None) {
                return r;
            }
        }
        if !self.is_scalar(to) {
            return self.rvalue_expr(e);
        }
        if let Some(fk) = self.soft_of(from) {
            let Some(ti) = self.scalar_of(to) else {
                return self.unsupported(e.span, "this conversion");
            };
            if ti.is_float() {
                return self.soft_to_native(e, value, fk, ti);
            }
            return self.unsupported(e.span, "this conversion");
        }
        if self.wide_of(from).is_some() {
            let Some(ti) = self.scalar_of(to) else {
                return self.unsupported(e.span, "this conversion");
            };
            if ti.is_int() {
                return self.wide_to_int(e, value, from, to, ti);
            }
            if ti.is_float() {
                return self.wide_to_float(e, value, from, ti);
            }
            return self.unsupported(e.span, "this conversion");
        }
        let (Some(fi), Some(ti)) = (self.scalar_of(from), self.scalar_of(to)) else {
            return self.unsupported(e.span, "this conversion");
        };
        let signed = self.is_signed(from);
        let Some(v) = self.scalar(value) else {
            return Res::Never;
        };
        if matches!(self.kind(from), TyKind::Int(_)) && ti.is_int() {
            // Only a generic instance can get here with a value that may not fit.
            let to_signed = self.is_signed(to);
            self.check_fits(v, signed, to_signed, ti, e.span);
        }
        if fi == ti {
            return Res::Val(v);
        }
        if let (IrTy::Int(bits), true, false) = (fi, ti.is_float(), signed) {
            return self.unsigned_to_float(v, bits, ti, e.span);
        }
        let kind = match (fi, ti) {
            (IrTy::Int(a), IrTy::Int(b)) if b > a => {
                if signed {
                    CastKind::SExt
                } else {
                    CastKind::ZExt
                }
            }
            (IrTy::Int(_), IrTy::Int(_)) => CastKind::Trunc,
            (IrTy::Int(_), t) if t.is_float() => CastKind::IntToFloat,
            (f, t) if f.is_float() && t.is_float() => CastKind::FloatResize,
            (IrTy::Bool, IrTy::Int(_)) => {
                // false is 0 and true is 1.
                let one = self.konst(ti, Const::Int(1), e.span);
                let zero = self.konst(ti, Const::Int(0), e.span);
                return self.select(v, one, zero, ti, e.span);
            }
            _ => return self.unsupported(e.span, "this conversion"),
        };
        self.wrap(Op::Cast(kind, v, ti), ti, e.span)
    }

    /// The IR only converts signed integers, so an unsigned one is widened first. A 64-bit one with
    /// its top bit set is halved (keeping the low bit, so that it rounds the same way) and doubled.
    fn unsigned_to_float(&mut self, v: Value, bits: u8, to: IrTy, span: Span) -> Res {
        let wide = IrTy::I64;
        let itof = CastKind::IntToFloat;
        if bits < 64 {
            let Some(w) = self.emit(Op::Cast(CastKind::ZExt, v, wide), Some(wide), span) else {
                return Res::Never;
            };
            return self.wrap(Op::Cast(itof, w, to), to, span);
        }
        let zero = self.konst(wide, Const::Int(0), span);
        let one = self.konst(wide, Const::Int(1), span);
        let parts = (|| {
            let high = self.emit(Op::Cmp(CmpOp::Lt, v, zero), Some(IrTy::Bool), span)?;
            let half = self.emit(Op::Bin(BinOp::UShr, v, one), Some(wide), span)?;
            let low = self.emit(Op::Bin(BinOp::And, v, one), Some(wide), span)?;
            let half = self.emit(Op::Bin(BinOp::Or, half, low), Some(wide), span)?;
            let small = self.emit(Op::Cast(itof, v, to), Some(to), span)?;
            let halved = self.emit(Op::Cast(itof, half, to), Some(to), span)?;
            let big = self.emit(Op::Bin(BinOp::Add, halved, halved), Some(to), span)?;
            Some((high, big, small))
        })();
        let Some((high, big, small)) = parts else {
            return Res::Never;
        };
        self.select(high, big, small, to, span)
    }

    /// `cond ? a : b` on two ready values.
    pub(crate) fn select(&mut self, cond: Value, a: Value, b: Value, ty: IrTy, span: Span) -> Res {
        let _ = span;
        let join = self.new_block(&[ty]);
        self.terminate(Term::Branch(
            cond,
            Target {
                block: join,
                args: vec![a],
            },
            Target {
                block: join,
                args: vec![b],
            },
        ));
        self.start(join);
        Res::Val(self.f.func.block_params(join)[0])
    }

    // ---- Blocks and statements -----------------------------------------------------------------------------------------

    /// A block. A memory value is written to `dst`; a scalar is returned.
    pub(crate) fn block(&mut self, b: &'a Block, dst: Option<Value>, want: Ty) -> Res {
        self.push_scope();
        if let Some(handle) = self.f.join_next.take() {
            if let Some(s) = self.f.scopes.last_mut() {
                s.push(ScopeItem::Join(handle));
            }
        }
        // Local functions are visible in the whole block.
        for s in &b.stmts {
            if let StmtKind::Item(it) = &s.kind {
                let f = self.f.file;
                self.index_item(f, it);
            }
        }
        for s in &b.stmts {
            if self.f.cur.is_none() {
                break;
            }
            self.stmt(s);
        }
        let r = match &b.tail {
            Some(t) if self.f.cur.is_some() => match dst {
                Some(d) => self.into(t, d, want),
                None => self.tail_value(t),
            },
            Some(_) => Res::Never,
            None if self.f.cur.is_none() => Res::Never,
            None => Res::Unit,
        };
        // A fresh owning scalar that is the block's value moves out to the enclosing scope.
        self.pop_scope_carrying(&r);
        if self.f.cur.is_none() {
            return Res::Never;
        }
        r
    }

    /// The value of a block's tail with no destination. A tail that names a local owning scalar (a
    /// `box`, say) moves it out, so the local's drop flag is cleared; a plain load would leave the
    /// flag set and the block's scope would free what the caller now holds.
    fn tail_value(&mut self, t: &'a Expr) -> Res {
        let r = self.expr(t);
        if let (Res::Val(v), ExprKind::Name(id)) = (&r, &strip_parens(t).kind) {
            let moved = matches!(
                self.res
                    .use_at(self.f.file, id.span.start)
                    .and_then(|d| self.f.locals.get(&d).copied()),
                Some(Local::Slot { flag: Some(_), .. })
            );
            if let (true, Some(ty)) = (moved, self.ty_of(t)) {
                if self.needs_drop(ty) {
                    self.mark_moved(t);
                    self.fresh_scalar(*v, ty);
                }
            }
        }
        r
    }

    /// The block that is a function body.
    pub(crate) fn block_value(&mut self, b: &'a Block, rp: RetPass, ret: Ty) -> Res {
        match rp {
            RetPass::Sret => {
                let dst = self.f.sret;
                let r = self.block(b, dst, ret);
                if matches!(r, Res::Unit) && !self.block_has_tail(b) {
                    return Res::Unit;
                }
                r
            }
            _ => self.block(b, None, ret),
        }
    }

    fn block_has_tail(&self, b: &Block) -> bool {
        b.tail.is_some()
    }

    pub(crate) fn body_expr(&mut self, e: &'a Expr, rp: RetPass, ret: Ty) -> Res {
        match rp {
            RetPass::Sret => {
                let dst = self.f.sret.unwrap_or(Value(0));
                self.into(e, dst, ret)
            }
            _ => self.expr(e),
        }
    }

    /// Lowers what is not itself the value of the arm around it (a statement, a loop), so that its
    /// temporaries end with it. Handing them to an outer scope would leak all but the last of them
    /// when it runs more than once.
    fn own_temporaries<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> T {
        let hoist = self.f.hoist.take();
        let r = f(self);
        self.f.hoist = hoist;
        r
    }

    fn stmt(&mut self, s: &'a Stmt) {
        self.own_temporaries(|me| me.stmt_kind(s));
    }

    fn stmt_kind(&mut self, s: &'a Stmt) {
        match &s.kind {
            StmtKind::Decl(d) => self.decl(d),
            // `defer` registers with the enclosing block, not with the statement's own temporary
            // scope (which ends at once and would run the deferred code on the spot). So does
            // `guard`: the names its condition binds live on, and so must what they view.
            StmtKind::Expr(e) if matches!(e.kind, ExprKind::Defer(_) | ExprKind::Guard { .. }) => {
                self.expr(e);
            }
            StmtKind::Expr(e) => {
                self.push_scope();
                self.expr(e);
                self.pop_scope();
            }
            StmtKind::Item(_) => {}
        }
    }

    fn decl(&mut self, d: &'a Decl) {
        let Some(init) = &d.init else {
            self.unsupported(d.pattern.span, "a declaration without a value");
            return;
        };
        let Some(it) = self.ty_of(init) else {
            self.unsupported(init.span, "a value of unknown type");
            return;
        };
        // The declared type, when written, decides the type of the variable (`var x: int? = 5`).
        let declared = match &d.pattern.kind {
            PatternKind::Binding { name, .. } => {
                let def = self.res.decls.get(&(self.f.file, name.span.start)).copied();
                def.and_then(|df| self.typed.local_tys.get(&df).copied())
                    .map(|t| self.conc(t))
            }
            _ => None,
        };
        let vt = declared.unwrap_or(it);
        match &d.pattern.kind {
            PatternKind::Wildcard => {
                self.push_scope();
                self.discard(init);
                self.pop_scope();
            }
            PatternKind::Binding { name, .. } => {
                let Some(&def) = self.res.decls.get(&(self.f.file, name.span.start)) else {
                    return;
                };
                // A local `const` can be named in compile-time code (`meta f(k)`): that code is a function of its
                // own, so it evaluates the initializer again where the name is used.
                if d.kind == DeclKind::Const && !self.globals.contains_key(&def) {
                    self.globals.insert(
                        def,
                        GlobalEntry {
                            file: self.f.file,
                            init,
                        },
                    );
                }
                self.bind_decl(def, init, vt, d.kind == DeclKind::Var);
            }
            _ => self.destructure_decl(d, init, it),
        }
    }

    /// `const x = e` / `var x = e` for a single name.
    pub(crate) fn bind_decl(&mut self, def: DefId, init: &'a Expr, vt: Ty, is_var: bool) {
        let scope = self.f.scopes.len().saturating_sub(1);
        self.f.decl_scopes.insert(def, scope);
        if self
            .typed
            .owned_views
            .lock()
            .is_ok_and(|v| v.contains(&def))
        {
            self.bind_own_text(def, init, vt);
            return;
        }
        match self.repr(vt) {
            Repr::Zst => {
                self.push_scope();
                self.expr(init);
                self.pop_scope();
            }
            Repr::Scalar(s) if !is_var && !self.needs_drop(vt) => {
                self.push_scope();
                let v = self.scalar(init);
                self.pop_scope();
                if let Some(v) = v {
                    let _ = s;
                    self.bind_local(def, Local::Val(v));
                }
            }
            _ => {
                let slot = match self.f.sret {
                    Some(sret) if self.f.ret_local == Some(def) => sret,
                    _ => self.slot_for(vt),
                };
                self.push_scope();
                let r = self.into(init, slot, vt);
                self.pop_scope();
                if matches!(r, Res::Never) {
                    return;
                }
                let flag = self.own(slot, vt, true);
                self.move_drop_out(def, slot);
                self.bind_local(
                    def,
                    Local::Slot {
                        ptr: slot,
                        ty: vt,
                        flag,
                    },
                );
            }
        }
    }

    /// A view of `def` outlives its block: its drop goes to the scope of the variable holding the view.
    fn move_drop_out(&mut self, def: DefId, slot: Value) {
        let Some(holder) = self
            .typed
            .kept_alive
            .lock()
            .ok()
            .and_then(|k| k.get(&def).copied())
        else {
            return;
        };
        let Some(&scope) = self.f.decl_scopes.get(&holder) else {
            return;
        };
        let Some(top) = self.f.scopes.last_mut() else {
            return;
        };
        if let Some(i) = top
            .iter()
            .rposition(|x| matches!(x, ScopeItem::Drop { ptr, .. } if *ptr == slot))
        {
            let item = top.remove(i);
            self.f.scopes[scope].insert(0, item);
        }
    }

    /// A `str` with a copy of its own: the text is built into a `string` that is dropped with the scope,
    /// and the name reads its pointer and length.
    fn bind_own_text(&mut self, def: DefId, init: &'a Expr, vt: Ty) {
        let string = self.types.string;
        let slot = self.slot_for(string);
        let zero = self.i64c(0);
        for off in [0, 8, 16] {
            self.store_at(slot, off, zero);
        }
        self.push_scope();
        let shown = self.show_expr(init, slot);
        self.pop_scope();
        if !shown {
            return;
        }
        self.own(slot, string, true);
        self.bind_local(
            def,
            Local::Slot {
                ptr: slot,
                ty: vt,
                flag: None,
            },
        );
    }

    // ---- Control flow -----------------------------------------------------------------------------------------------------

    /// The IR value type of an `if` / `loop` / ... result: `Void` for none or never.
    fn arm_ty(&mut self, t: Ty) -> Repr {
        self.repr(t)
    }

    fn if_expr(
        &mut self,
        e: &'a Expr,
        i: &'a IfExpr,
        unless: bool,
        dst: Option<Value>,
        want: Ty,
    ) -> Res {
        let rt = self.ty_of(e).unwrap_or(self.types.void);
        let repr = self.arm_ty(rt);
        let then_b = self.new_block(&[]);
        let else_b = self.new_block(&[]);
        let outer = self.f.scopes.len().checked_sub(1);
        self.push_scope();
        if unless {
            self.cond_branch(&i.cond, else_b, then_b);
        } else {
            self.cond_branch(&i.cond, then_b, else_b);
        }
        let join_params: Vec<IrTy> = match repr {
            Repr::Scalar(s) => vec![s],
            _ => vec![],
        };
        let join = self.new_block(&join_params);
        let mut reached = false;
        self.start(then_b);
        if let Some(t) = &i.then.tail {
            self.mark_branch(t);
        }
        let r = self.block(
            &i.then,
            if matches!(repr, Repr::Mem(_)) {
                dst
            } else {
                None
            },
            want,
        );
        reached |= self.finish_arm(r, join, repr);
        self.start(else_b);
        let saved_hoist = std::mem::replace(&mut self.f.hoist, outer);
        let r = match &i.else_ {
            Some(el) => self.arm_expr(el, repr, dst, want),
            None => Res::Unit,
        };
        self.f.hoist = saved_hoist;
        reached |= self.finish_arm(r, join, repr);
        // The condition's temporaries end where the arms join.
        if !reached {
            self.f.scopes.pop();
            self.f.cur = None;
            return Res::Never;
        }
        self.start(join);
        let res = match repr {
            Repr::Scalar(_) => Res::Val(self.f.func.block_params(join)[0]),
            _ => Res::Unit,
        };
        self.pop_scope_carrying(&res);
        res
    }

    /// An arm that is an expression (`else` branch, ternary side, `case` body expression).
    pub(crate) fn arm_expr(
        &mut self,
        e: &'a Expr,
        repr: Repr,
        dst: Option<Value>,
        want: Ty,
    ) -> Res {
        self.push_scope();
        self.mark_branch(e);
        let r = match repr {
            Repr::Mem(_) => match dst {
                Some(d) => self.into(e, d, want),
                None => self.expr(e),
            },
            _ => self.expr(e),
        };
        if self.f.cur.is_some() {
            self.pop_scope_carrying(&r);
        } else {
            self.f.scopes.pop();
        }
        r
    }

    /// Jumps to the join block with the arm's value. Gives whether control reaches the join.
    pub(crate) fn finish_arm(&mut self, r: Res, join: BlockId, repr: Repr) -> bool {
        if self.f.cur.is_none() || matches!(r, Res::Never) {
            return false;
        }
        match (r, repr) {
            (Res::Val(v), Repr::Scalar(_)) => {
                self.jump(join, vec![v]);
                true
            }
            (_, Repr::Scalar(_)) => {
                self.unsupported(Span::new(0, 0), "an arm without a value");
                false
            }
            _ => {
                self.jump(join, vec![]);
                true
            }
        }
    }

    fn ternary(
        &mut self,
        e: &'a Expr,
        cond: &'a Expr,
        then: &'a Expr,
        else_: &'a Expr,
        dst: Option<Value>,
        want: Ty,
    ) -> Res {
        let rt = self.ty_of(e).unwrap_or(self.types.void);
        let repr = self.arm_ty(rt);
        let then_b = self.new_block(&[]);
        let else_b = self.new_block(&[]);
        let outer = self.f.scopes.len().checked_sub(1);
        self.push_scope();
        self.cond_branch(cond, then_b, else_b);
        let params: Vec<IrTy> = match repr {
            Repr::Scalar(s) => vec![s],
            _ => vec![],
        };
        let join = self.new_block(&params);
        let mut reached = false;
        let saved_hoist = std::mem::replace(&mut self.f.hoist, outer);
        self.start(then_b);
        let r = self.arm_expr(then, repr, dst, want);
        reached |= self.finish_arm(r, join, repr);
        self.start(else_b);
        let r = self.arm_expr(else_, repr, dst, want);
        reached |= self.finish_arm(r, join, repr);
        self.f.hoist = saved_hoist;
        if !reached {
            self.f.scopes.pop();
            self.f.cur = None;
            return Res::Never;
        }
        self.start(join);
        let res = match repr {
            Repr::Scalar(_) => Res::Val(self.f.func.block_params(join)[0]),
            _ => Res::Unit,
        };
        self.pop_scope_carrying(&res);
        res
    }

    fn while_loop(&mut self, cond: &'a Expr, body: &'a Block) -> Res {
        let label = self.f.pending_label.take();
        let head = self.new_block(&[]);
        let body_b = self.new_block(&[]);
        let no_b = self.new_block(&[]);
        let exit = self.new_block(&[]);
        self.jump(head, vec![]);
        self.start(head);
        let depth = self.f.scopes.len();
        self.push_scope();
        self.cond_branch(cond, body_b, no_b);
        // When the condition fails, what it made is dropped before leaving.
        let saved = self.f.cur;
        self.start(no_b);
        self.exit_scopes(depth);
        self.jump(exit, vec![]);
        self.f.cur = saved;
        self.f.loops.push(LoopCtx {
            label,
            cont: head,
            exit,
            break_ty: None,
            break_dst: None,
            scope_depth: depth,
            break_depth: None,
        });
        self.start(body_b);
        let void = self.types.void;
        let r = self.block(body, None, void);
        if !matches!(r, Res::Never) {
            // The condition's temporaries end with the iteration.
            self.pop_scope_at_end();
            self.jump(head, vec![]);
        } else {
            self.f.scopes.pop();
        }
        self.f.loops.pop();
        self.start(exit);
        Res::Unit
    }

    /// `do { body } while cond`: the body runs once before the first test; `continue` goes to the test.
    fn do_while_loop(&mut self, cond: &'a Expr, body: &'a Block) -> Res {
        let label = self.f.pending_label.take();
        let body_b = self.new_block(&[]);
        let test_b = self.new_block(&[]);
        let yes_b = self.new_block(&[]);
        let no_b = self.new_block(&[]);
        let exit = self.new_block(&[]);
        self.jump(body_b, vec![]);
        self.start(body_b);
        let depth = self.f.scopes.len();
        self.f.loops.push(LoopCtx {
            label,
            cont: test_b,
            exit,
            break_ty: None,
            break_dst: None,
            scope_depth: depth,
            break_depth: None,
        });
        let void = self.types.void;
        let r = self.block(body, None, void);
        self.f.loops.pop();
        if !matches!(r, Res::Never) {
            self.jump(test_b, vec![]);
        }
        self.start(test_b);
        self.push_scope();
        self.cond_branch(cond, yes_b, no_b);
        // Either way, what the condition made is dropped before going on.
        let saved = self.f.cur;
        self.start(yes_b);
        self.exit_scopes(depth);
        self.jump(body_b, vec![]);
        self.start(no_b);
        self.exit_scopes(depth);
        self.jump(exit, vec![]);
        self.f.cur = saved;
        self.f.scopes.pop();
        self.start(exit);
        Res::Unit
    }

    /// Runs the drops of the innermost scope and removes it (when control is still live).
    fn pop_scope_at_end(&mut self) {
        self.pop_scope();
    }

    /// `name: { ... }`: a block that `break name` (or `break name value`) leaves early.
    fn labeled_block(
        &mut self,
        e: &'a Expr,
        name: String,
        b: &'a Block,
        dst: Option<Value>,
    ) -> Res {
        let rt = self.ty_of(e).unwrap_or(self.types.void);
        let want = rt;
        let params: Vec<IrTy> = match self.repr(rt) {
            Repr::Scalar(s) => vec![s],
            Repr::Mem(_) if dst.is_none() => {
                return self.unsupported(e.span, "a labelled block with a value of this type")
            }
            _ => vec![],
        };
        let break_dst = if matches!(self.repr(rt), Repr::Mem(_)) {
            dst
        } else {
            None
        };
        let exit = self.new_block(&params);
        let depth = self.f.scopes.len();
        self.f.loops.push(LoopCtx {
            label: Some(name),
            cont: exit,
            exit,
            break_ty: params.first().copied(),
            break_dst,
            scope_depth: depth,
            break_depth: None,
        });
        let r = self.block(b, break_dst, want);
        self.f.loops.pop();
        match r {
            Res::Never => {}
            Res::Val(v) if !params.is_empty() => self.jump(exit, vec![v]),
            _ if params.is_empty() => self.jump(exit, vec![]),
            _ => {
                return self.unsupported(e.span, "a labelled block without a value");
            }
        }
        let reached = self.f.func.blocks.iter().any(|bl| match &bl.term {
            Some(Term::Jump(t)) => t.block == exit,
            Some(Term::Branch(_, a, c)) => a.block == exit || c.block == exit,
            _ => false,
        });
        if !reached {
            self.f.cur = None;
            return Res::Never;
        }
        self.start(exit);
        match params.first() {
            Some(_) => Res::Val(self.f.func.block_params(exit)[0]),
            None => Res::Unit,
        }
    }

    fn loop_expr(&mut self, e: &'a Expr, body: &'a Block, dst: Option<Value>, want: Ty) -> Res {
        let label = self.f.pending_label.take();
        let rt = self.ty_of(e).unwrap_or(self.types.void);
        let repr = self.repr(rt);
        let params: Vec<IrTy> = match repr {
            Repr::Scalar(s) => vec![s],
            _ => vec![],
        };
        let head = self.new_block(&[]);
        let exit = self.new_block(&params);
        self.jump(head, vec![]);
        self.start(head);
        let break_ty = match repr {
            Repr::Scalar(s) => Some(s),
            _ => None,
        };
        let break_dst = if matches!(repr, Repr::Mem(_)) {
            dst
        } else {
            None
        };
        let _ = want;
        let depth = self.f.scopes.len();
        self.f.loops.push(LoopCtx {
            label,
            cont: head,
            exit,
            break_ty,
            break_dst,
            scope_depth: depth,
            break_depth: None,
        });
        let void = self.types.void;
        let r = self.block(body, None, void);
        if !matches!(r, Res::Never) {
            self.jump(head, vec![]);
        }
        self.f.loops.pop();
        // The exit is reached only through `break`; if nothing broke, the loop never ends.
        let reached = self.f.func.blocks.iter().any(|b| match &b.term {
            Some(Term::Jump(t)) => t.block == exit,
            Some(Term::Branch(_, a, c)) => a.block == exit || c.block == exit,
            _ => false,
        });
        if !reached {
            self.f.cur = None;
            return Res::Never;
        }
        self.start(exit);
        match repr {
            Repr::Scalar(_) => Res::Val(self.f.func.block_params(exit)[0]),
            _ => Res::Unit,
        }
    }

    /// Runs the body of a loop: a block, or code made by the caller (a builder's clauses).
    pub(crate) fn run_body(&mut self, body: &mut LoopBody<'a, '_>, want: Ty) -> Res {
        match body {
            LoopBody::Block(b) => self.block(b, None, want),
            LoopBody::Code(f) => {
                self.push_scope();
                let r = f(self);
                if matches!(r, Res::Never) {
                    self.f.scopes.pop();
                } else {
                    self.pop_scope();
                }
                r
            }
        }
    }

    fn for_loop(&mut self, e: &'a Expr, f: &'a ForExpr) -> Res {
        let label = self.f.pending_label.take();
        let (pats, iter, keys_only): (&'a [Pattern], &'a Expr, bool) = match &f.head {
            ForHead::Of { pats, iter } => (pats, iter, false),
            ForHead::In { pat, iter } => (std::slice::from_ref(pat), iter, true),
            ForHead::C { init, cond, step } => {
                return self.c_for(
                    label,
                    init.as_deref(),
                    cond.as_ref(),
                    step.as_ref(),
                    &f.body,
                )
            }
        };
        if let ExprKind::Range {
            start: Some(start),
            end: Some(end),
            inclusive,
            step,
        } = &iter.kind
        {
            let step = step.as_deref();
            return self.for_range(
                label,
                pats,
                start,
                end,
                *inclusive,
                step,
                &mut LoopBody::Block(&f.body),
                iter.span,
            );
        }
        let _ = e;
        self.for_each(label, pats, iter, &mut LoopBody::Block(&f.body), keys_only)
    }

    /// `for (init; cond; step) { body }`.
    fn c_for(
        &mut self,
        label: Option<String>,
        init: Option<&'a Stmt>,
        cond: Option<&'a Expr>,
        step: Option<&'a Expr>,
        body: &'a Block,
    ) -> Res {
        self.push_scope();
        if let Some(s) = init {
            self.stmt(s);
        }
        let head = self.new_block(&[]);
        let body_b = self.new_block(&[]);
        let no_b = self.new_block(&[]);
        let step_b = self.new_block(&[]);
        let exit = self.new_block(&[]);
        self.jump(head, vec![]);
        self.start(head);
        let depth = self.f.scopes.len();
        self.push_scope();
        match cond {
            Some(c) => self.cond_branch(c, body_b, no_b),
            None => self.jump(body_b, vec![]),
        }
        let saved = self.f.cur;
        self.start(no_b);
        self.exit_scopes(depth);
        self.jump(exit, vec![]);
        self.f.cur = saved;
        self.f.loops.push(LoopCtx {
            label,
            cont: step_b,
            exit,
            break_ty: None,
            break_dst: None,
            scope_depth: depth,
            break_depth: None,
        });
        self.start(body_b);
        let void = self.types.void;
        let r = self.block(body, None, void);
        if !matches!(r, Res::Never) {
            self.pop_scope();
            self.jump(step_b, vec![]);
        } else {
            self.f.scopes.pop();
        }
        self.f.loops.pop();
        self.start(step_b);
        if let Some(st) = step {
            self.push_scope();
            self.expr(st);
            self.pop_scope();
        }
        self.jump(head, vec![]);
        self.start(exit);
        self.pop_scope();
        Res::Unit
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_range(
        &mut self,
        label: Option<String>,
        pats: &'a [Pattern],
        start: &'a Expr,
        end: &'a Expr,
        inclusive: bool,
        step_e: Option<&'a Expr>,
        body: &mut LoopBody<'a, '_>,
        span: Span,
    ) -> Res {
        let [pat] = pats else {
            return self.unsupported(span, "this `for` pattern");
        };
        let var = match &pat.kind {
            PatternKind::Binding { name, mode: None } => {
                self.res.decls.get(&(self.f.file, name.span.start)).copied()
            }
            PatternKind::Wildcard => None,
            _ => return self.unsupported(pat.span, "this `for` pattern"),
        };
        let Some(sty) = self.ty_of(start) else {
            return self.unsupported(span, "a range of unknown type");
        };
        if let Some(r) = self.for_range_mem(
            label.clone(),
            var,
            sty,
            start,
            end,
            inclusive,
            step_e,
            body,
            span,
        ) {
            return r;
        }
        let Some(ty) = self.scalar_of(sty) else {
            return self.unsupported(span, "a range of this type");
        };
        let signed = self.is_signed(sty);
        let Some(a) = self.scalar(start) else {
            return Res::Never;
        };
        let Some(b) = self.scalar(end) else {
            return Res::Never;
        };
        let step_v = match step_e {
            Some(s) => match self.scalar(s) {
                Some(v) => Some(v),
                None => return Res::Never,
            },
            None => None,
        };
        self.for_range_vals(
            label,
            var,
            ty,
            signed,
            a,
            b,
            Incl::Static(inclusive),
            step_v,
            body,
            span,
        )
    }

    /// The loop of `for i of a..b`, once the ends (and the step) are values. `incl` says whether `b` is part of
    /// the range: known when the loop is written, or a flag read from a range stored in a variable.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn for_range_vals(
        &mut self,
        label: Option<String>,
        var: Option<DefId>,
        ty: IrTy,
        signed: bool,
        a: Value,
        b: Value,
        incl: Incl,
        step_v: Option<Value>,
        body: &mut LoopBody<'a, '_>,
        span: Span,
    ) -> Res {
        let inclusive = matches!(incl, Incl::Static(true));
        let head = self.new_block(&[ty]);
        let body_b = self.new_block(&[]);
        let step = self.new_block(&[]);
        let exit = self.new_block(&[]);
        self.jump(head, vec![a]);
        self.start(head);
        let i = self.f.func.block_params(head)[0];
        let cmp = match (inclusive, signed) {
            (false, true) => CmpOp::Lt,
            (false, false) => CmpOp::ULt,
            (true, true) => CmpOp::Le,
            (true, false) => CmpOp::ULe,
        };
        let up = match incl {
            Incl::Static(_) => self.emit(Op::Cmp(cmp, i, b), Some(IrTy::Bool), span),
            Incl::Dynamic(flag) => {
                let (lt, le) = if signed {
                    (CmpOp::Lt, CmpOp::Le)
                } else {
                    (CmpOp::ULt, CmpOp::ULe)
                };
                let x = self.emit(Op::Cmp(lt, i, b), Some(IrTy::Bool), span);
                let y = self.emit(Op::Cmp(le, i, b), Some(IrTy::Bool), span);
                match (x, y) {
                    (Some(x), Some(y)) => match self.select(flag, y, x, IrTy::Bool, span) {
                        Res::Val(v) => Some(v),
                        _ => None,
                    },
                    _ => None,
                }
            }
        };
        let cond = match (step_v, up) {
            (Some(sv), Some(up)) if signed || ty.is_float() => {
                // A step below zero walks down: the loop runs while the value is above the end.
                let zero = if ty.is_float() {
                    self.konst(ty, Const::Float(0.0), span)
                } else {
                    self.konst(ty, Const::Int(0), span)
                };
                let pos = self.emit(Op::Cmp(CmpOp::Gt, sv, zero), Some(IrTy::Bool), span);
                let down = match incl {
                    Incl::Static(inc) => {
                        let down_op = if inc { CmpOp::Ge } else { CmpOp::Gt };
                        self.emit(Op::Cmp(down_op, i, b), Some(IrTy::Bool), span)
                    }
                    Incl::Dynamic(flag) => {
                        let x = self.emit(Op::Cmp(CmpOp::Gt, i, b), Some(IrTy::Bool), span);
                        let y = self.emit(Op::Cmp(CmpOp::Ge, i, b), Some(IrTy::Bool), span);
                        match (x, y) {
                            (Some(x), Some(y)) => match self.select(flag, y, x, IrTy::Bool, span) {
                                Res::Val(v) => Some(v),
                                _ => None,
                            },
                            _ => None,
                        }
                    }
                };
                match (pos, down) {
                    (Some(pos), Some(down)) => match self.select(pos, up, down, IrTy::Bool, span) {
                        Res::Val(v) => Some(v),
                        _ => None,
                    },
                    _ => None,
                }
            }
            _ => up,
        };
        if let Some(c) = cond {
            self.branch(c, body_b, exit);
        }
        self.f.item = Some(super::consume::LoopItem::Val(i));
        if let Some(d) = var {
            self.bind_local(d, Local::Val(i));
        }
        let depth = self.f.scopes.len();
        self.f.loops.push(LoopCtx {
            label,
            cont: step,
            exit,
            break_ty: None,
            break_dst: None,
            scope_depth: depth,
            break_depth: None,
        });
        self.start(body_b);
        let void = self.types.void;
        let r = self.run_body(body, void);
        if !matches!(r, Res::Never) {
            self.jump(step, vec![]);
        }
        self.f.loops.pop();
        self.start(step);
        let next = if let Some(sv) = step_v {
            self.emit(Op::Bin(BinOp::Add, i, sv), Some(ty), span)
        } else if !matches!(incl, Incl::Static(false)) {
            // After the last value, stop without adding (the add could overflow).
            let at_end = self.emit(Op::Cmp(CmpOp::Eq, i, b), Some(IrTy::Bool), span);
            let at_end = match (incl, at_end) {
                (Incl::Dynamic(flag), Some(eq)) => {
                    let no = self.konst(IrTy::Bool, Const::Bool(false), span);
                    match self.select(flag, eq, no, IrTy::Bool, span) {
                        Res::Val(v) => Some(v),
                        _ => None,
                    }
                }
                (_, v) => v,
            };
            let more = self.new_block(&[]);
            if let Some(c) = at_end {
                self.branch(c, exit, more);
            }
            self.start(more);
            let one = self.konst(ty, Const::Int(1), span);
            self.emit(Op::Bin(BinOp::Add, i, one), Some(ty), span)
        } else {
            let one = self.konst(ty, Const::Int(1), span);
            self.emit(Op::Bin(BinOp::Add, i, one), Some(ty), span)
        };
        if let Some(n) = next {
            self.jump(head, vec![n]);
        }
        self.start(exit);
        Res::Unit
    }

    fn find_loop(&self, label: Option<&Ident>) -> Option<usize> {
        match label {
            Some(l) => {
                let name = self.src_text(l.span);
                self.f
                    .loops
                    .iter()
                    .rposition(|c| c.label.as_deref() == Some(name))
            }
            None => self.f.loops.len().checked_sub(1),
        }
    }

    fn break_expr(&mut self, e: &'a Expr, label: Option<&Ident>, value: Option<&'a Expr>) -> Res {
        let Some(i) = self.find_loop(label) else {
            return self.unsupported(e.span, "`break` outside a loop");
        };
        let exit = self.f.loops[i].exit;
        let want = self.f.loops[i].break_ty;
        let bdst = self.f.loops[i].break_dst;
        let depth = self.f.loops[i]
            .break_depth
            .unwrap_or(self.f.loops[i].scope_depth);
        let args = match (value, want, bdst) {
            (Some(v), Some(_), _) => match self.consume_scalar(v) {
                Some(x) => vec![x],
                None => return Res::Never,
            },
            (Some(v), None, Some(d)) => {
                let t = self.ty_of(v).unwrap_or(self.types.void);
                if let Res::Never = self.into(v, d, t) {
                    return Res::Never;
                }
                vec![]
            }
            (None, None, _) => vec![],
            (Some(v), None, None) => {
                self.expr(v);
                vec![]
            }
            _ => return self.unsupported(e.span, "`break` with a mismatched value"),
        };
        self.exit_scopes(depth);
        self.jump(exit, args);
        Res::Never
    }

    fn continue_expr(&mut self, e: &'a Expr, label: Option<&Ident>) -> Res {
        let Some(i) = self.find_loop(label) else {
            return self.unsupported(e.span, "`continue` outside a loop");
        };
        let to = self.f.loops[i].cont;
        let depth = self.f.loops[i].scope_depth;
        self.exit_scopes(depth);
        self.jump(to, vec![]);
        Res::Never
    }

    /// `become f(args)`: a call that ends the function. A call to the function itself with plain number
    /// parameters becomes a jump back to the top; any other is a call followed by `return`.
    fn become_expr(&mut self, e: &'a Expr, call: &'a Expr) -> Res {
        if let (Some(head), ExprKind::Call { callee, args, .. }) = (self.f.tail_head, &call.kind) {
            if let (Some((target, _)), ExprKind::Name(_)) =
                (self.call_target(call.span), &strip_parens(callee).kind)
            {
                if Some(target) == self.f.cur_def {
                    let Some(info) = self.typed.fn_infos.get(&target).cloned() else {
                        return self.unsupported(e.span, "`become` of this call");
                    };
                    let Some(srcs) = self.match_args(&info, target, args, call.span) else {
                        return Res::Never;
                    };
                    let sig_params: Vec<(Pass, Ty, Option<Mode>)> = {
                        let map = self.f.subst.clone();
                        self.sig_of(&info, &map).params
                    };
                    let mut vals = Vec::new();
                    for ((pass, ty, mode), src) in sig_params.iter().zip(srcs) {
                        match self.lower_arg(*pass, *ty, *mode, src, call.span) {
                            Some(v) => vals.push(v),
                            None => return Res::Never,
                        }
                    }
                    self.exit_scopes(0);
                    self.jump(head, vals);
                    return Res::Never;
                }
            }
        }
        self.return_expr(e, Some(call))
    }

    fn return_expr(&mut self, e: &'a Expr, v: Option<&'a Expr>) -> Res {
        if v.is_none() {
            if let Some(r) = self.generator_return() {
                return r;
            }
        }
        let ret = self.f.ret_ty;
        match (v, self.repr(ret)) {
            (Some(x), Repr::Scalar(_)) => {
                let Some(val) = self.consume_scalar(x) else {
                    return Res::Never;
                };
                self.exit_scopes(0);
                self.terminate(Term::Return(Some(val)));
            }
            (Some(x), Repr::Mem(_)) => {
                let dst = self.f.sret.unwrap_or(Value(0));
                if let Res::Never = self.into(x, dst, ret) {
                    return Res::Never;
                }
                self.exit_scopes(0);
                self.terminate(Term::Return(None));
            }
            (None, Repr::Mem(_)) => {
                // `return` in a `void ! E` function: success.
                self.write_ok_void(ret);
                self.exit_scopes(0);
                self.terminate(Term::Return(None));
            }
            (Some(x), Repr::Zst) => {
                self.expr(x);
                self.exit_scopes(0);
                self.terminate(Term::Return(None));
            }
            (None, Repr::Zst) => {
                self.exit_scopes(0);
                self.terminate(Term::Return(None));
            }
            _ => return self.unsupported(e.span, "this `return`"),
        }
        Res::Never
    }
}

pub(crate) fn strip_parens(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Paren(i) => strip_parens(i),
        _ => e,
    }
}

/// Does `e` name a value that stays where it is after being read?
fn is_place(e: &Expr) -> bool {
    match &strip_parens(e).kind {
        ExprKind::Name(_)
        | ExprKind::SelfValue
        | ExprKind::Field { .. }
        | ExprKind::TupleIndex { .. } => true,
        ExprKind::Index { index, .. } => !matches!(index.kind, ExprKind::Range { .. }),
        _ => false,
    }
}
