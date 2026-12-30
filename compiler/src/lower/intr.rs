//! Functions the compiler supplies: the `rt*` intrinsics the library is written over, and the
//! built-in `print`, `assert`, `panic`, `todo` and `unreachable`.
//!
//! The library (`compiler/core/core.pel`) implements lists, text, maps and so on in the language
//! itself, on top of a small set of operations: raw memory (`rtAlloc`, `rtLoad*`, `rtOffset`, ...),
//! knowledge about a type (`rtSizeOf<T>`, `rtDropFn<T>`, ...) and moving values in and out of
//! memory (`rtWrite`, `rtRead`). Each is expanded inline where it is called.

use super::*;

impl<'a> Lowerer<'a> {
    pub(crate) fn is_intrinsic(&self, def: DefId) -> bool {
        let Some(e) = self.fns.get(&def) else {
            return false;
        };
        if !matches!(e.decl.body, FnBody::None) {
            return false;
        }
        let module = self.program.module(e.file);
        let package = &self.program.package(module.package).name;
        let in_core = package == "core";
        let name = &self.res.def(def).name;
        if package == "std" && module.path == "ffi" && name == "offsetOf" {
            return true;
        }
        in_core
            && (is_rt_name(name)
                || matches!(
                    name.as_str(),
                    "print" | "assert" | "panic" | "todo" | "unreachable"
                )
                || crate::embedfile::Kind::of(name).is_some())
    }

    /// An intrinsic that is used as a function value would need a real body; none do yet.
    pub(crate) fn lower_intrinsic_job(
        &mut self,
        _id: FuncId,
        _def: DefId,
        _s: &HashMap<DefId, Ty>,
    ) {
    }

    /// The type argument of an intrinsic such as `rtSizeOf<T>`.
    fn intr_type(&mut self, def: DefId, map: &HashMap<DefId, Ty>) -> Option<Ty> {
        let g = self.typed.fn_infos.get(&def)?.generics.first().copied()?;
        let t = *map.get(&g)?;
        Some(self.conc_with(t, &HashMap::new()))
    }

    /// All type arguments of an intrinsic, in declaration order.
    fn intr_types(&mut self, def: DefId, map: &HashMap<DefId, Ty>) -> Vec<Ty> {
        let gens = self
            .typed
            .fn_infos
            .get(&def)
            .map(|i| i.generics.clone())
            .unwrap_or_default();
        gens.iter()
            .filter_map(|g| map.get(g).copied())
            .map(|t| self.conc_with(t, &HashMap::new()))
            .collect()
    }

    pub(crate) fn arg_value(&mut self, args: &'a [Arg], i: usize) -> Option<Value> {
        self.arg_scalar(args, i)
    }

    fn arg_scalar(&mut self, args: &'a [Arg], i: usize) -> Option<Value> {
        match args.get(i) {
            Some(a) => self.scalar(&a.value),
            None => None,
        }
    }

