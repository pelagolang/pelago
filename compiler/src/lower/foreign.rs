//! Calls to foreign functions (`ext "C" fn`): the arguments are scalars, the call is one `Op::CallForeign`
//! naming an entry of the module's foreign table. The system's loader finds the function when the program
//! starts; nothing here knows how (that is the backend's part).

use super::*;
use crate::ir::ForeignFn;

impl<'a> Lowerer<'a> {
    pub(crate) fn is_foreign(&self, def: DefId) -> bool {
        self.fns
            .get(&def)
            .is_some_and(|f| f.mods.is_ext && f.mods.ext_abi.is_some())
    }

    /// The first text argument of the attribute `name` on the function, without its quotes.
    fn attr_text(&self, def: DefId, name: &str) -> Option<String> {
        let entry = self.fns.get(&def)?;
        let src = &self.program.module(entry.file).src;
        let a = entry.attrs.iter().find(|a| {
            let n = &a.name;
            &src[n.span.start as usize..n.span.end as usize] == name
        })?;
        let e = a.args.first()?;
        let t = &src[e.span.start as usize..e.span.end as usize];
        Some(t.trim_matches('"').to_string())
    }

    /// The type a value has in the registers of a call: narrow integers and `bool` travel as 32-bit values,
    /// extended by the caller (Apple's convention requires it, clang-built callees assume it, and on the other
    /// systems it is harmless). This is not C's default argument promotion, which only variadic arguments get.
    fn wire(t: IrTy) -> IrTy {
        match t {
            IrTy::Bool => IrTy::I32,
            IrTy::Int(b) if b < 32 => IrTy::I32,
            t => t,
        }
    }

    /// Widens a narrow integer or a `bool` to 32 bits, keeping its sign when it has one.
    fn widen(&mut self, v: Value, signed: bool, span: Span) -> Option<Value> {
        match self.vty(v) {
            IrTy::Bool => {
                let one = self.emit(Op::Const(IrTy::I32, Const::Int(1)), Some(IrTy::I32), span)?;
                let zero = self.emit(Op::Const(IrTy::I32, Const::Int(0)), Some(IrTy::I32), span)?;
                self.emit(Op::Select(v, one, zero), Some(IrTy::I32), span)
            }
            IrTy::Int(b) if b < 32 => {
                let k = if signed {
                    CastKind::SExt
                } else {
                    CastKind::ZExt
                };
                self.emit(Op::Cast(k, v, IrTy::I32), Some(IrTy::I32), span)
            }
            _ => Some(v),
        }
    }

