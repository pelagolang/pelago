//! The intermediate representation: SSA in basic blocks.
//!
//! A [`Func`] is a list of blocks. A block has parameters (instead of phi nodes), a list of
//! instructions and one terminator. Every value is assigned once. The entry block's parameters are
//! the function's parameters. Everything is stored in flat vectors and referred to by number.
//!
//! This first version has scalar types and pointers; aggregates arrive with the lowering of
//! structs and enums.

mod effects;
pub use effects::{check as check_promises, Broken};
pub mod image;
mod interp;
pub mod opt;
pub(crate) mod pmir;
mod print;
#[cfg(test)]
mod tests;
mod verify;

pub(crate) use interp::fold;
pub use interp::{
    restrict_compile_time, run, run_capture, run_debug, run_full, run_os, Capture, DebugHook,
    DebugValue, OsEnv, Outcome, Sandbox, StopInfo, Val,
};
pub use print::{print_func, print_module};
pub use verify::{verify_func, verify_module};

use crate::span::Span;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct Value(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct BlockId(pub u32);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct FuncId(pub u32);

/// The type of a value in the IR.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum IrTy {
    /// An integer of 8, 16, 32 or 64 bits. Signedness lives in the operations, not the type.
    Int(u8),
    F32,
    F64,
    Bool,
    Ptr,
    Void,
    /// Two 64-bit integer lanes (an SSE2 register). Made by [`Op::VUn`] and [`Op::VBin`], read by a store or
    /// a reduction; never in memory layouts of the language.
    V2I64,
    /// A `lanes` value or mask that native code passes in registers. It stands only for a parameter or a
    /// return place, in [`Func::params`] and in the types of a [`Op::CallPtr`]: the value itself is its
    /// address ([`IrTy::value`]), so only the code generators treat it differently. `bytes` is the size in
    /// memory, a mask goes as one bit per lane in an integer register, and `out` marks the place a result
    /// is written to (it takes no argument register; the result comes back in registers).
    Lanes {
        bytes: u8,
        mask: bool,
        out: bool,
    },
}

impl IrTy {
    /// The type of the IR value that stands for a parameter of this type.
    pub fn value(self) -> IrTy {
        match self {
            IrTy::Lanes { .. } => IrTy::Ptr,
            t => t,
        }
    }

    /// The registers a parameter or result of this type takes in our own calling convention: itself, or for
    /// `lanes` a vector register for every 16 bytes (one if shorter) and for a mask one integer register.
    pub fn registers(self) -> (IrTy, usize) {
        match self {
            IrTy::Lanes { mask: true, .. } => (IrTy::I64, 1),
            IrTy::Lanes { bytes, .. } => (IrTy::V2I64, (bytes as usize / 16).max(1)),
            t => (t, 1),
        }
    }

    pub const I64: IrTy = IrTy::Int(64);
    pub const I32: IrTy = IrTy::Int(32);
    pub const I8: IrTy = IrTy::Int(8);

    pub fn is_int(self) -> bool {
        matches!(self, IrTy::Int(_))
    }

    /// Size in bytes in memory.
    pub fn size(self) -> u32 {
        match self {
            IrTy::Int(b) => b as u32 / 8,
            IrTy::F32 => 4,
            IrTy::F64 | IrTy::Ptr => 8,
            IrTy::V2I64 => 16,
            IrTy::Lanes { .. } => 8,
            IrTy::Bool => 1,
            IrTy::Void => 0,
        }
    }

    pub fn is_float(self) -> bool {
        matches!(self, IrTy::F32 | IrTy::F64)
    }

