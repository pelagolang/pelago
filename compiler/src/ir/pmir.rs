//! The `.pmir` form of a function: its IR as bytes, written and read back exactly.
//!
//! It is what the module cache stores ([`crate::mircache`]). Only the optimiser's view is kept: the
//! source variables (`Func::vars`) are for debuggers, which run unoptimised code, and are left out, as
//! is the C convention (`Func::c_abi`), which no pass reads or changes: the cache keeps the caller's.
//!
//! Source locations are written as numbers into a table of the function's distinct spans, in order of
//! first use, so a function that only moved in its file has the same bytes. The table is not part of
//! them: reading takes the table of the function being replaced.
//!
//! Numbers are LEB128. Reading never panics: bytes that are not a function give `None`.

use super::*;

/// The distinct spans of a function; number 0 is always "no location".
pub(crate) struct Spans(Vec<Span>, std::collections::HashMap<Span, u64>);

impl Spans {
    fn new() -> Spans {
        Spans(
            vec![Span::default()],
            std::collections::HashMap::from([(Span::default(), 0)]),
        )
    }

    fn id(&mut self, s: Span) -> u64 {
        let next = self.0.len() as u64;
        let id = *self.1.entry(s).or_insert(next);
        if id == next {
            self.0.push(s);
        }
        id
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    /// The locations in the order of their numbers.
    pub(crate) fn list(&self) -> &[Span] {
        &self.0
    }

    /// A table as [`Spans::list`] gave it, for reading.
    pub(crate) fn from_list(list: Vec<Span>) -> Spans {
        Spans(list, Default::default())
    }

    pub(crate) fn empty() -> Spans {
        Spans::new()
    }
}

/// Every variant of an enum without data, in a fixed order: the number written is the place here.
macro_rules! unit_enum {
    ($put:ident, $get:ident, $ty:ident, $($v:ident),+) => {
        fn $put(w: &mut W, v: $ty) {
            const ALL: &[$ty] = &[$($ty::$v),+];
            // A variant added to the enum and not to the list fails to build here.
            match v { $($ty::$v)|+ => {} }
            w.num(ALL.iter().position(|x| *x == v).unwrap_or(0) as u64);
        }
        fn $get(r: &mut R) -> Option<$ty> {
            const ALL: &[$ty] = &[$($ty::$v),+];
            ALL.get(r.num()? as usize).copied()
        }
    };
}

unit_enum!(
    put_bin, get_bin, BinOp, Add, Sub, Mul, Div, Rem, UDiv, URem, MulHi, UMulHi, And, Or, Xor, Shl,
    Shr, UShr
);
unit_enum!(put_cmp, get_cmp, CmpOp, Eq, Ne, Lt, Le, Gt, Ge, ULt, ULe, UGt, UGe);
unit_enum!(
    put_cast,
    get_cast,
    CastKind,
    ZExt,
    SExt,
    Trunc,
    IntToFloat,
    FloatToInt,
    FloatResize,
    PtrToInt,
    IntToPtr
);
unit_enum!(
    put_vbin, get_vbin, VBin, Build, Add, Sub, And, Or, Xor, AddB, AddH, AddS, SubB, SubH, SubS,
    FAddS, FSubS, FMulS, FDivS, FAddD, FSubD, FMulD, FDivD, QAddSB, QAddSH, QAddUB, QAddUH, QSubSB,
    QSubSH, QSubUB, QSubUH, MulH, FSqrtS, FSqrtD, UMinB, UMaxB, SMinH, SMaxH, FMinS, FMaxS, FMinD,
    FMaxD, EqB, EqH, EqS, GtB, GtH, GtS, FEqS, FLtS, FLeS, FEqD, FLtD, FLeD, PackH, PackS, ZipB,
    ZipH, MulS, SMinB, SMaxB, UMinH, UMaxH, SMinS, SMaxS, UMinS, UMaxS
);
unit_enum!(put_scan, get_scan, Scan, Text, Space);
unit_enum!(put_fun, get_fun, FUn, Sqrt, Floor, Ceil);
unit_enum!(put_bits, get_bits, BitFn, Ones, HighZeros, LowZeros, ByteSwap);

struct W<'a> {
    out: Vec<u8>,
    spans: &'a mut Spans,
}