    pub(crate) fn intrinsic_call(
        &mut self,
        e: &'a Expr,
        def: DefId,
        map: &HashMap<DefId, Ty>,
        recv: Option<&'a Expr>,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Res {
        let _ = recv;
        let name = self.res.def(def).name.clone();
        let sp = e.span;
        let ptr = IrTy::Ptr;
        match name.as_str() {
            "rtSoaLen" | "rtSoaPush" | "rtSoaInsert" | "rtSoaRemove" | "rtSoaClear" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "a `soa` operation on an unknown type");
                };
                self.intr_soa(&name, e, t, args, dst)
            }
            "embedText" | "embedBytes" | "embedDir" => self.embed(e, dst),
            "rtStaticStr" | "rtStaticBytes" => {
                let (Some(p), Some(n), Some(t)) = (
                    self.arg_scalar(args, 0),
                    self.arg_scalar(args, 1),
                    self.ty_of(e),
                ) else {
                    return self.unsupported(sp, "a view of static data");
                };
                let d = dst.unwrap_or_else(|| self.slot_for(t));
                self.store_at(d, 0, p);
                self.store_at(d, 8, n);
                if name == "rtStaticBytes" {
                    let z = self.i64c(0);
                    self.store_at(d, 16, z);
                }
                match dst {
                    Some(_) => Res::Unit,
                    None => Res::Val(d),
                }
            }
            "rtNull" => {
                let z = self.i64c(0);
                self.wrap(Op::Cast(CastKind::IntToPtr, z, ptr), ptr, sp)
            }
            "rtAlloc" => {
                let Some(n) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(Op::Alloc(n), ptr, sp)
            }
            "rtRealloc" => {
                let (Some(p), Some(n)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                self.wrap(Op::Realloc(p, n), ptr, sp)
            }
            "rtFree" => {
                let Some(p) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.emit(Op::Free(p, 0), None, sp);
                Res::Unit
            }
            "rtOsReserve" | "rtOsCommit" | "rtOsRelease" | "rtOsRemap" | "rtOsAdviseNohuge"
            | "rtOsDiscard" | "rtOsAdviseHuge" | "rtOsState" | "rtOsWrite" | "rtOsRead"
            | "rtOsExit" | "rtOsArgv" | "rtOsOpen" | "rtOsClose" | "rtOsClock" | "rtOsSleep"
            | "rtAtomicCas" | "rtAtomicAdd" | "rtAtomicSwap" | "rtThreadStart" | "rtFutexWait"
            | "rtFutexWake" | "rtOsFs" | "rtOsDents" | "rtOsIo" | "rtOsRandom" | "rtThreadWord"
            | "rtCpuBits" | "rtSyscall" => self.intr_os(&name, args, sp),
            "rtPow5Table" => {
                let d = self.module.add_data(&crate::lower::pow5::table());
                let Some(p) = self.emit(Op::DataAddr(d), Some(ptr), sp) else {
                    return Res::Never;
                };
                Res::Val(p)
            }
            "rtFloatFromBits" => {
                let Some(bits) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let slot = self.slot_bytes(8, 8);
                self.emit(Op::Store(slot, bits), None, sp);
                self.wrap(Op::Load(IrTy::F64, slot), IrTy::F64, sp)
            }
            "rtFloatToBits" => {
                let Some(x) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let slot = self.slot_bytes(8, 8);
                self.emit(Op::Store(slot, x), None, sp);
                self.wrap(Op::Load(IrTy::I64, slot), IrTy::I64, sp)
            }
            "rtScanText" | "rtScanSpace" => {
                let Some(p) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let kind = if name == "rtScanText" {
                    crate::ir::Scan::Text
                } else {
                    crate::ir::Scan::Space
                };
                self.wrap(Op::Scan(kind, p), IrTy::I64, sp)
            }
            "rtVecBin" => {
                let k = args.first().and_then(|a| match a.value.kind {
                    ExprKind::Int => crate::typecheck::literal_value(self.src_text(a.value.span)),
                    _ => None,
                });
                let Some(op) = k.and_then(|k| vector_op(k as i64)) else {
                    return self.unsupported(sp, "`rtVecBin` needs the number of an operation");
                };
                let (Some(out), Some(b)) = (self.arg_scalar(args, 1), self.arg_scalar(args, 2))
                else {
                    return Res::Never;
                };
                let v = IrTy::V2I64;
                let x = self.emit(Op::Load(v, out), Some(v), sp);
                let y = self.emit(Op::Load(v, b), Some(v), sp);
                let (Some(x), Some(y)) = (x, y) else {
                    return Res::Never;
                };
                let Some(r) = self.emit(Op::VBin(op, x, y), Some(v), sp) else {
                    return Res::Never;
                };
                self.emit(Op::Store(out, r), None, sp);
                Res::Unit
            }
            "rtVecBinW" | "rtVecCheckedW" => {
                let k = args.first().and_then(|a| match a.value.kind {
                    ExprKind::Int => crate::typecheck::literal_value(self.src_text(a.value.span)),
                    _ => None,
                });
                let checked = name == "rtVecCheckedW";
                let valid = |k: &u128| {
                    if checked {
                        *k < 16
                    } else {
                        *k < 38 || (54..63).contains(k)
                    }
                };
                let Some(k) = k.filter(valid) else {
                    return self.unsupported(sp, "`rtVecBinW` needs the number of an operation");
                };
                let (Some(out), Some(b), Some(wide)) = (
                    self.arg_scalar(args, 1),
                    self.arg_scalar(args, 2),
                    self.arg_scalar(args, 3),
                ) else {
                    return Res::Never;
                };
                match self.vector_wide(k as u8, checked, out, b, wide, sp) {
                    Some(()) => Res::Unit,
                    None => Res::Never,
                }
            }
            "rtVecChecked" => {
                let k = args.first().and_then(|a| match a.value.kind {
                    ExprKind::Int => crate::typecheck::literal_value(self.src_text(a.value.span)),
                    _ => None,
                });
                let Some(kind) = k.filter(|k| (0..16).contains(k)) else {
                    return self.unsupported(sp, "`rtVecChecked` needs the number of an operation");
                };
                let (Some(out), Some(b)) = (self.arg_scalar(args, 1), self.arg_scalar(args, 2))
                else {
                    return Res::Never;
                };
                match self.vector_checked(kind as u32, out, b, sp) {
                    Some(()) => Res::Unit,
                    None => Res::Never,
                }
            }
            "rtVecCompare" | "rtVecChoose" => {
                let k = args.first().and_then(|a| match a.value.kind {
                    ExprKind::Int => crate::typecheck::literal_value(self.src_text(a.value.span)),
                    _ => None,
                });
                let Some(kind) = k.filter(|k| (0..96).contains(k)) else {
                    return self.unsupported(sp, "a vector operation needs its number");
                };
                let mut at = Vec::new();
                for i in 1..args.len() {
                    let Some(p) = self.arg_scalar(args, i) else {
                        return Res::Never;
                    };
                    at.push(p);
                }
                let done = if name == "rtVecCompare" {
                    self.vector_compare(kind as u32, at[0], at[1], at[2], sp)
                } else {
                    self.vector_choose(kind as u32, [at[0], at[1], at[2], at[3]], sp)
                };
                match done {
                    Some(()) => Res::Unit,
                    None => Res::Never,
                }
            }
            "rtScanSet" => {
                let (Some(p), Some(table)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                self.wrap(Op::ScanSet(p, table), IrTy::I64, sp)
            }
            "rtDataWord" => {
                // The address of the k-th word of the block the compiler keeps for the library's own
                // state; `k` is a literal, so a bad one is a compile error, not a stop.
                let k = args.first().and_then(|a| match a.value.kind {
                    ExprKind::Int => crate::typecheck::literal_value(self.src_text(a.value.span)),
                    _ => None,
                });
                let Some(k) =
                    k.filter(|k| (0..crate::ir::DATA_WORDS as i128).contains(&(*k as i128)))
                else {
                    return self.unsupported(
                        sp,
                        "`rtDataWord` needs a number literal below 128 (`DATA_WORDS`)",
                    );
                };
                let d = self.module.word_block();
                let base = self.emit(Op::DataAddr(d), Some(IrTy::Ptr), sp);
                let off = self.i64c(k as i64 * 8);
                let Some(base) = base else {
                    return Res::Never;
                };
                self.wrap(Op::PtrAdd(base, off), ptr, sp)
            }
            "rtIntAddr" => {
                let Some(n) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(Op::Cast(CastKind::IntToPtr, n, ptr), ptr, sp)
            }
            "rtCtxInit" => {
                let (Some(b), Some(n), Some(c), Some(e)) = (
                    self.arg_scalar(args, 0),
                    self.arg_scalar(args, 1),
                    self.arg_scalar(args, 2),
                    self.arg_scalar(args, 3),
                ) else {
                    return Res::Never;
                };
                self.wrap(Op::CtxInit(b, n, c, e), ptr, sp)
            }
            "rtFnAddr" => {
                let Some(ExprKind::Name(id)) = args.first().map(|a| &a.value.kind) else {
                    return self.unsupported(sp, "`rtFnAddr` needs the name of a function");
                };
                let Some(def) = self.res.use_at(self.f.file, id.span.start) else {
                    return self.unsupported(sp, "`rtFnAddr` of an unknown name");
                };
                let Some(f) = self.request_fn(def, &HashMap::new()) else {
                    return self.unsupported(sp, "`rtFnAddr` of this function");
                };
                self.wrap(Op::FuncAddr(f), ptr, sp)
            }
            "rtCtxSwitch" => {
                let (Some(s), Some(t)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                self.emit(Op::CtxSwitch(s, t), None, sp);
                Res::Unit
            }
            "rtOffset" => {
                let (Some(p), Some(n)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                self.wrap(Op::PtrAdd(p, n), ptr, sp)
            }
            "rtCopy" => {
                let (Some(d), Some(s), Some(n)) = (
                    self.arg_scalar(args, 0),
                    self.arg_scalar(args, 1),
                    self.arg_scalar(args, 2),
                ) else {
                    return Res::Never;
                };
                self.emit(Op::MemCopy(d, s, n), None, sp);
                Res::Unit
            }
            "rtIsNull" => {
                let Some(p) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let n = self
                    .emit(
                        Op::Cast(CastKind::PtrToInt, p, IrTy::I64),
                        Some(IrTy::I64),
                        sp,
                    )
                    .unwrap_or(p);
                let z = self.i64c(0);
                self.wrap(Op::Cmp(CmpOp::Eq, n, z), IrTy::Bool, sp)
            }
            "rtAddrInt" => {
                let Some(p) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(Op::Cast(CastKind::PtrToInt, p, IrTy::I64), IrTy::I64, sp)
            }
            "rtLoadInt" | "rtLoadByte" | "rtLoadPtr" | "rtLoadFloat" | "rtLoadChar"
            | "rtLoadBool" => {
                let t = match name.as_str() {
                    "rtLoadInt" => IrTy::I64,
                    "rtLoadByte" => IrTy::Int(8),
                    "rtLoadPtr" => ptr,
                    "rtLoadFloat" => IrTy::F64,
                    "rtLoadBool" => IrTy::Bool,
                    _ => IrTy::Int(32),
                };
                let Some(p) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(Op::Load(t, p), t, sp)
            }
            "rtStoreInt" | "rtStoreByte" | "rtStorePtr" | "rtStoreFloat" | "rtStoreChar"
            | "rtStoreBool" => {
                let (Some(p), Some(v)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                self.emit(Op::Store(p, v), None, sp);
                Res::Unit
            }
            "rtPrint" => {
                let (Some(p), Some(n)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                self.emit(Op::Print(p, n), None, sp);
                Res::Unit
            }
            "rtToByte" => {
                let Some(n) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(Op::Cast(CastKind::Trunc, n, IrTy::Int(8)), IrTy::Int(8), sp)
            }
            "rtWrap" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtWrap` of an unknown type");
                };
                let (Some(n), Some(to)) = (self.arg_scalar(args, 0), self.scalar_of(t)) else {
                    return Res::Never;
                };
                if self.vty(n) == to {
                    return Res::Val(n);
                }
                self.wrap(Op::Cast(CastKind::Trunc, n, to), to, sp)
            }
            "rtToChar" => {
                let Some(n) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(
                    Op::Cast(CastKind::Trunc, n, IrTy::Int(32)),
                    IrTy::Int(32),
                    sp,
                )
            }
            "rtShowTo" | "rtShowItemTo" | "rtDebugItemTo" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtShowTo` of an unknown type");
                };
                let (Some(p), Some(out)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                let outer = self.f.debug;
                self.f.debug = name == "rtDebugItemTo";
                let ok = self.show_at(p, t, out, name != "rtShowTo");
                self.f.debug = outer;
                if ok {
                    Res::Unit
                } else {
                    Res::Never
                }
            }
            "rtToF32" => {
                let Some(n) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(Op::Cast(CastKind::FloatResize, n, IrTy::F32), IrTy::F32, sp)
            }
            "rtFma" => {
                let (Some(a), Some(b), Some(c)) = (
                    self.arg_scalar(args, 0),
                    self.arg_scalar(args, 1),
                    self.arg_scalar(args, 2),
                ) else {
                    return Res::Never;
                };
                self.wrap(Op::Fma(a, b, c), IrTy::F64, sp)
            }
            "rtOnes" | "rtHighZeros" | "rtLowZeros" | "rtByteSwap" => {
                let Some(x) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let o = match name.as_str() {
                    "rtOnes" => BitFn::Ones,
                    "rtHighZeros" => BitFn::HighZeros,
                    "rtByteSwap" => BitFn::ByteSwap,
                    _ => BitFn::LowZeros,
                };
                self.wrap(Op::Bits(o, x), IrTy::I64, sp)
            }
            "rtSqrt" | "rtFloor" | "rtCeil" => {
                let Some(x) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let o = match name.as_str() {
                    "rtSqrt" => FUn::Sqrt,
                    "rtFloor" => FUn::Floor,
                    _ => FUn::Ceil,
                };
                self.wrap(Op::FUn(o, x), IrTy::F64, sp)
            }
            "rtULt" | "rtUShr" | "rtUMulHi" | "rtUDiv" | "rtURem" => {
                let (Some(a), Some(b)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                match name.as_str() {
                    "rtULt" => self.wrap(Op::Cmp(CmpOp::ULt, a, b), IrTy::Bool, sp),
                    other => {
                        let o = match other {
                            "rtUShr" => BinOp::UShr,
                            "rtUMulHi" => BinOp::UMulHi,
                            "rtUDiv" => BinOp::UDiv,
                            _ => BinOp::URem,
                        };
                        self.wrap(Op::Bin(o, a, b), IrTy::I64, sp)
                    }
                }
            }
            "rtToInt" => {
                let Some(x) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.wrap(Op::Cast(CastKind::FloatToInt, x, IrTy::I64), IrTy::I64, sp)
            }
            // The checker saw that the type is a struct with a field of this name.
            "offsetOf" => {
                let found = self.intr_type(def, map).and_then(|t| {
                    let TyKind::Adt(d, _) = self.kind(t) else {
                        return None;
                    };
                    let ExprKind::Str(parts) = &args.first()?.value.kind else {
                        return None;
                    };
                    let [StrPart::Text(s)] = parts.as_slice() else {
                        return None;
                    };
                    let field = self.src_text(*s).to_string();
                    let fields = &self.typed.adts.get(&d)?.fields;
                    let at = fields
                        .iter()
                        .position(|&(f, _)| self.res.def(f).name == field)?;
                    Some(self.struct_fields(t).get(at)?.off)
                });
                let Some(off) = found else {
                    return self.unsupported(sp, "`offsetOf` of an unknown field");
                };
                Res::Val(self.i64c(off as i64))
            }
            "rtSizeOf" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtSizeOf` of an unknown type");
                };
                let n = self.layout(t).size;
                Res::Val(self.i64c(n as i64))
            }
            "rtAlignOf" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtAlignOf` of an unknown type");
                };
                let n = self.layout(t).align;
                Res::Val(self.i64c(n as i64))
            }
            "rtSlotOff" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtSlotOff` of an unknown type");
                };
                let slot = args.first().and_then(|a| match a.value.kind {
                    ExprKind::Int => self.src_text(a.value.span).parse::<usize>().ok(),
                    _ => None,
                });
                let Some(i) = slot else {
                    return self
                        .unsupported(sp, "`rtSlotOff` with a slot that is not a plain number");
                };
                let fs = self.struct_fields(t);
                let Some(f) = fs.get(i) else {
                    return self.unsupported(sp, "`rtSlotOff` past the last slot");
                };
                let off = f.off;
                Res::Val(self.i64c(off as i64))
            }
            "rtIsInt" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtIsInt` of an unknown type");
                };
                let yes = matches!(self.kind(t), TyKind::Int(crate::types::IntKind::I64));
                Res::Val(self.konst(IrTy::Bool, Const::Bool(yes), sp))
            }
            "rtIsSmallUint" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtIsSmallUint` of an unknown type");
                };
                let yes = matches!(
                    self.kind(t),
                    TyKind::Int(
                        crate::types::IntKind::U8
                            | crate::types::IntKind::U16
                            | crate::types::IntKind::U32
                    )
                );
                Res::Val(self.konst(IrTy::Bool, Const::Bool(yes), sp))
            }
            "rtNeedsDrop" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtNeedsDrop` of an unknown type");
                };
                let yes = self.needs_drop(t);
                Res::Val(self.konst(IrTy::Bool, Const::Bool(yes), sp))
            }
            "rtAddrOf" => self.intr_addr_of(e, args),
            "rtWrite" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtWrite` of an unknown type");
                };
                let (Some(d), Some(v)) = (self.arg_scalar(args, 0), args.get(1)) else {
                    return Res::Never;
                };
                match self.into(&v.value, d, t) {
                    Res::Never => Res::Never,
                    _ => Res::Unit,
                }
            }
            "rtRead" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtRead` of an unknown type");
                };
                let Some(p) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                match self.repr(t) {
                    Repr::Scalar(s) => self.wrap(Op::Load(s, p), s, sp),
                    Repr::Zst => Res::Unit,
                    Repr::Mem(_) => {
                        let d = match dst {
                            Some(d) => d,
                            None => self.slot_for(t),
                        };
                        self.copy_mem(d, p, t);
                        if dst.is_none() {
                            self.own(d, t, false);
                            return Res::Val(d);
                        }
                        Res::Unit
                    }
                }
            }
            "rtCast" => {
                let tys = self.intr_types(def, map);
                let [a, b] = tys.as_slice() else {
                    return self.unsupported(sp, "`rtCast` of unknown types");
                };
                let (a, b) = (*a, *b);
                let Some(arg) = args.first() else {
                    return Res::Never;
                };
                match (self.repr(a), self.repr(b)) {
                    (Repr::Mem(_), Repr::Mem(_)) => {
                        self.with_dst(dst, b, |s, d| s.into(&arg.value, d, a))
                    }
                    (Repr::Mem(_), Repr::Scalar(sb)) => {
                        let slot = self.slot_for(a);
                        if let Res::Never = self.into(&arg.value, slot, a) {
                            return Res::Never;
                        }
                        Res::Val(self.load_at(slot, 0, sb))
                    }
                    (Repr::Scalar(_), Repr::Mem(_)) => {
                        self.with_dst(dst, b, |s, d| match s.consume_scalar(&arg.value) {
                            Some(v) => {
                                s.store_scalar_ty(d, v);
                                Res::Unit
                            }
                            None => Res::Never,
                        })
                    }
                    (Repr::Scalar(sa), Repr::Scalar(sb)) => match self.consume_scalar(&arg.value) {
                        Some(v) if sa == sb => Res::Val(v),
                        Some(v) if sa == IrTy::Ptr && matches!(sb, IrTy::Int(_)) => {
                            self.wrap(Op::Cast(CastKind::PtrToInt, v, sb), sb, sp)
                        }
                        Some(v) if sb == IrTy::Ptr && matches!(sa, IrTy::Int(_)) => {
                            self.wrap(Op::Cast(CastKind::IntToPtr, v, sb), sb, sp)
                        }
                        Some(v) => Res::Val(v),
                        None => Res::Never,
                    },
                    _ => match self.consume_scalar(&arg.value) {
                        Some(v) => Res::Val(v),
                        None => Res::Never,
                    },
                }
            }
            "rtClone" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtClone` of an unknown type");
                };
                let Some(src) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                match self.repr(t) {
                    Repr::Mem(_) => self.with_dst(dst, t, |s, d| {
                        s.clone_into(src, d, t);
                        Res::Unit
                    }),
                    Repr::Scalar(sc) => {
                        if self.needs_drop(t) {
                            let slot = self.slot_for(t);
                            self.clone_into(src, slot, t);
                            Res::Val(self.load_at(slot, 0, sc))
                        } else {
                            Res::Val(self.load_at(src, 0, sc))
                        }
                    }
                    Repr::Zst => Res::Unit,
                }
            }
            "rtCloneTo" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtCloneTo` of an unknown type");
                };
                let (Some(s), Some(d)) = (self.arg_scalar(args, 0), self.arg_scalar(args, 1))
                else {
                    return Res::Never;
                };
                self.clone_into(s, d, t);
                Res::Unit
            }
            "rtDropAt" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "`rtDropAt` of an unknown type");
                };
                let Some(p) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                self.drop_at(p, t);
                Res::Unit
            }
            "rtDropFn" | "rtCloneFn" | "rtEqFn" | "rtCmpFn" | "rtHashFn" | "rtShowFn" => {
                let Some(t) = self.intr_type(def, map) else {
                    return self.unsupported(sp, "a glue function of an unknown type");
                };
                let kind = match name.as_str() {
                    "rtDropFn" => GlueKind::Drop,
                    "rtCloneFn" => GlueKind::Clone,
                    "rtEqFn" => GlueKind::Eq,
                    "rtCmpFn" => GlueKind::Cmp,
                    "rtHashFn" => GlueKind::Hash,
                    _ => GlueKind::Show,
                };
                match self.glue_fn(kind, t) {
                    Some(f) => {
                        if matches!(kind, GlueKind::Drop) {
                            self.glue_in_table(crate::ir::glue_slot::RAW_DROP, f);
                        }
                        self.wrap(Op::FuncAddr(f), ptr, sp)
                    }
                    None => {
                        let z = self.i64c(0);
                        self.wrap(Op::Cast(CastKind::IntToPtr, z, ptr), ptr, sp)
                    }
                }
            }
            "rtCallVoid1" | "rtCallVoid2" | "rtCallBool2" | "rtCallInt2" | "rtCallInt1" => {
                let Some(f) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let n = if name.ends_with('1') { 1 } else { 2 };
                let mut vals = Vec::new();
                for i in 0..n {
                    match self.arg_scalar(args, i + 1) {
                        Some(v) => vals.push(v),
                        None => return Res::Never,
                    }
                }
                let ps = vec![ptr; n];
                let (ret, res) = if name.contains("Void") {
                    (IrTy::Void, None)
                } else if name.contains("Bool") {
                    (IrTy::Bool, Some(IrTy::Bool))
                } else {
                    (IrTy::I64, Some(IrTy::I64))
                };
                let result = self.emit(Op::CallPtr(ps, ret, f, vals), res, sp);
                // The library only calls its own drop functions this way. A program may pass anything.
                let package = self.program.module(self.f.file).package;
                if name == "rtCallVoid1" && self.program.package(package).name == "core" {
                    self.mark_dyn(crate::ir::DynCall::Any(crate::ir::glue_slot::RAW_DROP));
                }
                match result {
                    Some(v) => Res::Val(v),
                    None => Res::Unit,
                }
            }
            "print" => self.print_call(e, args),
            "assert" => {
                let Some(c) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let bad = self.emit(Op::Not(c), Some(IrTy::Bool), sp).unwrap_or(c);
                self.stop_if(bad, "assertion failed");
                Res::Unit
            }
            "panic" => {
                if let Some(a) = args.first() {
                    if let Res::Val(h) = self.expr(&a.value) {
                        self.print_text_at(h);
                    }
                }
                self.stop_with("panic")
            }
            "todo" => self.stop_with("todo: not written yet"),
            "unreachable" => self.stop_with("reached unreachable code"),
            other => self.unsupported(sp, &format!("the intrinsic `{other}`")),
        }
    }

    /// A built-in function reached by its name only (when the resolver gave it no definition in `core`).
    /// An `embed` call: the file the checker read, as static data, viewed by the result.
    fn embed(&mut self, e: &'a Expr, dst: Option<Value>) -> Res {
        let key = (self.f.file, e.span.start, e.span.end);
        let (Some(found), Some(t)) = (self.typed.embeds.get(&key).cloned(), self.ty_of(e)) else {
            return self.unsupported(e.span, "an embedded file that was not read");
        };
        let d = dst.unwrap_or_else(|| self.slot_for(t));
        let (p, n) = if self.typed.stream_embeds && found.data.on_disk() {
            let d = self.module.add_file(found.data.clone());
            let p = self
                .emit(Op::DataAddr(d), Some(IrTy::Ptr), e.span)
                .unwrap_or(Value(0));
            (p, self.i64c(found.data.len() as i64))
        } else {
            match found.data.read() {
                Ok(bytes) => self.static_bytes(&bytes),
                Err(why) => return self.unsupported(e.span, &why),
            }
        };
        self.store_at(d, 0, p);
        match found.kind {
            crate::embedfile::Kind::Dir => {}
            crate::embedfile::Kind::Text => self.store_at(d, 8, n),
            crate::embedfile::Kind::Bytes => {
                self.store_at(d, 8, n);
                let z = self.i64c(0);
                self.store_at(d, 16, z);
            }
        }
        match dst {
            Some(_) => Res::Unit,
            None => Res::Val(d),
        }
    }

    pub(crate) fn intrinsic_by_name(
        &mut self,
        e: &'a Expr,
        name: &str,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Res {
        let _ = dst;
        match name {
            "print" => self.print_call(e, args),
            "assert" => {
                let Some(c) = self.arg_scalar(args, 0) else {
                    return Res::Never;
                };
                let bad = self.emit(Op::Not(c), Some(IrTy::Bool), e.span).unwrap_or(c);
                self.stop_if(bad, "assertion failed");
                Res::Unit
            }
            "panic" => {
                if let Some(a) = args.first() {
                    if let Res::Val(h) = self.expr(&a.value) {
                        self.print_text_at(h);
                    }
                }
                self.stop_with("panic")
            }
            "todo" => self.stop_with("todo: not written yet"),
            "unreachable" => self.stop_with("reached unreachable code"),
            other => self.unsupported(e.span, &format!("the built-in `{other}`")),
        }
    }

    fn stop_with(&mut self, msg: &str) -> Res {
        self.terminate(Term::Stop(msg.to_string(), self.f.loc));
        Res::Never
    }

    /// Writes the text of a `string` or `str` (at address `h`) followed by a newline.
    fn print_text_at(&mut self, h: Value) {
        let p = self.load_at(h, 0, IrTy::Ptr);
        let n = self.load_at(h, 8, IrTy::I64);
        self.emit(Op::Print(p, n), None, Span::new(0, 0));
        self.print_newline();
    }

    pub(crate) fn print_newline(&mut self) {
        self.print_static(b"\n");
    }

    /// Writes constant bytes.
    pub(crate) fn print_static(&mut self, bytes: &[u8]) {
        let d = self.module.add_data(bytes);
        let p = self.emit(Op::DataAddr(d), Some(IrTy::Ptr), Span::new(0, 0));
        let n = self.i64c(bytes.len() as i64);
        if let Some(p) = p {
            self.emit(Op::Print(p, n), None, Span::new(0, 0));
        }
    }

    fn intr_addr_of(&mut self, e: &'a Expr, args: &'a [Arg]) -> Res {
        let Some(a) = args.first() else {
            return self.unsupported(e.span, "`rtAddrOf` without an argument");
        };
        let arg = &a.value;
        let Some(t) = self.ty_of(arg) else {
            return self.unsupported(arg.span, "`rtAddrOf` of an unknown type");
        };
        if let Some(p) = self.place(arg) {
            return Res::Val(p);
        }
        if self.failed() {
            return Res::Never;
        }
        match self.repr(t) {
            Repr::Mem(_) => self.expr(arg),
            Repr::Scalar(_) => {
                let Some(v) = self.scalar(arg) else {
                    return Res::Never;
                };
                let slot = self.slot_for(t);
                self.store_scalar_ty(slot, v);
                Res::Val(slot)
            }
            Repr::Zst => {
                let s = self.slot_bytes(1, 1);
                Res::Val(s)
            }
        }
    }
}