    pub fn name(self) -> String {
        match self {
            IrTy::Int(b) => format!("i{b}"),
            IrTy::F32 => "f32".into(),
            IrTy::F64 => "f64".into(),
            IrTy::Bool => "bool".into(),
            IrTy::Ptr => "ptr".into(),
            IrTy::Void => "void".into(),
            IrTy::V2I64 => "v2i64".into(),
            IrTy::Lanes { bytes, mask, out } => format!(
                "{}{}{bytes}",
                if out { "out " } else { "" },
                if mask { "mask" } else { "lanes" }
            ),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Const {
    Int(i128),
    Float(f64),
    Bool(bool),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    /// Signed division and remainder; unsigned forms are separate.
    Div,
    Rem,
    UDiv,
    URem,
    /// The high half of the full product: `(a * b) >> bits`, signed and unsigned. Integers up to 64 bits.
    MulHi,
    UMulHi,
    And,
    Or,
    Xor,
    Shl,
    /// Arithmetic (signed) and logical (unsigned) right shifts.
    Shr,
    UShr,
}

impl BinOp {
    pub fn name(self) -> &'static str {
        match self {
            BinOp::Add => "add",
            BinOp::Sub => "sub",
            BinOp::Mul => "mul",
            BinOp::Div => "div",
            BinOp::Rem => "rem",
            BinOp::UDiv => "udiv",
            BinOp::URem => "urem",
            BinOp::MulHi => "mulhi",
            BinOp::UMulHi => "umulhi",
            BinOp::And => "and",
            BinOp::Or => "or",
            BinOp::Xor => "xor",
            BinOp::Shl => "shl",
            BinOp::Shr => "shr",
            BinOp::UShr => "ushr",
        }
    }

    pub fn is_bitwise(self) -> bool {
        matches!(
            self,
            BinOp::And | BinOp::Or | BinOp::Xor | BinOp::Shl | BinOp::Shr | BinOp::UShr
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    /// Unsigned orderings.
    ULt,
    ULe,
    UGt,
    UGe,
}

impl CmpOp {
    /// The comparison that is true exactly when this one is false (for integers).
    pub fn inverse(self) -> CmpOp {
        match self {
            CmpOp::Eq => CmpOp::Ne,
            CmpOp::Ne => CmpOp::Eq,
            CmpOp::Lt => CmpOp::Ge,
            CmpOp::Ge => CmpOp::Lt,
            CmpOp::Le => CmpOp::Gt,
            CmpOp::Gt => CmpOp::Le,
            CmpOp::ULt => CmpOp::UGe,
            CmpOp::UGe => CmpOp::ULt,
            CmpOp::ULe => CmpOp::UGt,
            CmpOp::UGt => CmpOp::ULe,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CmpOp::Eq => "eq",
            CmpOp::Ne => "ne",
            CmpOp::Lt => "lt",
            CmpOp::Le => "le",
            CmpOp::Gt => "gt",
            CmpOp::Ge => "ge",
            CmpOp::ULt => "ult",
            CmpOp::ULe => "ule",
            CmpOp::UGt => "ugt",
            CmpOp::UGe => "uge",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CastKind {
    /// Widen an integer, filling with zeros or with the sign.
    ZExt,
    SExt,
    Trunc,
    IntToFloat,
    FloatToInt,
    FloatResize,
    /// Reinterpret between a pointer and a 64-bit integer.
    PtrToInt,
    IntToPtr,
}

impl CastKind {
    pub fn name(self) -> &'static str {
        match self {
            CastKind::ZExt => "zext",
            CastKind::SExt => "sext",
            CastKind::Trunc => "trunc",
            CastKind::IntToFloat => "itof",
            CastKind::FloatToInt => "ftoi",
            CastKind::FloatResize => "fresize",
            CastKind::PtrToInt => "ptrtoint",
            CastKind::IntToPtr => "inttoptr",
        }
    }
}

/// When a `CheckedIf` may stop.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Test {
    /// A bool and the value it must have.
    Bool(Value, bool),
    /// A comparison that holds; made again where it is needed, so no bool is kept.
    Cmp(CmpOp, Value, Value),
}

impl Test {
    pub fn for_each_value(&self, mut f: impl FnMut(Value)) {
        match self {
            Test::Bool(c, _) => f(*c),
            Test::Cmp(_, a, b) => {
                f(*a);
                f(*b);
            }
        }
    }

    pub fn map_values(&mut self, mut f: impl FnMut(Value) -> Value) {
        match self {
            Test::Bool(c, _) => *c = f(*c),
            Test::Cmp(_, a, b) => {
                *a = f(*a);
                *b = f(*b);
            }
        }
    }
}

/// One-operand vector operations. Shift counts are below 64.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VUn {
    /// An `i64` copied to both lanes.
    Splat,
    /// Each lane shifted left or logically right by a constant.
    Shl(u8),
    UShr(u8),
    /// The wrapping sum of the lanes, an `i64`.
    ReduceAdd,
}

/// Two-operand vector operations on 128 bits, all lane by lane. `Add` and `Sub` are on two 64-bit
/// lanes; a `B`, `H` or `S` suffix means 8, 16 or 32-bit lanes. Integer ones wrap; `F..S` and `F..D` are
/// IEEE on four `f32` or two `f64`. `Q..` saturates, signed (`S`) or unsigned (`U`). `FSqrt..` is the root of
/// the second operand; the first is not read. `..Min` is `a < b ? a : b` and `..Max` is `a > b ? a : b` in each
/// lane, so a NaN or two zeros give the second. Comparisons give all ones or all zeros per lane (`Gt` is signed).
/// `Pack..` narrows the 16-bit (`H`) or 32-bit (`S`) masks of the two operands to half as wide; `Zip..` puts the
/// lanes of the low halves of the two side by side: with a mask twice, a mask twice as wide.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VBin {
    /// Two `i64`s, the first in lane 0 and the second in lane 1.
    Build,
    Add,
    Sub,
    And,
    Or,
    Xor,
    AddB,
    AddH,
    AddS,
    SubB,
    SubH,
    SubS,
    FAddS,
    FSubS,
    FMulS,
    FDivS,
    FAddD,
    FSubD,
    FMulD,
    FDivD,
    QAddSB,
    QAddSH,
    QAddUB,
    QAddUH,
    QSubSB,
    QSubSH,
    QSubUB,
    QSubUH,
    MulH,
    FSqrtS,
    FSqrtD,
    UMinB,
    UMaxB,
    SMinH,
    SMaxH,
    FMinS,
    FMaxS,
    FMinD,
    FMaxD,
    EqB,
    EqH,
    EqS,
    GtB,
    GtH,
    GtS,
    FEqS,
    FLtS,
    FLeS,
    FEqD,
    FLtD,
    FLeD,
    PackH,
    PackS,
    ZipB,
    ZipH,
    /// The product of each 32-bit lane, cut to 32 bits. This and the rest below need SSE4.1 on x86-64.
    MulS,
    SMinB,
    SMaxB,
    UMinH,
    UMaxH,
    SMinS,
    SMaxS,
    UMinS,
    UMaxS,
}

impl VBin {
    pub fn name(self) -> &'static str {
        match self {
            VBin::Build => "vbuild",
            VBin::Add => "vadd",
            VBin::Sub => "vsub",
            VBin::And => "vand",
            VBin::Or => "vor",
            VBin::Xor => "vxor",
            VBin::AddB => "vaddb",
            VBin::AddH => "vaddh",
            VBin::AddS => "vadds",
            VBin::SubB => "vsubb",
            VBin::SubH => "vsubh",
            VBin::SubS => "vsubs",
            VBin::FAddS => "vfadds",
            VBin::FSubS => "vfsubs",
            VBin::FMulS => "vfmuls",
            VBin::FDivS => "vfdivs",
            VBin::FAddD => "vfaddd",
            VBin::FSubD => "vfsubd",
            VBin::FMulD => "vfmuld",
            VBin::FDivD => "vfdivd",
            VBin::QAddSB => "vqaddsb",
            VBin::QAddSH => "vqaddsh",
            VBin::QAddUB => "vqaddub",
            VBin::QAddUH => "vqadduh",
            VBin::QSubSB => "vqsubsb",
            VBin::QSubSH => "vqsubsh",
            VBin::QSubUB => "vqsubub",
            VBin::QSubUH => "vqsubuh",
            VBin::MulH => "vmulh",
            VBin::FSqrtS => "vfsqrts",
            VBin::FSqrtD => "vfsqrtd",
            VBin::UMinB => "vuminb",
            VBin::UMaxB => "vumaxb",
            VBin::SMinH => "vsminh",
            VBin::SMaxH => "vsmaxh",
            VBin::FMinS => "vfmins",
            VBin::FMaxS => "vfmaxs",
            VBin::FMinD => "vfmind",
            VBin::FMaxD => "vfmaxd",
            VBin::EqB => "veqb",
            VBin::EqH => "veqh",
            VBin::EqS => "veqs",
            VBin::GtB => "vgtb",
            VBin::GtH => "vgth",
            VBin::GtS => "vgts",
            VBin::FEqS => "vfeqs",
            VBin::FLtS => "vflts",
            VBin::FLeS => "vfles",
            VBin::FEqD => "vfeqd",
            VBin::FLtD => "vfltd",
            VBin::FLeD => "vfled",
            VBin::PackH => "vpackh",
            VBin::PackS => "vpacks",
            VBin::ZipB => "vzipb",
            VBin::ZipH => "vziph",
            VBin::MulS => "vmuls",
            VBin::SMinB => "vsminb",
            VBin::SMaxB => "vsmaxb",
            VBin::UMinH => "vuminh",
            VBin::UMaxH => "vumaxh",
            VBin::SMinS => "vsmins",
            VBin::SMaxS => "vsmaxs",
            VBin::UMinS => "vumins",
            VBin::UMaxS => "vumaxs",
        }
    }

    /// The result on two registers as lane pairs (`[0]` holds the low 8 bytes). `Build` is not lane-wise.
    pub fn eval(self, x: [u64; 2], y: [u64; 2]) -> [u64; 2] {
        fn int(x: u64, y: u64, bits: u32, f: fn(u64, u64) -> u64) -> u64 {
            let mask = u64::MAX >> (64 - bits);
            (0..64 / bits).fold(0, |out, i| {
                let at = i * bits;
                out | (f(x >> at, y >> at) & mask) << at
            })
        }
        fn single(x: u64, y: u64, f: fn(f32, f32) -> f32) -> u64 {
            let lane = |at: u32| {
                let (a, b) = (
                    f32::from_bits((x >> at) as u32),
                    f32::from_bits((y >> at) as u32),
                );
                u64::from(f(a, b).to_bits()) << at
            };
            lane(0) | lane(32)
        }
        fn double(x: u64, y: u64, f: fn(f64, f64) -> f64) -> u64 {
            f(f64::from_bits(x), f64::from_bits(y)).to_bits()
        }
        let each = |g: &dyn Fn(u64, u64) -> u64| [g(x[0], y[0]), g(x[1], y[1])];
        fn all(yes: bool) -> u64 {
            if yes {
                u64::MAX
            } else {
                0
            }
        }
        // Each `from`-bit lane of `x` then `y`, cut to half as wide.
        let pack = |from: u32| {
            let half = from / 2;
            let one = |v: [u64; 2]| {
                (0..128 / from).fold(0u64, |out, i| {
                    let lane = v[(i * from / 64) as usize] >> (i * from % 64);
                    out | (lane & (u64::MAX >> (64 - half))) << (i * half)
                })
            };
            [one(x), one(y)]
        };
        // The lanes of `x[0]` and `y[0]` in turn.
        let zip = |bits: u32| {
            let mask = u64::MAX >> (64 - bits);
            let mut out = [0u64; 2];
            for i in 0..64 / bits {
                let pair = (x[0] >> (i * bits) & mask) | (y[0] >> (i * bits) & mask) << bits;
                let at = i * 2 * bits;
                out[(at / 64) as usize] |= pair << (at % 64);
            }
            out
        };
        match self {
            VBin::Build => unreachable!("`vbuild` takes two scalars"),
            VBin::Add => each(&u64::wrapping_add),
            VBin::Sub => each(&u64::wrapping_sub),
            VBin::And => each(&|a, b| a & b),
            VBin::Or => each(&|a, b| a | b),
            VBin::Xor => each(&|a, b| a ^ b),
            VBin::AddB => each(&|a, b| int(a, b, 8, u64::wrapping_add)),
            VBin::AddH => each(&|a, b| int(a, b, 16, u64::wrapping_add)),
            VBin::AddS => each(&|a, b| int(a, b, 32, u64::wrapping_add)),
            VBin::SubB => each(&|a, b| int(a, b, 8, u64::wrapping_sub)),
            VBin::SubH => each(&|a, b| int(a, b, 16, u64::wrapping_sub)),
            VBin::SubS => each(&|a, b| int(a, b, 32, u64::wrapping_sub)),
            VBin::FAddS => each(&|a, b| single(a, b, |a, b| a + b)),
            VBin::FSubS => each(&|a, b| single(a, b, |a, b| a - b)),
            VBin::FMulS => each(&|a, b| single(a, b, |a, b| a * b)),
            VBin::FDivS => each(&|a, b| single(a, b, |a, b| a / b)),
            VBin::FAddD => each(&|a, b| double(a, b, |a, b| a + b)),
            VBin::FSubD => each(&|a, b| double(a, b, |a, b| a - b)),
            VBin::FMulD => each(&|a, b| double(a, b, |a, b| a * b)),
            VBin::FDivD => each(&|a, b| double(a, b, |a, b| a / b)),
            VBin::QAddSB => {
                each(&|a, b| int(a, b, 8, |a, b| (a as i8).saturating_add(b as i8) as u64))
            }
            VBin::QAddSH => {
                each(&|a, b| int(a, b, 16, |a, b| (a as i16).saturating_add(b as i16) as u64))
            }
            VBin::QAddUB => {
                each(&|a, b| int(a, b, 8, |a, b| u64::from((a as u8).saturating_add(b as u8))))
            }
            VBin::QAddUH => each(&|a, b| {
                int(a, b, 16, |a, b| {
                    u64::from((a as u16).saturating_add(b as u16))
                })
            }),
            VBin::QSubSB => {
                each(&|a, b| int(a, b, 8, |a, b| (a as i8).saturating_sub(b as i8) as u64))
            }
            VBin::QSubSH => {
                each(&|a, b| int(a, b, 16, |a, b| (a as i16).saturating_sub(b as i16) as u64))
            }
            VBin::QSubUB => {
                each(&|a, b| int(a, b, 8, |a, b| u64::from((a as u8).saturating_sub(b as u8))))
            }
            VBin::QSubUH => each(&|a, b| {
                int(a, b, 16, |a, b| {
                    u64::from((a as u16).saturating_sub(b as u16))
                })
            }),
            VBin::UMinB => each(&|a, b| int(a, b, 8, |a, b| u64::from((a as u8).min(b as u8)))),
            VBin::UMaxB => each(&|a, b| int(a, b, 8, |a, b| u64::from((a as u8).max(b as u8)))),
            VBin::SMinH => each(&|a, b| int(a, b, 16, |a, b| (a as i16).min(b as i16) as u64)),
            VBin::SMaxH => each(&|a, b| int(a, b, 16, |a, b| (a as i16).max(b as i16) as u64)),
            VBin::FMinS => each(&|a, b| single(a, b, |a, b| if a < b { a } else { b })),
            VBin::FMaxS => each(&|a, b| single(a, b, |a, b| if a > b { a } else { b })),
            VBin::FMinD => each(&|a, b| double(a, b, |a, b| if a < b { a } else { b })),
            VBin::FMaxD => each(&|a, b| double(a, b, |a, b| if a > b { a } else { b })),
            VBin::EqB => each(&|a, b| int(a, b, 8, |a, b| all(a as u8 == b as u8))),
            VBin::EqH => each(&|a, b| int(a, b, 16, |a, b| all(a as u16 == b as u16))),
            VBin::EqS => each(&|a, b| int(a, b, 32, |a, b| all(a as u32 == b as u32))),
            VBin::GtB => each(&|a, b| int(a, b, 8, |a, b| all(a as i8 > b as i8))),
            VBin::GtH => each(&|a, b| int(a, b, 16, |a, b| all(a as i16 > b as i16))),
            VBin::GtS => each(&|a, b| int(a, b, 32, |a, b| all(a as i32 > b as i32))),
            VBin::FEqS => each(&|a, b| single(a, b, |a, b| f32::from_bits(all(a == b) as u32))),
            VBin::FLtS => each(&|a, b| single(a, b, |a, b| f32::from_bits(all(a < b) as u32))),
            VBin::FLeS => each(&|a, b| single(a, b, |a, b| f32::from_bits(all(a <= b) as u32))),
            VBin::FEqD => each(&|a, b| double(a, b, |a, b| f64::from_bits(all(a == b)))),
            VBin::FLtD => each(&|a, b| double(a, b, |a, b| f64::from_bits(all(a < b)))),
            VBin::FLeD => each(&|a, b| double(a, b, |a, b| f64::from_bits(all(a <= b)))),
            VBin::PackH => pack(16),
            VBin::PackS => pack(32),
            VBin::ZipB => zip(8),
            VBin::ZipH => zip(16),
            VBin::MulS => each(&|a, b| int(a, b, 32, u64::wrapping_mul)),
            VBin::SMinB => each(&|a, b| int(a, b, 8, |a, b| (a as i8).min(b as i8) as u64)),
            VBin::SMaxB => each(&|a, b| int(a, b, 8, |a, b| (a as i8).max(b as i8) as u64)),
            VBin::UMinH => each(&|a, b| int(a, b, 16, |a, b| (a as u16).min(b as u16) as u64)),
            VBin::UMaxH => each(&|a, b| int(a, b, 16, |a, b| (a as u16).max(b as u16) as u64)),
            VBin::SMinS => each(&|a, b| int(a, b, 32, |a, b| (a as i32).min(b as i32) as u64)),
            VBin::SMaxS => each(&|a, b| int(a, b, 32, |a, b| (a as i32).max(b as i32) as u64)),
            VBin::UMinS => each(&|a, b| int(a, b, 32, |a, b| (a as u32).min(b as u32) as u64)),
            VBin::UMaxS => each(&|a, b| int(a, b, 32, |a, b| (a as u32).max(b as u32) as u64)),
            VBin::MulH => each(&|a, b| int(a, b, 16, u64::wrapping_mul)),
            VBin::FSqrtS => each(&|_, b| single(b, b, |a, _| a.sqrt())),
            VBin::FSqrtD => [
                double(y[0], y[0], |a, _| a.sqrt()),
                double(y[1], y[1], |a, _| a.sqrt()),
            ],
        }
    }
}

/// What `Op::Scan` looks for. SSE2 and NEON are part of their base instruction sets, so every program can use them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scan {
    /// A quote, a backslash or a byte below 32: where a JSON string stops being plain.
    Text,
    /// Any byte other than a space, tab, line feed or carriage return.
    Space,
}

impl Scan {
    pub fn name(self) -> &'static str {
        match self {
            Scan::Text => "scantext",
            Scan::Space => "scanspace",
        }
    }