impl W<'_> {
    fn num(&mut self, mut v: u64) {
        while v >= 0x80 {
            self.out.push(v as u8 | 0x80);
            v >>= 7;
        }
        self.out.push(v as u8);
    }
    fn bytes(&mut self, b: &[u8]) {
        self.num(b.len() as u64);
        self.out.extend_from_slice(b);
    }
    fn flag(&mut self, b: bool) {
        self.out.push(u8::from(b));
    }
    fn val(&mut self, v: Value) {
        self.num(u64::from(v.0));
    }
    fn vals(&mut self, v: &[Value]) {
        self.num(v.len() as u64);
        v.iter().for_each(|v| self.val(*v));
    }
    fn ty(&mut self, t: IrTy) {
        match t {
            IrTy::Int(b) => {
                self.num(0);
                self.num(u64::from(b));
            }
            IrTy::F32 => self.num(1),
            IrTy::F64 => self.num(2),
            IrTy::Bool => self.num(3),
            IrTy::Ptr => self.num(4),
            IrTy::Void => self.num(5),
            IrTy::V2I64 => self.num(6),
            IrTy::Lanes { bytes, mask, out } => {
                self.num(7);
                self.num(u64::from(bytes) << 2 | u64::from(mask) << 1 | u64::from(out));
            }
        }
    }
    fn tys(&mut self, v: &[IrTy]) {
        self.num(v.len() as u64);
        v.iter().for_each(|t| self.ty(*t));
    }
    fn span(&mut self, s: Span) {
        let id = self.spans.id(s);
        self.num(id);
    }
    fn mark(&mut self, m: Option<(u32, Span)>) {
        self.flag(m.is_some());
        if let Some((file, s)) = m {
            self.num(u64::from(file));
            self.span(s);
        }
    }
    fn target(&mut self, t: &Target) {
        self.num(u64::from(t.block.0));
        self.vals(&t.args);
    }

    fn op(&mut self, op: &Op) {
        let tag = |w: &mut Self, t: u64| w.num(t);
        match op {
            Op::Const(t, c) => {
                tag(self, 0);
                self.ty(*t);
                match c {
                    Const::Int(v) => {
                        self.num(0);
                        self.out.extend_from_slice(&v.to_le_bytes());
                    }
                    Const::Float(v) => {
                        self.num(1);
                        self.out.extend_from_slice(&v.to_bits().to_le_bytes());
                    }
                    Const::Bool(v) => {
                        self.num(2);
                        self.flag(*v);
                    }
                }
            }
            Op::Bin(o, a, b) => {
                tag(self, 1);
                put_bin(self, *o);
                self.val(*a);
                self.val(*b);
            }
            Op::Checked(o, s, a, b) => {
                tag(self, 2);
                put_bin(self, *o);
                self.flag(*s);
                self.val(*a);
                self.val(*b);
            }
            Op::CheckedIf(o, s, test, a, b) => {
                tag(self, 3);
                put_bin(self, *o);
                self.flag(*s);
                match test {
                    Test::Bool(c, want) => {
                        self.num(0);
                        self.val(*c);
                        self.flag(*want);
                    }
                    Test::Cmp(c, x, y) => {
                        self.num(1);
                        put_cmp(self, *c);
                        self.val(*x);
                        self.val(*y);
                    }
                }
                self.val(*a);
                self.val(*b);
            }
            Op::Cmp(o, a, b) => {
                tag(self, 4);
                put_cmp(self, *o);
                self.val(*a);
                self.val(*b);
            }
            Op::Select(a, b, c) => {
                tag(self, 5);
                self.vals(&[*a, *b, *c]);
            }
            Op::Fma(a, b, c) => {
                tag(self, 6);
                self.vals(&[*a, *b, *c]);
            }
            Op::Neg(a) => {
                tag(self, 7);
                self.val(*a);
            }
            Op::FUn(o, a) => {
                tag(self, 8);
                put_fun(self, *o);
                self.val(*a);
            }
            Op::Bits(o, a) => {
                tag(self, 34);
                put_bits(self, *o);
                self.val(*a);
            }
            Op::ScanSet(a, b) => {
                tag(self, 31);
                self.val(*a);
                self.val(*b);
            }
            Op::Scan(o, a) => {
                tag(self, 9);
                put_scan(self, *o);
                self.val(*a);
            }
            Op::Not(a) => {
                tag(self, 10);
                self.val(*a);
            }
            Op::VUn(o, a) => {
                tag(self, 11);
                match o {
                    VUn::Splat => self.num(0),
                    VUn::Shl(n) => {
                        self.num(1);
                        self.num(u64::from(*n));
                    }
                    VUn::UShr(n) => {
                        self.num(2);
                        self.num(u64::from(*n));
                    }
                    VUn::ReduceAdd => self.num(3),
                }
                self.val(*a);
            }
            Op::VecWide(k, a, b) => {
                tag(self, 35);
                self.num(u64::from(*k));
                self.val(*a);
                self.val(*b);
            }
            Op::VBin(o, a, b) => {
                tag(self, 12);
                put_vbin(self, *o);
                self.val(*a);
                self.val(*b);
            }
            Op::Cast(k, a, t) => {
                tag(self, 13);
                put_cast(self, *k);
                self.val(*a);
                self.ty(*t);
            }
            Op::Call(f, args) => {
                tag(self, 14);
                self.num(u64::from(f.0));
                self.vals(args);
            }
            Op::Slot(size, align) => {
                tag(self, 15);
                self.num(u64::from(*size));
                self.num(u64::from(*align));
            }
            Op::PtrAdd(a, b) => {
                tag(self, 16);
                self.val(*a);
                self.val(*b);
            }
            Op::MemCopy(a, b, c) => {
                tag(self, 17);
                self.vals(&[*a, *b, *c]);
            }
            Op::DataAddr(n) => {
                tag(self, 18);
                self.num(u64::from(*n));
            }
            Op::FuncAddr(f) => {
                tag(self, 19);
                self.num(u64::from(f.0));
            }
            Op::CallPtr(params, ret, f, args) => {
                tag(self, 20);
                self.tys(params);
                self.ty(*ret);
                self.val(*f);
                self.vals(args);
            }
            Op::Print(a, b) => {
                tag(self, 21);
                self.val(*a);
                self.val(*b);
            }
            Op::Load(t, a) => {
                tag(self, 22);
                self.ty(*t);
                self.val(*a);
            }
            Op::Store(a, b) => {
                tag(self, 23);
                self.val(*a);
                self.val(*b);
            }
            Op::Alloc(a) => {
                tag(self, 24);
                self.val(*a);
            }
            Op::Realloc(a, b) => {
                tag(self, 25);
                self.val(*a);
                self.val(*b);
            }
            Op::Free(a, n) => {
                tag(self, 26);
                self.val(*a);
                self.num(u64::from(*n));
            }
            Op::CtxInit(a, b, c, d) => {
                tag(self, 27);
                self.vals(&[*a, *b, *c, *d]);
            }
            Op::CtxSwitch(a, b) => {
                tag(self, 28);
                self.val(*a);
                self.val(*b);
            }
            Op::Os(k, a, b, c) => {
                tag(self, 29);
                self.num(OsKind::ALL.iter().position(|x| x == k).unwrap_or(0) as u64);
                self.vals(&[*a, *b, *c]);
            }
            Op::CallForeign(n, args) => {
                tag(self, 30);
                self.num(u64::from(*n));
                self.vals(args);
            }
            Op::Asm(a, p) => {
                tag(self, 33);
                self.bytes(&a.code);
                self.num(a.operands.len() as u64);
                for o in &a.operands {
                    self.num(
                        u64::from(o.reg) | u64::from(o.float) << 8 | u64::from(o.changed) << 9,
                    );
                }
                self.num(u64::from(a.int_used));
                self.num(u64::from(a.float_used));
                self.vals(&[*p]);
            }
            Op::ForeignAddr(n) => {
                tag(self, 32);
                self.num(u64::from(*n));
            }
        }
    }
}