impl<'a> Lowerer<'a> {
    /// Whether the function being lowered is `core`'s `rtStackNew`, whose system calls only map memory.
    fn maps_a_stack(&self) -> bool {
        let package = self.program.module(self.f.file).package;
        self.program.package(package).name == "core" && self.f.func.name.ends_with("rtStackNew")
    }

    /// The OS memory calls (kept out of `intrinsic_call`, whose stack frame is already large in debug builds).
    #[inline(never)]
    fn intr_os(&mut self, name: &str, args: &'a [Arg], sp: Span) -> Res {
        let kind = match name {
            "rtOsWrite" => crate::ir::OsKind::Write,
            "rtOsRead" => crate::ir::OsKind::Read,
            "rtOsExit" => crate::ir::OsKind::Exit,
            "rtOsArgv" => crate::ir::OsKind::Argv,
            "rtOsOpen" => crate::ir::OsKind::Open,
            "rtOsClose" => crate::ir::OsKind::Close,
            "rtOsClock" => crate::ir::OsKind::Clock,
            "rtOsSleep" => crate::ir::OsKind::Sleep,
            "rtAtomicCas" => crate::ir::OsKind::AtomicCas,
            "rtAtomicAdd" => crate::ir::OsKind::AtomicAdd,
            "rtAtomicSwap" => crate::ir::OsKind::AtomicSwap,
            "rtThreadStart" => crate::ir::OsKind::ThreadStart,
            "rtFutexWait" => crate::ir::OsKind::FutexWait,
            "rtFutexWake" => crate::ir::OsKind::FutexWake,
            "rtOsFs" => crate::ir::OsKind::Fs,
            "rtOsDents" => crate::ir::OsKind::Dents,
            "rtOsIo" => crate::ir::OsKind::Io,
            "rtOsRandom" => crate::ir::OsKind::Random,
            "rtOsReserve" => crate::ir::OsKind::Reserve,
            "rtOsCommit" => crate::ir::OsKind::Commit,
            "rtOsRelease" => crate::ir::OsKind::Release,
            "rtOsRemap" => crate::ir::OsKind::Remap,
            "rtOsDiscard" => crate::ir::OsKind::Discard,
            "rtOsState" => crate::ir::OsKind::State,
            "rtOsAdviseHuge" => crate::ir::OsKind::AdviseHuge,
            "rtThreadWord" => crate::ir::OsKind::ThreadWord,
            "rtCpuBits" => crate::ir::OsKind::CpuBits,
            "rtSyscall" if self.maps_a_stack() => crate::ir::OsKind::StackSyscall,
            "rtSyscall" => crate::ir::OsKind::Syscall,
            _ => crate::ir::OsKind::AdviseNoHuge,
        };
        let mut vs = Vec::new();
        for i in 0..kind.arity() {
            let Some(v) = self.arg_scalar(args, i) else {
                return Res::Never;
            };
            // An address travels as an `i64`: the first operand of the memory calls, the second of the
            // descriptor calls.
            let addr_at = if matches!(
                kind,
                crate::ir::OsKind::Write
                    | crate::ir::OsKind::Read
                    | crate::ir::OsKind::Clock
                    | crate::ir::OsKind::Fs
                    | crate::ir::OsKind::Dents
            ) {
                1
            } else {
                0
            };
            let v = if i == addr_at
                && !matches!(
                    kind,
                    crate::ir::OsKind::Reserve
                        | crate::ir::OsKind::Exit
                        | crate::ir::OsKind::Close
                        | crate::ir::OsKind::Sleep
                        | crate::ir::OsKind::Io
                ) {
                let Some(n) = self.emit(
                    Op::Cast(CastKind::PtrToInt, v, IrTy::I64),
                    Some(IrTy::I64),
                    sp,
                ) else {
                    return Res::Never;
                };
                n
            } else {
                v
            };
            vs.push(v);
        }
        if vs.is_empty() {
            // `os_argv` reads nothing; the operands are placeholders.
            let Some(z) = self.emit(Op::Const(IrTy::I64, Const::Int(0)), Some(IrTy::I64), sp)
            else {
                return Res::Never;
            };
            vs.push(z);
        }
        let (a, b, c) = (
            vs[0],
            *vs.get(1).unwrap_or(&vs[0]),
            *vs.get(2).unwrap_or(&vs[0]),
        );
        if kind == crate::ir::OsKind::Exit {
            self.emit(Op::Os(kind, a, b, c), Some(IrTy::I64), sp);
            return Res::Unit;
        }
        self.wrap(Op::Os(kind, a, b, c), IrTy::I64, sp)
    }
}