    pub fn picks(self, b: u8) -> bool {
        match self {
            Scan::Text => b == b'"' || b == b'\\' || b < 32,
            Scan::Space => !matches!(b, b' ' | b'\t' | b'\n' | b'\r'),
        }
    }
}

/// One-operand float operations that the hardware does exactly: the result is the correctly rounded
/// (square root) or exact (rounding to a whole number) value, the same on every target.
/// A count of the bits of a 64-bit integer (see [`Op::Bits`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum BitFn {
    /// How many bits are set.
    Ones,
    /// Zero bits above the highest set bit, of a value that is not zero.
    HighZeros,
    /// Zero bits below the lowest set bit, of a value that is not zero.
    LowZeros,
    /// The eight bytes in the other order.
    ByteSwap,
}

impl BitFn {
    pub fn name(self) -> &'static str {
        match self {
            BitFn::Ones => "ones",
            BitFn::HighZeros => "highzeros",
            BitFn::LowZeros => "lowzeros",
            BitFn::ByteSwap => "byteswap",
        }
    }

    pub fn apply(self, x: u64) -> u64 {
        match self {
            BitFn::Ones => u64::from(x.count_ones()),
            BitFn::HighZeros => u64::from(x.leading_zeros()),
            BitFn::LowZeros => u64::from(x.trailing_zeros()),
            BitFn::ByteSwap => x.swap_bytes(),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum FUn {
    /// Square root; a negative number gives NaN.
    Sqrt,
    /// The largest whole number not above the operand.
    Floor,
    /// The smallest whole number not below the operand.
    Ceil,
}

impl FUn {
    pub fn name(self) -> &'static str {
        match self {
            FUn::Sqrt => "fsqrt",
            FUn::Floor => "ffloor",
            FUn::Ceil => "fceil",
        }
    }

    /// The value for an `f64` operand (an `f32` is widened first and narrowed after: both steps are exact
    /// for these operations).
    pub fn apply(self, x: f64) -> f64 {
        match self {
            FUn::Sqrt => x.sqrt(),
            FUn::Floor => x.floor(),
            FUn::Ceil => x.ceil(),
        }
    }
}

/// The operating system memory calls. Each takes up to three `i64` or `ptr`
/// operands and gives an `i64`: an address or `0` for success, a negative error otherwise
/// (`OS_NOMEM`, `OS_BAD`, `OS_FAIL`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OsKind {
    /// `(size)`: address-space only, no access (`mmap` `PROT_NONE`, `VirtualAlloc` `MEM_RESERVE`).
    Reserve,
    /// `(address, size)`: make a reserved range readable and writable.
    Commit,
    /// `(address, size)`: give the range back.
    Release,
    /// `(address, old size, new size)`: move or grow a block, the first bytes kept; gives the new address.
    Remap,
    /// `(address, size)`: ask the system not to use huge pages here (a hint; a no-op where there is none).
    AdviseNoHuge,
    /// `(fd, address, count)`: write to a file descriptor (standard output is flushed first); the count
    /// written or a negative error number.
    Write,
    /// `(fd, address, count)`: read from a file descriptor; the count read, 0 at the end, or a negative error.
    Read,
    /// `(status)`: end the program at once.
    Exit,
    /// `()`: the address of the start-up block (argument count, argument pointers, 0, environment pointers, 0).
    Argv,
    /// `(path, mode)`: open the file at the zero-terminated path; mode 0 reads, 1 writes (created or
    /// emptied), 2 appends. The descriptor (3 or more), or a negative `OS_*` error.
    Open,
    /// `(fd)`: close a descriptor from `Open`; 0, or a negative `OS_*` error.
    Close,
    /// `(which, address)`: read a clock into 16 bytes at `address` (seconds, then nanoseconds, two `i64`s);
    /// `which` 0 is the wall clock (since 1970-01-01 UTC), 1 the monotonic clock (from some fixed point,
    /// never going back). 0, or a negative `OS_*` error (`OS_FAIL` where the target has no clock call yet).
    Clock,
    /// `(op, path, aux)`: one file-system call on the zero-terminated path. `op` 0 asks whether it exists,
    /// 1 removes a file, 2 removes an empty directory, 3 creates a directory, 4 renames it to the zero-
    /// terminated path whose address is `aux`, 5 writes its `stat` (size and kind: two `i64`s, kind 1 file,
    /// 2 directory, 3 other) at the address `aux`. 0, or a negative `OS_*` error (`OS_FAIL` where the target
    /// has no such call yet, and for any other failure).
    Fs,
    /// `(fd, address, count)`: read directory entries from a descriptor opened on a directory, as
    /// `getdents64` does on Linux (records of inode, offset, length (`u16`), type (`u8`), zero-terminated
    /// name); the bytes written, 0 at the end, or a negative `OS_*` error.
    Dents,
    /// `(address, count)`: fill `count` bytes (1 to 256) at `address` with random bytes from the system's
    /// generator; 0, or a negative `OS_*` error (`OS_BAD` for a bad count, `OS_FAIL` where the target has no
    /// such call yet).
    Random,
    /// `(seconds, nanoseconds)`: let the process sleep for that long (`nanosleep`); it may return early,
    /// so callers look at the clock again. 0, or a negative `OS_*` error (`OS_FAIL` where the target has
    /// no such call yet).
    Sleep,
    /// `(address, expected, new)`: if the 8 bytes at the (8-aligned) address equal `expected`, store `new`
    /// there; either way gives the value that was there. Sequentially consistent. Atomics are runtime
    /// routines (`lock cmpxchg` on x86-64, a `ldaxr`/`stlxr` loop on AArch64), not IR instructions of their
    /// own: they are rare, and the call keeps the optimiser and both back ends' instruction sets as they are.
    AtomicCas,
    /// `(address, delta)`: add `delta` to the 8 bytes at the address, wrapping; gives the old value.
    /// `delta` 0 is an atomic load.
    AtomicAdd,
    /// `(address, new)`: store `new` at the address; gives the old value.
    AtomicSwap,
    /// `(code, arg, stack_top)`: start an operating system thread that calls `code(arg)` on the stack that
    /// ends at `stack_top` (16-aligned, below it the memory is the thread's), and ends itself when `code`
    /// returns. The 8 bytes at `stack_top - 8` are the thread's word: its id from the start, 0 once it has
    /// ended (and a `FutexWake` on it), after which the stack may be freed. Gives the thread's id, or a negative `OS_*` error (`OS_FAIL` where the target has no threads
    /// yet, and always in the interpreter, which runs one task at a time). The new thread must not use the
    /// allocator until it is made safe for several threads.
    ThreadStart,
    /// `(address, expected, nanoseconds)`: if the 4 bytes at the address still equal `expected`, sleep until a
    /// `FutexWake` on that address, or for at most `nanoseconds` (negative: no limit). Gives 0 after a wake, a
    /// timeout or a spurious return alike, so the caller looks at its condition again; `OS_FAIL` where the
    /// target has no such call.
    FutexWait,
    /// `(address, count)`: wake at most `count` threads waiting on the address; gives how many woke.
    FutexWake,
    /// `(address, size)`: the contents of the whole pages are dead: give them back to the system and keep the range
    /// mapped (`madvise(MADV_DONTNEED)`). They read as zero afterwards. Gives 0, or `OS_FAIL` where the target has no
    /// such call yet.
    Discard,
    /// `()`: the address of the runtime's state words (the allocator's region and lock, the stack's base), or 0 where
    /// the target keeps none that the library may read. Only `core` reads it, to trim memory.
    State,
    /// `(op, fd, arg)`: one call on an open descriptor. `op` 0, 1 and 2 seek to `arg` bytes from the start, the
    /// current position and the end, and give the new position; 3 asks whether the descriptor is a terminal
    /// (1 or 0); 4 flushes the file's data to the device (`fsync`); 5 sets the file's length to `arg` (the
    /// position is not moved). 0 or more, or a negative `OS_*` error (`OS_FAIL` where the target has no such
    /// call yet, and for any other failure; the operations on a terminal or a pipe that cannot seek give
    /// the system's error number, negated).
    Io,
    /// `()`: the address of this thread's two words of its own (16 bytes, zero at the start of every thread): the
    /// library keeps the running task and the running coroutine there. The same address on every call in a thread,
    /// a different one in each thread. In the interpreter, which has one thread, it is a block it makes on the
    /// first call.
    ThreadWord,
    /// `(address, size)`: ask the system to use huge pages for a range that is being filled (only a hint; gives 0 and
    /// does nothing where there is no such call).
    AdviseHuge,
    /// `(block)`: one system call (Linux and macOS). The block is seven 8-byte words: the call's number and its
    /// six arguments. Gives what the kernel gives, with an error as the negated error number on both systems.
    /// `OS_FAIL` on Windows, which has no stable system call numbers, and in the interpreter.
    Syscall,
    /// `()`: in a shared library, take the lock an exported function runs under (the same thread may
    /// take it again).
    LibraryEnter,
    /// `()`: give it back; output is written when the outermost call leaves.
    LibraryLeave,
    /// The end of a function C called: a thread that C made gives its cached blocks back.
    CallbackLeave,
    /// `()`: what the processor can do: `cpuid` leaf 1's `ecx` on x86-64, with the FMA bit cleared where the system
    /// does not save the AVX registers, and bit 62 set so the answer is never 0. All ones elsewhere. Only `core`
    /// reads it (`rtCpuHas`).
    CpuBits,
    /// The system call that maps a task's stack (`core`'s `rtStackNew`): the same code as `Syscall`, but it reaches
    /// memory only, as `Reserve` does, so it does not make a program one that uses the process.
    StackSyscall,
}

