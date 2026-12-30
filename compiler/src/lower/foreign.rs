//! Calls to foreign functions (`ext "C" fn`): the call is one `Op::CallForeign` naming an entry of the module's
//! foreign table, with every piece of every argument as a scalar operand and the place (`abi`) it travels in.
//! The system's loader finds the function when the program starts; nothing here knows how.

use super::export::{Kind, Param};
use super::*;
use crate::codes::Code;
use crate::ir::{AbiLoc, CAbi, ForeignFn, FuncId};

/// A call into C before its arguments are placed.
struct CCall {
    lib: Option<String>,
    symbol: String,
    /// The address to call, when the function is not named by a library.
    target: Option<Value>,
    /// How many of the arguments the declaration names (the rest are variadic).
    named: usize,
    variadic: bool,
    /// What each argument is, and its value (a struct's is the address of a copy).
    kinds: Vec<abi::ArgKind>,
    vals: Vec<Value>,
    /// The `inout` places, with the slot C writes and their type.
    copy_back: Vec<(Value, Value, Ty)>,
    ret_ty: Ty,
    own_ret: IrTy,
    /// The promises (bits) declared with `@assume`.
    assumed: u8,
}

impl<'a> Lowerer<'a> {
    /// Where the `ext "C" var` is: the address the loader found for it (or where it was linked in).
    pub(super) fn foreign_var_place(&mut self, def: DefId, sp: Span) -> Option<Value> {
        let symbol = self
            .attr_text(def, "symbol")
            .unwrap_or_else(|| self.res.def(def).name.clone());
        if self.var_has_attr(def, "threadLocal") {
            return self.thread_local_place(def, &symbol, sp);
        }
        let id = self.module.add_foreign(ForeignFn {
            lib: self.attr_text(def, "link"),
            symbol,
            params: Vec::new(),
            locs: Vec::new(),
            ret: IrTy::Void,
            ret_regs: Vec::new(),
            variadic: false,
            data: true,
        });
        let place = self.emit(Op::ForeignAddr(id), Some(IrTy::Ptr), sp);
        self.mark_dyn(crate::ir::DynCall::ModuleVar);
        place
    }

    /// Where this thread's copy of a `@threadLocal` variable is. The loader is asked at every use, because the
    /// address differs from thread to thread: `dlsym` gives the caller's own.
    fn thread_local_place(&mut self, def: DefId, symbol: &str, sp: Span) -> Option<Value> {
        let os = self.program.target.os.clone();
        let lib = self.attr_text(def, "link");
        if os == "windows" {
            self.unsupported(sp, &mistake(Code::BadForeignDecl, "a Windows DLL cannot export a thread-local variable: declare a C function that returns its address"));
            return None;
        }
        if lib
            .as_deref()
            .is_some_and(|l| [".o", ".a"].iter().any(|end| l.ends_with(end)))
        {
            self.unsupported(
                sp,
                &mistake(
                    Code::BadForeignDecl,
                    "a thread-local variable is reached in a shared library, not a static one",
                ),
            );
            return None;
        }
        let handle = match lib.as_deref() {
            None | Some("c") => {
                self.emit(Op::Const(IrTy::Ptr, Const::Int(0)), Some(IrTy::Ptr), sp)?
            }
            Some(l) => {
                let system = if os == "macos" {
                    crate::native::Os::MacOs
                } else {
                    crate::native::Os::Linux
                };
                let file = crate::native::library_file(Some(l), system);
                let name = self.c_text(&file, sp)?;
                // `RTLD_NOW`, the same number on Linux and macOS.
                let now = self.emit(Op::Const(IrTy::I32, Const::Int(2)), Some(IrTy::I32), sp)?;
                self.loader_call("dlopen", vec![name, now], sp)?
            }
        };
        let name = self.c_text(symbol, sp)?;
        let place = self.loader_call("dlsym", vec![handle, name], sp);
        self.mark_dyn(crate::ir::DynCall::ModuleVar);
        place
    }

    fn c_text(&mut self, text: &str, sp: Span) -> Option<Value> {
        let mut bytes = text.as_bytes().to_vec();
        bytes.push(0);
        let data = self.module.add_data(&bytes);
        self.emit(Op::DataAddr(data), Some(IrTy::Ptr), sp)
    }