/// The bytes of `f`, and the table its locations are numbered by.
pub(crate) fn write(f: &Func) -> (Vec<u8>, Spans) {
    let mut spans = Spans::new();
    let out = write_with(f, &mut spans);
    (out, spans)
}

/// The same with a table that may already hold locations: the numbers it gave stay.
pub(crate) fn write_with(f: &Func, spans: &mut Spans) -> Vec<u8> {
    let mut w = W {
        out: Vec::new(),
        spans,
    };
    w.bytes(f.name.as_bytes());
    w.tys(&f.params);
    w.ty(f.ret);
    w.tys(&f.values);
    w.num(f.insts.len() as u64);
    for i in &f.insts {
        w.flag(i.result.is_some());
        if let Some(v) = i.result {
            w.val(v);
        }
        w.op(&i.op);
        w.span(i.span);
    }
    w.num(f.blocks.len() as u64);
    for b in &f.blocks {
        w.vals(&b.params);
        w.num(b.insts.len() as u64);
        b.insts.iter().for_each(|i| w.num(*i as u64));
        match &b.term {
            None => w.num(0),
            Some(Term::Jump(t)) => {
                w.num(1);
                w.target(t);
            }
            Some(Term::Branch(c, a, b)) => {
                w.num(2);
                w.val(*c);
                w.target(a);
                w.target(b);
            }
            Some(Term::Return(v)) => {
                w.num(3);
                w.flag(v.is_some());
                if let Some(v) = v {
                    w.val(*v);
                }
            }
            Some(Term::Stop(msg, s)) => {
                w.num(4);
                w.bytes(msg.as_bytes());
                w.span(*s);
            }
            Some(Term::Unreachable) => w.num(5),
        }
        w.flag(b.tail);
        w.flag(b.slow);
    }
    w.mark(f.checkfree);
    w.mark(f.inline_always);
    w.mark(f.leaf);
    f.promises.iter().for_each(|&p| w.mark(p));
    w.flag(f.boundary);
    w.flag(f.c_callback);
    w.vals(&f.let_ptrs);
    let mut frozen: Vec<usize> = f.frozen.iter().copied().collect();
    frozen.sort_unstable();
    w.num(frozen.len() as u64);
    frozen.iter().for_each(|i| w.num(*i as u64));
    w.out
}

