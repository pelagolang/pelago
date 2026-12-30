//! The SSE and AVX instructions, as one table: each row is the old two-operand form and, with `v` in
//! front, the AVX form with a separate destination (on `xmm` or `ymm` registers).

/// The mandatory prefix.
pub(super) const NP: u8 = 0;
pub(super) const P66: u8 = 1;
pub(super) const F3: u8 = 2;
pub(super) const F2: u8 = 3;

/// The opcode map: `0F`, `0F 38`, `0F 3A`.
pub(super) const M1: u8 = 1;
pub(super) const M2: u8 = 2;
pub(super) const M3: u8 = 3;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Shape {
    /// `op d, s` (legacy) and `vop d, a, s` (AVX).
    Binary,
    /// `op d, s, imm` and `vop d, a, s, imm`.
    BinaryImm,
    /// `op d, s` in both forms.
    Unary,
    /// `op d, s, imm` in both forms.
    UnaryImm,
    /// A move: also `op [m], s` with the opcode in `store`.
    Move { store: u8 },
    /// A compare that sets the flags and writes no register.
    Flags,
}

pub(super) struct Row {
    pub name: &'static str,
    pub pp: u8,
    pub map: u8,
    pub opcode: u8,
    pub shape: Shape,
}

const fn row(name: &'static str, pp: u8, map: u8, opcode: u8, shape: Shape) -> Row {
    Row {
        name,
        pp,
        map,
        opcode,
        shape,
    }
}

macro_rules! table {
    ($($name:literal $pp:ident $map:ident $op:literal $shape:expr;)*) => {
        &[$(row($name, $pp, $map, $op, $shape)),*]
    };
}

use Shape::{Binary as B, BinaryImm as BI, Flags as FL, Unary as U, UnaryImm as UI};

const fn mv(store: u8) -> Shape {
    Shape::Move { store }
}