    /// A call of one of the C library's loader functions, which take scalars and give an address.
    fn loader_call(&mut self, symbol: &str, args: Vec<Value>, sp: Span) -> Option<Value> {
        let params: Vec<IrTy> = args.iter().map(|v| self.vty(*v)).collect();
        let kinds: Vec<abi::ArgKind> = params
            .iter()
            .map(|t| abi::ArgKind::Scalar {
                ty: *t,
                bytes: t.size().max(1),
            })
            .collect();
        let machine = self.program.target.clone();
        let cc = abi::Cc::of(&machine.os, &machine.arch);
        let (placed, _) = abi::plan(cc, &kinds, kinds.len(), false, None);
        let id = self.module.add_foreign(ForeignFn {
            lib: None,
            symbol: symbol.to_string(),
            params,
            locs: placed.iter().map(|p| p.loc).collect(),
            ret: IrTy::Ptr,
            ret_regs: Vec::new(),
            variadic: false,
            data: false,
        });
        let operands = placed.iter().map(|p| args[p.arg]).collect();
        self.emit(Op::CallForeign(id, operands), Some(IrTy::Ptr), sp)
    }

    fn var_has_attr(&self, def: DefId, name: &str) -> bool {
        self.foreign_vars.get(&def).is_some_and(|&(file, attrs)| {
            let src = &self.program.module(file).src;
            attrs
                .iter()
                .any(|a| &src[a.name.span.start as usize..a.name.span.end as usize] == name)
        })
    }

    pub(crate) fn is_foreign(&self, def: DefId) -> bool {
        self.fns
            .get(&def)
            .is_some_and(|f| f.mods.is_ext && f.mods.ext_abi.is_some())
    }