/// The library intrinsics and runtime functions are named `rt` and a capital: `rtAlloc`, `rtLoadInt`.
pub(crate) fn is_rt_name(name: &str) -> bool {
    name.strip_prefix("rt")
        .and_then(|rest| rest.chars().next())
        .is_some_and(|c| c.is_ascii_uppercase())
}

impl Lowerer<'_> {
    /// Adds or subtracts the lanes, stops if the sign bits show that one overflowed, else stores:
    /// signed overflow is `(x ^ r) & (y ^ r)` for `+` and `(x ^ y) & (x ^ r)` for `-`; an unsigned carry is
    /// `(x & y) | ((x | y) & !r)` and a borrow `(!x & y) | ((!x | y) & r)`.
    fn vector_checked(&mut self, kind: u32, out: Value, b: Value, sp: Span) -> Option<()> {
        use crate::ir::{VBin, VUn};
        let (width, signed, subtract) = (8u32 << (kind / 4), kind & 2 != 0, kind & 1 != 0);
        let v = IrTy::V2I64;
        let x = self.emit(Op::Load(v, out), Some(v), sp)?;
        let y = self.emit(Op::Load(v, b), Some(v), sp)?;
        let op = match (width, subtract) {
            (8, false) => VBin::AddB,
            (16, false) => VBin::AddH,
            (32, false) => VBin::AddS,
            (_, false) => VBin::Add,
            (8, true) => VBin::SubB,
            (16, true) => VBin::SubH,
            (32, true) => VBin::SubS,
            (_, true) => VBin::Sub,
        };
        let r = self.emit(Op::VBin(op, x, y), Some(v), sp)?;
        let bin =
            |s: &mut Self, o: VBin, a: Value, b: Value| s.emit(Op::VBin(o, a, b), Some(v), sp);
        let splat = |s: &mut Self, word: u64| {
            let k = s.i64c(word as i64);
            s.emit(Op::VUn(VUn::Splat, k), Some(v), sp)
        };
        let flags = if signed {
            let first = bin(self, VBin::Xor, x, if subtract { y } else { r })?;
            let second = bin(self, VBin::Xor, if subtract { x } else { y }, r)?;
            bin(self, VBin::And, first, second)?
        } else {
            let ones = splat(self, u64::MAX)?;
            let x = if subtract {
                bin(self, VBin::Xor, x, ones)?
            } else {
                x
            };
            let r = if subtract {
                r
            } else {
                bin(self, VBin::Xor, r, ones)?
            };
            let both = bin(self, VBin::And, x, y)?;
            let either = bin(self, VBin::Or, x, y)?;
            let late = bin(self, VBin::And, either, r)?;
            bin(self, VBin::Or, both, late)?
        };
        // The top bit of every lane; shifted down by one so that adding the two halves cannot wrap to 0.
        let tops = (0..64 / width).fold(0u64, |m, i| m | 1 << (i * width + width - 1));
        let tops = splat(self, tops)?;
        let flags = bin(self, VBin::And, flags, tops)?;
        let flags = self.emit(Op::VUn(VUn::UShr(1), flags), Some(v), sp)?;
        let any = self.emit(Op::VUn(VUn::ReduceAdd, flags), Some(IrTy::I64), sp)?;
        let zero = self.i64c(0);
        let overflowed = self.emit(Op::Cmp(CmpOp::Ne, any, zero), Some(IrTy::Bool), sp)?;
        self.stop_if(overflowed, "arithmetic overflow");
        self.emit(Op::Store(out, r), None, sp);
        Some(())
    }
}