impl OsKind {
    pub const ALL: [OsKind; 33] = [
        OsKind::Reserve,
        OsKind::Commit,
        OsKind::Release,
        OsKind::Remap,
        OsKind::AdviseNoHuge,
        OsKind::Write,
        OsKind::Read,
        OsKind::Exit,
        OsKind::Argv,
        OsKind::Open,
        OsKind::Close,
        OsKind::Clock,
        OsKind::Fs,
        OsKind::Dents,
        OsKind::Random,
        OsKind::Sleep,
        OsKind::AtomicCas,
        OsKind::AtomicAdd,
        OsKind::AtomicSwap,
        OsKind::ThreadStart,
        OsKind::FutexWait,
        OsKind::FutexWake,
        OsKind::Discard,
        OsKind::State,
        OsKind::Io,
        OsKind::ThreadWord,
        OsKind::AdviseHuge,
        OsKind::Syscall,
        OsKind::LibraryEnter,
        OsKind::LibraryLeave,
        OsKind::CallbackLeave,
        OsKind::CpuBits,
        OsKind::StackSyscall,
    ];

    /// Whether the call reaches the process (arguments, descriptors, exit) rather than memory.
    pub fn is_process(self) -> bool {
        matches!(
            self,
            OsKind::Write
                | OsKind::Read
                | OsKind::Exit
                | OsKind::Argv
                | OsKind::Open
                | OsKind::Close
                | OsKind::Clock
                | OsKind::Fs
                | OsKind::Dents
                | OsKind::Random
                | OsKind::Sleep
                | OsKind::Io
                | OsKind::Syscall
        )
    }

