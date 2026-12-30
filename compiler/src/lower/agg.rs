//! Building aggregates: tuples, structs, enum cases, `option` and `result` values, and the
//! implicit conversions that put a value into a differently shaped destination.

use super::*;
use crate::ir::SharedVar;

impl<'a> Lowerer<'a> {
    // ---- Conversions at a destination --------------------------------------------------------------------------

    /// When the destination type differs from the expression's type: a value into an `option`, a
    /// `string` into a `str` view, an `obj` into its base. `None` means no conversion applies.
    pub(crate) fn coerce_into(
        &mut self,
        e: &'a Expr,
        have: Ty,
        dst: Value,
        want: Ty,
    ) -> Option<Res> {
        let (hk, wk) = (self.kind(have), self.kind(want));
        match (hk, wk) {
            (TyKind::Never, _) => Some(self.expr(e)),
            (_, TyKind::Option(inner)) if !matches!(self.kind(have), TyKind::Option(_)) => {
                let info = self.enum_info(want)?;
                let some = info.variants.get(1)?.first().copied()?;
                let p = self.at(dst, some.off);
                let r = self.into(e, p, inner);
                if matches!(r, Res::Never) {
                    return Some(r);
                }
                let tag = self.konst(info.tag, Const::Int(1), e.span);
                self.store_at(dst, 0, tag);
                Some(Res::Unit)
            }
            (TyKind::String, TyKind::Str) => {
                let Res::Val(h) = self.expr(e) else {
                    return Some(Res::Never);
                };
                // Inside a ternary or `if` arm the temporary owning the text must outlive the arm.
                if let Some(idx) = self.f.hoist {
                    if idx + 1 < self.f.scopes.len() {
                        let last = self.f.scopes.len() - 1;
                        let at = self.f.scopes[last]
                            .iter()
                            .position(|it| matches!(it, ScopeItem::Drop { ptr, .. } if *ptr == h));
                        if let Some(at) = at {
                            let item = self.f.scopes[last].remove(at);
                            self.f.scopes[idx].push(item);
                        }
                    }
                }
                let p = self.load_at(h, 0, IrTy::Ptr);
                let n = self.load_at(h, 8, IrTy::I64);
                self.store_at(dst, 0, p);
                self.store_at(dst, 8, n);
                Some(Res::Unit)
            }
            (TyKind::Adt(a, _), TyKind::Adt(b, _))
                if a != b && self.res.def(a).kind == DefKind::Obj =>
            {
                // An object used as its base: the same address.
                Some(self.into_exact(e, dst, have))
            }
            (TyKind::Array(_, len), TyKind::List(_) | TyKind::Iter(_)) => {
                // A fixed array used as a list: a view of its elements.
                let n = self.array_len(len);
                let (p, _) = self.scrutinee(e)?;
                let nv = self.i64c(n);
                let zero = self.i64c(0);
                self.store_at(dst, 0, p);
                self.store_at(dst, 8, nv);
                self.store_at(dst, 16, zero);
                Some(Res::Unit)
            }
            (_, TyKind::Any(iface)) => self.coerce_to_any(e, have, dst, iface),
            _ => None,
        }
    }

    /// An address `off` bytes into a value (computed now, before the arguments that use it).
    pub(crate) fn at(&mut self, base: Value, off: u32) -> Value {
        self.addr(base, off)
    }

    // ---- Tuples, structs --------------------------------------------------------------------------------------------

    pub(crate) fn tuple_lit(&mut self, e: &'a Expr, es: &'a [Expr], dst: Value, t: Ty) -> Res {
        let fs = self.struct_fields(t);
        if fs.len() != es.len() {
            return self.unsupported(e.span, "a tuple of this shape");
        }
        self.building(|s, held| {
            for (x, f) in es.iter().zip(fs.iter()) {
                let p = s.at(dst, f.off);
                if let Res::Never = s.into(x, p, f.ty) {
                    return Res::Never;
                }
                s.hold(held, p, f.ty);
            }
            Res::Unit
        })
    }