impl Lowerer<'_> {
    /// `rtVecBinW(k, out, b, wide)` and `rtVecCheckedW`: the operation on 16 bytes, or on 32 when `wide` holds.
    /// The 32 are one AVX2 instruction under `--cpu=x86-64-v3` and two halves everywhere else.
    fn vector_wide(
        &mut self,
        k: u8,
        checked: bool,
        out: Value,
        b: Value,
        wide: Value,
        sp: Span,
    ) -> Option<()> {
        let (full, narrow, done) = (
            self.new_block(&[]),
            self.new_block(&[]),
            self.new_block(&[]),
        );
        self.branch(wide, full, narrow);
        self.start(full);
        if self.program.target.cpu_level >= 3 {
            if checked {
                let op = Op::VecWide(64 + k, out, b);
                let flags = self.emit(op, Some(IrTy::I64), sp)?;
                let zero = self.i64c(0);
                let cmp = Op::Cmp(CmpOp::Ne, flags, zero);
                let overflowed = self.emit(cmp, Some(IrTy::Bool), sp)?;
                self.stop_if(overflowed, "arithmetic overflow");
            } else {
                self.emit(Op::VecWide(k, out, b), None, sp);
            }
        } else {
            self.vector_half(k, checked, out, b, sp)?;
            let sixteen = self.i64c(16);
            let out = self.emit(Op::PtrAdd(out, sixteen), Some(IrTy::Ptr), sp)?;
            let b = self.emit(Op::PtrAdd(b, sixteen), Some(IrTy::Ptr), sp)?;
            self.vector_half(k, checked, out, b, sp)?;
        }
        self.jump(done, Vec::new());
        self.start(narrow);
        self.vector_half(k, checked, out, b, sp)?;
        self.jump(done, Vec::new());
        self.start(done);
        Some(())
    }

    fn vector_half(&mut self, k: u8, checked: bool, out: Value, b: Value, sp: Span) -> Option<()> {
        if checked {
            return self.vector_checked(u32::from(k), out, b, sp);
        }
        let v = IrTy::V2I64;
        let x = self.emit(Op::Load(v, out), Some(v), sp)?;
        let y = self.emit(Op::Load(v, b), Some(v), sp)?;
        let r = self.vbin(vector_op(i64::from(k))?, x, y, sp)?;
        self.emit(Op::Store(out, r), None, sp);
        Some(())
    }

    fn vbin(&mut self, o: crate::ir::VBin, a: Value, b: Value, sp: Span) -> Option<Value> {
        self.emit(Op::VBin(o, a, b), Some(IrTy::V2I64), sp)
    }

    fn vsplat(&mut self, word: u64, sp: Span) -> Option<Value> {
        let k = self.i64c(word as i64);
        self.emit(Op::VUn(crate::ir::VUn::Splat, k), Some(IrTy::V2I64), sp)
    }

    /// Moves the first `bytes` (4, 8 or 16) bytes from one address to another.
    fn move_low(&mut self, to: Value, from: Value, bytes: u32, sp: Span) -> Option<()> {
        let ty = match bytes {
            4 => IrTy::I32,
            8 => IrTy::I64,
            _ => IrTy::V2I64,
        };
        let x = self.emit(Op::Load(ty, from), Some(ty), sp)?;
        self.emit(Op::Store(to, x), None, sp);
        Some(())
    }

    fn vector_compare(
        &mut self,
        kind: u32,
        out: Value,
        a: Value,
        b: Value,
        sp: Span,
    ) -> Option<()> {
        use crate::ir::VBin;
        let (lg, class, rel) = (kind / 32, kind / 8 % 4, kind % 8);
        let v = IrTy::V2I64;
        let mut x = self.emit(Op::Load(v, a), Some(v), sp)?;
        let mut y = self.emit(Op::Load(v, b), Some(v), sp)?;
        let ones = self.vsplat(u64::MAX, sp)?;
        let mut mask = if class == 2 {
            let [eq, lt, le] = if lg == 2 {
                [VBin::FEqS, VBin::FLtS, VBin::FLeS]
            } else {
                [VBin::FEqD, VBin::FLtD, VBin::FLeD]
            };
            match rel {
                0 => self.vbin(eq, x, y, sp)?,
                1 => {
                    let same = self.vbin(eq, x, y, sp)?;
                    self.vbin(VBin::Xor, same, ones, sp)?
                }
                2 => self.vbin(lt, x, y, sp)?,
                3 => self.vbin(le, x, y, sp)?,
                4 => self.vbin(lt, y, x, sp)?,
                _ => self.vbin(le, y, x, sp)?,
            }
        } else {
            let (eq, gt) = match lg {
                0 => (VBin::EqB, VBin::GtB),
                1 => (VBin::EqH, VBin::GtH),
                _ => (VBin::EqS, VBin::GtS),
            };
            // Unsigned order is signed order with the top bit of every lane flipped.
            if class == 1 && rel >= 2 {
                let width = 8 << lg;
                let tops = (0..64 / width).fold(0u64, |m, i| m | 1 << (i * width + width - 1));
                let tops = self.vsplat(tops, sp)?;
                x = self.vbin(VBin::Xor, x, tops, sp)?;
                y = self.vbin(VBin::Xor, y, tops, sp)?;
            }
            // `!=`, `<=` and `>=` are the other relation turned over.
            let plain = match rel {
                0 | 1 => self.vbin(eq, x, y, sp)?,
                2 | 5 => self.vbin(gt, y, x, sp)?,
                _ => self.vbin(gt, x, y, sp)?,
            };
            if matches!(rel, 1 | 3 | 5) {
                self.vbin(VBin::Xor, plain, ones, sp)?
            } else {
                plain
            }
        };
        if lg == 2 {
            mask = self.vbin(VBin::PackS, mask, mask, sp)?;
        }
        if lg >= 1 {
            mask = self.vbin(VBin::PackH, mask, mask, sp)?;
        }
        let low = self.vsplat(0x0101_0101_0101_0101, sp)?;
        let bools = self.vbin(VBin::And, mask, low, sp)?;
        let slot = self.slot_bytes(16, 16);
        self.emit(Op::Store(slot, bools), None, sp);
        self.move_low(out, slot, 16 >> lg, sp)
    }

    /// `[out, mask, a, b]` are addresses.
    fn vector_choose(&mut self, width: u32, [out, m, a, b]: [Value; 4], sp: Span) -> Option<()> {
        use crate::ir::VBin;
        let v = IrTy::V2I64;
        let slot = self.slot_bytes(16, 16);
        self.move_low(slot, m, 16 / width, sp)?;
        let bools = self.emit(Op::Load(v, slot), Some(v), sp)?;
        let zero = self.vsplat(0, sp)?;
        let mut mask = self.vbin(VBin::GtB, bools, zero, sp)?;
        if width >= 2 {
            mask = self.vbin(VBin::ZipB, mask, mask, sp)?;
        }
        if width == 4 {
            mask = self.vbin(VBin::ZipH, mask, mask, sp)?;
        }
        let x = self.emit(Op::Load(v, a), Some(v), sp)?;
        let y = self.emit(Op::Load(v, b), Some(v), sp)?;
        let ones = self.vsplat(u64::MAX, sp)?;
        let other = self.vbin(VBin::Xor, mask, ones, sp)?;
        let x = self.vbin(VBin::And, x, mask, sp)?;
        let y = self.vbin(VBin::And, y, other, sp)?;
        let r = self.vbin(VBin::Or, x, y, sp)?;
        self.emit(Op::Store(out, r), None, sp);
        Some(())
    }
}

/// The operation `rtVecBin` names by number; `std.simd` writes these numbers.
fn vector_op(k: i64) -> Option<crate::ir::VBin> {
    use crate::ir::VBin::*;
    let ops = [
        Add, Sub, And, Or, Xor, AddB, AddH, AddS, SubB, SubH, SubS, FAddS, FSubS, FMulS, FDivS,
        FAddD, FSubD, FMulD, FDivD, QAddSB, QAddSH, QAddUB, QAddUH, QSubSB, QSubSH, QSubUB, QSubUH,
        MulH, FSqrtS, FSqrtD, UMinB, UMaxB, SMinH, SMaxH, FMinS, FMaxS, FMinD, FMaxD, EqB, EqH,
        EqS, GtB, GtH, GtS, FEqS, FLtS, FLeS, FEqD, FLtD, FLeD, PackH, PackS, ZipB, ZipH, MulS,
        SMinB, SMaxB, UMinH, UMaxH, SMinS, SMaxS, UMinS, UMaxS,
    ];
    ops.get(usize::try_from(k).ok()?).copied()
}
