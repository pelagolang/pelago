//! Operators written by the program (`impl add for vec`), the pipe operator and conversions.

use super::call::ArgSource;
use super::memnum::MemNum;
use super::*;

impl<'a> Lowerer<'a> {
    /// `a + b`, `-a` or `a += b` on a user type: a call to the operator's method, when the checker
    /// recorded one for this expression.
    pub(crate) fn user_operator(&mut self, e: &'a Expr, _span: Span) -> Option<Res> {
        let (def, map) = self.operator_target(e)?;
        match &e.kind {
            ExprKind::Binary { lhs, rhs, .. } => {
                let Some(srcs) = self.operator_args(lhs, rhs) else {
                    return Some(Res::Never);
                };
                Some(self.call_with(e, def, &map, srcs, None))
            }
            ExprKind::Unary { operand, .. } => {
                let srcs = vec![ArgSource::Expr(operand)];
                Some(self.call_with(e, def, &map, srcs, None))
            }
            ExprKind::Assign { lhs, rhs, .. } => {
                let lt = self.ty_of(lhs)?;
                let p = self.place(lhs)?;
                let tmp = self.slot_for(lt);
                let srcs = vec![ArgSource::Expr(lhs), ArgSource::Expr(rhs)];
                match self.call_with(e, def, &map, srcs, Some(tmp)) {
                    Res::Never => Some(Res::Never),
                    Res::Val(v) => {
                        // A result that is a plain scalar.
                        let flag = self.local_flag(lhs);
                        self.emit_drop(p, lt, flag);
                        self.emit(Op::Store(p, v), None, e.span);
                        if let Some(f) = flag {
                            let one = self.konst(IrTy::Bool, Const::Bool(true), e.span);
                            self.emit(Op::Store(f, one), None, e.span);
                        }
                        Some(Res::Unit)
                    }
                    _ => {
                        let flag = self.local_flag(lhs);
                        self.emit_drop(p, lt, flag);
                        self.copy_mem(p, tmp, lt);
                        if let Some(f) = flag {
                            let one = self.konst(IrTy::Bool, Const::Bool(true), e.span);
                            self.emit(Op::Store(f, one), None, e.span);
                        }
                        Some(Res::Unit)
                    }
                }
            }
            _ => None,
        }
    }

    /// The method an operator calls, if it calls one. The checker resolves `a * b` on a bounded `T`
    /// through the bound; where this instance's `T` is a number there is no method, and the plain
    /// operator does the work. Where several `impl`s give the operator, `rhs` picks one.
    pub(crate) fn operator_target(&mut self, e: &'a Expr) -> Option<(DefId, HashMap<DefId, Ty>)> {
        let (def, map) = self.call_target(e.span)?;
        let rhs = match &e.kind {
            ExprKind::Binary { rhs, .. } | ExprKind::Assign { rhs, .. } => Some(rhs),
            _ => None,
        };
        let parent = self.res.def(def).parent;
        if let Some(parent) = parent.filter(|p| self.res.def(*p).kind == DefKind::Interface) {
            if let Some(&t) = map.get(&parent) {
                let t = self.conc(t);
                let other = rhs.and_then(|r| self.ty_of(r)).map(|r| self.conc(r));
                if matches!(self.kind(t), TyKind::Int(_) | TyKind::Float(_))
                    && other.is_none_or(|r| r == t)
                {
                    return None;
                }
                if let Some(r) = other {
                    let name = self.res.def(def).name.clone();
                    if let Some(found) = self.find_operator_impl(parent, t, r, &name) {
                        return Some(found);
                    }
                }
            }
        }
        Some((def, map))
    }

    /// The method of the `impl iface` for `self_ty` that takes `rhs` on the right.
    fn find_operator_impl(
        &mut self,
        iface: DefId,
        self_ty: Ty,
        rhs: Ty,
        name: &str,
    ) -> Option<(DefId, HashMap<DefId, Ty>)> {
        let impls = self.typed.impls.clone();
        for im in impls.iter().filter(|im| im.iface == Some(iface)) {
            let Some(&m) = im.methods.get(name) else {
                continue;
            };
            let mut map = HashMap::new();
            let want = im.iface_args.first().copied().unwrap_or(im.self_ty);
            if self.match_ty(im.self_ty, self_ty, &mut map) && self.match_ty(want, rhs, &mut map) {
                return Some((m, map));
            }
        }
        None
    }

