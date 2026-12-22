//! Calls to foreign functions (`ext "C" fn`): the call is one `Op::CallForeign` naming an entry of the module's
//! foreign table, with every piece of every argument as a scalar operand and the place (`abi`) it travels in.
//! The system's loader finds the function when the program starts; nothing here knows how.

use super::*;
use crate::ir::{AbiLoc, Export, ForeignFn};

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

    /// How C sees a `@c struct`: its size and every scalar in it, arrays and inner structs spread out.
    fn struct_desc(&mut self, t: Ty) -> abi::StructDesc {
        let size = self.layout(t).size;
        let mut leaves = Vec::new();
        self.leaves(t, 0, &mut leaves);
        abi::StructDesc { size, leaves }
    }

    fn leaves(&mut self, t: Ty, off: u32, out: &mut Vec<(u32, IrTy)>) {
        if let Some(s) = self.scalar_of(t) {
            out.push((off, s));
        } else if let TyKind::Array(elem, len) = self.kind(t) {
            let size = self.layout(elem).size;
            for i in 0..self.array_len(len).max(0) as u32 {
                self.leaves(elem, off + i * size, out);
            }
        } else {
            for f in self.struct_fields(t) {
                self.leaves(f.ty, off + f.off, out);
            }
        }
    }

    /// A struct crosses the boundary as whole 8-byte words, so it is copied into a slot that has them.
    fn word_slot(&mut self, size: u32) -> Value {
        self.slot_bytes(super::ty::align_up(size.max(1), 8), 8)
    }

    fn copy_value(&mut self, to: Value, from: Value, t: Ty) {
        match self.scalar_of(t) {
            Some(s) => {
                let v = self.load_at(from, 0, s);
                self.store_at(to, 0, v);
            }
            None => self.copy_mem(to, from, t),
        }
    }

    fn part_of_struct(&mut self, copy: Value, part: abi::Part, span: Span) -> Option<Value> {
        match part {
            abi::Part::Value | abi::Part::Addr => Some(copy),
            abi::Part::Load(off, t) => {
                let v = self.load_at(copy, off, t);
                self.widen(v, false, span)
            }
        }
    }

    /// The address C calls for the named function `arg`, a parameter of the function type `ft`: a function
    /// that takes what C passes, calls the Pelago one and gives its result back the way C reads it.
    fn callback(&mut self, arg: &'a Expr, ft: Ty) -> Option<Value> {
        let named = match &arg.kind {
            ExprKind::Name(id) => self.res.use_at(self.f.file, id.span.start),
            _ => None,
        };
        let entry = named.and_then(|d| self.fns.get(&d).map(|f| (d, f.mods.is_async)));
        let (Some((def, false)), Some(sig)) = (entry, self.fn_value_sig(ft)) else {
            self.unsupported(
                arg.span,
                "a callback that is not the name of a top-level function",
            );
            return None;
        };
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            self.unsupported(arg.span, "a function without a signature");
            return None;
        };
        if !info.generics.is_empty() || info.has_self {
            self.unsupported(arg.span, "a generic function or a method as a callback");
            return None;
        }
        let Some(target) = self.request_fn(def, &HashMap::new()) else {
            self.unsupported(arg.span, "this function as a callback");
            return None;
        };
        let own: Vec<IrTy> = sig.ir_params[1..].to_vec();
        let ret_signed = self.is_signed(sig.ret);
        let name = self.unique_name(format!(
            "{} as callback",
            self.module.funcs[target.0 as usize].name
        ));
        let id = self.c_wrapper(target, &own, sig.ir_ret, ret_signed, &name)?;
        self.emit(Op::FuncAddr(id), Some(IrTy::Ptr), arg.span)
    }

    /// A function that C can call (`c_callback`) and that calls `target`: narrow values are cleaned up on
    /// the way in and extended on the way out.
    fn c_wrapper(
        &mut self,
        target: FuncId,
        own: &[IrTy],
        ir_ret: IrTy,
        ret_signed: bool,
        name: &str,
    ) -> Option<FuncId> {
        let wire: Vec<IrTy> = own.iter().map(|t| Self::wire(*t)).collect();
        let ret_wire = Self::wire(ir_ret);
        let mut func = Func::new(name, &wire, ret_wire);
        func.c_callback = true;
        let entry = func.entry();
        let params = func.block_params(entry).to_vec();
        let mut args = Vec::new();
        for (v, t) in params.into_iter().zip(own) {
            // C passes a narrow value in the low bits and may leave the rest dirty.
            let v = match *t {
                IrTy::Bool => {
                    let low = func.emit(
                        entry,
                        Op::Cast(CastKind::Trunc, v, IrTy::Int(8)),
                        Some(IrTy::Int(8)),
                    )?;
                    let zero = func.emit(
                        entry,
                        Op::Const(IrTy::Int(8), Const::Int(0)),
                        Some(IrTy::Int(8)),
                    )?;
                    func.emit(entry, Op::Cmp(CmpOp::Ne, low, zero), Some(IrTy::Bool))?
                }
                IrTy::Int(b) if b < 32 => func.emit(
                    entry,
                    Op::Cast(CastKind::Trunc, v, IrTy::Int(b)),
                    Some(IrTy::Int(b)),
                )?,
                _ => v,
            };
            args.push(v);
        }
        let result = func.emit(
            entry,
            Op::Call(target, args),
            (ir_ret != IrTy::Void).then_some(ir_ret),
        );
        let result = match (result, ir_ret) {
            (Some(v), IrTy::Bool) => {
                let one = func.emit(entry, Op::Const(IrTy::I32, Const::Int(1)), Some(IrTy::I32))?;
                let zero =
                    func.emit(entry, Op::Const(IrTy::I32, Const::Int(0)), Some(IrTy::I32))?;
                func.emit(entry, Op::Select(v, one, zero), Some(IrTy::I32))
            }
            (Some(v), IrTy::Int(b)) if b < 32 => {
                let k = if ret_signed {
                    CastKind::SExt
                } else {
                    CastKind::ZExt
                };
                func.emit(entry, Op::Cast(k, v, IrTy::I32), Some(IrTy::I32))
            }
            (r, _) => r,
        };
        func.terminate(entry, Term::Return(result));
        Some(self.module.add(func))
    }

    /// The `@export` functions: each gets a C-callable wrapper, listed in the module for the builder of a
    /// shared library.
    pub(crate) fn exports(&mut self) {
        let mut found: Vec<DefId> = self
            .fns
            .keys()
            .copied()
            .filter(|d| self.has_attr(*d, "export"))
            .collect();
        found.sort();
        for def in found {
            let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
                continue;
            };
            let at = self.fns[&def].decl.name.span;
            if !info.generics.is_empty() || info.has_self {
                self.unsupported(at, "exporting a generic function or a method");
                continue;
            }
            let symbol = self
                .attr_text(def, "export")
                .unwrap_or_else(|| self.res.def(def).name.clone());
            let ret = self.conc(info.ret);
            let ret_c = match self.kind(ret) {
                TyKind::Void => Some((IrTy::Void, "void")),
                _ => self.c_type(ret),
            };
            let params: Vec<_> = info
                .params
                .iter()
                .map(|p| {
                    let t = self.conc(p.ty);
                    (p.name.clone(), self.c_type(t), p.mode)
                })
                .collect();
            let Some((ir_ret, ret_name)) = ret_c else {
                self.unsupported(
                    at,
                    "an exported result that is not a number, a `bool` or a `ptr`",
                );
                continue;
            };
            if params.len() > 4 || params.iter().any(|p| p.1.is_none() || p.2.is_some()) {
                self.unsupported(
                    at,
                    "an exported function takes at most four numbers, `bool`s or `ptr`s, without `inout` or `sink`",
                );
                continue;
            }
            let ret_signed = self.is_signed(ret);
            let Some(target) = self.request_fn(def, &HashMap::new()) else {
                self.unsupported(at, "exporting this function");
                continue;
            };
            let own: Vec<IrTy> = params.iter().filter_map(|p| p.1.map(|c| c.0)).collect();
            let name = self.unique_name(format!("{symbol} as export"));
            let Some(id) = self.c_wrapper(target, &own, ir_ret, ret_signed, &name) else {
                continue;
            };
            if self.module.exports.iter().any(|e| e.symbol == symbol) {
                self.unsupported(at, "two functions exported under one name");
                continue;
            }
            let args: Vec<String> = params
                .iter()
                .filter_map(|p| p.1.map(|c| format!("{} {}", c.1, p.0)))
                .collect();
            let args = if args.is_empty() {
                "void".to_string()
            } else {
                args.join(", ")
            };
            self.module.exports.push(Export {
                declaration: format!("{ret_name} {symbol}({args});"),
                func: self.module.funcs[id.0 as usize].name.clone(),
                symbol,
            });
        }
    }

    /// The IR type and the C name of a type an exported function may take or give.
    fn c_type(&mut self, t: Ty) -> Option<(IrTy, &'static str)> {
        let ir = self.scalar_of(t)?;
        let signed = self.is_signed(t);
        let name = match (ir, signed) {
            (IrTy::Bool, _) => "bool",
            (IrTy::Int(8), true) => "int8_t",
            (IrTy::Int(8), false) => "uint8_t",
            (IrTy::Int(16), true) => "int16_t",
            (IrTy::Int(16), false) => "uint16_t",
            (IrTy::Int(32), true) => "int32_t",
            (IrTy::Int(32), false) => "uint32_t",
            (IrTy::I64, true) => "int64_t",
            (IrTy::I64, false) => "uint64_t",
            (IrTy::F32, _) => "float",
            (IrTy::F64, _) => "double",
            (IrTy::Ptr, _) => "void *",
            _ => return None,
        };
        Some((ir, name))
    }

    /// Whether the declaration carries the attribute `name` (`@indirect` takes no argument).
    fn has_attr(&self, def: DefId, name: &str) -> bool {
        self.fns.get(&def).is_some_and(|entry| {
            let src = &self.program.module(entry.file).src;
            entry
                .attrs
                .iter()
                .any(|a| &src[a.name.span.start as usize..a.name.span.end as usize] == name)
        })
    }

    pub(crate) fn foreign_call(
        &mut self,
        e: &'a Expr,
        def: DefId,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Res {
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
        // The result: nothing, a scalar, or a `@c struct`.
        let ret_ty = self.conc(info.ret);
        let ret_struct = (self.is_mem(ret_ty)).then(|| self.struct_desc(ret_ty));
        let own_ret = match self.kind(ret_ty) {
            TyKind::Void | TyKind::Never => IrTy::Void,
            _ if ret_struct.is_some() => IrTy::Void,
            _ => match self.scalar_of(ret_ty) {
                Some(t) => t,
                None => return self.unsupported(e.span, "a foreign result that C cannot give"),
            },
        };
        // Numbers narrower than 32 bits cross the boundary as extended 32-bit values (see `wire`), so the
        // backends only meet 32- and 64-bit integers, floats and addresses; the declared width is restored
        // on the result below.
        let ret = Self::wire(own_ret);

        // The arguments, in the order they are written: a value, or the address of a copy of a struct.
        let mut kinds = Vec::new();
        let mut vals = Vec::new();
        // `inout` arguments: the value is copied to a fresh slot whose address C gets, and copied back after
        // the call. Exclusive access means nothing else can see the place meanwhile, so C may keep no
        // pointer into it that outlives the call; the copy also fixes the width C writes.
        let mut copy_back: Vec<(Value, Value, Ty)> = Vec::new();
        // `@indirect`: the first argument is the address to call; C does not see it.
        let indirect = self.has_attr(def, "indirect");
        let mut target = None;
        let address = abi::ArgKind::Scalar {
            ty: IrTy::Ptr,
            bytes: 8,
        };
        for (i, a) in args.iter().enumerate() {
            if indirect && i == 0 {
                let Some(v) = self.scalar(&a.value) else {
                    return Res::Never;
                };
                target = Some(v);
                continue;
            }
            if i < fixed && info.params[i].mode == Some(Mode::Inout) {
                let t = self.conc(info.params[i].ty);
                let Some(place) = self.place(&a.value) else {
                    if !self.failed() {
                        self.unsupported(a.value.span, "an `inout` argument that is not a place");
                    }
                    return Res::Never;
                };
                let tmp = self.slot_for(t);
                self.copy_value(tmp, place, t);
                copy_back.push((place, tmp, t));
                kinds.push(address.clone());
                vals.push(tmp);
                continue;
            }
            if i < fixed && matches!(self.kind(info.params[i].ty), TyKind::Fn(..)) {
                let t = self.conc(info.params[i].ty);
                let Some(code) = self.callback(&a.value, t) else {
                    return Res::Never;
                };
                kinds.push(address.clone());
                vals.push(code);
                continue;
            }
            let t = if i < fixed {
                Some(self.conc(info.params[i].ty))
            } else {
                self.ty_of(&a.value)
            };
            let Some(t) = t else {
                return self.unsupported(a.value.span, "an argument of unknown type");
            };
            if i < fixed && self.is_mem(t) {
                let desc = self.struct_desc(t);
                let copy = self.word_slot(desc.size);
                if let Res::Never = self.into(&a.value, copy, t) {
                    return Res::Never;
                }
                kinds.push(abi::ArgKind::Struct(desc));
                vals.push(copy);
                continue;
            }
            // Past the declared parameters the argument's own type decides what C receives.
            if i >= fixed
                && !self
                    .scalar_of(t)
                    .is_some_and(|t| t != IrTy::Void && t != IrTy::V2I64)
            {
                return self.unsupported(
                    a.value.span,
                    "a C variadic argument that is not a number or an address",
                );
            }
            let Some(v) = self.scalar(&a.value) else {
                return Res::Never;
            };
            let signed = self.ty_of(&a.value).is_some_and(|t| self.is_signed(t));
            let bytes = self.vty(v).size().max(1);
            let promoted = match self.vty(v) {
                // A C variadic's extra arguments get the default promotions: `float` becomes `double`.
                IrTy::F32 if i >= fixed => self.emit(
                    Op::Cast(CastKind::FloatResize, v, IrTy::F64),
                    Some(IrTy::F64),
                    e.span,
                ),
                _ => self.widen(v, signed, e.span),
            };
            let Some(v) = promoted else {
                return Res::Never;
            };
            kinds.push(abi::ArgKind::Scalar {
                ty: self.vty(v),
                bytes,
            });
            vals.push(v);
        }

        let machine = self.program.target.clone();
        let cc = abi::Cc::of(&machine.os, &machine.arch);
        let named = fixed - usize::from(indirect);
        let (placed, ret_place) = abi::plan(cc, &kinds, named, variadic, ret_struct.as_ref());

        // Where a struct result goes, and the operand that says so.
        let mut operands = Vec::new();
        let mut locs = Vec::new();
        if let Some(t) = target {
            operands.push(t);
            locs.push(AbiLoc::Target);
        }
        let mut ret_regs = Vec::new();
        let mut result_slot = None;
        // The words the result registers are stored in before the value is copied out.
        let mut words = None;
        if let Some(desc) = &ret_struct {
            let out = match dst {
                Some(d) => d,
                None => self.slot_for(ret_ty),
            };
            result_slot = Some(out);
            match &ret_place {
                abi::RetPlace::Indirect(loc) => {
                    operands.push(out);
                    locs.push(*loc);
                }
                abi::RetPlace::Regs(regs) => {
                    let w = self.word_slot(desc.size);
                    words = Some((w, desc.size));
                    operands.push(w);
                    locs.push(AbiLoc::Dest);
                    ret_regs = regs.clone();
                }
                abi::RetPlace::Plain => {}
            }
        }
        for p in placed {
            let v = match (&kinds[p.arg], p.part) {
                (abi::ArgKind::Scalar { .. }, _) => Some(vals[p.arg]),
                (abi::ArgKind::Struct(_), part) => self.part_of_struct(vals[p.arg], part, e.span),
            };
            let Some(v) = v else {
                return Res::Never;
            };
            operands.push(v);
            locs.push(p.loc);
        }

        let symbol = self
            .attr_text(def, "symbol")
            .unwrap_or_else(|| self.res.def(def).name.clone());
        let params = operands.iter().map(|v| self.vty(*v)).collect();
        let id = self.module.add_foreign(ForeignFn {
            lib: self.attr_text(def, "link"),
            symbol,
            params,
            locs,
            ret,
            ret_regs,
            variadic,
        });
        let result = self.emit(
            Op::CallForeign(id, operands),
            (ret != IrTy::Void).then_some(ret),
            e.span,
        );
        if matches!(self.kind(ret_ty), TyKind::Never) {
            self.terminate(Term::Unreachable);
            return Res::Never;
        }
        for (place, tmp, t) in copy_back {
            self.copy_value(place, tmp, t);
        }
        if let Some(out) = result_slot {
            if let Some((w, size)) = words {
                self.copy_bytes(out, w, size);
            }
            return if dst.is_none() {
                Res::Val(out)
            } else {
                Res::Unit
            };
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