    pub fn name(self) -> &'static str {
        match self {
            OsKind::Reserve => "os_reserve",
            OsKind::Commit => "os_commit",
            OsKind::Release => "os_release",
            OsKind::Remap => "os_remap",
            OsKind::AdviseNoHuge => "os_advise_nohuge",
            OsKind::Write => "os_write",
            OsKind::Read => "os_read",
            OsKind::Exit => "os_exit",
            OsKind::Argv => "os_argv",
            OsKind::Open => "os_open",
            OsKind::Close => "os_close",
            OsKind::Clock => "os_clock",
            OsKind::Fs => "os_fs",
            OsKind::Dents => "os_dents",
            OsKind::Random => "os_random",
            OsKind::Sleep => "os_sleep",
            OsKind::AtomicCas => "os_atomic_cas",
            OsKind::AtomicAdd => "os_atomic_add",
            OsKind::AtomicSwap => "os_atomic_swap",
            OsKind::ThreadStart => "os_thread_start",
            OsKind::FutexWait => "os_futex_wait",
            OsKind::FutexWake => "os_futex_wake",
            OsKind::Discard => "os_discard",
            OsKind::State => "os_state",
            OsKind::Io => "os_io",
            OsKind::ThreadWord => "os_thread_word",
            OsKind::AdviseHuge => "os_advise_huge",
            OsKind::Syscall => "os_syscall",
            OsKind::StackSyscall => "os_stack_syscall",
            OsKind::LibraryEnter => "library_enter",
            OsKind::LibraryLeave => "library_leave",
            OsKind::CallbackLeave => "callback_leave",
            OsKind::CpuBits => "os_cpu_bits",
        }
    }

    /// How many operands the call reads (the others are not looked at).
    pub fn arity(self) -> usize {
        match self {
            OsKind::Argv
            | OsKind::State
            | OsKind::ThreadWord
            | OsKind::LibraryEnter
            | OsKind::LibraryLeave
            | OsKind::CallbackLeave
            | OsKind::CpuBits => 0,
            OsKind::Reserve
            | OsKind::Exit
            | OsKind::Close
            | OsKind::Syscall
            | OsKind::StackSyscall => 1,
            OsKind::Commit
            | OsKind::Release
            | OsKind::AdviseNoHuge
            | OsKind::AdviseHuge
            | OsKind::Discard
            | OsKind::Open
            | OsKind::Clock
            | OsKind::Random
            | OsKind::Sleep
            | OsKind::AtomicAdd
            | OsKind::AtomicSwap
            | OsKind::FutexWake => 2,
            OsKind::Remap
            | OsKind::Write
            | OsKind::Read
            | OsKind::Fs
            | OsKind::Dents
            | OsKind::AtomicCas
            | OsKind::ThreadStart
            | OsKind::FutexWait
            | OsKind::Io => 3,
        }
    }
}