    /// The receiver and the argument of a binary operator's method.
    fn operator_args(&mut self, lhs: &'a Expr, rhs: &'a Expr) -> Option<Vec<ArgSource<'a>>> {
        // A number on the left of lanes: the lanes are the receiver. The number is still worked out first.
        let (l, r) = (self.ty_of(lhs)?, self.ty_of(rhs)?);
        let (l, r) = (self.conc(l), self.conc(r));
        if matches!(self.kind(l), TyKind::Int(_) | TyKind::Float(_)) && self.through_lanes(r) != r {
            let x = self.scalar(lhs)?;
            return Some(vec![ArgSource::Expr(rhs), ArgSource::Val(x)]);
        }
        Some(vec![ArgSource::Expr(lhs), ArgSource::Expr(rhs)])
    }

    pub(crate) fn user_operator_into(&mut self, e: &'a Expr, dst: Value) -> Option<Res> {
        let (def, map) = self.operator_target(e)?;
        match &e.kind {
            ExprKind::Binary { lhs, rhs, .. } => {
                let Some(srcs) = self.operator_args(lhs, rhs) else {
                    return Some(Res::Never);
                };
                Some(self.call_with(e, def, &map, srcs, Some(dst)))
            }
            ExprKind::Unary { operand, .. } => {
                let srcs = vec![ArgSource::Expr(operand)];
                Some(self.call_with(e, def, &map, srcs, Some(dst)))
            }
            _ => None,
        }
    }

    // ---- Conversions: `x to T` ----------------------------------------------------------------------------

    /// A conversion the program wrote with `converts`: a call to its method.
    pub(crate) fn user_convert(
        &mut self,
        e: &'a Expr,
        value: &'a Expr,
        dst: Option<Value>,
    ) -> Option<Res> {
        let (def, map) = self.call_target(e.span)?;
        let srcs = vec![ArgSource::Expr(value)];
        Some(self.call_with(e, def, &map, srcs, dst))
    }

    /// A conversion whose result lives in memory (`to string`, `to str`, upcasts).
    pub(crate) fn convert_mem(
        &mut self,
        e: &'a Expr,
        v: &'a Expr,
        checked: bool,
        dst: Value,
        t: Ty,
    ) -> Res {
        if let Some(r) = self.user_convert(e, v, Some(dst)) {
            return r;
        }
        if checked {
            return self.downcast(e, v, dst, t);
        }
        let Some(from) = self.ty_of(v) else {
            return self.unsupported(e.span, "this conversion");
        };
        if let Some(k) = self.soft_of(t) {
            return self.soft_convert(e, v, from, dst, k);
        }
        if self.wide_of(t).is_some() && !matches!(self.kind(from), TyKind::String) {
            return self.wide_convert(e, v, from, t, dst);
        }
        match (self.kind(from), self.kind(t)) {
            (TyKind::String, TyKind::String) => self.into(v, dst, t),
            (_, TyKind::String) => {
                let z = self.i64c(0);
                let np = self
                    .emit(
                        Op::Cast(CastKind::IntToPtr, z, IrTy::Ptr),
                        Some(IrTy::Ptr),
                        e.span,
                    )
                    .unwrap_or(dst);
                self.store_at(dst, 0, np);
                let z1 = self.i64c(0);
                self.store_at(dst, 8, z1);
                let z2 = self.i64c(0);
                self.store_at(dst, 16, z2);
                if self.show_expr(v, dst) {
                    Res::Unit
                } else {
                    Res::Never
                }
            }
            (TyKind::String, TyKind::Str) => {
                let Res::Val(p) = self.expr(v) else {
                    return Res::Never;
                };
                let d = self.load_at(p, 0, IrTy::Ptr);
                let n = self.load_at(p, 8, IrTy::I64);
                self.store_at(dst, 0, d);
                self.store_at(dst, 8, n);
                Res::Unit
            }
            _ => self.into(v, dst, t),
        }
    }

    // ---- `?.` ---------------------------------------------------------------------------------------------

    /// Tests an optional base; on `none` writes `none` to `dst` and jumps to `done`. Gives the address
    /// of the payload when the base is there. The caller continues in the `some` block.
    fn opt_base(
        &mut self,
        base: &'a Expr,
        dst: Value,
        t: Ty,
        done: BlockId,
    ) -> Option<(Value, Ty)> {
        let sp = base.span;
        let (p, bt) = self.scrutinee(base)?;
        let TyKind::Option(inner) = self.kind(bt) else {
            self.unsupported(sp, "`?.` on a value that is not an option");
            return None;
        };
        let binfo = self.enum_info(bt)?;
        let tinfo = self.enum_info(t)?;
        let tag = self.load_at(p, 0, binfo.tag);
        let zero = self.konst(binfo.tag, Const::Int(0), sp);
        let is_none = self.emit(Op::Cmp(CmpOp::Eq, tag, zero), Some(IrTy::Bool), sp)?;
        let none_b = self.new_block(&[]);
        let some_b = self.new_block(&[]);
        self.branch(is_none, none_b, some_b);
        self.start(none_b);
        let z = self.konst(tinfo.tag, Const::Int(0), sp);
        self.store_at(dst, 0, z);
        self.jump(done, vec![]);
        self.start(some_b);
        let off = binfo.variants.get(1)?.first()?.off;
        Some((self.addr(p, off), inner))
    }

    /// `a?.b`: the field of the value inside `a`, or `none`.
    pub(crate) fn opt_field(
        &mut self,
        e: &'a Expr,
        base: &'a Expr,
        name: &Ident,
        dst: Value,
        t: Ty,
    ) -> Res {
        let sp = e.span;
        let done = self.new_block(&[]);
        let Some((q, inner)) = self.opt_base(base, dst, t, done) else {
            return Res::Never;
        };
        let TyKind::Adt(d, _) = self.kind(inner) else {
            return self.unsupported(sp, "`?.` on this type");
        };
        let fname = self.src_text(name.span).to_string();
        let Some(idx) = self.typed.adts.get(&d).and_then(|a| {
            a.fields
                .iter()
                .position(|(fd, _)| self.res.def(*fd).name == fname)
        }) else {
            return self.unsupported(name.span, "an unknown field");
        };
        let fs = self.struct_fields(inner);
        let Some(f) = fs.get(idx).copied() else {
            return Res::Never;
        };
        let obj = self.res.def(d).kind == DefKind::Obj;
        let fbase = if obj {
            let o = self.load_at(q, 0, IrTy::Ptr);
            self.addr(o, super::obj::OBJ_HEADER)
        } else {
            q
        };
        let faddr = self.addr(fbase, f.off);
        self.some_from(faddr, f.ty, dst, t);
        self.jump(done, vec![]);
        self.start(done);
        Res::Unit
    }

    /// Writes `some(copy of the value at src)` to `dst` (or the value itself when it is already an option).
    fn some_from(&mut self, src: Value, ft: Ty, dst: Value, t: Ty) {
        let sp = Span::new(0, 0);
        if matches!(self.kind(ft), TyKind::Option(_)) {
            self.clone_into(src, dst, ft);
            return;
        }
        if let Some(info) = self.enum_info(t) {
            if let Some(pf) = info.variants.get(1).and_then(|v| v.first()) {
                let p = self.addr(dst, pf.off);
                self.clone_into(src, p, ft);
            }
            let one = self.konst(info.tag, Const::Int(1), sp);
            self.store_at(dst, 0, one);
        }
    }

    /// `a?.method(args)`: calls the method on the value inside `a`, or gives `none`.
    pub(crate) fn opt_call(
        &mut self,
        e: &'a Expr,
        base: &'a Expr,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Res {
        let sp = e.span;
        let Some(t) = self.ty_of(e) else {
            return self.unsupported(sp, "`?.` call of unknown type");
        };
        let Some((def, map)) = self.call_target(sp) else {
            return self.unsupported(sp, "a `?.` call the checker did not record");
        };
        let d = match dst {
            Some(d) => d,
            None => self.slot_for(t),
        };
        let done = self.new_block(&[]);
        let Some((q, _inner)) = self.opt_base(base, d, t, done) else {
            return Res::Never;
        };
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            return self.unsupported(sp, "a function without a signature");
        };
        let ret = self.conc_with(info.ret, &map);
        let mut srcs = vec![ArgSource::Addr(q)];
        match self.match_args(&info, def, args, sp) {
            Some(mut v) => srcs.append(&mut v),
            None => return Res::Never,
        }
        let Some(tinfo) = self.enum_info(t) else {
            return Res::Never;
        };
        let wrapped = !matches!(self.kind(ret), TyKind::Option(_));
        let payload = tinfo.variants.get(1).and_then(|v| v.first()).copied();
        let target = if wrapped {
            payload.map(|pf| self.addr(d, pf.off))
        } else {
            Some(d)
        };
        match self.repr(ret) {
            Repr::Mem(_) => {
                if let Res::Never = self.call_with(e, def, &map, srcs, target) {
                    return Res::Never;
                }
            }
            Repr::Scalar(_) => match self.call_with(e, def, &map, srcs, None) {
                Res::Val(v) => {
                    if let Some(p) = target {
                        self.emit(Op::Store(p, v), None, sp);
                    }
                }
                _ => return Res::Never,
            },
            Repr::Zst => {
                if let Res::Never = self.call_with(e, def, &map, srcs, None) {
                    return Res::Never;
                }
            }
        }
        if wrapped {
            let one = self.konst(tinfo.tag, Const::Int(1), sp);
            self.store_at(d, 0, one);
        }
        self.jump(done, vec![]);
        self.start(done);
        match dst {
            Some(_) => Res::Unit,
            None => {
                self.own(d, t, false);
                Res::Val(d)
            }
        }
    }

    // ---- Ranges as values --------------------------------------------------------------------------------

    /// A range kept in a value: the two ends, whether the end counts, and whether each end is
    /// there (`2..` has no end, `..3` has no start; a missing end is stored as zero).
    pub(crate) fn range_value(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        let ExprKind::Range {
            start,
            end,
            inclusive,
            step,
        } = &e.kind
        else {
            return self.unsupported(e.span, "this range");
        };
        let fs = self.struct_fields(t);
        if fs.len() != 6 {
            return self.unsupported(e.span, "a range of this type");
        }
        for (side, f) in [(start, &fs[0]), (end, &fs[1])] {
            let p = self.at(dst, f.off);
            match side {
                Some(x) => {
                    if let Res::Never = self.into(x, p, f.ty) {
                        return Res::Never;
                    }
                }
                None => {
                    let zero = match self.scalar_of(f.ty) {
                        Some(s) if s.is_float() => self.konst(s, Const::Float(0.0), e.span),
                        Some(s) => self.konst(s, Const::Int(0), e.span),
                        None => return self.unsupported(e.span, "an open range of this type"),
                    };
                    self.store_at(dst, f.off, zero);
                }
            }
        }
        let flags = [*inclusive, start.is_some(), end.is_some()];
        for (f, v) in fs[2..5].iter().zip(flags) {
            let flag = self.konst(IrTy::Bool, Const::Bool(v), e.span);
            self.store_at(dst, f.off, flag);
        }
        // The step is kept as an `int`; a range of another kind of number has the step 1.
        if let (Some(s), Some(MemNum::Soft(_))) = (step, self.mem_num(fs[0].ty)) {
            let _ = s;
            return self.unsupported(
                e.span,
                "a `step` on a range of this type kept in a variable",
            );
        }
        if let (Some(s), Some(MemNum::Wide(n, signed))) = (step, self.mem_num(fs[0].ty)) {
            let Some(p) = self.wide_operand(s, fs[0].ty) else {
                return Res::Never;
            };
            let v = self.wide_to_i64(p, n, signed);
            self.store_at(dst, fs[5].off, v);
            return Res::Unit;
        }
        let int_step = match (step, self.scalar_of(fs[0].ty)) {
            (Some(s), Some(ty)) if ty.is_int() => {
                let signed = self.signed_of(s);
                match self.scalar(s) {
                    Some(v) => Some(self.resize(v, IrTy::I64, signed, e.span)),
                    None => return Res::Never,
                }
            }
            _ => None,
        };
        let step_v = int_step.unwrap_or_else(|| self.i64c(1));
        self.store_at(dst, fs[5].off, step_v);
        Res::Unit
    }
}