    /// `(a, b; 6)`: the items written again and again, in order, up to the length of the braid.
    pub(crate) fn braid_repeat_lit(
        &mut self,
        e: &'a Expr,
        es: &'a [Expr],
        dst: Value,
        t: Ty,
    ) -> Res {
        let fs = self.struct_fields(t);
        if es.is_empty() {
            return self.unsupported(e.span, "a braid without items");
        }
        // Plain slots whose items make whole cycles repeat byte for byte: write the first round, then double the
        // filled part with block copies, so the code does not grow with the length of the braid.
        let k = es.len();
        let cycle = match self.kind(t) {
            TyKind::AltTuple(ts, _) => ts.len().max(1),
            _ => 1,
        };
        let doubles = k.is_multiple_of(cycle)
            && fs.len() > 2 * k
            && !fs.iter().take(k).any(|f| self.needs_drop(f.ty))
            // The slots must sit at the same places in every round.
            && (k..fs.len()).all(|i| fs[i].off - fs[i - k].off == fs[k].off - fs[0].off);
        // Each item is computed once; later rounds copy the finished slot.
        for (i, f) in fs.iter().enumerate() {
            if doubles && i == k {
                break;
            }
            let p = self.at(dst, f.off);
            if i < es.len() {
                if let Res::Never = self.into(&es[i], p, f.ty) {
                    return Res::Never;
                }
            } else {
                let src = self.at(dst, fs[i - es.len()].off);
                self.clone_into(src, p, f.ty);
            }
        }
        if doubles {
            let mut filled = k;
            while filled < fs.len() {
                let more = filled.min(fs.len() - filled);
                let last = fs[more - 1];
                let bytes = last.off + self.layout(last.ty).size;
                if bytes > 0 {
                    let p = self.at(dst, fs[filled].off);
                    let n = self.i64c(bytes as i64);
                    self.emit(Op::MemCopy(p, dst, n), None, e.span);
                }
                filled += more;
            }
        }
        Res::Unit
    }

    pub(crate) fn struct_lit(
        &mut self,
        e: &'a Expr,
        inits: &'a [StructInit],
        dst: Value,
        t: Ty,
    ) -> Res {
        let TyKind::Adt(d, _) = self.kind(t) else {
            return self.unsupported(e.span, "a struct literal of this type");
        };
        if self.res.def(d).kind == DefKind::Obj {
            return self.unsupported(
                e.span,
                "an object literal on the memory path (internal error)",
            );
        }
        self.fill_struct(e, inits, dst, t)
    }

    /// Writes the fields of a struct value at `dst` (also used for the part of an `obj` after its header).
    pub(crate) fn fill_struct(
        &mut self,
        e: &'a Expr,
        inits: &'a [StructInit],
        dst: Value,
        t: Ty,
    ) -> Res {
        let TyKind::Adt(d, _) = self.kind(t) else {
            return self.unsupported(e.span, "a struct literal of this type");
        };
        let fs = self.struct_fields(t);
        let decls: Vec<DefId> = self
            .typed
            .adts
            .get(&d)
            .map(|a| a.fields.iter().map(|(f, _)| *f).collect())
            .unwrap_or_default();
        // The spread source, evaluated once.
        let mut spread: Option<Value> = None;
        for i in inits {
            if let StructInit::Spread(b) = i {
                match self.expr(b) {
                    Res::Val(p) => spread = Some(p),
                    _ => return Res::Never,
                }
            }
        }
        // A `@union` is given one field: the bytes past it are zeroed, and the other fields are not written.
        let union = self.typed.c_layouts.get(&d).is_some_and(|l| l.union);
        // Bits are written one field at a time, so the padding between them starts as zero.
        if union || fs.iter().any(|f| f.bits.is_some()) {
            self.zero(dst, t);
        }
        self.building(|s, held| {
            for (fd, f) in decls.iter().zip(fs.iter()) {
                let name = s.res.def(*fd).name.clone();
                if union
                    && !inits.iter().any(
                        |i| matches!(i, StructInit::Field(fi) if s.src_text(fi.name.span) == name),
                    )
                {
                    continue;
                }
                // A bit field is made in a temporary and then put in its bits.
                let p = match f.bits {
                    Some(_) => s.slot_for(f.ty),
                    None => s.at(dst, f.off),
                };
                let init = inits.iter().find_map(|i| match i {
                    StructInit::Field(fi) if s.src_text(fi.name.span) == name => Some(fi),
                    _ => None,
                });
                match init {
                    Some(fi) => match &fi.value {
                        Some(v) => {
                            if let Res::Never = s.into(v, p, f.ty) {
                                return Res::Never;
                            }
                        }
                        None => {
                            // `point { x, y }`: the variable of the same name.
                            let Some(def) = s.res.use_at(s.f.file, fi.name.span.start) else {
                                return s.unsupported(fi.name.span, "a field shorthand");
                            };
                            s.move_local_into(def, p, f.ty, fi.name.span);
                        }
                    },
                    None => match spread {
                        Some(base) => {
                            let src = s.field_at(base, f);
                            s.clone_into(src, p, f.ty);
                        }
                        None => {
                            let Some(&(file, dflt)) = s.field_defaults.get(fd) else {
                                return s.unsupported(e.span, "a field without a value");
                            };
                            let saved = s.f.file;
                            s.f.file = file;
                            let r = s.into(dflt, p, f.ty);
                            s.f.file = saved;
                            if let Res::Never = r {
                                return Res::Never;
                            }
                        }
                    },
                }
                s.put_bits(dst, f, p);
                if !union {
                    s.hold(held, p, f.ty);
                }
            }
            Res::Unit
        })
    }