    pub(crate) fn foreign_call(&mut self, e: &'a Expr, def: DefId, args: &'a [Arg]) -> Res {
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            return self.unsupported(e.span, "a function without a signature");
        };
        let variadic = info
            .params
            .last()
            .is_some_and(|p| p.variadic && p.name == "...");
        let fixed = info.params.len() - usize::from(variadic);
        if args.len() < fixed || (!variadic && args.len() != fixed) {
            return self.unsupported(e.span, "a foreign call with the wrong number of arguments");
        }
        if args.iter().any(|a| a.label.is_some() || a.spread) {
            return self.unsupported(e.span, "a foreign call with labelled or spread arguments");
        }
        let mut params = Vec::new();
        for p in &info.params[..fixed] {
            match self.scalar_of(p.ty) {
                // An `inout` parameter is a C pointer to a copy of the value (see below).
                Some(_) if p.mode == Some(Mode::Inout) => params.push(IrTy::Ptr),
                Some(t) => params.push(Self::wire(t)),
                None => {
                    return self.unsupported(e.span, "a foreign parameter that is not a scalar")
                }
            }
        }
        let own_ret = match self.kind(info.ret) {
            TyKind::Void | TyKind::Never => IrTy::Void,
            _ => match self.scalar_of(info.ret) {
                Some(t) => t,
                None => return self.unsupported(e.span, "a foreign result that is not a scalar"),
            },
        };
        // Numbers narrower than 32 bits cross the boundary as extended 32-bit values (see `wire`), so the
        // backends only meet 32- and 64-bit integers, floats and addresses; the declared width is restored
        // on the result below.
        let ret = Self::wire(own_ret);
        let mut vals = Vec::new();
        // `inout` arguments: the value is copied to a fresh slot whose address C gets, and copied back after
        // the call. Exclusive access means nothing else can see the place meanwhile, so C may keep no
        // pointer into it that outlives the call; the copy also fixes the width C writes.
        let mut copy_back: Vec<(Value, Value, IrTy)> = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if i < fixed && info.params[i].mode == Some(Mode::Inout) {
                let t = self.scalar_of(info.params[i].ty).unwrap_or(IrTy::Ptr);
                let Some(place) = self.place(&a.value) else {
                    if !self.failed() {
                        self.unsupported(a.value.span, "an `inout` argument that is not a place");
                    }
                    return Res::Never;
                };
                let tmp = self.slot_for(info.params[i].ty);
                let v = self.load_at(place, 0, t);
                self.store_at(tmp, 0, v);
                copy_back.push((place, tmp, t));
                vals.push(tmp);
                continue;
            }
            if i >= fixed {
                // Past the declared parameters the argument's own type decides what C receives.
                let ok = self
                    .ty_of(&a.value)
                    .and_then(|t| self.scalar_of(t))
                    .is_some_and(|t| t != IrTy::Void && t != IrTy::V2I64);
                if !ok {
                    return self.unsupported(
                        a.value.span,
                        "a C variadic argument that is not a number or an address",
                    );
                }
            }
            let Some(v) = self.scalar(&a.value) else {
                return Res::Never;
            };
            let signed = self.ty_of(&a.value).is_some_and(|t| self.is_signed(t));
            let promoted = if i < fixed {
                self.widen(v, signed, e.span)
            } else {
                // A C variadic's extra arguments get the default promotions: `float` becomes `double`.
                match self.vty(v) {
                    IrTy::F32 => self.emit(
                        Op::Cast(CastKind::FloatResize, v, IrTy::F64),
                        Some(IrTy::F64),
                        e.span,
                    ),
                    _ => self.widen(v, signed, e.span),
                }
            };
            let Some(v) = promoted else {
                return Res::Never;
            };
            vals.push(v);
        }
        let symbol = self
            .attr_text(def, "symbol")
            .unwrap_or_else(|| self.res.def(def).name.clone());
        let id = self.module.add_foreign(ForeignFn {
            lib: self.attr_text(def, "link"),
            symbol,
            params,
            ret,
            variadic,
        });
        let result = self.emit(
            Op::CallForeign(id, vals),
            (ret != IrTy::Void).then_some(ret),
            e.span,
        );
        if matches!(self.kind(info.ret), TyKind::Never) {
            self.terminate(Term::Unreachable);
            return Res::Never;
        }
        for (place, tmp, t) in copy_back {
            let v = self.load_at(tmp, 0, t);
            self.store_at(place, 0, v);
        }
        // A result narrower than 32 bits comes back in the low bits of a register: cut it to its own width.
        let result = match (result, own_ret) {
            (Some(v), IrTy::Bool) => {
                let low = self.emit(
                    Op::Cast(CastKind::Trunc, v, IrTy::I8),
                    Some(IrTy::I8),
                    e.span,
                );
                let zero = self.emit(Op::Const(IrTy::I8, Const::Int(0)), Some(IrTy::I8), e.span);
                match (low, zero) {
                    (Some(l), Some(z)) => {
                        self.emit(Op::Cmp(CmpOp::Ne, l, z), Some(IrTy::Bool), e.span)
                    }
                    _ => None,
                }
            }
            (Some(v), IrTy::Int(b)) if b < 32 => self.emit(
                Op::Cast(CastKind::Trunc, v, IrTy::Int(b)),
                Some(IrTy::Int(b)),
                e.span,
            ),
            (r, _) => r,
        };
        match result {
            Some(v) => Res::Val(v),
            None if ret == IrTy::Void => Res::Unit,
            None => Res::Never,
        }
    }
}