    /// The first text argument of the attribute `name` on the function, without its quotes.
    pub(super) fn attr_text(&self, def: DefId, name: &str) -> Option<String> {
        let (file, attrs) = match self.foreign_vars.get(&def) {
            Some(&(file, attrs)) => (file, attrs),
            None => self.fns.get(&def).map(|f| (f.file, f.attrs))?,
        };
        let src = &self.program.module(file).src;
        let a = attrs.iter().find(|a| {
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
    pub(super) fn wire(t: IrTy) -> IrTy {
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
    pub(super) fn struct_desc(&mut self, t: Ty) -> abi::StructDesc {
        let size = self.layout(t).size;
        let class = match self.kind(t) {
            TyKind::Int(k) if k.bits() == 128 => abi::Class::Int128,
            TyKind::Float(FloatKind::F128) => abi::Class::Vector,
            TyKind::Adt(d, _) if size == 16 && self.typed.c_vectors.contains(&d) => {
                abi::Class::Vector
            }
            // MinGW passes its `long double` as any 16-byte struct, by address.
            TyKind::Adt(d, _)
                if self.typed.c_long_doubles.contains(&d)
                    && self.program.target.os != "windows" =>
            {
                abi::Class::LongDouble
            }
            _ => abi::Class::Struct,
        };
        let mut leaves = Vec::new();
        if class == abi::Class::Struct {
            if matches!(self.kind(t), TyKind::Adt(d, _) if self.typed.c_vectors.contains(&d)) {
                // An 8-byte vector travels like a `double`.
                leaves.push((0, IrTy::F64));
            } else {
                self.leaves(t, 0, &mut leaves);
            }
        }
        let align = self.layout(t).align;
        let natural = if self.c_layout(t).packed {
            1
        } else {
            let asked = self.field_aligns(t).into_iter().max().unwrap_or(0);
            let widest = leaves.iter().map(|(_, s)| s.size()).max().unwrap_or(1);
            widest.max(asked).min(align)
        };
        abi::StructDesc {
            class,
            size,
            align,
            natural,
            leaves,
        }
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
                match f.bits {
                    // To C's conventions a bit field is an integer in the bytes it covers.
                    Some(b) => {
                        for byte in b.pos / 8..(b.pos + u32::from(b.width)).div_ceil(8) {
                            out.push((off + byte, IrTy::Int(8)));
                        }
                    }
                    None => self.leaves(f.ty, off + f.off, out),
                }
            }
        }
    }

    /// The copy of an argument that is passed from memory. Windows x64 hands C its address for a value of 16
    /// bytes, and C reads a vector or an `__int128` there with instructions that need it aligned.
    fn arg_slot(&mut self, desc: &abi::StructDesc) -> Value {
        match desc.class {
            abi::Class::Struct if desc.align <= 8 => self.word_slot(desc.size),
            abi::Class::Struct => self.slot_bytes(super::ty::align_up(desc.size, 8), desc.align),
            _ => self.slot_bytes(desc.size, 16),
        }
    }

    /// A struct crosses the boundary as whole 8-byte words, so it is copied into a slot that has them.
    pub(super) fn word_slot(&mut self, size: u32) -> Value {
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

    /// The address C calls for the named function `arg`, passed where a parameter has a function type.
    fn callback(&mut self, arg: &'a Expr) -> Option<Value> {
        let named = match &arg.kind {
            ExprKind::Name(id) => self.res.use_at(self.f.file, id.span.start),
            _ => None,
        };
        let entry = named.and_then(|d| self.fns.get(&d).map(|f| (d, f.mods.is_async)));
        let Some((def, false)) = entry else {
            self.unsupported(
                arg.span,
                "a callback that is not the name of a top-level function",
            );
            return None;
        };
        self.c_adapter(arg.span, def)
    }

    /// The name of a top-level function used as a C function pointer.
    pub(crate) fn c_fn_address(&mut self, e: &'a Expr, def: DefId) -> Res {
        match self.c_adapter(e.span, def) {
            Some(v) => Res::Val(v),
            None => Res::Never,
        }
    }

    /// The address of a function that takes what C passes, calls the Pelago function `def` and gives its
    /// result back the way C reads it.
    fn c_adapter(&mut self, at: Span, def: DefId) -> Option<Value> {
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            self.unsupported(at, "a function without a signature");
            return None;
        };
        if !info.generics.is_empty() || info.has_self {
            self.unsupported(at, "a generic function or a method as a callback");
            return None;
        }
        let Some(target) = self.request_fn(def, &HashMap::new()) else {
            self.unsupported(at, "this function as a callback");
            return None;
        };
        let name = format!("{} as callback", self.module.funcs[target.0 as usize].name);
        if let Some(i) = self.module.funcs.iter().position(|f| f.name == name) {
            return self.emit(Op::FuncAddr(FuncId(i as u32)), Some(IrTy::Ptr), at);
        }
        // A `@c struct` in the signature, or a library (C may then come back on any thread, after the export
        // that handed out the address has returned, and must take the lock): wrap it as an export is wrapped.
        let lock = self.fns.keys().any(|d| self.has_attr(*d, "export"));
        let ret = self.conc(info.ret);
        if lock
            || self.is_mem(ret)
            || info.params.iter().any(|p| {
                let t = self.conc(p.ty);
                self.is_mem(t)
            })
        {
            let mut params = Vec::new();
            for p in &info.params {
                let ty = self.conc(p.ty);
                let kind = if self.is_mem(ty) {
                    Kind::Struct(ty)
                } else {
                    Kind::Scalar(self.scalar_of(ty)?)
                };
                params.push(Param { kind, ty });
            }
            let ret_kind = match self.kind(ret) {
                TyKind::Void | TyKind::Never => None,
                _ if self.is_mem(ret) => Some(Kind::Struct(ret)),
                _ => Some(Kind::Scalar(self.scalar_of(ret)?)),
            };
            let id = self.export_wrapper(&name, target, def, &params, ret_kind, ret, lock);
            return self.emit(Op::FuncAddr(id), Some(IrTy::Ptr), at);
        }
        let sig = self.sig_of(&info, &HashMap::new());
        let own: Vec<IrTy> = sig.ir_params.clone();
        let ret_signed = self.is_signed(sig.ret);
        let id = self.c_wrapper(target, &own, sig.ir_ret, ret_signed, &name)?;
        self.emit(Op::FuncAddr(id), Some(IrTy::Ptr), at)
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
        // Where C puts each argument, in registers and on the stack.
        let kinds: Vec<abi::ArgKind> = wire
            .iter()
            .map(|t| abi::ArgKind::Scalar {
                ty: *t,
                bytes: t.size().max(1),
            })
            .collect();
        let machine = self.program.target.clone();
        let cc = abi::Cc::of(&machine.os, &machine.arch);
        let (placed, _) = abi::plan(cc, &kinds, kinds.len(), false, None);
        func.c_abi = Some(Box::new(CAbi {
            params: placed.iter().map(|p| p.loc).collect(),
            result: Vec::new(),
        }));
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
        let zero = func.emit(entry, Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64))?;
        func.emit(
            entry,
            Op::Os(crate::ir::OsKind::CallbackLeave, zero, zero, zero),
            Some(IrTy::I64),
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

    /// `f(a, b)` where `f` is a C function pointer.
    pub(crate) fn c_pointer_call(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        ty: Ty,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Res {
        let ty = self.conc(ty);
        let TyKind::CFn(ps, ret_ty) = self.kind(ty) else {
            return self.unsupported(e.span, "calling something that is not a function pointer");
        };
        let Some(target) = self.scalar(callee) else {
            return Res::Never;
        };
        let mut kinds = Vec::new();
        let mut vals = Vec::new();
        for (a, p) in args.iter().zip(&ps) {
            if self.is_mem(*p) {
                let desc = self.struct_desc(*p);
                let copy = self.arg_slot(&desc);
                if let Res::Never = self.into(&a.value, copy, *p) {
                    return Res::Never;
                }
                kinds.push(abi::ArgKind::Struct(desc));
                vals.push(copy);
                continue;
            }
            let Some(v) = self.scalar(&a.value) else {
                return Res::Never;
            };
            let signed = self.is_signed(*p);
            let bytes = self.vty(v).size().max(1);
            let Some(v) = self.widen(v, signed, e.span) else {
                return Res::Never;
            };
            kinds.push(abi::ArgKind::Scalar {
                ty: self.vty(v),
                bytes,
            });
            vals.push(v);
        }
        let own_ret = match self.kind(ret_ty) {
            TyKind::Void => IrTy::Void,
            _ if self.is_mem(ret_ty) => IrTy::Void,
            _ => match self.scalar_of(ret_ty) {
                Some(t) => t,
                None => return self.unsupported(e.span, "a result that C cannot give"),
            },
        };
        let named = kinds.len();
        self.c_call(
            e,
            CCall {
                assumed: 0,
                lib: None,
                symbol: "function pointer".to_string(),
                target: Some(target),
                named,
                variadic: false,
                kinds,
                vals,
                copy_back: Vec::new(),
                ret_ty,
                own_ret,
            },
            dst,
        )
    }

    /// A result narrower than 32 bits comes back in the low bits of a register: cut it to its own width.
    fn narrowed(&mut self, result: Option<Value>, own: IrTy, span: Span) -> Option<Value> {
        match (result, own) {
            (Some(v), IrTy::Bool) => {
                let low = self.emit(Op::Cast(CastKind::Trunc, v, IrTy::I8), Some(IrTy::I8), span);
                let zero = self.emit(Op::Const(IrTy::I8, Const::Int(0)), Some(IrTy::I8), span);
                match (low, zero) {
                    (Some(l), Some(z)) => {
                        self.emit(Op::Cmp(CmpOp::Ne, l, z), Some(IrTy::Bool), span)
                    }
                    _ => None,
                }
            }
            (Some(v), IrTy::Int(b)) if b < 32 => self.emit(
                Op::Cast(CastKind::Trunc, v, IrTy::Int(b)),
                Some(IrTy::Int(b)),
                span,
            ),
            (r, _) => r,
        }
    }

    /// Whether the declaration carries the attribute `name` (`@indirect` takes no argument).
    pub(super) fn has_attr(&self, def: DefId, name: &str) -> bool {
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
                // The copy is what C sees, so it is aligned as the field it stands for.
                let l = self.layout(t);
                let align = l.align.max(self.place_align(&a.value));
                let tmp = self.slot_bytes(l.size.max(1), align);
                self.copy_value(tmp, place, t);
                copy_back.push((place, tmp, t));
                kinds.push(address.clone());
                vals.push(tmp);
                continue;
            }
            if i < fixed && matches!(self.kind(info.params[i].ty), TyKind::Fn(..)) {
                let Some(code) = self.callback(&a.value) else {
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
                let copy = self.arg_slot(&desc);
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

        let symbol = self
            .attr_text(def, "symbol")
            .unwrap_or_else(|| self.res.def(def).name.clone());
        self.c_call(
            e,
            CCall {
                assumed: self.assumed_bits(def),
                lib: self.attr_text(def, "link"),
                symbol,
                target,
                named: fixed - usize::from(indirect),
                variadic,
                kinds,
                vals,
                copy_back,
                ret_ty,
                own_ret,
            },
            dst,
        )
    }

    /// Places a C call's arguments and result where the target's convention has them, and emits it.
    fn c_call(&mut self, e: &'a Expr, call: CCall, dst: Option<Value>) -> Res {
        let CCall {
            lib,
            symbol,
            target,
            named,
            variadic,
            kinds,
            vals,
            copy_back,
            ret_ty,
            own_ret,
            assumed,
        } = call;
        let ret_struct = (self.is_mem(ret_ty)).then(|| self.struct_desc(ret_ty));
        let ret = Self::wire(own_ret);
        let machine = self.program.target.clone();
        let cc = abi::Cc::of(&machine.os, &machine.arch);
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

        let params = operands.iter().map(|v| self.vty(*v)).collect();
        let id = self.module.add_foreign(ForeignFn {
            lib,
            symbol,
            params,
            locs,
            ret,
            ret_regs,
            variadic,
            data: false,
        });
        let result = self.emit(
            Op::CallForeign(id, operands),
            (ret != IrTy::Void).then_some(ret),
            e.span,
        );
        if assumed != 0 {
            self.mark_dyn(crate::ir::DynCall::Assumed(assumed));
        }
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
        let result = self.narrowed(result, own_ret, e.span);
        match result {
            Some(v) => Res::Val(v),
            None if ret == IrTy::Void => Res::Unit,
            None => Res::Never,
        }
    }
}
