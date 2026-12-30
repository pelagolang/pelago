//! `@export`: the functions of a shared library. Each gets a wrapper that C calls (`CAbi` says where C puts
//! what): it takes the library's lock, turns C's values into Pelago's, calls the function and turns the
//! result back.
//!
//! What C passes is only lent for the call where Pelago only reads it. A string is copied, so that the
//! function may keep it; a slice is a view of the caller's elements.

use super::abi::{self, ArgKind, Part, RetPlace};
use super::{FnState, Lowerer, Pass, RetPass};
use crate::ast::Mode;
use crate::codes::Code;
use crate::ir::{
    AbiLoc, BinOp, CAbi, CastKind, CmpOp, Export, Func, FuncId, IrTy, Op, OsKind, Term, Value,
};
use crate::resolve::DefId;
use crate::span::Span;
use crate::types::{FloatKind, Ty, TyKind};
use std::collections::HashMap;

const NOWHERE: Span = Span { start: 0, end: 0 };

/// How one exported parameter or result looks to C.
#[derive(Clone)]
pub(super) enum Kind {
    /// A number, `bool`, `char` or `ptr`, and the width of its type.
    Scalar(IrTy),
    /// `const char *`, ending in a zero byte.
    Text,
    /// A pointer to the elements and their count.
    Slice,
    /// A `@c struct` by value.
    Struct(Ty),
}

pub(super) struct Param {
    pub(super) kind: Kind,
    pub(super) ty: Ty,
}

const ODD_EXPORT: &str = "a `@packed`, `@align` or `@union` struct, or one with bit fields, is not exported by value: C's way of passing it is not built";