struct R<'a> {
    b: &'a [u8],
    spans: &'a Spans,
}

impl<'a> R<'a> {
    fn byte(&mut self) -> Option<u8> {
        let (&first, rest) = self.b.split_first()?;
        self.b = rest;
        Some(first)
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.b.len() {
            return None;
        }
        let (head, rest) = self.b.split_at(n);
        self.b = rest;
        Some(head)
    }
    fn num(&mut self) -> Option<u64> {
        let mut v = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            v |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }
    fn u32(&mut self) -> Option<u32> {
        u32::try_from(self.num()?).ok()
    }
    fn index(&mut self) -> Option<usize> {
        usize::try_from(self.num()?).ok()
    }
    /// A list; its length cannot pass the bytes left, so a bad one does not ask for memory.
    fn list<T>(&mut self, mut one: impl FnMut(&mut Self) -> Option<T>) -> Option<Vec<T>> {
        let n = self.index()?;
        if n > self.b.len() {
            return None;
        }
        (0..n).map(|_| one(self)).collect()
    }
    fn string(&mut self) -> Option<String> {
        let n = self.index()?;
        String::from_utf8(self.take(n)?.to_vec()).ok()
    }
    fn flag(&mut self) -> Option<bool> {
        match self.byte()? {
            0 => Some(false),
            1 => Some(true),
            _ => None,
        }
    }
    fn val(&mut self) -> Option<Value> {
        self.u32().map(Value)
    }
    fn vals(&mut self) -> Option<Vec<Value>> {
        self.list(R::val)
    }
    fn some<const N: usize>(&mut self) -> Option<[Value; N]> {
        self.vals()?.try_into().ok()
    }
    fn ty(&mut self) -> Option<IrTy> {
        Some(match self.num()? {
            0 => IrTy::Int(u8::try_from(self.num()?).ok()?),
            1 => IrTy::F32,
            2 => IrTy::F64,
            3 => IrTy::Bool,
            4 => IrTy::Ptr,
            5 => IrTy::Void,
            6 => IrTy::V2I64,
            7 => {
                let n = self.num()?;
                IrTy::Lanes {
                    bytes: u8::try_from(n >> 2).ok()?,
                    mask: n & 2 != 0,
                    out: n & 1 != 0,
                }
            }
            _ => return None,
        })
    }
    fn span(&mut self) -> Option<Span> {
        let i = self.index()?;
        self.spans.0.get(i).copied()
    }
    fn mark(&mut self) -> Option<Option<(u32, Span)>> {
        Some(if self.flag()? {
            Some((self.u32()?, self.span()?))
        } else {
            None
        })
    }
    fn target(&mut self) -> Option<Target> {
        Some(Target {
            block: BlockId(self.u32()?),
            args: self.vals()?,
        })
    }