    /// Moves the value made at `p` into the bits of a bit field of the struct at `dst`.
    fn put_bits(&mut self, dst: Value, f: &super::ty::Field, p: Value) {
        let Some(bits) = f.bits else {
            return;
        };
        if let super::ty::Repr::Scalar(s) = self.repr(f.ty) {
            let v = self.load_at(p, 0, s);
            self.write_bits(dst, bits, v, f.ty);
        }
    }

    /// Zeroes the storage of a value of type `t` at `dst`.
    fn zero(&mut self, dst: Value, t: Ty) {
        let size = self.layout(t).size;
        let sp = Span::new(0, 0);
        let mut off = 0;
        for (ty, step) in [(IrTy::I64, 8), (IrTy::I32, 4), (IrTy::I8, 1)] {
            while off + step <= size {
                let zero = self.konst(ty, Const::Int(0), sp);
                self.store_at(dst, off, zero);
                off += step;
            }
        }
    }

    /// Writes the default value of every field that has one.
    /// The storage of a value that a struct's `init` is about to build holds nothing yet: it is zeroed,
    /// so that a field read or changed before it is assigned is empty and not whatever was there.
    /// Dropping an empty value does nothing, except where it would run a user's `deinit`: such a field
    /// gets a flag, so that its first assignment drops nothing (see `FnState::init_fields`).
    pub(crate) fn begin_init(&mut self, dst: Value, t: Ty, this: Option<DefId>) {
        let sp = Span::new(0, 0);
        self.zero(dst, t);
        self.fill_defaults(dst, t);
        let (Some(this), TyKind::Adt(d, _)) = (this, self.kind(t)) else {
            return;
        };
        let fields: Vec<DefId> = self
            .typed
            .adts
            .get(&d)
            .map(|a| a.fields.iter().map(|(f, _)| *f).collect())
            .unwrap_or_default();
        let layouts = self.struct_fields(t);
        let mut flags = HashMap::new();
        for (fd, f) in fields.iter().zip(layouts.iter()) {
            if !self.runs_deinit(f.ty, 0) {
                continue;
            }
            let flag = self.slot_bytes(1, 1);
            let set = self.field_defaults.contains_key(fd);
            let v = self.konst(IrTy::Bool, Const::Bool(set), sp);
            self.emit(Op::Store(flag, v), None, sp);
            flags.insert(self.res.def(*fd).name.clone(), flag);
        }
        self.f.init_fields = Some((this, flags));
    }

    /// Whether dropping a zeroed value of this type calls a `deinit` written by the user.
    fn runs_deinit(&mut self, t: Ty, depth: u32) -> bool {
        if depth > 8 || !self.needs_drop(t) {
            return false;
        }
        match self.kind(t) {
            TyKind::Adt(d, _) if self.res.def(d).kind == DefKind::Obj => false,
            TyKind::Adt(d, _) if self.res.member(d, "deinit").is_some() => true,
            TyKind::Adt(d, _) if self.res.def(d).kind != DefKind::Enum => {
                let fs = self.struct_fields(t);
                fs.into_iter().any(|f| self.runs_deinit(f.ty, depth + 1))
            }
            TyKind::Adt(..) | TyKind::Option(_) | TyKind::Result(..) => {
                let tys: Vec<Ty> = self
                    .enum_info(t)
                    .and_then(|e| e.variants.first().map(|v| v.iter().map(|f| f.ty).collect()))
                    .unwrap_or_default();
                tys.into_iter().any(|x| self.runs_deinit(x, depth + 1))
            }
            TyKind::Tuple(ts) | TyKind::AltTuple(ts, _) => {
                ts.into_iter().any(|x| self.runs_deinit(x, depth + 1))
            }
            TyKind::Array(e, _) => self.runs_deinit(e, depth + 1),
            _ => false,
        }
    }