/// The error values of an `OsKind` call.
pub const OS_NOMEM: i64 = -1;
pub const OS_BAD: i64 = -2;
pub const OS_FAIL: i64 = -3;
/// `Open` and `Fs` (and `Dents`): no such file or directory, and permission denied. Any other failure is the
/// system's error number, negated (`-17` for "exists"; the interpreter gives the Linux numbers on every host).
/// Windows still gives `OS_FAIL` for the others. (A directory opens for reading on Linux and
/// fails at the first read with `EISDIR` (-21); on Windows it fails to open with `OS_ACCES`.)
pub const OS_NOENT: i64 = -4;
pub const OS_ACCES: i64 = -5;

#[derive(Clone, PartialEq, Debug)]
pub enum Op {
    Const(IrTy, Const),
    Bin(BinOp, Value, Value),
    /// Like `Bin` for `Add`, `Sub`, `Mul`, but stops the program on overflow (signed: `true`).
    Checked(BinOp, bool, Value, Value),
    /// `Checked` that only stops when the test holds: the other way it is the wrapping operation. Made when
    /// a branch's side runs ahead of the branch.
    CheckedIf(BinOp, bool, Test, Value, Value),
    Cmp(CmpOp, Value, Value),
    /// The second value when the bool is true, else the third (both are already computed).
    Select(Value, Value, Value),
    /// `a * b + c` with a single rounding (floats only): the same result on every target.
    Fma(Value, Value, Value),
    Neg(Value),
    /// A float square root or rounding to a whole number (see `FUn`).
    FUn(FUn, Value),
    /// A count of the bits of an `i64`, as an `i64`.
    Bits(BitFn, Value),
    /// Looks at the 16 bytes at a pointer together and gives the number of the first one that `Scan` picks, or 16.
    Scan(Scan, Value),
    /// `(p, table)`: the number of the first of the 16 places from `p` where the four bytes from there match one
    /// of the table's groups, or 16. Reads `p[0..19]`. The table holds, for each of the four positions, 16 bytes
    /// indexed by the low half of a byte and 16 by its high half, one bit for each group.
    ScanSet(Value, Value),
    Not(Value),
    VUn(VUn, Value),
    VBin(VBin, Value, Value),
    Cast(CastKind, Value, IrTy),
    Call(FuncId, Vec<Value>),
    /// Reserve stack space of this size and alignment (in bytes); gives its address.
    Slot(u32, u32),
    /// An address moved by a number of bytes.
    PtrAdd(Value, Value),
    /// Copy this many bytes from the second address to the first (the areas do not overlap).
    MemCopy(Value, Value, Value),
    /// `VecWide(k, out, b)`: a lane operation on 32 bytes with AVX2 (`--cpu=x86-64-v3`). `k` below 64 is the number
    /// of a `VBin` in `rtVecBin`: `*out = *out op *b`. From 64 on it is 64 plus a kind of `rtVecChecked`, and the
    /// result is not 0 when a lane did not fit.
    VecWide(u8, Value, Value),
    /// The address of the n-th piece of static data (a string literal, a table).
    DataAddr(u32),
    /// The address of a function, for a call through a pointer.
    FuncAddr(FuncId),
    /// Call through a function address, with the signature the callee must have.
    CallPtr(Vec<IrTy>, IrTy, Value, Vec<Value>),
    /// Write bytes (address, length) to the program's output.
    Print(Value, Value),
    Load(IrTy, Value),
    Store(Value, Value),
    /// Heap memory of the given size in bytes; gives its address.
    Alloc(Value),
    /// Change the size of a heap block (a null address allocates): gives the block's address, which may
    /// be a new one. The first bytes up to the smaller size are kept, the rest is zero; the old
    /// address is dead. A large block can move without copying.
    Realloc(Value, Value),
    /// The block, and the bytes it was asked for where its type says (a box), else 0.
    Free(Value, u32),
    /// Prepares a context for `CtxSwitch`: a stack of `size` bytes at `base` (addresses grow down from the end
    /// in compiled code) and the function it starts in, `code(env)`, which never returns. Gives the
    /// context's handle. Nothing runs yet.
    CtxInit(Value, Value, Value, Value),
    /// Saves the running context's handle at the address in the first value and continues the context
    /// whose handle is the second. Comes back when something switches to the saved handle.
    CtxSwitch(Value, Value),
    /// An operating system memory call (see `OsKind`); the operands past its arity repeat the first.
    Os(OsKind, Value, Value, Value),
    /// Call a function of a foreign library, by its number in `Module::foreign`. The operands past the
    /// declared parameters (a C variadic's) carry their own types.
    CallForeign(u32, Vec<Value>),
    /// The address of a foreign variable (`ext "C" var`), by its number in `Module::foreign`.
    ForeignAddr(u32),
    /// Run an `asm` block over the buffer at the address: eight bytes for each operand.
    Asm(Box<AsmBlock>, Value),
}

/// An assembled `asm` block: its machine code and the registers that carry operands.
#[derive(Clone, PartialEq, Debug)]
pub struct AsmBlock {
    pub code: Vec<u8>,
    pub operands: Vec<AsmReg>,
    /// The general and float registers the block destroys, a bit each.
    pub int_used: u32,
    pub float_used: u32,
}

/// The register of one operand of an `asm` block.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct AsmReg {
    pub reg: u8,
    pub float: bool,
    pub changed: bool,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Inst {
    /// The value this makes, when it makes one.
    pub result: Option<Value>,
    pub op: Op,
    pub span: Span,
}