    fn op(&mut self) -> Option<Op> {
        Some(match self.num()? {
            0 => {
                let t = self.ty()?;
                let c = match self.num()? {
                    0 => Const::Int(i128::from_le_bytes(self.take(16)?.try_into().ok()?)),
                    1 => Const::Float(f64::from_bits(u64::from_le_bytes(
                        self.take(8)?.try_into().ok()?,
                    ))),
                    2 => Const::Bool(self.flag()?),
                    _ => return None,
                };
                Op::Const(t, c)
            }
            1 => Op::Bin(get_bin(self)?, self.val()?, self.val()?),
            2 => Op::Checked(get_bin(self)?, self.flag()?, self.val()?, self.val()?),
            3 => {
                let (o, s) = (get_bin(self)?, self.flag()?);
                let test = match self.num()? {
                    0 => Test::Bool(self.val()?, self.flag()?),
                    1 => Test::Cmp(get_cmp(self)?, self.val()?, self.val()?),
                    _ => return None,
                };
                Op::CheckedIf(o, s, test, self.val()?, self.val()?)
            }
            4 => Op::Cmp(get_cmp(self)?, self.val()?, self.val()?),
            5 => {
                let [a, b, c] = self.some()?;
                Op::Select(a, b, c)
            }
            6 => {
                let [a, b, c] = self.some()?;
                Op::Fma(a, b, c)
            }
            7 => Op::Neg(self.val()?),
            8 => Op::FUn(get_fun(self)?, self.val()?),
            34 => Op::Bits(get_bits(self)?, self.val()?),
            35 => Op::VecWide(u8::try_from(self.num()?).ok()?, self.val()?, self.val()?),
            31 => Op::ScanSet(self.val()?, self.val()?),
            9 => Op::Scan(get_scan(self)?, self.val()?),
            10 => Op::Not(self.val()?),
            11 => {
                let o = match self.num()? {
                    0 => VUn::Splat,
                    1 => VUn::Shl(u8::try_from(self.num()?).ok()?),
                    2 => VUn::UShr(u8::try_from(self.num()?).ok()?),
                    3 => VUn::ReduceAdd,
                    _ => return None,
                };
                Op::VUn(o, self.val()?)
            }
            12 => Op::VBin(get_vbin(self)?, self.val()?, self.val()?),
            13 => Op::Cast(get_cast(self)?, self.val()?, self.ty()?),
            14 => Op::Call(FuncId(self.u32()?), self.vals()?),
            15 => Op::Slot(self.u32()?, self.u32()?),
            16 => Op::PtrAdd(self.val()?, self.val()?),
            17 => {
                let [a, b, c] = self.some()?;
                Op::MemCopy(a, b, c)
            }
            18 => Op::DataAddr(self.u32()?),
            19 => Op::FuncAddr(FuncId(self.u32()?)),
            20 => Op::CallPtr(self.list(R::ty)?, self.ty()?, self.val()?, self.vals()?),
            21 => Op::Print(self.val()?, self.val()?),
            22 => Op::Load(self.ty()?, self.val()?),
            23 => Op::Store(self.val()?, self.val()?),
            24 => Op::Alloc(self.val()?),
            25 => Op::Realloc(self.val()?, self.val()?),
            26 => Op::Free(self.val()?, self.u32()?),
            27 => {
                let [a, b, c, d] = self.some()?;
                Op::CtxInit(a, b, c, d)
            }
            28 => Op::CtxSwitch(self.val()?, self.val()?),
            29 => {
                let k = *OsKind::ALL.get(self.index()?)?;
                let [a, b, c] = self.some()?;
                Op::Os(k, a, b, c)
            }
            30 => Op::CallForeign(self.u32()?, self.vals()?),
            32 => Op::ForeignAddr(self.u32()?),
            33 => {
                let n = self.index()?;
                let code = self.take(n)?.to_vec();
                let operands = self.list(|r| {
                    let v = r.num()?;
                    Some(AsmReg {
                        reg: v as u8,
                        float: v & 0x100 != 0,
                        changed: v & 0x200 != 0,
                    })
                })?;
                let (int_used, float_used) = (self.u32()?, self.u32()?);
                let [p] = self.some()?;
                Op::Asm(
                    Box::new(AsmBlock {
                        code,
                        operands,
                        int_used,
                        float_used,
                    }),
                    p,
                )
            }
            _ => return None,
        })
    }
}