    pub(crate) fn fill_defaults(&mut self, dst: Value, t: Ty) {
        let TyKind::Adt(d, _) = self.kind(t) else {
            return;
        };
        let fs = self.struct_fields(t);
        let decls: Vec<DefId> = self
            .typed
            .adts
            .get(&d)
            .map(|a| a.fields.iter().map(|(f, _)| *f).collect())
            .unwrap_or_default();
        for (fd, f) in decls.iter().zip(fs.iter()) {
            if let Some(&(file, dflt)) = self.field_defaults.get(fd) {
                let p = match f.bits {
                    Some(_) => self.slot_for(f.ty),
                    None => self.at(dst, f.off),
                };
                let saved = self.f.file;
                self.f.file = file;
                self.into(dflt, p, f.ty);
                self.f.file = saved;
                self.put_bits(dst, f, p);
            }
        }
    }

    /// Moves (or copies) the value of a variable to an address.
    pub(crate) fn move_local_into(&mut self, def: DefId, dst: Value, t: Ty, span: Span) {
        match self.f.locals.get(&def).copied() {
            Some(Local::Slot { ptr, .. }) if self.copies_by_clone(t) => {
                self.clone_into(ptr, dst, t)
            }
            Some(Local::Val(v)) => self.store_scalar_ty(dst, v),
            Some(Local::Slot { ptr, ty, flag }) => match self.repr(ty) {
                Repr::Scalar(s) => {
                    if let Some(v) = self.emit(Op::Load(s, ptr), Some(s), span) {
                        self.store_scalar_ty(dst, v);
                    }
                    if let Some(f) = flag {
                        self.clear_flag(f);
                    }
                }
                Repr::Mem(_) => {
                    self.copy_mem(dst, ptr, t);
                    if let Some(f) = flag {
                        self.clear_flag(f);
                    }
                }
                Repr::Zst => {}
            },
            None => {
                self.unsupported(span, "a variable here");
            }
        }
    }

    /// A deep copy of the value at `src` into `dst` (a plain copy of bytes when nothing is owned).
    pub(crate) fn clone_into(&mut self, src: Value, dst: Value, t: Ty) {
        match self.repr(t) {
            Repr::Zst => {}
            Repr::Scalar(s) => {
                if self.needs_drop(t) {
                    if let Some(g) = self.glue_fn(GlueKind::Clone, t) {
                        self.emit(Op::Call(g, vec![src, dst]), None, Span::new(0, 0));
                        return;
                    }
                }
                let v = self.load_at(src, 0, s);
                self.store_scalar_ty(dst, v);
            }
            Repr::Mem(_) => {
                if self.needs_drop(t) {
                    if let Some(g) = self.glue_fn(GlueKind::Clone, t) {
                        self.emit(Op::Call(g, vec![src, dst]), None, Span::new(0, 0));
                        return;
                    }
                }
                self.copy_mem(dst, src, t);
            }
        }
    }

    // ---- Enums, options, results -------------------------------------------------------------------------------------

    /// Runs `f` with an address for the result: `dst`, or a new temporary owned by the scope.
    pub(crate) fn with_dst(
        &mut self,
        dst: Option<Value>,
        t: Ty,
        f: impl FnOnce(&mut Self, Value) -> Res,
    ) -> Res {
        match dst {
            Some(d) => f(self, d),
            None => {
                let slot = self.slot_for(t);
                let r = f(self, slot);
                if matches!(r, Res::Never) {
                    return r;
                }
                self.own(slot, t, false);
                Res::Val(slot)
            }
        }
    }