impl Lowerer<'_> {
    pub(crate) fn exports(&mut self) {
        let mut found: Vec<DefId> = self
            .fns
            .keys()
            .copied()
            .filter(|d| self.has_attr(*d, "export"))
            .collect();
        found.sort();
        for def in found {
            self.export(def);
        }
    }

    fn export(&mut self, def: DefId) {
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            return;
        };
        let at = self.fns[&def].decl.name.span;
        if !info.generics.is_empty() || info.has_self {
            self.export_error(def, at, "exporting a generic function or a method");
            return;
        }
        let symbol = self
            .attr_text(def, "export")
            .unwrap_or_else(|| self.res.def(def).name.clone());

        // What C gives and gets, and how the header writes it.
        let mut params = Vec::new();
        let mut decls = Vec::new();
        for p in &info.params {
            let t = self.conc(p.ty);
            let inout = p.mode == Some(Mode::Inout);
            let name = &p.name;
            if p.mode == Some(Mode::Sink) || p.variadic {
                self.export_error(def, at, "an exported parameter that is `sink` or variadic");
                return;
            }
            let slice = match self.types.kind_of(self.types.shallow(t)) {
                TyKind::Slice(e) => Some(*e),
                _ => None,
            };
            let kind = if let Some(elem) = slice {
                let Some(c) = self.c_name(elem) else {
                    self.export_error(def, at, "an exported slice of something that is not a number, a `bool`, a `ptr` or a `@c struct`");
                    return;
                };
                let constness = if inout { "" } else { "const " };
                decls.push(format!("{constness}{c} *{name}"));
                decls.push(format!("int64_t {name}_len"));
                Kind::Slice
            } else if inout {
                self.export_error(def, at, "an exported `inout` parameter that is not a slice");
                return;
            } else if matches!(self.kind(t), TyKind::String) {
                decls.push(format!("const char *{name}"));
                Kind::Text
            } else if let Some(c) = self.c_name(t) {
                decls.push(format!("{c} {name}"));
                match self.scalar_of(t) {
                    Some(s) => Kind::Scalar(s),
                    None => Kind::Struct(t),
                }
            } else {
                self.export_error(def, at, "an exported parameter that is not a number, a `bool`, a `ptr`, a `string`, a slice or a `@c struct`");
                return;
            };
            if matches!(kind, Kind::Struct(_)) && self.odd_struct(t) {
                self.export_error(def, at, ODD_EXPORT);
                return;
            }
            params.push(Param { kind, ty: t });
        }
        let ret = self.conc(info.ret);
        let (ret_kind, ret_name) = if matches!(self.kind(ret), TyKind::Void) {
            (None, "void".to_string())
        } else if matches!(self.kind(ret), TyKind::String) {
            (Some(Kind::Text), "char *".to_string())
        } else if let Some(c) = self.c_name(ret) {
            let kind = match self.scalar_of(ret) {
                Some(s) => Kind::Scalar(s),
                None => Kind::Struct(ret),
            };
            (Some(kind), c)
        } else {
            self.unsupported(
                at,
                "an exported result that is not a number, a `bool`, a `ptr`, a `string` or a `@c struct`",
            );
            return;
        };

        if matches!(ret_kind, Some(Kind::Struct(_))) && self.odd_struct(ret) {
            self.export_error(def, at, ODD_EXPORT);
            return;
        }
        let Some(target) = self.request_fn(def, &HashMap::new()) else {
            self.export_error(def, at, "exporting this function");
            return;
        };
        let name = self.unique_name(format!("{symbol} as export"));
        let id = self.export_wrapper(&name, target, def, &params, ret_kind.clone(), ret, true);
        let args = if decls.is_empty() {
            "void".to_string()
        } else {
            decls.join(", ")
        };
        let space = if ret_name.ends_with('*') { "" } else { " " };
        self.add_export(
            def,
            at,
            &symbol,
            id,
            format!("{ret_name}{space}{symbol}({args});"),
        );
        if matches!(ret_kind, Some(Kind::Text)) {
            // The text is the caller's: this gives it back.
            let free = format!("{symbol}_free");
            let name = self.unique_name(format!("{free} as export"));
            let id = self.free_wrapper(&name);
            self.add_export(def, at, &free, id, format!("void {free}(char *text);"));
        }
    }

    /// An export is not part of any function being lowered, so its error is reported here and now.
    fn export_error(&mut self, def: DefId, at: Span, what: &str) {
        let file = self.fns[&def].file;
        let name = self.res.def(def).name.clone();
        // Always an error: a library without the symbol its source promises must not be written.
        let what = if what == ODD_EXPORT {
            what.to_string()
        } else {
            format!("{what} is not supported")
        };
        let what = super::mistake(Code::CannotExport, what);
        self.diags.push(super::fail_diag(file, at, &what, &name));
    }

    /// Whether C's way of passing a struct by value is one that is not built (see `CLayout`).
    fn odd_struct(&mut self, t: Ty) -> bool {
        match self.kind(t) {
            TyKind::Array(e, _) => self.odd_struct(e),
            TyKind::Adt(d, _) if self.typed.c_structs.contains(&d) => {
                self.typed.c_layouts.contains_key(&d)
                    || self.struct_fields(t).iter().any(|f| self.odd_struct(f.ty))
            }
            _ => false,
        }
    }

    fn add_export(&mut self, def: DefId, at: Span, symbol: &str, id: FuncId, declaration: String) {
        if self.module.exports.iter().any(|e| e.symbol == symbol) {
            self.export_error(def, at, "two functions exported under one name");
            return;
        }
        self.module.exports.push(Export {
            symbol: symbol.to_string(),
            func: self.module.funcs[id.0 as usize].name.clone(),
            declaration,
        });
    }

    /// The C name of a scalar or a `@c struct`, whose `typedef` is added to the header.
    fn c_name(&mut self, t: Ty) -> Option<String> {
        if let TyKind::Adt(d, _) = self.kind(t) {
            if !self.typed.c_structs.contains(&d) {
                return None;
            }
            if self.typed.c_long_doubles.contains(&d) {
                // On Windows only MinGW has this type: any other compiler must not take the header.
                if self.program.target.os == "windows" {
                    let guard = "#if !defined(__LDBL_MANT_DIG__) || __LDBL_MANT_DIG__ != 64\n#error \"this library takes MinGW's 80-bit long double\"\n#endif".to_string();
                    if !self.module.c_types.contains(&guard) {
                        self.module.c_types.push(guard);
                    }
                }
                return Some("long double".to_string());
            }
            let name = self.res.def(d).name.clone();
            let fields = self.typed.adts.get(&d)?.fields.clone();
            let mut body = String::new();
            let least = self.typed.field_aligns.get(&d).cloned();
            for (i, (f, ft)) in fields.into_iter().enumerate() {
                let aligned = match least.as_ref().and_then(|l| l.get(i)) {
                    Some(&n) if n > 0 => format!(" __attribute__((aligned({n})))"),
                    _ => String::new(),
                };
                let field = self.res.def(f).name.clone();
                let (mut ft, mut dims) = (self.conc(ft), String::new());
                while let TyKind::Array(elem, len) = self.kind(ft) {
                    dims.push_str(&format!("[{}]", self.array_len(len)));
                    ft = elem;
                }
                let c = self.c_name(ft)?;
                let space = if c.ends_with('*') { "" } else { " " };
                body.push_str(&format!("    {c}{space}{field}{dims}{aligned};\n"));
            }
            let typedef = if self.typed.c_vectors.contains(&d) {
                // In C this is a vector type: the lanes, not the field names.
                let (_, first) = self.typed.adts.get(&d)?.fields.first().copied()?;
                let mut lane = self.conc(first);
                while let TyKind::Array(elem, _) = self.kind(lane) {
                    lane = elem;
                }
                let mut lane = self.c_name(lane)?;
                let size = self.layout(t).size;
                // Windows' 8-byte vector is `__m64`, whatever it holds.
                if size == 8 && self.program.target.os == "windows" {
                    lane = "long long".to_string();
                }
                format!("typedef {lane} {name} __attribute__((vector_size({size})));")
            } else {
                format!("typedef struct {name} {{\n{body}}} {name};")
            };
            if !self.module.c_types.contains(&typedef) {
                self.module.c_types.push(typedef);
            }
            return Some(name);
        }
        if let TyKind::CFn(ps, r) = self.kind(t) {
            let mut args = Vec::new();
            for p in ps {
                args.push(self.c_name(p)?);
            }
            let ret = match self.kind(r) {
                TyKind::Void => "void".to_string(),
                _ => self.c_name(r)?,
            };
            let args = if args.is_empty() {
                "void".to_string()
            } else {
                args.join(", ")
            };
            // Named after the signature, so equal ones share a `typedef`.
            let shape: String = format!("{ret} {args}")
                .replace('*', "p")
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                .filter(|w| !w.is_empty())
                .map(|w| w.trim_end_matches("_t"))
                .collect::<Vec<_>>()
                .join("_");
            let name = format!("pel_fn_{shape}");
            let typedef = format!("typedef {ret} (*{name})({args});");
            if !self.module.c_types.contains(&typedef) {
                self.module.c_types.push(typedef);
            }
            return Some(name);
        }
        match self.kind(t) {
            TyKind::Int(k) if k.bits() == 128 => {
                let unsigned = if k.signed() { "" } else { "unsigned " };
                return Some(format!("{unsigned}__int128"));
            }
            // GCC names it `__float128` on x86-64 only; on AArch64 Linux it is `long double`.
            TyKind::Float(FloatKind::F128) => {
                return Some(match self.program.target.arch.as_str() {
                    "aarch64" => "long double".to_string(),
                    _ => "__float128".to_string(),
                });
            }
            _ => {}
        }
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
        Some(name.to_string())
    }

    fn op(&mut self, op: Op, ty: IrTy) -> Value {
        self.emit(op, Some(ty), NOWHERE).unwrap_or(Value(0))
    }

    fn library_lock(&mut self, kind: OsKind) {
        let z = self.i64c(0);
        self.emit(Op::Os(kind, z, z, z), Some(IrTy::I64), NOWHERE);
    }

    /// The count of bytes before the first zero at `p`.
    fn c_length(&mut self, p: Value) -> Value {
        let head = self.new_block(&[IrTy::I64]);
        let body = self.new_block(&[]);
        let done = self.new_block(&[]);
        let zero = self.i64c(0);
        self.jump(head, vec![zero]);
        self.start(head);
        let n = self.f.func.block_params(head)[0];
        let at = self.op(Op::PtrAdd(p, n), IrTy::Ptr);
        let byte = self.op(Op::Load(IrTy::Int(8), at), IrTy::Int(8));
        let nul = self.op(
            Op::Const(IrTy::Int(8), crate::ir::Const::Int(0)),
            IrTy::Int(8),
        );
        let more = self.op(Op::Cmp(CmpOp::Ne, byte, nul), IrTy::Bool);
        self.branch(more, body, done);
        self.start(body);
        let one = self.i64c(1);
        let next = self.op(Op::Bin(BinOp::Add, n, one), IrTy::I64);
        self.jump(head, vec![next]);
        self.start(done);
        n
    }

    fn positive(&mut self, n: Value) -> Value {
        let zero = self.i64c(0);
        self.op(Op::Cmp(CmpOp::Lt, zero, n), IrTy::Bool)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn export_wrapper(
        &mut self,
        name: &str,
        target: FuncId,
        def: DefId,
        params: &[Param],
        ret_kind: Option<Kind>,
        ret: Ty,
        lock: bool,
    ) -> FuncId {
        // Where C puts each argument.
        let mut kinds = Vec::new();
        for p in params {
            let address = ArgKind::Scalar {
                ty: IrTy::Ptr,
                bytes: 8,
            };
            match &p.kind {
                Kind::Scalar(s) => kinds.push(ArgKind::Scalar {
                    ty: Self::wire(*s),
                    bytes: self.layout(p.ty).size.max(1),
                }),
                Kind::Text => kinds.push(address),
                Kind::Slice => {
                    kinds.push(address);
                    kinds.push(ArgKind::Scalar {
                        ty: IrTy::I64,
                        bytes: 8,
                    });
                }
                Kind::Struct(t) => kinds.push(ArgKind::Struct(self.struct_desc(*t))),
            }
        }
        let ret_struct = match &ret_kind {
            Some(Kind::Struct(t)) => Some(self.struct_desc(*t)),
            _ => None,
        };
        let machine = self.program.target.clone();
        let cc = abi::Cc::of(&machine.os, &machine.arch);
        let (placed, ret_place) = abi::plan(cc, &kinds, kinds.len(), false, ret_struct.as_ref());

        let mut tys = Vec::new();
        let mut abi = CAbi::default();
        let ret_address = match ret_place {
            RetPlace::Indirect(loc) => {
                tys.push(IrTy::Ptr);
                abi.params.push(loc);
                true
            }
            _ => false,
        };
        for p in &placed {
            tys.push(match (&kinds[p.arg], p.part) {
                (ArgKind::Scalar { ty, .. }, _) => *ty,
                (_, Part::Load(_, t)) => Self::wire(t),
                _ => IrTy::Ptr,
            });
            abi.params.push(p.loc);
        }

        let sig_info = self.typed.fn_infos[&def].clone();
        let sig = self.sig_of(&sig_info, &HashMap::new());
        let ir_ret = match &ret_kind {
            None => IrTy::Void,
            Some(Kind::Scalar(s)) => Self::wire(*s),
            Some(Kind::Text) => IrTy::Ptr,
            Some(_) if ret_address => IrTy::Ptr,
            Some(_) => match &ret_place {
                // The registers are loaded from where the returned address points.
                RetPlace::Regs(regs) => {
                    abi.result = regs.clone();
                    IrTy::Ptr
                }
                _ => IrTy::Void,
            },
        };

        let void = self.types.void;
        let mut state = FnState::empty(void);
        state.func = Func::new(name, &tys, ir_ret);
        state.func.c_callback = true;
        state.cur = Some(state.func.entry());
        let outer = std::mem::replace(&mut self.f, state);

        let entry = self.f.func.entry();
        let mut given = self.f.func.block_params(entry).to_vec().into_iter();
        let out = ret_address.then(|| given.next().unwrap_or(Value(0)));
        let given: Vec<Value> = given.collect();
        if lock {
            self.library_lock(OsKind::LibraryEnter);
        }

        // The pieces of each argument, by number.
        let mut pieces: Vec<Vec<(Part, Value)>> = vec![Vec::new(); kinds.len()];
        for (p, v) in placed.iter().zip(&given) {
            pieces[p.arg].push((p.part, *v));
        }
        let mut pieces = pieces.into_iter();
        let mut args = Vec::new();
        let result_slot =
            matches!(sig.ret_pass, RetPass::Sret | RetPass::Vec).then(|| self.slot_for(ret));
        args.extend(result_slot);
        let mut texts = Vec::new();
        for (p, (pass, _, _)) in params.iter().zip(&sig.params) {
            let first = pieces.next().unwrap_or_default();
            let value = match &p.kind {
                Kind::Scalar(s) => {
                    let v = self.narrow(first[0].1, *s);
                    args.push(v);
                    continue;
                }
                Kind::Text => {
                    let from = first[0].1;
                    let n = self.c_length(from);
                    let slot = self.slot_for(p.ty);
                    let none = self.i64c(0);
                    self.store_at(slot, 0, none);
                    self.store_at(slot, 8, n);
                    self.store_at(slot, 16, n);
                    let some = self.positive(n);
                    self.if_then_pub(some, |s| {
                        let copy = s.op(Op::Alloc(n), IrTy::Ptr);
                        s.emit(Op::MemCopy(copy, from, n), None, NOWHERE);
                        s.store_at(slot, 0, copy);
                    });
                    texts.push(slot);
                    slot
                }
                Kind::Slice => {
                    let from = first[0].1;
                    let count = pieces.next().unwrap_or_default()[0].1;
                    let zero = self.i64c(0);
                    let negative = self.op(Op::Cmp(CmpOp::Lt, count, zero), IrTy::Bool);
                    self.stop_if(negative, "a negative length from the caller");
                    let slot = self.slot_for(p.ty);
                    self.store_at(slot, 0, from);
                    self.store_at(slot, 8, count);
                    self.store_at(slot, 16, zero);
                    slot
                }
                Kind::Struct(t) => match first.first() {
                    Some((Part::Addr, at)) => *at,
                    _ => {
                        let size = self.layout(*t).size;
                        let slot = self.word_slot(size);
                        for (part, v) in first {
                            if let Part::Load(off, _) = part {
                                self.store_at(slot, off, v);
                            }
                        }
                        slot
                    }
                },
            };
            match pass {
                Pass::Skip => {}
                Pass::Ptr => args.push(value),
                Pass::Vec => {
                    let v = self.load_at(value, 0, IrTy::V2I64);
                    args.push(v);
                }
                Pass::Val(t) => {
                    let v = self.load_at(value, 0, *t);
                    args.push(v);
                }
            }
        }
        let called = self.emit(
            Op::Call(target, args),
            (sig.ir_ret != IrTy::Void).then_some(sig.ir_ret),
            NOWHERE,
        );
        for slot in texts {
            let cap = self.load_at(slot, 16, IrTy::I64);
            let owned = self.positive(cap);
            self.if_then_pub(owned, |s| {
                let data = s.load_at(slot, 0, IrTy::Ptr);
                s.emit(Op::Free(data, 0), None, NOWHERE);
            });
        }

        let result = match &ret_kind {
            None => None,
            Some(Kind::Scalar(s)) => {
                let signed = self.is_signed(ret);
                called.map(|v| match *s {
                    IrTy::Bool => {
                        let one =
                            self.op(Op::Const(IrTy::I32, crate::ir::Const::Int(1)), IrTy::I32);
                        let zero =
                            self.op(Op::Const(IrTy::I32, crate::ir::Const::Int(0)), IrTy::I32);
                        self.op(Op::Select(v, one, zero), IrTy::I32)
                    }
                    IrTy::Int(b) if b < 32 => {
                        let k = if signed {
                            CastKind::SExt
                        } else {
                            CastKind::ZExt
                        };
                        self.op(Op::Cast(k, v, IrTy::I32), IrTy::I32)
                    }
                    _ => v,
                })
            }
            Some(Kind::Text) => {
                // A copy that ends in a zero, which the caller owns.
                let from = result_slot.unwrap_or(Value(0));
                let n = self.load_at(from, 8, IrTy::I64);
                let one = self.i64c(1);
                let size = self.op(Op::Bin(BinOp::Add, n, one), IrTy::I64);
                let copy = self.op(Op::Alloc(size), IrTy::Ptr);
                let data = self.load_at(from, 0, IrTy::Ptr);
                let some = self.positive(n);
                self.if_then_pub(some, |s| {
                    s.emit(Op::MemCopy(copy, data, n), None, NOWHERE);
                });
                let end = self.op(Op::PtrAdd(copy, n), IrTy::Ptr);
                let nul = self.op(
                    Op::Const(IrTy::Int(8), crate::ir::Const::Int(0)),
                    IrTy::Int(8),
                );
                self.emit(Op::Store(end, nul), None, NOWHERE);
                let cap = self.load_at(from, 16, IrTy::I64);
                let owned = self.positive(cap);
                self.if_then_pub(owned, |s| {
                    s.emit(Op::Free(data, 0), None, NOWHERE);
                });
                Some(copy)
            }
            Some(_) => {
                let size = self.layout(ret).size;
                let slot = self.word_slot(size);
                match (result_slot, called) {
                    (Some(from), _) => self.copy_bytes(slot, from, size),
                    (None, Some(v)) => self.store_at(slot, 0, v),
                    (None, None) => {}
                }
                match out {
                    Some(to) => {
                        self.copy_bytes(to, slot, size);
                        Some(to)
                    }
                    None => Some(slot),
                }
            }
        };
        if lock {
            self.library_lock(OsKind::LibraryLeave);
        }
        // (A callback, not an export: see `has_callbacks`.)
        if name.ends_with(" as callback") {
            self.library_lock(OsKind::CallbackLeave);
        }
        self.terminate(Term::Return(result));
        let mut func = std::mem::replace(&mut self.f, outer).func;
        func.c_abi = Some(Box::new(abi));
        func.compact();
        self.module.add(func)
    }

    /// C passes a narrow value in the low bits of a 32-bit one and may leave the rest dirty.
    fn narrow(&mut self, v: Value, t: IrTy) -> Value {
        match t {
            IrTy::Bool => {
                let low = self.op(Op::Cast(CastKind::Trunc, v, IrTy::Int(8)), IrTy::Int(8));
                let zero = self.op(
                    Op::Const(IrTy::Int(8), crate::ir::Const::Int(0)),
                    IrTy::Int(8),
                );
                self.op(Op::Cmp(CmpOp::Ne, low, zero), IrTy::Bool)
            }
            IrTy::Int(b) if b < 32 => {
                self.op(Op::Cast(CastKind::Trunc, v, IrTy::Int(b)), IrTy::Int(b))
            }
            _ => v,
        }
    }

    /// `<symbol>_free(text)`: gives back the text an export returned.
    fn free_wrapper(&mut self, name: &str) -> FuncId {
        let void = self.types.void;
        let mut state = FnState::empty(void);
        state.func = Func::new(name, &[IrTy::Ptr], IrTy::Void);
        state.func.c_callback = true;
        state.cur = Some(state.func.entry());
        let outer = std::mem::replace(&mut self.f, state);
        let entry = self.f.func.entry();
        let text = self.f.func.block_params(entry)[0];
        if !self.module.concurrent {
            self.library_lock(OsKind::LibraryEnter);
        }
        let address = self.op(Op::Cast(CastKind::PtrToInt, text, IrTy::I64), IrTy::I64);
        let zero = self.i64c(0);
        let given = self.op(Op::Cmp(CmpOp::Ne, address, zero), IrTy::Bool);
        self.if_then_pub(given, |s| {
            s.emit(Op::Free(text, 0), None, NOWHERE);
        });
        if !self.module.concurrent {
            self.library_lock(OsKind::LibraryLeave);
        }
        self.terminate(Term::Return(None));
        let mut func = std::mem::replace(&mut self.f, outer).func;
        func.c_abi = Some(Box::new(CAbi {
            params: vec![AbiLoc::Int(0)],
            result: Vec::new(),
        }));
        func.compact();
        self.module.add(func)
    }
}