/// Where a jump goes and the values it hands to the block's parameters.
#[derive(Clone, PartialEq, Debug)]
pub struct Target {
    pub block: BlockId,
    pub args: Vec<Value>,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Term {
    Jump(Target),
    Branch(Value, Target, Target),
    Return(Option<Value>),
    /// Stop the program with a message (a bug was found: overflow, bounds, `panic`), and where in the source
    /// (a location, see `Span::at`; the default span says nowhere).
    Stop(String, Span),
    Unreachable,
}

#[derive(Clone, Default, Debug)]
pub struct Block {
    pub params: Vec<Value>,
    pub insts: Vec<usize>,
    pub term: Option<Term>,
    /// The header of a loop that finishes what a vectorised loop left over (or is the vector loop):
    /// the unroller and the vectoriser leave it alone.
    pub tail: bool,
    /// The checked copy of a loop that `opt::bce` made a check-free copy of: it runs only when the
    /// guard in front of the loops fails, so `@checkfree` does not count what it still tests.
    pub slow: bool,
}

#[derive(Clone, Debug)]
pub struct Func {
    pub name: String,
    pub params: Vec<IrTy>,
    pub ret: IrTy,
    /// The type of each value.
    pub values: Vec<IrTy>,
    pub blocks: Vec<Block>,
    pub insts: Vec<Inst>,
    /// Set for a function written `@checkfree`: the module and the declaration it came from. The
    /// optimiser keeps it a function of its own, and the build fails when an index test is left on
    /// its fast path (`opt::kept_checks`).
    pub checkfree: Option<(u32, Span)>,
    /// Set for a function written `@inline_always`: the inliner copies it into every call whatever its
    /// size; the build fails if a call to it is left (it is recursive).
    pub inline_always: Option<(u32, Span)>,
    /// Set for a function written `@leaf`: a promise that, once optimised, it makes no calls and keeps
    /// no stack slot, so the code generator needs no frame for it; the build fails otherwise.
    pub leaf: Option<(u32, Span)>,
    /// Set for each `Promise` the function makes, in the order of `Promise::ALL`: the build fails if it, or
    /// anything it calls, breaks it (`effects`).
    pub promises: [Option<(u32, Span)>; 3],
    /// A part of the runtime whose waiting and shared state do not count against a promise: the one-time
    /// set-up of a module value and the arenas' epoch counter.
    pub boundary: bool,
    /// The calls (instruction numbers) that go through a method table, for `effects`.
    pub dyn_calls: std::collections::BTreeMap<usize, DynCall>,
    /// C calls this function (a callback): it takes and gives what the C convention passes. Only the
    /// Windows x86-64 backend, whose own convention differs, gives it an entry of its own.
    pub c_callback: bool,
    /// For an `@export` wrapper: where C puts the arguments and takes the result. Without it a callback
    /// is placed like any call of the compiler's own.
    pub c_abi: Option<Box<CAbi>>,
    /// The pointer parameters that are `let` parameters passed in memory: what they reach is not written during
    /// the call. Set by lowering.
    pub let_ptrs: Vec<Value>,
    /// The loads (instruction numbers) whose address comes from a `let` pointer parameter through `ptradd` and
    /// other such loads: frozen for the whole call. Set by `opt::frozen`; an inlined copy never has the mark.
    pub frozen: std::collections::HashSet<usize>,
    /// The source variables of the function, for a debugger. Set by lowering; the optimiser does not
    /// keep them in step, so a debug run is not optimised.
    pub vars: Vec<DebugVar>,
}

/// The keys of `Module::methods` that are not a method: the glue a table or an environment holds.
pub mod glue_slot {
    const TABLE: u32 = u32::MAX;
    pub const OBJ_DROP: (u32, u32) = (TABLE, 0);
    pub const OBJ_CLONE: (u32, u32) = (TABLE, 1);
    pub const ANY_DROP: (u32, u32) = (TABLE, 2);
    pub const ENV_DROP: (u32, u32) = (TABLE, 3);
    pub const ANY_EQ: (u32, u32) = (TABLE, 4);
    pub const ANY_HASH: (u32, u32) = (TABLE, 5);
    /// The drop functions the library keeps as raw addresses (an arena's records).
    pub const RAW_DROP: (u32, u32) = (TABLE, 6);

    /// Whether a key names glue, which is traced where it can be, and not a method.
    pub fn is_glue(key: (u32, u32)) -> bool {
        key.0 == TABLE
    }
}

/// What a function can promise never to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Promise {
    NoAlloc,
    NoWait,
    Pure,
}

impl Promise {
    pub const ALL: [Promise; 3] = [Promise::NoAlloc, Promise::NoWait, Promise::Pure];

    /// The word of the attribute.
    pub fn word(self) -> &'static str {
        match self {
            Promise::NoAlloc => "noalloc",
            Promise::NoWait => "nowait",
            Promise::Pure => "pure",
        }
    }

    /// Its bit in a set of promises.
    pub fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// What `effects` must know about an instruction beyond the instruction itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DynCall {
    /// A call through a method table: any method in the slot `Module::methods` names.
    Any((u32, u32)),
    /// The same, for a method declared with these promises (bits): each is checked where it is written.
    Promised((u32, u32), u8),
    /// The drop of a boxed value, which frees its heap copy.
    Frees,
    /// A C function declared `@assume`, with the promises (bits) taken on trust.
    Assumed(u8),
    /// A call of a function value: where it cannot be traced, it may be any of `Module::values`.
    Value,
    /// The address of a module `var`.
    ModuleVar,
}

/// How a debugger shows a variable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugKind {
    /// An integer of this many bytes.
    Int {
        bytes: u8,
        signed: bool,
    },
    Float {
        bytes: u8,
    },
    Bool,
    Char,
    /// `string` or `str`: an address and a length.
    Text,
    /// Anything else: only its type is shown.
    Other,
}

/// Where a source variable lives while its function runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DebugLoc {
    /// In this SSA value.
    Val(Value),
    /// In memory at the address this value holds.
    Mem(Value),
}

/// A named variable of a function (a parameter, `const`, `var` or pattern name).
#[derive(Clone, Debug)]
pub struct DebugVar {
    pub name: String,
    /// The type as the source writes it.
    pub ty: String,
    pub kind: DebugKind,
    pub loc: DebugLoc,
    /// The source line (a location, see `Span::at`) of the declaration; the variable is in scope from there.
    pub from: Span,
}

/// A function the system's loader provides from a library outside the program (`ext "C" fn`).
#[derive(Clone, PartialEq, Debug)]
pub struct ForeignFn {
    /// The library as the program names it (`m`, `libm.so.6`), or none for the system's C library.
    pub lib: Option<String>,
    /// The symbol the library exports.
    pub symbol: String,
    /// The types of the operands of a call. A C variadic has one entry per operand of that call, so calls
    /// of different shapes are different entries.
    pub params: Vec<IrTy>,
    /// Where each operand travels, decided by the target's C convention.
    pub locs: Vec<AbiLoc>,
    /// `IrTy::Void` for no result.
    pub ret: IrTy,
    /// The registers of a struct result: where each piece arrives and its offset. The first operand is then
    /// the address to store them at (its place is `AbiLoc::Dest`).
    pub ret_regs: Vec<(AbiLoc, u32, IrTy)>,
    /// A C variadic function.
    pub variadic: bool,
    /// A variable, not a function: only its address is asked for (see `Op::ForeignAddr`).
    pub data: bool,
}

/// The C convention of one function that C calls.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct CAbi {
    /// Per parameter.
    pub params: Vec<AbiLoc>,
    /// For a struct that goes back in registers: the function returns its address, and each register
    /// gets the piece of this type at this offset.
    pub result: Vec<(AbiLoc, u32, IrTy)>,
}

/// One `@export` function.
#[derive(Clone, Debug)]
pub struct Export {
    /// The name the library gives it.
    pub symbol: String,
    /// The name of its C-callable wrapper among the module's functions.
    pub func: String,
    /// Its declaration for the C header.
    pub declaration: String,
}

/// Where an operand of a foreign call, or a piece of its result, is kept.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AbiLoc {
    /// The n-th integer argument (or result) register of the convention.
    Int(u8),
    /// The n-th floating-point argument (or result) register.
    Float(u8),
    /// Windows x64, a variadic float: in the vector and the integer register of its position.
    Both(u8),
    /// The AArch64 register that holds the address of a large result.
    X8,
    /// The x87 register `st0`, where System V returns a `long double`.
    X87,
    /// In the outgoing argument area, `bytes` wide, `off` bytes from the stack pointer.
    Stack { off: u32, bytes: u8 },
    /// Not passed: the address where the result registers are stored.
    Dest,
    /// Not passed: the address of the function to call (`@indirect`). Such an entry imports nothing.
    Target,
}