    pub(crate) fn none_lit(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        let Some(info) = self.enum_info(t) else {
            return self.unsupported(e.span, "`none` here");
        };
        let tag = self.konst(info.tag, Const::Int(0), e.span);
        self.store_at(dst, 0, tag);
        Res::Unit
    }

    /// A case without payload used as a value: `empty`, `.empty`, `shape.empty`.
    pub(crate) fn variant_value(&mut self, e: &'a Expr, dst: Value, t: Ty) -> Res {
        let variant = match &e.kind {
            ExprKind::Name(id) => self.res.use_at(self.f.file, id.span.start),
            ExprKind::Field { name, .. } => self.res.use_at(self.f.file, name.span.start),
            ExprKind::DotName(name) => {
                let TyKind::Adt(d, _) = self.kind(t) else {
                    return self.unsupported(e.span, "a case of this type");
                };
                self.res.member(d, self.src_text(name.span))
            }
            _ => None,
        };
        // A module-level `const` of a type kept in memory (a soft float): its value is built where
        // it is used, the way a scalar one is in `global_value`.
        if let Some(c) = variant.filter(|v| self.res.def(*v).kind == DefKind::Const) {
            if let Some(g) = self.globals.get(&c) {
                let (file, init) = (g.file, g.init);
                let lit = matches!(init.kind, ExprKind::Float).then_some((
                    file,
                    init.span.start,
                    init.span.end,
                    t,
                ));
                let saved = std::mem::replace(&mut self.f.file, file);
                let outer = std::mem::replace(&mut self.lit_override, lit);
                let r = self.into(init, dst, t);
                self.lit_override = outer;
                self.f.file = saved;
                return r;
            }
        }
        let Some(v) = variant.filter(|v| self.res.def(*v).kind == DefKind::Variant) else {
            return self.unsupported(e.span, "this name as a value");
        };
        let Some(owner) = self.res.def(v).parent else {
            return Res::Never;
        };
        let (Some(info), Some(idx)) = (self.enum_info(t), self.variant_index(owner, v)) else {
            return self.unsupported(e.span, "an enum case");
        };
        let tag = self.konst(info.tag, Const::Int(idx as i128), e.span);
        self.store_at(dst, 0, tag);
        Res::Unit
    }

    pub(crate) fn enum_ctor(
        &mut self,
        e: &'a Expr,
        t: Ty,
        owner: DefId,
        variant: DefId,
        args: &'a [Arg],
        dst: Value,
    ) -> Res {
        let (Some(info), Some(idx)) = (self.enum_info(t), self.variant_index(owner, variant))
        else {
            return self.unsupported(e.span, "an enum case");
        };
        let labels: Vec<Option<String>> = self
            .typed
            .adts
            .get(&owner)
            .and_then(|a| a.variants.get(idx))
            .map(|(_, fs)| fs.iter().map(|(l, _)| l.clone()).collect())
            .unwrap_or_default();
        let fields = info.variants[idx].clone();
        if self.fill_payload(e, args, &labels, &fields, dst).is_none() {
            return Res::Never;
        }
        let tag = self.konst(info.tag, Const::Int(idx as i128), e.span);
        self.store_at(dst, 0, tag);
        Res::Unit
    }

    /// Evaluates the arguments of a case into its payload fields.
    #[allow(clippy::explicit_counter_loop)]
    fn fill_payload(
        &mut self,
        e: &'a Expr,
        args: &'a [Arg],
        labels: &[Option<String>],
        fields: &[Field],
        dst: Value,
    ) -> Option<()> {
        if args.len() != fields.len() {
            self.unsupported(e.span, "a case with a different number of values");
            return None;
        }
        let mut next = 0usize;
        let mut held = Vec::new();
        let mut whole = Some(());
        for a in args {
            let idx = match &a.label {
                Some(l) => {
                    let name = self.src_text(l.span);
                    labels
                        .iter()
                        .position(|x| x.as_deref() == Some(name))
                        .unwrap_or(next)
                }
                None => next,
            };
            next += 1;
            let f = fields.get(idx)?;
            let p = self.at(dst, f.off);
            if let Res::Never = self.into(&a.value, p, f.ty) {
                whole = None;
                break;
            }
            self.hold(&mut held, p, f.ty);
        }
        self.release(&held);
        whole
    }