/// Reads what [`write`] made, with the locations of `spans`. The variables are left empty.
pub(crate) fn read(bytes: &[u8], spans: &Spans) -> Option<Func> {
    let mut r = R { b: bytes, spans };
    let name = r.string()?;
    let params = r.list(R::ty)?;
    let ret = r.ty()?;
    let values = r.list(R::ty)?;
    let insts = r.list(|r| {
        let result = if r.flag()? { Some(r.val()?) } else { None };
        Some(Inst {
            result,
            op: r.op()?,
            span: r.span()?,
        })
    })?;
    let blocks = r.list(|r| {
        let params = r.vals()?;
        let insts = r.list(R::index)?;
        let term = match r.num()? {
            0 => None,
            1 => Some(Term::Jump(r.target()?)),
            2 => Some(Term::Branch(r.val()?, r.target()?, r.target()?)),
            3 => Some(Term::Return(if r.flag()? { Some(r.val()?) } else { None })),
            4 => Some(Term::Stop(r.string()?, r.span()?)),
            5 => Some(Term::Unreachable),
            _ => return None,
        };
        Some(Block {
            params,
            insts,
            term,
            tail: r.flag()?,
            slow: r.flag()?,
        })
    })?;
    let f = Func {
        name,
        params,
        ret,
        values,
        blocks,
        insts,
        checkfree: r.mark()?,
        inline_always: r.mark()?,
        leaf: r.mark()?,
        promises: [r.mark()?, r.mark()?, r.mark()?],
        boundary: r.flag()?,
        dyn_calls: Default::default(),
        c_callback: r.flag()?,
        c_abi: None,
        let_ptrs: r.vals()?,
        frozen: r.list(R::index)?.into_iter().collect(),
        vars: Vec::new(),
    };
    r.b.is_empty().then_some(f)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Func {
        let at = |line| Span::at(1, line);
        Func {
            name: "main.f".into(),
            params: vec![IrTy::I64],
            ret: IrTy::I64,
            values: vec![IrTy::I64, IrTy::I64],
            blocks: vec![Block {
                params: vec![Value(0)],
                insts: vec![0],
                term: Some(Term::Return(Some(Value(1)))),
                tail: false,
                slow: true,
            }],
            insts: vec![Inst {
                result: Some(Value(1)),
                op: Op::Checked(BinOp::Add, true, Value(0), Value(0)),
                span: at(3),
            }],
            checkfree: None,
            inline_always: Some((2, at(9))),
            leaf: None,
            promises: [None; 3],
            boundary: false,
            dyn_calls: Default::default(),
            c_abi: None,
            c_callback: false,
            let_ptrs: Vec::new(),
            frozen: Default::default(),
            vars: Vec::new(),
        }
    }

    #[test]
    fn a_function_reads_back_as_written() {
        let f = sample();
        let (bytes, spans) = write(&f);
        let g = read(&bytes, &spans).unwrap();
        assert_eq!(format!("{f:?}"), format!("{g:?}"));
    }

    #[test]
    fn a_moved_function_has_the_same_bytes() {
        let f = sample();
        let mut g = sample();
        g.insts[0].span = Span::at(1, 30);
        g.inline_always = Some((2, Span::at(1, 90)));
        assert_eq!(write(&f).0, write(&g).0);
    }

    #[test]
    fn damaged_bytes_are_refused_without_a_panic() {
        let (bytes, spans) = write(&sample());
        for cut in 0..bytes.len() {
            assert!(read(&bytes[..cut], &spans).is_none());
        }
        for i in 0..bytes.len() {
            for flip in [1u8, 0x80, 0xff] {
                let mut bad = bytes.clone();
                bad[i] ^= flip;
                let _ = read(&bad, &spans);
            }
        }
    }
}