#[derive(Clone, Default, Debug)]
pub struct Module {
    /// The `--cpu` level the program is built for (1 is the baseline).
    pub cpu_level: i64,
    pub funcs: Vec<Func>,
    /// The foreign functions the program calls (see `Op::CallForeign`).
    pub foreign: Vec<ForeignFn>,
    /// The `@export` functions (what a shared library gives its users).
    pub exports: Vec<Export>,
    /// A shared library whose callers run at the same time (`build --lib --concurrent`): no export lock.
    pub concurrent: bool,
    /// The module `var`s the code reaches: their data block and who declares them.
    pub shared_vars: Vec<SharedVar>,
    /// The `typedef`s of the `@c struct`s the exports use, each after those it holds.
    pub c_types: Vec<String>,
    /// Static data, such as string literals.
    pub data: Vec<Vec<u8>>,
    /// The blocks of `data` that are embedded files still on disk; their entry there is empty.
    pub on_disk: std::collections::BTreeMap<u32, std::sync::Arc<crate::embedfile::Data>>,
    /// Where in the built image the writer left those files out (0: it did not).
    pub hole: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// The number of the zeroed data block that holds the words of `rtDataWord`, once a function asks.
    pub words: Option<u32>,
    /// The source files that locations (`Span::at`) name: file number `n` is `files[n - 1]`, written as a
    /// diagnostic writes it (`core.rt`, `main`).
    pub files: Vec<String>,
    /// What each method table slot can hold, by (interface or root `obj`, slot): filled in by lowering as
    /// it builds the tables, and read by `effects`.
    /// The functions that are used as values (closures, and functions passed or stored by name).
    pub values: std::collections::BTreeSet<FuncId>,
    pub methods: std::collections::BTreeMap<(u32, u32), std::collections::BTreeSet<FuncId>>,
}

/// A module `var` in static data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SharedVar {
    pub data: u32,
    pub name: String,
    /// The package that declares it (`core`, `std`, or one of the program's).
    pub package: String,
}

/// The words `rtDataWord` can name: the library keeps its own state there (the heap's chunk lists).
pub const DATA_WORDS: usize = 128;

impl Module {
    /// Adds a foreign function and gives its number (an equal declaration is shared).
    pub fn add_foreign(&mut self, f: ForeignFn) -> u32 {
        if let Some(i) = self.foreign.iter().position(|g| *g == f) {
            return i as u32;
        }
        self.foreign.push(f);
        self.foreign.len() as u32 - 1
    }

    /// Adds static data and gives its number (equal data is shared).
    pub fn add_data(&mut self, bytes: &[u8]) -> u32 {
        let same =
            |(i, d): (usize, &Vec<u8>)| d == bytes && !self.on_disk.contains_key(&(i as u32));
        if let Some(i) = self.data.iter().enumerate().position(same) {
            return i as u32;
        }
        self.data.push(bytes.to_vec());
        self.data.len() as u32 - 1
    }

    /// The block of writable words (made on first use).
    pub fn word_block(&mut self) -> u32 {
        if let Some(i) = self.words {
            return i;
        }
        let i = self.add_zeroed_data(DATA_WORDS * 8);
        self.words = Some(i);
        i
    }

    /// Adds an embedded file as static data without reading it.
    pub fn add_file(&mut self, file: std::sync::Arc<crate::embedfile::Data>) -> u32 {
        if let Some((i, _)) = self.on_disk.iter().find(|(_, f)| **f == file) {
            return *i;
        }
        let i = self.data.len() as u32;
        self.data.push(Vec::new());
        self.on_disk.insert(i, file);
        i
    }

    /// Adds `size` bytes of zeroed static data of its own (for variables that live for the whole program).
    pub fn add_zeroed_data(&mut self, size: usize) -> u32 {
        self.data.push(vec![0; size]);
        self.data.len() as u32 - 1
    }

    pub fn add(&mut self, f: Func) -> FuncId {
        self.funcs.push(f);
        FuncId(self.funcs.len() as u32 - 1)
    }
}

impl Func {
    /// A function with its entry block (block 0) holding the parameters.
    pub fn new(name: &str, params: &[IrTy], ret: IrTy) -> Func {
        let mut f = Func {
            name: name.to_string(),
            params: params.to_vec(),
            ret,
            values: Vec::new(),
            blocks: Vec::new(),
            insts: Vec::new(),
            checkfree: None,
            inline_always: None,
            leaf: None,
            promises: [None; 3],
            boundary: false,
            dyn_calls: Default::default(),
            c_callback: false,
            c_abi: None,
            let_ptrs: Vec::new(),
            frozen: std::collections::HashSet::new(),
            vars: Vec::new(),
        };
        let values: Vec<IrTy> = params.iter().map(|t| t.value()).collect();
        let entry = f.new_block(&values);
        debug_assert_eq!(entry, BlockId(0));
        f
    }

    pub fn entry(&self) -> BlockId {
        BlockId(0)
    }

    pub fn new_value(&mut self, ty: IrTy) -> Value {
        self.values.push(ty);
        Value(self.values.len() as u32 - 1)
    }

    pub fn ty(&self, v: Value) -> IrTy {
        self.values[v.0 as usize]
    }

    pub fn new_block(&mut self, params: &[IrTy]) -> BlockId {
        let ps = params.iter().map(|t| self.new_value(*t)).collect();
        self.blocks.push(Block {
            params: ps,
            ..Block::default()
        });
        BlockId(self.blocks.len() as u32 - 1)
    }

    pub fn block_params(&self, b: BlockId) -> &[Value] {
        &self.blocks[b.0 as usize].params
    }

    /// Adds an instruction to the end of a block. `ty` is the type of the result, `None` for
    /// instructions that make no value.
    pub fn emit(&mut self, b: BlockId, op: Op, ty: Option<IrTy>) -> Option<Value> {
        self.emit_at(b, op, ty, Span::new(0, 0))
    }

    pub fn emit_at(&mut self, b: BlockId, op: Op, ty: Option<IrTy>, span: Span) -> Option<Value> {
        let result = ty.map(|t| self.new_value(t));
        self.insts.push(Inst { result, op, span });
        let id = self.insts.len() - 1;
        self.blocks[b.0 as usize].insts.push(id);
        result
    }

    pub fn terminate(&mut self, b: BlockId, t: Term) {
        self.blocks[b.0 as usize].term = Some(t);
    }

    /// Removes the blocks that cannot be reached from the entry and renumbers the rest.
    pub fn compact(&mut self) {
        let n = self.blocks.len();
        let mut seen = vec![false; n];
        let mut stack = vec![0usize];
        seen[0] = true;
        while let Some(b) = stack.pop() {
            for s in self.successors(BlockId(b as u32)) {
                let s = s.0 as usize;
                if s < n && !seen[s] {
                    seen[s] = true;
                    stack.push(s);
                }
            }
        }
        if seen.iter().all(|x| *x) {
            return;
        }
        let mut map = vec![u32::MAX; n];
        let mut next = 0u32;
        for (i, keep) in seen.iter().enumerate() {
            if *keep {
                map[i] = next;
                next += 1;
            }
        }
        let old = std::mem::take(&mut self.blocks);
        for (i, mut b) in old.into_iter().enumerate() {
            if !seen[i] {
                continue;
            }
            let fix = |t: &mut Target| t.block = BlockId(map[t.block.0 as usize]);
            match &mut b.term {
                Some(Term::Jump(t)) => fix(t),
                Some(Term::Branch(_, a, c)) => {
                    fix(a);
                    fix(c);
                }
                _ => {}
            }
            self.blocks.push(b);
        }
    }

    /// The blocks a block can go to.
    pub fn successors(&self, b: BlockId) -> Vec<BlockId> {
        match &self.blocks[b.0 as usize].term {
            Some(Term::Jump(t)) => vec![t.block],
            Some(Term::Branch(_, a, c)) => vec![a.block, c.block],
            _ => Vec::new(),
        }
    }
}