    pub(crate) fn enum_ctor_by_name(
        &mut self,
        e: &'a Expr,
        t: Ty,
        name: &str,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Res {
        // The case belongs to the enum the context expects (possibly inside an `option`).
        let et = match self.kind(t) {
            TyKind::Option(inner) => inner,
            _ => t,
        };
        let TyKind::Adt(d, _) = self.kind(et) else {
            return self.unsupported(e.span, "a case of this type");
        };
        let Some(v) = self.res.member(d, name) else {
            return self.unsupported(e.span, "an unknown case");
        };
        self.with_dst(dst, et, |s, dst| s.enum_ctor(e, et, d, v, args, dst))
    }

    pub(crate) fn result_ctor(
        &mut self,
        e: &'a Expr,
        is_err: bool,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Res {
        let Some(t) = self.ty_of(e) else {
            return self.unsupported(e.span, "`ok` / `err` of unknown type");
        };
        let Some(info) = self.enum_info(t) else {
            return self.unsupported(e.span, "`ok` / `err` here");
        };
        let idx = usize::from(is_err);
        let fields = info.variants[idx].clone();
        let tag_ty = info.tag;
        self.with_dst(dst, t, |s, dst| {
            if let (Some(f), Some(a)) = (fields.first(), args.first()) {
                let p = s.at(dst, f.off);
                if let Res::Never = s.into(&a.value, p, f.ty) {
                    return Res::Never;
                }
            } else if let Some(a) = args.first() {
                s.expr(&a.value);
            }
            let tag = s.konst(tag_ty, Const::Int(idx as i128), e.span);
            s.store_at(dst, 0, tag);
            Res::Unit
        })
    }

    // ---- Names that are not variables ------------------------------------------------------------------------------------

    pub(crate) fn global_value(&mut self, e: &'a Expr, def: DefId) -> Res {
        match self.res.def(def).kind {
            DefKind::Variant => self.rvalue_expr(e),
            DefKind::Var | DefKind::Const if self.is_global_var(def) && self.stored_once(def) => {
                let Some(p) = self.global_place(def, e.span) else {
                    return Res::Never;
                };
                let Some(t) = self.ty_of(e) else {
                    return self.unsupported(e.span, "a global of unknown type");
                };
                match self.repr(t) {
                    Repr::Scalar(s) => match self.emit(Op::Load(s, p), Some(s), e.span) {
                        Some(v) => Res::Val(v),
                        None => Res::Never,
                    },
                    Repr::Mem(_) => Res::Val(p),
                    Repr::Zst => Res::Unit,
                }
            }
            DefKind::Const | DefKind::Var | DefKind::Local => {
                let Some(g) = self.globals.get(&def) else {
                    return self.unsupported(e.span, "a name that is not a variable");
                };
                let (file, init) = (g.file, g.init);
                // The initializer is evaluated where the constant is used.
                let saved = self.f.file;
                // A literal constant takes the type of the place that uses it.
                let lit = match (&init.kind, self.ty_of(e)) {
                    (ExprKind::Float, Some(t)) => Some((file, init.span.start, init.span.end, t)),
                    _ => None,
                };
                self.f.file = file;
                let outer = std::mem::replace(&mut self.lit_override, lit);
                let r = self.expr(init);
                self.lit_override = outer;
                self.f.file = saved;
                r
            }
            DefKind::Fn => match self.ty_of(e) {
                Some(t) if matches!(self.kind(t), TyKind::CFn(..)) => self.c_fn_address(e, def),
                _ => self.fn_as_value(e, def),
            },
            // A `meta N: int` parameter: the number this instance was made for.
            DefKind::GenericParam => {
                let t = self.f.subst.get(&def).copied();
                match t.map(|t| self.kind(t)) {
                    Some(TyKind::Const(k)) => Res::Val(self.i64c(k as i64)),
                    _ => self.unsupported(e.span, "a value parameter that has no value here"),
                }
            }
            _ => self.unsupported(e.span, "a name that is not a variable"),
        }
    }

    /// A module-level `var`, Pelago's own or C's.
    pub(crate) fn is_global_var(&self, def: DefId) -> bool {
        self.globals.contains_key(&def) || self.foreign_vars.contains_key(&def)
    }

    /// Whether a module-level name is one stored value: every `var`, and a `const` that holds a lock,
    /// an atomic or the like, which every use must share (other constants are evaluated where used).
    pub(crate) fn stored_once(&mut self, def: DefId) -> bool {
        match self.res.def(def).kind {
            DefKind::Var => true,
            DefKind::Const => {
                let Some(init) = self.globals.get(&def).map(|g| (g.file, g.init)) else {
                    return false;
                };
                let saved = self.f.file;
                self.f.file = init.0;
                let t = self.ty_of(init.1);
                self.f.file = saved;
                t.is_some_and(|t| self.typed.holds_sync(self.res, self.program, t))
            }
            _ => false,
        }
    }

    /// The address of a module-level `var`, initialized the first time it is reached.
    pub(crate) fn global_place(&mut self, def: DefId, at: Span) -> Option<Value> {
        if self.foreign_vars.contains_key(&def) {
            return self.foreign_var_place(def, at);
        }
        let g = self.globals.get(&def)?;
        let (file, init) = (g.file, g.init);
        let saved = self.f.file;
        self.f.file = file;
        let t = self.ty_of(init);
        // Several threads can reach a module value for the first time together: one makes it and the
        // others wait. The `core` library's own are what the scheduler is made of, so they cannot wait
        // through it; they are set by constants before any thread starts.
        let package = self.program.module(file).package;
        let claimed = self.program.package(package).name != "core";
        let result = (|| {
            let t = t?;
            let size = self.layout(t).size as usize;
            let idx = match self.global_data.get(&def) {
                Some(i) => *i,
                None => {
                    // A claimed value's state is a whole word, for the atomic operations on it.
                    let bytes = if claimed {
                        size.next_multiple_of(8) + 8
                    } else {
                        size + 1
                    };
                    let i = self.module.add_zeroed_data(bytes);
                    self.global_data.insert(def, i);
                    if self.res.def(def).kind == DefKind::Var {
                        self.module.shared_vars.push(SharedVar {
                            data: i,
                            name: self.res.def(def).name.clone(),
                            package: self.program.package(package).name.clone(),
                        });
                    }
                    i
                }
            };
            let sp = init.span;
            let p = self.emit(Op::DataAddr(idx), Some(IrTy::Ptr), sp)?;
            if claimed && self.res.def(def).kind == DefKind::Var {
                self.mark_dyn(crate::ir::DynCall::ModuleVar);
            }
            let go = self.new_block(&[]);
            let join = self.new_block(&[]);
            let state = claimed.then(|| self.addr(p, size.next_multiple_of(8) as u32));
            if let Some(state) = state {
                // x86 keeps the order of loads, so a made value can be seen with a plain one. Other
                // processors ask through the atomic operation each time.
                if self.program.target.arch == "x86_64" {
                    let now = self.load_at(state, 0, IrTy::Int(64));
                    let made = self.konst(IrTy::Int(64), Const::Int(2), sp);
                    let seen = self.emit(Op::Cmp(CmpOp::Eq, now, made), Some(IrTy::Bool), sp)?;
                    let ask = self.new_block(&[]);
                    self.branch(seen, join, ask);
                    self.start(ask);
                }
                let mine = self.call_core("rtGlobalClaim", vec![state])?;
                self.branch(mine, go, join);
                self.start(go);
            } else {
                let flag = self.addr(p, size as u32);
                let set = self.load_at(flag, 0, IrTy::Bool);
                self.branch(set, join, go);
                self.start(go);
                let one = self.konst(IrTy::Bool, Const::Bool(true), sp);
                self.emit(Op::Store(flag, one), None, sp);
            }
            self.push_scope();
            let r = self.into(init, p, t);
            if matches!(r, Res::Never) {
                self.f.scopes.pop();
            } else {
                self.pop_scope();
                if let Some(state) = state {
                    self.call_core("rtGlobalReady", vec![state]);
                }
                self.jump(join, vec![]);
            }
            self.start(join);
            Some(p)
        })();
        self.f.file = saved;
        result
    }

    pub(crate) fn global_or_variant(&mut self, e: &'a Expr) -> Res {
        let ExprKind::Field { name, .. } = &e.kind else {
            return self.unsupported(e.span, "a path");
        };
        match self.res.use_at(self.f.file, name.span.start) {
            Some(def) => self.global_value(e, def),
            None => self.unsupported(e.span, "a path"),
        }
    }
}