/// Sorted by name (a test checks it), so that a name is found by halving.
pub(super) const TABLE: &[Row] = table! {
    "addpd" P66 M1 0x58 B; "addps" NP M1 0x58 B; "addsd" F2 M1 0x58 B; "addss" F3 M1 0x58 B;
    "aesdec" P66 M2 0xde B; "aesdeclast" P66 M2 0xdf B; "aesenc" P66 M2 0xdc B;
    "aesenclast" P66 M2 0xdd B; "andnpd" P66 M1 0x55 B; "andnps" NP M1 0x55 B;
    "andpd" P66 M1 0x54 B; "andps" NP M1 0x54 B; "blendps" P66 M3 0x0c BI;
    "comisd" P66 M1 0x2f FL; "comiss" NP M1 0x2f FL; "cvtdq2ps" NP M1 0x5b U;
    "cvtps2dq" P66 M1 0x5b U; "cvtsd2ss" F2 M1 0x5a B; "cvtss2sd" F3 M1 0x5a B;
    "cvttps2dq" F3 M1 0x5b U; "divpd" P66 M1 0x5e B; "divps" NP M1 0x5e B; "divsd" F2 M1 0x5e B;
    "divss" F3 M1 0x5e B; "maxpd" P66 M1 0x5f B; "maxps" NP M1 0x5f B; "maxsd" F2 M1 0x5f B;
    "maxss" F3 M1 0x5f B; "minpd" P66 M1 0x5d B; "minps" NP M1 0x5d B; "minsd" F2 M1 0x5d B;
    "minss" F3 M1 0x5d B; "movapd" P66 M1 0x28 mv(0x29); "movaps" NP M1 0x28 mv(0x29);
    "movdqa" P66 M1 0x6f mv(0x7f); "movdqu" F3 M1 0x6f mv(0x7f); "movupd" P66 M1 0x10 mv(0x11);
    "movups" NP M1 0x10 mv(0x11); "mulpd" P66 M1 0x59 B; "mulps" NP M1 0x59 B;
    "mulsd" F2 M1 0x59 B; "mulss" F3 M1 0x59 B; "orpd" P66 M1 0x56 B; "orps" NP M1 0x56 B;
    "packssdw" P66 M1 0x6b B; "packsswb" P66 M1 0x63 B; "packuswb" P66 M1 0x67 B;
    "paddb" P66 M1 0xfc B; "paddd" P66 M1 0xfe B; "paddq" P66 M1 0xd4 B; "paddsb" P66 M1 0xec B;
    "paddsw" P66 M1 0xed B; "paddusb" P66 M1 0xdc B; "paddusw" P66 M1 0xdd B;
    "paddw" P66 M1 0xfd B; "palignr" P66 M3 0x0f BI; "pand" P66 M1 0xdb B; "pandn" P66 M1 0xdf B;
    "pavgb" P66 M1 0xe0 B; "pavgw" P66 M1 0xe3 B; "pclmulqdq" P66 M3 0x44 BI;
    "pcmpeqb" P66 M1 0x74 B; "pcmpeqd" P66 M1 0x76 B; "pcmpeqq" P66 M2 0x29 B;
    "pcmpeqw" P66 M1 0x75 B; "pcmpgtb" P66 M1 0x64 B; "pcmpgtd" P66 M1 0x66 B;
    "pcmpgtq" P66 M2 0x37 B; "pcmpgtw" P66 M1 0x65 B; "pmaddubsw" P66 M2 0x04 B;
    "pmaddwd" P66 M1 0xf5 B; "pmaxsd" P66 M2 0x3d B; "pmaxsw" P66 M1 0xee B;
    "pmaxub" P66 M1 0xde B; "pminsd" P66 M2 0x39 B; "pminsw" P66 M1 0xea B; "pminub" P66 M1 0xda B;
    "pmulhuw" P66 M1 0xe4 B; "pmulhw" P66 M1 0xe5 B; "pmulld" P66 M2 0x40 B;
    "pmullw" P66 M1 0xd5 B; "pmuludq" P66 M1 0xf4 B; "por" P66 M1 0xeb B; "psadbw" P66 M1 0xf6 B;
    "pshufb" P66 M2 0x00 B; "pshufd" P66 M1 0x70 UI; "pshufhw" F3 M1 0x70 UI;
    "pshuflw" F2 M1 0x70 UI; "psubb" P66 M1 0xf8 B; "psubd" P66 M1 0xfa B; "psubq" P66 M1 0xfb B;
    "psubsb" P66 M1 0xe8 B; "psubsw" P66 M1 0xe9 B; "psubusb" P66 M1 0xd8 B;
    "psubusw" P66 M1 0xd9 B; "psubw" P66 M1 0xf9 B; "ptest" P66 M2 0x17 FL;
    "punpckhbw" P66 M1 0x68 B; "punpckhdq" P66 M1 0x6a B; "punpckhqdq" P66 M1 0x6d B;
    "punpckhwd" P66 M1 0x69 B; "punpcklbw" P66 M1 0x60 B; "punpckldq" P66 M1 0x62 B;
    "punpcklqdq" P66 M1 0x6c B; "punpcklwd" P66 M1 0x61 B; "pxor" P66 M1 0xef B;
    "rcpps" NP M1 0x53 U; "roundpd" P66 M3 0x09 UI; "roundps" P66 M3 0x08 UI;
    "rsqrtps" NP M1 0x52 U; "shufpd" P66 M1 0xc6 BI; "shufps" NP M1 0xc6 BI;
    "sqrtpd" P66 M1 0x51 U; "sqrtps" NP M1 0x51 U; "sqrtsd" F2 M1 0x51 B; "sqrtss" F3 M1 0x51 B;
    "subpd" P66 M1 0x5c B; "subps" NP M1 0x5c B; "subsd" F2 M1 0x5c B; "subss" F3 M1 0x5c B;
    "ucomisd" P66 M1 0x2e FL; "ucomiss" NP M1 0x2e FL; "unpckhps" NP M1 0x15 B;
    "unpcklps" NP M1 0x14 B; "xorpd" P66 M1 0x57 B; "xorps" NP M1 0x57 B;
};

pub(super) fn find(name: &str) -> Option<&'static Row> {
    TABLE
        .binary_search_by(|r| r.name.cmp(name))
        .ok()
        .map(|i| &TABLE[i])
}

/// Shifts of each element by a number: `(name, opcode, register field)`.
pub(super) const SHIFTS: [(&str, u8, u8); 10] = [
    ("pslld", 0x72, 6),
    ("pslldq", 0x73, 7),
    ("psllq", 0x73, 6),
    ("psllw", 0x71, 6),
    ("psrad", 0x72, 4),
    ("psraw", 0x71, 4),
    ("psrld", 0x72, 2),
    ("psrldq", 0x73, 3),
    ("psrlq", 0x73, 2),
    ("psrlw", 0x71, 2),
];
