//! Types, as the checker sees them.
//!
//! Types are interned: equal types have the same [`Ty`] id, so comparing is a number compare.
//! Inference variables live in the same table and are solved by unification, with a trail so a
//! failed attempt can be undone (used when trying several `impl`s).

use crate::ast::Mode;
use crate::resolve::DefId;
use crate::span::Span;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Ty(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum IntKind {
    I8,
    I16,
    I32,
    I64,
    I128,
    I256,
    U8,
    U16,
    U32,
    U64,
    U128,
    U256,
}

impl IntKind {
    pub const fn bits(self) -> u32 {
        match self {
            IntKind::I8 | IntKind::U8 => 8,
            IntKind::I16 | IntKind::U16 => 16,
            IntKind::I32 | IntKind::U32 => 32,
            IntKind::I64 | IntKind::U64 => 64,
            IntKind::I128 | IntKind::U128 => 128,
            IntKind::I256 | IntKind::U256 => 256,
        }
    }

    pub const fn signed(self) -> bool {
        matches!(
            self,
            IntKind::I8
                | IntKind::I16
                | IntKind::I32
                | IntKind::I64
                | IntKind::I128
                | IntKind::I256
        )
    }

    pub const fn name(self) -> &'static str {
        match self {
            IntKind::I8 => "int8",
            IntKind::I16 => "int16",
            IntKind::I32 => "int32",
            IntKind::I64 => "int",
            IntKind::U8 => "uint8",
            IntKind::U16 => "uint16",
            IntKind::U32 => "uint32",
            IntKind::U64 => "uint64",
            IntKind::I128 => "int128",
            IntKind::U128 => "uint128",
            IntKind::I256 => "int256",
            IntKind::U256 => "uint256",
        }
    }

    /// How many 64-bit words a value of this type takes when it is wider than a machine word, else 0.
    pub const fn words(self) -> u32 {
        if self.bits() > 64 {
            self.bits() / 64
        } else {
            0
        }
    }

    /// Does the value `magnitude` (negated if `negative`) fit?
    pub fn fits(self, magnitude: u128, negative: bool) -> bool {
        // Literals are read as `u128`, so 256-bit types accept what a `u128` can hold.
        let bits = self.bits().min(128);
        if self.signed() {
            let max = (1u128 << (bits - 1)) - 1;
            if negative {
                magnitude <= max + 1
            } else {
                magnitude <= max
            }
        } else {
            (!negative || magnitude == 0) && (bits == 128 || magnitude < (1u128 << bits))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FloatKind {
    F16,
    F32,
    F64,
    F128,
    F256,
}

impl FloatKind {
    pub const fn bits(self) -> u32 {
        match self {
            FloatKind::F16 => 16,
            FloatKind::F32 => 32,
            FloatKind::F64 => 64,
            FloatKind::F128 => 128,
            FloatKind::F256 => 256,
        }
    }

    /// Floats the machine has no instructions for: they are done in software (`softfloat.pel`).
    pub const fn soft(self) -> bool {
        matches!(self, FloatKind::F16 | FloatKind::F128 | FloatKind::F256)
    }

    /// `(exponent bits, fraction bits)` of the IEEE 754 binary format.
    pub const fn format(self) -> (u32, u32) {
        match self {
            FloatKind::F16 => (5, 10),
            FloatKind::F32 => (8, 23),
            FloatKind::F64 => (11, 52),
            FloatKind::F128 => (15, 112),
            FloatKind::F256 => (19, 236),
        }
    }

    /// Bytes in memory, and 64-bit words in the working copy.
    pub const fn bytes(self) -> u32 {
        self.bits() / 8
    }

    pub const fn words(self) -> u32 {
        if self.bits() <= 64 {
            1
        } else {
            self.bits() / 64
        }
    }
}

/// The length of a fixed array: known, a `meta` parameter, or not worked out.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum ArrayLen {
    Known(u64),
    /// A length that is a type-level term: a `meta N` parameter, an inference variable for one, or a known value.
    Term(Ty),
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ParamTy {
    pub mode: Option<Mode>,
    pub ty: Ty,
}

#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum TyKind {
    Int(IntKind),
    Float(FloatKind),
    Bool,
    Char,
    /// `string`: owned text.
    String,
    /// `str`: a view of text.
    Str,
    Void,
    /// The type of expressions that never finish (`return`, `panic(...)`).
    Never,
    /// The catch-all `error` type.
    Error,
    /// A struct, obj or enum, with its type arguments.
    Adt(DefId, Vec<Ty>),
    /// A generic parameter, inside the generic item.
    Param(DefId),
    /// A compile-time number given as a generic argument (`zeros<8>`).
    Const(i128),
    /// Arithmetic on compile-time numbers (`N + 1`, `N * 2`); folds to a `Const` once both sides are known.
    ConstOp(u8, Ty, Ty),
    List(Ty),
    /// `[T..]` or `slice<T>`: a window onto part of a list or array. It owns nothing and cannot be stored
    /// or returned; it has the layout of a list header, and its length cannot change.
    Slice(Ty),
    Array(Ty, ArrayLen),
    /// `soa<T>`: one column per field of `T` (the length is the block size of `soa<T, N>`, or unknown).
    Soa(Ty, ArrayLen),
    Tuple(Vec<Ty>),
    /// `(A, B; N)`
    AltTuple(Vec<Ty>, ArrayLen),
    Option(Ty),
    Result(Ty, Ty),
    Map(Ty, Ty),
    Set(Ty),
    Range(Ty),
    Iter(Ty),
    Box(Ty),
    /// parameters, return type, `once` (callable once; calling consumes it)
    Fn(Vec<ParamTy>, Ty, bool),
    /// `ptr`: a raw address, used by the library (`unsafe`).
    Ptr,
    /// `ext "C" fn(..) -> R`: the address of a function with C's calling convention.
    CFn(Vec<Ty>, Ty),
    /// `any iface`
    Any(DefId),
    /// An inference variable.
    Var(u32),
    /// Something that already failed or is not modelled yet: unifies with everything quietly.
    Unknown,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VarKind {
    General,
    /// An integer literal's type until it is known: any integer type, `int` by default.
    Int,
    /// A float literal's type until it is known.
    Float,
}

#[derive(Clone)]
pub struct TypeTable {
    kinds: Vec<TyKind>,
    map: HashMap<TyKind, Ty>,
    bind: Vec<Option<Ty>>,
    var_kind: Vec<VarKind>,
    var_origin: Vec<Span>,
    trail: Vec<u32>,
    /// Type parameters bounded by `floating` or `integer`: a literal may take their type.
    pub float_params: HashSet<DefId>,
    pub int_params: HashSet<DefId>,
    /// The bytes a scalable vector (`lanes<T>`) holds: 0 while types are checked, where the number of lanes
    /// stays a term of its own, and set by lowering, which needs the number.
    pub scalable_bytes: u64,
    pub unknown: Ty,
    pub void: Ty,
    pub never: Ty,
    pub bool_: Ty,
    pub int: Ty,
    pub float: Ty,
    pub string: Ty,
    pub str_: Ty,
    pub char_: Ty,
    pub error: Ty,
}

/// The `ConstOp` that stands for the number of lanes of a scalable vector.
pub const SCALABLE: u8 = b'v';

impl Default for TypeTable {
    fn default() -> TypeTable {
        TypeTable::new()
    }
}

impl TypeTable {
    pub fn new() -> TypeTable {
        let mut t = TypeTable {
            kinds: Vec::new(),
            map: HashMap::new(),
            bind: Vec::new(),
            var_kind: Vec::new(),
            var_origin: Vec::new(),
            trail: Vec::new(),
            float_params: HashSet::new(),
            int_params: HashSet::new(),
            scalable_bytes: 0,
            unknown: Ty(0),
            void: Ty(0),
            never: Ty(0),
            bool_: Ty(0),
            int: Ty(0),
            float: Ty(0),
            string: Ty(0),
            str_: Ty(0),
            char_: Ty(0),
            error: Ty(0),
        };
        t.unknown = t.mk(TyKind::Unknown);
        t.void = t.mk(TyKind::Void);
        t.never = t.mk(TyKind::Never);
        t.bool_ = t.mk(TyKind::Bool);
        t.int = t.mk(TyKind::Int(IntKind::I64));
        t.float = t.mk(TyKind::Float(FloatKind::F64));
        t.string = t.mk(TyKind::String);
        t.str_ = t.mk(TyKind::Str);
        t.char_ = t.mk(TyKind::Char);
        t.error = t.mk(TyKind::Error);
        t
    }

    pub fn mk(&mut self, k: TyKind) -> Ty {
        if let Some(&t) = self.map.get(&k) {
            return t;
        }
        let t = Ty(self.kinds.len() as u32);
        self.kinds.push(k.clone());
        self.map.insert(k, t);
        t
    }

    /// The kind of a type, without following inference variables.
    pub fn kind(&self, t: Ty) -> &TyKind {
        &self.kinds[t.0 as usize]
    }

    /// The type with solved variables followed one level.
    pub fn shallow(&self, mut t: Ty) -> Ty {
        while let TyKind::Var(v) = self.kinds[t.0 as usize] {
            match self.bind[v as usize] {
                Some(next) => t = next,
                None => break,
            }
        }
        t
    }

    pub fn kind_of(&self, t: Ty) -> &TyKind {
        self.kind(self.shallow(t))
    }

    pub fn fresh(&mut self, kind: VarKind, origin: Span) -> Ty {
        let v = self.bind.len() as u32;
        self.bind.push(None);
        self.var_kind.push(kind);
        self.var_origin.push(origin);
        self.mk(TyKind::Var(v))
    }

    pub fn var_info(&self, t: Ty) -> Option<(VarKind, Span)> {
        match self.kind_of(t) {
            TyKind::Var(v) => Some((self.var_kind[*v as usize], self.var_origin[*v as usize])),
            _ => None,
        }
    }

    pub fn is_unknown(&self, t: Ty) -> bool {
        matches!(self.kind_of(t), TyKind::Unknown)
    }

    pub fn int_kind(&self, t: Ty) -> Option<IntKind> {
        match self.kind_of(t) {
            TyKind::Int(k) => Some(*k),
            _ => None,
        }
    }

    // ---- Constructors ---------------------------------------------------------------------

    pub fn list(&mut self, e: Ty) -> Ty {
        self.mk(TyKind::List(e))
    }
    pub fn option(&mut self, e: Ty) -> Ty {
        self.mk(TyKind::Option(e))
    }
    pub fn result(&mut self, t: Ty, e: Ty) -> Ty {
        self.mk(TyKind::Result(t, e))
    }
    pub fn tuple(&mut self, ts: Vec<Ty>) -> Ty {
        self.mk(TyKind::Tuple(ts))
    }

    // ---- Unification ----------------------------------------------------------------------

    pub fn snapshot(&self) -> usize {
        self.trail.len()
    }

    pub fn rollback(&mut self, mark: usize) {
        while self.trail.len() > mark {
            if let Some(v) = self.trail.pop() {
                self.bind[v as usize] = None;
            }
        }
    }

    fn occurs(&self, v: u32, t: Ty) -> bool {
        let t = self.shallow(t);
        match self.kind(t) {
            TyKind::Var(w) => *w == v,
            TyKind::Adt(_, args) | TyKind::Tuple(args) | TyKind::AltTuple(args, _) => {
                args.iter().any(|a| self.occurs(v, *a))
            }
            TyKind::List(a)
            | TyKind::Slice(a)
            | TyKind::Option(a)
            | TyKind::Set(a)
            | TyKind::Range(a)
            | TyKind::Iter(a)
            | TyKind::Box(a) => self.occurs(v, *a),
            TyKind::Array(a, n) | TyKind::Soa(a, n) => {
                self.occurs(v, *a) || matches!(n, ArrayLen::Term(t) if self.occurs(v, *t))
            }
            TyKind::Result(a, b) | TyKind::Map(a, b) | TyKind::ConstOp(_, a, b) => {
                self.occurs(v, *a) || self.occurs(v, *b)
            }
            TyKind::Fn(ps, r, _) => ps.iter().any(|p| self.occurs(v, p.ty)) || self.occurs(v, *r),
            TyKind::CFn(ps, r) => ps.iter().any(|p| self.occurs(v, *p)) || self.occurs(v, *r),
            _ => false,
        }
    }

    fn bind_var(&mut self, v: u32, t: Ty) -> bool {
        // Literal variables only accept their own kind of type.
        let t = self.shallow(t);
        match (self.var_kind[v as usize], self.kind(t).clone()) {
            (VarKind::General, TyKind::Var(w)) if w == v => return true,
            (VarKind::General, _) => {
                if self.occurs(v, t) {
                    return false;
                }
            }
            (VarKind::Int, TyKind::Int(_)) | (VarKind::Float, TyKind::Float(_)) => {}
            (VarKind::Int, TyKind::Param(d)) if self.int_params.contains(&d) => {}
            (VarKind::Float, TyKind::Param(d)) if self.float_params.contains(&d) => {}
            (k, TyKind::Var(w)) => {
                if w == v {
                    return true;
                }
                // Two variables: the more specific kind survives.
                let other = self.var_kind[w as usize];
                match (k, other) {
                    (a, b) if a == b => {}
                    (_, VarKind::General) => {
                        // Bind the general one to us instead.
                        self.bind[w as usize] = Some(self.kinds_ty_of_var(v));
                        self.trail.push(w);
                        return true;
                    }
                    (VarKind::General, _) => {}
                    _ => return false,
                }
            }
            (_, TyKind::Unknown) => return true,
            _ => return false,
        }
        self.bind[v as usize] = Some(t);
        self.trail.push(v);
        true
    }

    fn kinds_ty_of_var(&mut self, v: u32) -> Ty {
        self.mk(TyKind::Var(v))
    }

    /// Makes `a` and `b` the same type if possible. On failure, partial progress is undone.
    pub fn unify(&mut self, a: Ty, b: Ty) -> bool {
        let mark = self.snapshot();
        if self.unify_inner(a, b) {
            true
        } else {
            self.rollback(mark);
            false
        }
    }

    fn unify_inner(&mut self, a: Ty, b: Ty) -> bool {
        let a = self.shallow(a);
        let b = self.shallow(b);
        if a == b {
            return true;
        }
        let ka = self.kind(a).clone();
        let kb = self.kind(b).clone();
        match (&ka, &kb) {
            (TyKind::Unknown, _) | (_, TyKind::Unknown) => true,
            (TyKind::Var(v), _) => self.bind_var(*v, b),
            (_, TyKind::Var(w)) => self.bind_var(*w, a),
            (TyKind::Adt(d1, a1), TyKind::Adt(d2, a2)) => d1 == d2 && self.unify_all(a1, a2),
            (TyKind::List(x), TyKind::List(y))
            | (TyKind::Slice(x), TyKind::Slice(y))
            | (TyKind::Option(x), TyKind::Option(y))
            | (TyKind::Set(x), TyKind::Set(y))
            | (TyKind::Range(x), TyKind::Range(y))
            | (TyKind::Iter(x), TyKind::Iter(y))
            | (TyKind::Box(x), TyKind::Box(y)) => self.unify_inner(*x, *y),
            (TyKind::Array(x, n), TyKind::Array(y, m)) | (TyKind::Soa(x, n), TyKind::Soa(y, m)) => {
                self.unify_len(*n, *m) && self.unify_inner(*x, *y)
            }
            (TyKind::Tuple(x), TyKind::Tuple(y)) => self.unify_all(x, y),
            (TyKind::ConstOp(o1, x1, y1), TyKind::ConstOp(o2, x2, y2)) => {
                o1 == o2 && self.unify_inner(*x1, *x2) && self.unify_inner(*y1, *y2)
            }
            (TyKind::ConstOp(op, x, y), TyKind::Const(k))
            | (TyKind::Const(k), TyKind::ConstOp(op, x, y)) => self.solve_const_op(*op, *x, *y, *k),
            (TyKind::AltTuple(x, n), TyKind::AltTuple(y, m)) => {
                self.unify_len(*n, *m) && self.unify_all(x, y)
            }
            (TyKind::Result(t1, e1), TyKind::Result(t2, e2))
            | (TyKind::Map(t1, e1), TyKind::Map(t2, e2)) => {
                self.unify_inner(*t1, *t2) && self.unify_inner(*e1, *e2)
            }
            (TyKind::Fn(p1, r1, o1), TyKind::Fn(p2, r2, o2)) => {
                o1 == o2
                    && p1.len() == p2.len()
                    && p1
                        .iter()
                        .zip(p2.iter())
                        .all(|(x, y)| x.mode == y.mode && self.unify_inner(x.ty, y.ty))
                    && self.unify_inner(*r1, *r2)
            }
            (TyKind::CFn(p1, r1), TyKind::CFn(p2, r2)) => {
                p1.len() == p2.len()
                    && p1
                        .iter()
                        .zip(p2.iter())
                        .all(|(x, y)| self.unify_inner(*x, *y))
                    && self.unify_inner(*r1, *r2)
            }
            _ => false,
        }
    }

    /// `x op y == k` where one side is a known number: solve for the other side.
    fn solve_const_op(&mut self, op: u8, x: Ty, y: Ty, k: i128) -> bool {
        let x = self.shallow(x);
        let y = self.shallow(y);
        let (kx, ky) = (self.kind(x).clone(), self.kind(y).clone());
        let (unknown, other, known_left) = match (&kx, &ky) {
            (_, TyKind::Const(c)) => (x, *c, false),
            (TyKind::Const(c), _) => (y, *c, true),
            _ => return false,
        };
        let want = match (op, known_left) {
            (b'+', _) => k.checked_sub(other),
            (b'-', false) => k.checked_add(other),
            (b'-', true) => other.checked_sub(k),
            (b'*', _) => (other != 0 && k % other == 0).then(|| k / other),
            _ => None,
        };
        match want {
            Some(w) => {
                let c = self.mk(TyKind::Const(w));
                self.unify_inner(unknown, c)
            }
            None => false,
        }
    }

    /// `a op b`, folded when both are numbers.
    pub fn const_op(&mut self, op: u8, a: Ty, b: Ty) -> Ty {
        let (a, b) = (self.shallow(a), self.shallow(b));
        if op == SCALABLE {
            return self.scalable_count(a);
        }
        if let (TyKind::Const(x), TyKind::Const(y)) = (self.kind(a), self.kind(b)) {
            let r = match op {
                b'+' => x.checked_add(*y),
                b'-' => x.checked_sub(*y),
                b'*' => x.checked_mul(*y),
                // Division and remainder of known numbers, for lengths such as `N / 2`.
                b'/' if *y > 0 && *x >= 0 => Some(x / y),
                b'%' if *y > 0 && *x >= 0 => Some(x % y),
                _ => None,
            };
            if let Some(r) = r {
                return self.mk(TyKind::Const(r));
            }
        }
        self.mk(TyKind::ConstOp(op, a, b))
    }

    /// The lane count of `lanes<T>`, from its lane type (or, once that is known, its size in bytes). Lanes
    /// of one size have one count, so a mask made by comparing them fits them.
    fn scalable_count(&mut self, of: Ty) -> Ty {
        let size = match self.kind(of) {
            TyKind::Int(k) => match k {
                IntKind::I8 | IntKind::U8 => Some(1),
                IntKind::I16 | IntKind::U16 => Some(2),
                IntKind::I32 | IntKind::U32 => Some(4),
                IntKind::I64 | IntKind::U64 => Some(8),
                _ => None,
            },
            TyKind::Float(FloatKind::F32) => Some(4),
            TyKind::Float(FloatKind::F64) => Some(8),
            _ => None,
        };
        let of = match size {
            Some(s) => self.mk(TyKind::Const(s)),
            None => of,
        };
        if self.scalable_bytes > 0 {
            if let TyKind::Const(s) = *self.kind(of) {
                if s > 0 {
                    return self.mk(TyKind::Const(i128::from(self.scalable_bytes) / s));
                }
            }
        }
        self.mk(TyKind::ConstOp(SCALABLE, of, of))
    }

    fn unify_all(&mut self, a: &[Ty], b: &[Ty]) -> bool {
        a.len() == b.len()
            && a.iter()
                .zip(b.iter())
                .all(|(x, y)| self.unify_inner(*x, *y))
    }

    // ---- Walking ------------------------------------------------------------------------------

    /// Replaces every solved variable by its type, all the way down.
    /// Two array lengths agree: equal numbers, or a term that can be made to match.
    fn unify_len(&mut self, n: ArrayLen, m: ArrayLen) -> bool {
        match (n, m) {
            (ArrayLen::Unknown, _) | (_, ArrayLen::Unknown) => true,
            (ArrayLen::Known(a), ArrayLen::Known(b)) => a == b,
            (ArrayLen::Term(a), ArrayLen::Term(b)) => self.unify_inner(a, b),
            (ArrayLen::Known(k), ArrayLen::Term(t)) | (ArrayLen::Term(t), ArrayLen::Known(k)) => {
                let c = self.mk(TyKind::Const(k as i128));
                self.unify_inner(t, c)
            }
        }
    }

    /// A length term that has become a number is a plain length.
    fn norm_len(&mut self, n: ArrayLen, f: impl FnOnce(&mut Self, Ty) -> Ty) -> ArrayLen {
        match n {
            ArrayLen::Term(t) => {
                let t = f(self, t);
                match self.kind(t) {
                    TyKind::Const(k) if *k >= 0 => ArrayLen::Known(*k as u64),
                    _ => ArrayLen::Term(t),
                }
            }
            other => other,
        }
    }

    pub fn zonk(&mut self, t: Ty) -> Ty {
        let t = self.shallow(t);
        let k = self.kind(t).clone();
        let new = match k {
            TyKind::ConstOp(op, a, b) => {
                let (a, b) = (self.zonk(a), self.zonk(b));
                return self.const_op(op, a, b);
            }
            TyKind::Adt(d, args) => {
                TyKind::Adt(d, args.into_iter().map(|a| self.zonk(a)).collect())
            }
            TyKind::Tuple(ts) => TyKind::Tuple(ts.into_iter().map(|a| self.zonk(a)).collect()),
            TyKind::AltTuple(ts, n) => {
                let n = self.norm_len(n, |c, t| c.zonk(t));
                TyKind::AltTuple(ts.into_iter().map(|a| self.zonk(a)).collect(), n)
            }
            TyKind::List(a) => TyKind::List(self.zonk(a)),
            TyKind::Slice(a) => TyKind::Slice(self.zonk(a)),
            TyKind::Array(a, n) => {
                let n = self.norm_len(n, |c, t| c.zonk(t));
                TyKind::Array(self.zonk(a), n)
            }
            TyKind::Soa(a, n) => {
                let n = self.norm_len(n, |c, t| c.zonk(t));
                TyKind::Soa(self.zonk(a), n)
            }
            TyKind::Option(a) => TyKind::Option(self.zonk(a)),
            TyKind::Set(a) => TyKind::Set(self.zonk(a)),
            TyKind::Range(a) => TyKind::Range(self.zonk(a)),
            TyKind::Iter(a) => TyKind::Iter(self.zonk(a)),
            TyKind::Box(a) => TyKind::Box(self.zonk(a)),
            TyKind::Result(a, b) => TyKind::Result(self.zonk(a), self.zonk(b)),
            TyKind::Map(a, b) => TyKind::Map(self.zonk(a), self.zonk(b)),
            TyKind::Fn(ps, r, once) => TyKind::Fn(
                ps.into_iter()
                    .map(|p| ParamTy {
                        mode: p.mode,
                        ty: self.zonk(p.ty),
                    })
                    .collect(),
                self.zonk(r),
                once,
            ),
            TyKind::CFn(ps, r) => {
                TyKind::CFn(ps.into_iter().map(|p| self.zonk(p)).collect(), self.zonk(r))
            }
            _ => return t,
        };
        self.mk(new)
    }

    /// Replaces generic parameters using `map`.
    pub fn subst(&mut self, t: Ty, map: &HashMap<DefId, Ty>) -> Ty {
        if map.is_empty() {
            return t;
        }
        let t = self.shallow(t);
        let k = self.kind(t).clone();
        let new = match k {
            TyKind::Param(d) => return map.get(&d).copied().unwrap_or(t),
            TyKind::ConstOp(op, a, b) => {
                let (a, b) = (self.subst(a, map), self.subst(b, map));
                return self.const_op(op, a, b);
            }
            TyKind::Adt(d, args) => {
                TyKind::Adt(d, args.into_iter().map(|a| self.subst(a, map)).collect())
            }
            TyKind::Tuple(ts) => {
                TyKind::Tuple(ts.into_iter().map(|a| self.subst(a, map)).collect())
            }
            TyKind::AltTuple(ts, n) => {
                let n = self.norm_len(n, |c, t| c.subst(t, map));
                TyKind::AltTuple(ts.into_iter().map(|a| self.subst(a, map)).collect(), n)
            }
            TyKind::List(a) => TyKind::List(self.subst(a, map)),
            TyKind::Slice(a) => TyKind::Slice(self.subst(a, map)),
            TyKind::Array(a, n) => {
                let n = self.norm_len(n, |c, t| c.subst(t, map));
                TyKind::Array(self.subst(a, map), n)
            }
            TyKind::Soa(a, n) => {
                let n = self.norm_len(n, |c, t| c.subst(t, map));
                TyKind::Soa(self.subst(a, map), n)
            }
            TyKind::Option(a) => TyKind::Option(self.subst(a, map)),
            TyKind::Set(a) => TyKind::Set(self.subst(a, map)),
            TyKind::Range(a) => TyKind::Range(self.subst(a, map)),
            TyKind::Iter(a) => TyKind::Iter(self.subst(a, map)),
            TyKind::Box(a) => TyKind::Box(self.subst(a, map)),
            TyKind::Result(a, b) => TyKind::Result(self.subst(a, map), self.subst(b, map)),
            TyKind::Map(a, b) => TyKind::Map(self.subst(a, map), self.subst(b, map)),
            TyKind::Fn(ps, r, once) => TyKind::Fn(
                ps.into_iter()
                    .map(|p| ParamTy {
                        mode: p.mode,
                        ty: self.subst(p.ty, map),
                    })
                    .collect(),
                self.subst(r, map),
                once,
            ),
            TyKind::CFn(ps, r) => TyKind::CFn(
                ps.into_iter().map(|p| self.subst(p, map)).collect(),
                self.subst(r, map),
            ),
            _ => return t,
        };
        self.mk(new)
    }

    /// Does the type still contain an unsolved variable?
    pub fn has_vars(&self, t: Ty) -> bool {
        let t = self.shallow(t);
        match self.kind(t) {
            TyKind::Var(_) => true,
            TyKind::Adt(_, args) | TyKind::Tuple(args) | TyKind::AltTuple(args, _) => {
                args.iter().any(|a| self.has_vars(*a))
            }
            TyKind::List(a)
            | TyKind::Slice(a)
            | TyKind::Option(a)
            | TyKind::Set(a)
            | TyKind::Range(a)
            | TyKind::Iter(a)
            | TyKind::Box(a) => self.has_vars(*a),
            TyKind::Array(a, n) | TyKind::Soa(a, n) => {
                self.has_vars(*a) || matches!(n, ArrayLen::Term(t) if self.has_vars(*t))
            }
            TyKind::Result(a, b) | TyKind::Map(a, b) | TyKind::ConstOp(_, a, b) => {
                self.has_vars(*a) || self.has_vars(*b)
            }
            TyKind::Fn(ps, r, _) => ps.iter().any(|p| self.has_vars(p.ty)) || self.has_vars(*r),
            TyKind::CFn(ps, r) => ps.iter().any(|p| self.has_vars(*p)) || self.has_vars(*r),
            _ => false,
        }
    }

    /// Binds every unsolved literal variable to its default (`int`, `float`).
    pub fn default_literals(&mut self) {
        for v in 0..self.bind.len() {
            if self.bind[v].is_none() {
                let default = match self.var_kind[v] {
                    VarKind::Int => Some(self.int),
                    VarKind::Float => Some(self.float),
                    VarKind::General => None,
                };
                if let Some(d) = default {
                    self.bind[v] = Some(d);
                }
            }
        }
    }

    /// How many variables exist so far.
    /// Gives up the variables made at or after `from` that nothing solved (a trial that is over).
    pub fn retire_vars_from(&mut self, from: u32) {
        let unknown = self.unknown;
        for v in from as usize..self.bind.len() {
            if self.bind[v].is_none() {
                self.bind[v] = Some(unknown);
            }
        }
    }

    pub fn var_count(&self) -> u32 {
        self.bind.len() as u32
    }

    /// Unsolved general variables created at or after `from`, with where they were created.
    pub fn unsolved(&self, from: u32) -> Vec<(u32, Span)> {
        (from as usize..self.bind.len())
            .filter(|&v| self.bind[v].is_none() && self.var_kind[v] == VarKind::General)
            .map(|v| (v as u32, self.var_origin[v]))
            .collect()
    }

    /// Prints a type the way it is written in source.
    pub fn display(&self, t: Ty, name_of: &dyn Fn(DefId) -> String) -> String {
        let t = self.shallow(t);
        let d = |x: Ty| self.display(x, name_of);
        match self.kind(t) {
            TyKind::Int(k) => k.name().to_string(),
            TyKind::Float(FloatKind::F32) => "float32".to_string(),
            TyKind::Float(FloatKind::F64) => "float".to_string(),
            TyKind::Float(FloatKind::F16) => "float16".to_string(),
            TyKind::Float(FloatKind::F128) => "float128".to_string(),
            TyKind::Float(FloatKind::F256) => "float256".to_string(),
            TyKind::Bool => "bool".to_string(),
            TyKind::Char => "char".to_string(),
            TyKind::String => "string".to_string(),
            TyKind::Str => "str".to_string(),
            TyKind::Ptr => "ptr".to_string(),
            TyKind::Void => "void".to_string(),
            TyKind::Never => "never".to_string(),
            TyKind::Error => "error".to_string(),
            TyKind::Unknown => "_".to_string(),
            TyKind::Adt(def, args) => {
                if args.is_empty() {
                    name_of(*def)
                } else {
                    format!(
                        "{}<{}>",
                        name_of(*def),
                        args.iter()
                            // `lanes<T>` is written without its count.
                            .filter(|a| !matches!(
                                self.kind(self.shallow(**a)),
                                TyKind::ConstOp(SCALABLE, ..)
                            ))
                            .map(|a| d(*a))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )
                }
            }
            TyKind::Param(def) => name_of(*def),
            TyKind::Const(k) => k.to_string(),
            TyKind::ConstOp(op, a, b) => format!("{} {} {}", d(*a), *op as char, d(*b)),
            TyKind::List(e) => format!("[{}]", d(*e)),
            TyKind::Slice(e) => format!("[{}..]", d(*e)),
            TyKind::Array(e, n) => match n {
                ArrayLen::Known(n) => format!("[{}; {n}]", d(*e)),
                ArrayLen::Term(t) => format!("[{}; {}]", d(*e), d(*t)),
                ArrayLen::Unknown => format!("[{}; _]", d(*e)),
            },
            TyKind::Soa(e, n) => match n {
                ArrayLen::Known(n) => format!("soa<{}, {n}>", d(*e)),
                ArrayLen::Term(t) => format!("soa<{}, {}>", d(*e), d(*t)),
                ArrayLen::Unknown => format!("soa<{}>", d(*e)),
            },
            TyKind::Tuple(ts) => format!(
                "({})",
                ts.iter().map(|a| d(*a)).collect::<Vec<_>>().join(", ")
            ),
            TyKind::AltTuple(ts, n) => {
                let len = match n {
                    ArrayLen::Known(n) => n.to_string(),
                    ArrayLen::Term(t) => d(*t),
                    ArrayLen::Unknown => "_".to_string(),
                };
                format!(
                    "braid<{}; {len}>",
                    ts.iter().map(|a| d(*a)).collect::<Vec<_>>().join(", ")
                )
            }
            TyKind::Option(e) => {
                let inner = d(*e);
                if matches!(self.kind_of(*e), TyKind::Fn(..) | TyKind::Result(..)) {
                    format!("({inner})?")
                } else {
                    format!("{inner}?")
                }
            }
            TyKind::Result(a, b) => format!("{} ! {}", d(*a), d(*b)),
            TyKind::Map(k, v) => format!("map<{}, {}>", d(*k), d(*v)),
            TyKind::Set(e) => format!("set<{}>", d(*e)),
            TyKind::Range(e) => format!("range<{}>", d(*e)),
            TyKind::Iter(e) => format!("iter<{}>", d(*e)),
            TyKind::Box(e) => format!("box<{}>", d(*e)),
            TyKind::Fn(ps, r, once) => {
                let kw = if *once { "once fn" } else { "fn" };
                let params: Vec<String> = ps
                    .iter()
                    .map(|p| match p.mode {
                        Some(m) => format!("{} {}", m.as_str(), d(p.ty)),
                        None => d(p.ty),
                    })
                    .collect();
                if self.kind_of(*r) == &TyKind::Void {
                    format!("{kw}({})", params.join(", "))
                } else {
                    format!("{kw}({}) -> {}", params.join(", "), d(*r))
                }
            }
            TyKind::CFn(ps, r) => {
                let params: Vec<String> = ps.iter().map(|p| d(*p)).collect();
                if self.kind_of(*r) == &TyKind::Void {
                    format!("ext \"C\" fn({})", params.join(", "))
                } else {
                    format!("ext \"C\" fn({}) -> {}", params.join(", "), d(*r))
                }
            }
            TyKind::Any(def) => format!("any {}", name_of(*def)),
            TyKind::Var(v) => match self.var_kind[*v as usize] {
                VarKind::Int => "{integer}".to_string(),
                VarKind::Float => "{float}".to_string(),
                VarKind::General => "_".to_string(),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interning_gives_equal_ids() {
        let mut t = TypeTable::new();
        let a = t.list(t.int);
        let b = t.list(t.int);
        assert_eq!(a, b);
        let c = t.list(t.string);
        assert_ne!(a, c);
    }

    #[test]
    fn variables_unify_and_roll_back() {
        let mut t = TypeTable::new();
        let v = t.fresh(VarKind::General, Span::new(0, 0));
        let l = t.list(v);
        let target = t.list(t.string);
        let mark = t.snapshot();
        assert!(t.unify(l, target));
        assert_eq!(t.shallow(v), t.string);
        t.rollback(mark);
        assert!(matches!(t.kind_of(v), TyKind::Var(_)));
    }

    #[test]
    fn a_failed_unify_leaves_nothing_behind() {
        let mut t = TypeTable::new();
        let v = t.fresh(VarKind::General, Span::new(0, 0));
        let a = t.tuple(vec![v, t.int]);
        let b = t.tuple(vec![t.string, t.string]);
        assert!(!t.unify(a, b));
        assert!(matches!(t.kind_of(v), TyKind::Var(_)));
    }

    #[test]
    fn literal_variables_only_take_their_kind() {
        let mut t = TypeTable::new();
        let i = t.fresh(VarKind::Int, Span::new(0, 0));
        assert!(!t.unify(i, t.string));
        assert!(!t.unify(i, t.float));
        let u8t = t.mk(TyKind::Int(IntKind::U8));
        assert!(t.unify(i, u8t));
        assert_eq!(t.shallow(i), u8t);
        let f = t.fresh(VarKind::Float, Span::new(0, 0));
        assert!(!t.unify(f, t.int));
        assert!(t.unify(f, t.float));
    }

    #[test]
    fn two_literal_variables_merge_and_default() {
        let mut t = TypeTable::new();
        let a = t.fresh(VarKind::Int, Span::new(0, 0));
        let b = t.fresh(VarKind::General, Span::new(0, 0));
        assert!(t.unify(b, a));
        t.default_literals();
        assert_eq!(t.zonk(b), t.int);
        assert_eq!(t.zonk(a), t.int);
    }

    #[test]
    fn integer_ranges() {
        assert!(IntKind::U8.fits(255, false));
        assert!(!IntKind::U8.fits(256, false));
        assert!(!IntKind::U8.fits(1, true));
        assert!(IntKind::I8.fits(128, true));
        assert!(!IntKind::I8.fits(129, true));
        assert!(!IntKind::I8.fits(128, false));
        assert!(IntKind::I64.fits(9_223_372_036_854_775_807, false));
        assert!(IntKind::U64.fits(u64::MAX as u128, false));
    }

    #[test]
    fn substitution_replaces_parameters() {
        let mut t = TypeTable::new();
        let p = t.mk(TyKind::Param(DefId(1)));
        let l = t.list(p);
        let mut m = HashMap::new();
        m.insert(DefId(1), t.int);
        let s = t.subst(l, &m);
        assert_eq!(s, t.list(t.int));
    }

    #[test]
    fn display_looks_like_source() {
        let mut t = TypeTable::new();
        let o = t.option(t.int);
        let r = t.result(t.int, t.error);
        let m = t.mk(TyKind::Map(t.string, o));
        let names = |_d: DefId| "x".to_string();
        assert_eq!(t.display(o, &names), "int?");
        assert_eq!(t.display(r, &names), "int ! error");
        assert_eq!(t.display(m, &names), "map<string, int?>");
    }
}
