//! Where each piece of a foreign call travels: the C conventions of the targets (System V x86-64, Windows x64,
//! and AAPCS64 with its Apple and Windows variants). The answer is a list of register and stack places, so the
//! backends only move values and never classify anything themselves.

use crate::ir::{AbiLoc, IrTy};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Cc {
    SysV,
    Win64,
    Aapcs { apple: bool, windows: bool },
}

impl Cc {
    pub(crate) fn of(os: &str, arch: &str) -> Cc {
        match (arch, os) {
            ("aarch64", os) => Cc::Aapcs {
                apple: os == "macos",
                windows: os == "windows",
            },
            (_, "windows") => Cc::Win64,
            _ => Cc::SysV,
        }
    }
}

/// What C takes a value in memory to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Struct,
    /// `__int128` and `unsigned __int128`.
    Int128,
    /// The x87 80-bit `long double` of System V x86-64, in 16 bytes.
    LongDouble,
    /// A 16-byte vector (`__m128`, `float32x4_t`) or `__float128`, which travels the same way.
    Vector,
}

/// A struct as C lays it out: its size and the scalars in it, at their offsets.
#[derive(Clone, Debug)]
pub(crate) struct StructDesc {
    pub class: Class,
    pub size: u32,
    /// The alignment of the whole, `@align` included.
    pub align: u32,
    /// The alignment its members ask for, which is what AAPCS64 goes by: 1 in a packed struct.
    pub natural: u32,
    pub leaves: Vec<(u32, IrTy)>,
}

impl StructDesc {
    /// The element type and count of a homogeneous floating-point aggregate (one to four equal floats).
    fn hfa(&self) -> Option<(IrTy, u32)> {
        let (_, first) = *self.leaves.first()?;
        let n = self.leaves.len() as u32;
        if !first.is_float() || !self.leaves.iter().all(|(_, t)| *t == first) {
            return None;
        }
        // The members of a union lie over each other: what counts is the places that hold a float.
        let mut places: Vec<u32> = self.leaves.iter().map(|(o, _)| *o).collect();
        places.sort_unstable();
        places.dedup();
        let n = if places.len() == n as usize {
            n
        } else {
            places.len() as u32
        };
        (n <= 4 && n * first.size() == self.size).then_some((first, n))
    }

    fn eightbytes(&self) -> u32 {
        self.size.div_ceil(8)
    }

    /// System V: whether anything lies in this eightbyte. One that holds only padding is not passed at all.
    fn used(&self, k: u32) -> bool {
        self.class != Class::Struct
            || self
                .leaves
                .iter()
                .any(|(o, t)| o / 8 <= k && k <= (o + t.size() - 1) / 8)
    }

    /// System V: an eightbyte is passed in a vector register only when everything in it is a float.
    fn sse(&self, k: u32) -> bool {
        if self.class == Class::Int128 {
            return false;
        }
        self.leaves
            .iter()
            .filter(|(o, t)| o / 8 <= k && k <= (o + t.size() - 1) / 8)
            .all(|(_, t)| t.is_float())
    }

    /// System V: passed in memory, because it is large or has a member off its own alignment (`@packed`).
    fn in_memory(&self) -> bool {
        self.size > 16
            || self.class == Class::Struct && self.leaves.iter().any(|(o, t)| o % t.size() != 0)
    }
}

#[derive(Clone, Debug)]
pub(crate) enum ArgKind {
    /// A number or address. `ty` is the type in a register, `bytes` the width of the declared type.
    Scalar {
        ty: IrTy,
        bytes: u32,
    },
    Struct(StructDesc),
}

/// Which part of an argument a place receives.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Part {
    /// The argument's own value.
    Value,
    /// `ty` loaded from the struct's copy at this offset.
    Load(u32, IrTy),
    /// The address of the struct's copy (passed by reference).
    Addr,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placed {
    pub arg: usize,
    pub part: Part,
    pub loc: AbiLoc,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum RetPlace {
    /// A scalar or no result: the usual result register.
    Plain,
    /// A struct that comes back in registers: where each piece is, and its offset in the struct.
    Regs(Vec<(AbiLoc, u32, IrTy)>),
    /// A struct the callee writes through an address passed in this place.
    Indirect(AbiLoc),
}

/// The running counts of one call.
struct State {
    int: u8,
    float: u8,
    stack: u32,
}

impl State {
    fn stack_slot(&mut self, bytes: u32, align: u32) -> AbiLoc {
        let off = self.stack.div_ceil(align) * align;
        self.stack = off + bytes;
        AbiLoc::Stack {
            off,
            bytes: bytes.min(8) as u8,
        }
    }
}

impl State {
    /// A 16-byte value on the stack, at a multiple of 16, as two words.
    fn stack_pair(&mut self) -> [(u32, AbiLoc); 2] {
        let low = self.stack_slot(8, 16);
        [(0, low), (8, self.stack_slot(8, 8))]
    }
}

/// Places the arguments of a call. The first `fixed` arguments are declared; the rest are variadic. `ret` is
/// the result when it is a struct.
pub(crate) fn plan(
    cc: Cc,
    args: &[ArgKind],
    fixed: usize,
    variadic: bool,
    ret: Option<&StructDesc>,
) -> (Vec<Placed>, RetPlace) {
    let mut st = State {
        int: 0,
        float: 0,
        stack: 0,
    };
    let ret_place = ret.map_or(RetPlace::Plain, |r| return_place(cc, r, &mut st));
    let mut out = Vec::new();
    for (arg, a) in args.iter().enumerate() {
        let extra = variadic && arg >= fixed;
        match cc {
            Cc::SysV => sysv(&mut st, &mut out, arg, a),
            Cc::Win64 => win64(&mut st, &mut out, arg, a, extra),
            Cc::Aapcs { apple, windows } => {
                if apple && extra {
                    // Apple passes every variadic argument on the stack, in 8-byte slots.
                    let loc = st.stack_slot(8, 8);
                    out.push(Placed {
                        arg,
                        part: Part::Value,
                        loc,
                    });
                } else {
                    // Windows treats the floats of a variadic function like integers.
                    aapcs(&mut st, &mut out, arg, a, apple, windows && variadic);
                }
            }
        }
    }
    (out, ret_place)
}

fn return_place(cc: Cc, r: &StructDesc, st: &mut State) -> RetPlace {
    // Both come back in the first vector register, on Windows x64 too.
    if r.class == Class::Vector || (r.class == Class::Int128 && cc == Cc::Win64) {
        return RetPlace::Regs(vec![(AbiLoc::Float(0), 0, IrTy::V2I64)]);
    }
    if r.class == Class::LongDouble {
        return RetPlace::Regs(vec![(AbiLoc::X87, 0, IrTy::V2I64)]);
    }
    match cc {
        Cc::SysV => {
            if r.in_memory() {
                st.int = 1;
                return RetPlace::Indirect(AbiLoc::Int(0));
            }
            let (mut int, mut float) = (0, 0);
            let mut v = Vec::new();
            for k in (0..r.eightbytes()).filter(|&k| r.used(k)) {
                if r.sse(k) {
                    v.push((AbiLoc::Float(float), 8 * k, IrTy::F64));
                    float += 1;
                } else {
                    v.push((AbiLoc::Int(int), 8 * k, IrTy::I64));
                    int += 1;
                }
            }
            RetPlace::Regs(v)
        }
        Cc::Win64 => {
            if matches!(r.size, 1 | 2 | 4 | 8) {
                RetPlace::Regs(vec![(AbiLoc::Int(0), 0, IrTy::I64)])
            } else {
                st.int = 1;
                RetPlace::Indirect(AbiLoc::Int(0))
            }
        }
        Cc::Aapcs { .. } => {
            if let Some((t, n)) = r.hfa() {
                RetPlace::Regs(
                    (0..n)
                        .map(|i| (AbiLoc::Float(i as u8), i * t.size(), t))
                        .collect(),
                )
            } else if r.size <= 16 {
                RetPlace::Regs(
                    (0..r.eightbytes())
                        .map(|k| (AbiLoc::Int(k as u8), 8 * k, IrTy::I64))
                        .collect(),
                )
            } else {
                // The address travels in `x8`, outside the argument registers.
                RetPlace::Indirect(AbiLoc::X8)
            }
        }
    }
}

fn sysv(st: &mut State, out: &mut Vec<Placed>, arg: usize, a: &ArgKind) {
    let mut push = |part, loc| out.push(Placed { arg, part, loc });
    match a {
        ArgKind::Scalar { ty, .. } => {
            let loc = if ty.is_float() && st.float < 8 {
                st.float += 1;
                AbiLoc::Float(st.float - 1)
            } else if !ty.is_float() && st.int < 6 {
                st.int += 1;
                AbiLoc::Int(st.int - 1)
            } else {
                st.stack_slot(8, 8)
            };
            push(Part::Value, loc);
        }
        ArgKind::Struct(s) if s.class == Class::Vector => {
            if st.float < 8 {
                st.float += 1;
                push(Part::Load(0, IrTy::V2I64), AbiLoc::Float(st.float - 1));
            } else {
                for (off, loc) in st.stack_pair() {
                    push(Part::Load(off, IrTy::I64), loc);
                }
            }
        }
        ArgKind::Struct(s) if s.class == Class::LongDouble => {
            // Always on the stack.
            for (off, loc) in st.stack_pair() {
                push(Part::Load(off, IrTy::I64), loc);
            }
        }
        ArgKind::Struct(s) if s.class == Class::Int128 && st.int + 2 > 6 => {
            // The whole value goes on the stack; a later argument may still take the free register.
            for (off, loc) in st.stack_pair() {
                push(Part::Load(off, IrTy::I64), loc);
            }
        }
        ArgKind::Struct(s) => {
            let n = s.eightbytes();
            let memory = s.in_memory();
            let used = |k: &u32| memory || s.used(*k);
            let floats = (0..n).filter(|k| used(k) && s.sse(*k)).count() as u32;
            let ints = (0..n).filter(used).count() as u32 - floats;
            // A struct goes wholly in registers or wholly on the stack.
            let fits =
                !memory && u32::from(st.int) + ints <= 6 && u32::from(st.float) + floats <= 8;
            for k in (0..n).filter(used) {
                let ty = if s.sse(k) && s.used(k) {
                    IrTy::F64
                } else {
                    IrTy::I64
                };
                let loc = if !fits {
                    st.stack_slot(8, if k == 0 && s.align >= 16 { 16 } else { 8 })
                } else if ty.is_float() {
                    st.float += 1;
                    AbiLoc::Float(st.float - 1)
                } else {
                    st.int += 1;
                    AbiLoc::Int(st.int - 1)
                };
                push(Part::Load(8 * k, ty), loc);
            }
        }
    }
}

fn win64(st: &mut State, out: &mut Vec<Placed>, arg: usize, a: &ArgKind, extra: bool) {
    // Each argument takes the register of its position; `st.int` counts positions.
    let pos = st.int;
    st.int += 1;
    let in_reg = pos < 4;
    let stack = AbiLoc::Stack {
        off: 8 * u32::from(pos),
        bytes: 8,
    };
    let (part, float) = match a {
        ArgKind::Scalar { ty, .. } => (Part::Value, ty.is_float()),
        // Structs of 1, 2, 4 or 8 bytes travel as an integer of that size; the others by reference.
        ArgKind::Struct(s) => match s.size {
            1 | 2 | 4 | 8 => (Part::Load(0, IrTy::Int(8 * s.size as u8)), false),
            _ => (Part::Addr, false),
        },
    };
    let loc = match (in_reg, float) {
        (false, _) => stack,
        (true, true) if extra => AbiLoc::Both(pos),
        (true, true) => AbiLoc::Float(pos),
        (true, false) => AbiLoc::Int(pos),
    };
    out.push(Placed { arg, part, loc });
}

fn aapcs(
    st: &mut State,
    out: &mut Vec<Placed>,
    arg: usize,
    a: &ArgKind,
    apple: bool,
    floats_as_ints: bool,
) {
    let mut push = |part, loc| out.push(Placed { arg, part, loc });
    // Apple packs the stack at each value's own size; the others give every value 8-byte slots.
    let slot = |st: &mut State, bytes: u32| {
        if apple {
            st.stack_slot(bytes, bytes.max(1))
        } else {
            st.stack_slot(8, 8)
        }
    };
    match a {
        ArgKind::Scalar { ty, bytes } => {
            let float = ty.is_float() && !floats_as_ints;
            let loc = if float && st.float < 8 {
                st.float += 1;
                AbiLoc::Float(st.float - 1)
            } else if !float && st.int < 8 {
                st.int += 1;
                AbiLoc::Int(st.int - 1)
            } else {
                slot(st, *bytes)
            };
            push(Part::Value, loc);
        }
        ArgKind::Struct(s) if s.class == Class::Vector => {
            if st.float < 8 {
                st.float += 1;
                push(Part::Load(0, IrTy::V2I64), AbiLoc::Float(st.float - 1));
            } else {
                for (off, loc) in st.stack_pair() {
                    push(Part::Load(off, IrTy::I64), loc);
                }
            }
        }
        ArgKind::Struct(s) if s.class == Class::Int128 => {
            // An even-numbered pair of registers; Apple takes any two in a row.
            if !apple {
                st.int = st.int.next_multiple_of(2);
            }
            if st.int + 2 <= 8 {
                for k in 0..2 {
                    st.int += 1;
                    push(Part::Load(8 * k, IrTy::I64), AbiLoc::Int(st.int - 1));
                }
            } else {
                st.int = 8;
                for (off, loc) in st.stack_pair() {
                    push(Part::Load(off, IrTy::I64), loc);
                }
            }
        }
        ArgKind::Struct(s) => {
            if let Some((t, n)) = s.hfa() {
                let n8 = n as u8;
                if st.float + n8 <= 8 {
                    for i in 0..n {
                        push(Part::Load(i * t.size(), t), AbiLoc::Float(st.float));
                        st.float += 1;
                    }
                } else {
                    st.float = 8;
                    if !apple {
                        st.stack = st.stack.div_ceil(8) * 8;
                    }
                    for i in 0..n {
                        let loc = st.stack_slot(t.size(), t.size());
                        push(Part::Load(i * t.size(), t), loc);
                    }
                    if !apple {
                        st.stack = st.stack.div_ceil(8) * 8;
                    }
                }
            } else if s.size > 16 {
                let loc = if st.int < 8 {
                    st.int += 1;
                    AbiLoc::Int(st.int - 1)
                } else {
                    st.stack_slot(8, 8)
                };
                push(Part::Addr, loc);
            } else {
                let n = s.eightbytes();
                if s.natural >= 16 {
                    // An even-numbered pair of registers, or a stack slot at a multiple of 16.
                    if !apple {
                        st.int = st.int.next_multiple_of(2);
                    }
                    if u32::from(st.int) + n > 8 {
                        st.stack = st.stack.next_multiple_of(16);
                    }
                }
                let fits = u32::from(st.int) + n <= 8;
                if !fits {
                    st.int = 8;
                }
                for k in 0..n {
                    let loc = if fits {
                        st.int += 1;
                        AbiLoc::Int(st.int - 1)
                    } else {
                        st.stack_slot(8, 8)
                    };
                    push(Part::Load(8 * k, IrTy::I64), loc);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use AbiLoc::{Float, Int, Stack, X8};

    const LINUX_ARM: Cc = Cc::Aapcs {
        apple: false,
        windows: false,
    };
    const APPLE: Cc = Cc::Aapcs {
        apple: true,
        windows: false,
    };

    fn st(size: u32, leaves: &[(u32, IrTy)]) -> StructDesc {
        StructDesc {
            class: Class::Struct,
            size,
            align: 8,
            natural: 8,
            leaves: leaves.to_vec(),
        }
    }

    fn locs(cc: Cc, args: &[ArgKind]) -> Vec<AbiLoc> {
        plan(cc, args, args.len(), false, None)
            .0
            .iter()
            .map(|p| p.loc)
            .collect()
    }

    fn i(bytes: u32) -> ArgKind {
        ArgKind::Scalar {
            ty: IrTy::I64,
            bytes,
        }
    }

    fn at(off: u32, bytes: u8) -> AbiLoc {
        Stack { off, bytes }
    }

    #[test]
    fn a_mixed_struct_uses_one_register_of_each_kind_on_system_v() {
        // struct { double x; int64_t n; }
        let s = st(16, &[(0, IrTy::F64), (8, IrTy::I64)]);
        assert_eq!(
            locs(Cc::SysV, &[ArgKind::Struct(s.clone())]),
            [Float(0), Int(0)]
        );
        // Two floats share an eightbyte; a float and an int share an integer one.
        let ff = st(8, &[(0, IrTy::F32), (4, IrTy::F32)]);
        assert_eq!(locs(Cc::SysV, &[ArgKind::Struct(ff)]), [Float(0)]);
        let fi = st(8, &[(0, IrTy::F32), (4, IrTy::I32)]);
        assert_eq!(locs(Cc::SysV, &[ArgKind::Struct(fi)]), [Int(0)]);
    }

    #[test]
    fn a_struct_that_does_not_fit_goes_wholly_on_the_stack() {
        let pair = st(16, &[(0, IrTy::I64), (8, IrTy::I64)]);
        let mut args = vec![i(8); 5];
        args.push(ArgKind::Struct(pair.clone()));
        args.push(i(8));
        assert_eq!(
            &locs(Cc::SysV, &args)[5..],
            [at(0, 8), at(8, 8), Int(5)],
            "a later scalar still takes the free register"
        );
        let mut args = vec![i(8); 7];
        args.push(ArgKind::Struct(pair));
        args.push(i(8));
        assert_eq!(
            &locs(LINUX_ARM, &args)[7..],
            [at(0, 8), at(8, 8), at(16, 8)]
        );
    }

    #[test]
    fn homogeneous_floats_travel_in_vector_registers_on_aarch64() {
        let quad = st(
            16,
            &[
                (0, IrTy::F32),
                (4, IrTy::F32),
                (8, IrTy::F32),
                (12, IrTy::F32),
            ],
        );
        assert_eq!(
            locs(LINUX_ARM, &[ArgKind::Struct(quad.clone())]),
            [Float(0), Float(1), Float(2), Float(3)]
        );
        // On System V the same struct is two SSE eightbytes.
        assert_eq!(
            locs(Cc::SysV, &[ArgKind::Struct(quad)]),
            [Float(0), Float(1)]
        );
    }

    #[test]
    fn big_structs_go_by_reference_or_through_x8() {
        let big = st(24, &[(0, IrTy::I64), (8, IrTy::I64), (16, IrTy::I64)]);
        assert_eq!(locs(LINUX_ARM, &[ArgKind::Struct(big.clone())]), [Int(0)]);
        assert_eq!(locs(Cc::Win64, &[ArgKind::Struct(big.clone())]), [Int(0)]);
        let (_, r) = plan(LINUX_ARM, &[i(8)], 1, false, Some(&big));
        assert_eq!(r, RetPlace::Indirect(X8));
        let (a, r) = plan(Cc::SysV, &[i(8)], 1, false, Some(&big));
        assert_eq!(r, RetPlace::Indirect(Int(0)));
        assert_eq!(
            a[0].loc,
            Int(1),
            "the hidden pointer takes the first register"
        );
    }

    #[test]
    fn apple_packs_the_stack_at_each_values_size() {
        let mut args = vec![i(8); 8];
        args.extend([i(1), i(1), i(4), i(8)]);
        assert_eq!(
            &locs(APPLE, &args)[8..],
            [at(0, 1), at(1, 1), at(4, 4), at(8, 8)]
        );
        assert_eq!(
            &locs(LINUX_ARM, &args)[8..],
            [at(0, 8), at(8, 8), at(16, 8), at(24, 8)]
        );
    }

    fn struct_of(class: Class) -> StructDesc {
        StructDesc {
            class,
            size: 16,
            align: 16,
            natural: 16,
            leaves: Vec::new(),
        }
    }

    fn wide(class: Class) -> ArgKind {
        ArgKind::Struct(struct_of(class))
    }

    #[test]
    fn a_128_bit_integer_takes_a_register_pair_or_an_aligned_stack_slot() {
        let x = wide(Class::Int128);
        assert_eq!(
            locs(LINUX_ARM, &[i(8), x.clone()]),
            [Int(0), Int(2), Int(3)]
        );
        assert_eq!(locs(APPLE, &[i(8), x.clone()]), [Int(0), Int(1), Int(2)]);
        let mut args = vec![i(8); 5];
        args.extend([x.clone(), i(8)]);
        assert_eq!(&locs(Cc::SysV, &args)[5..], [at(0, 8), at(8, 8), Int(5)]);
        let mut args = vec![i(8); 7];
        args.extend([x.clone(), i(8)]);
        assert_eq!(
            &locs(LINUX_ARM, &args)[7..],
            [at(0, 8), at(8, 8), at(16, 8)]
        );
        assert_eq!(locs(Cc::Win64, &[x]), [Int(0)]);
        // It has no fields to look at: both halves are integers.
        let (placed, ret) = plan(Cc::SysV, &[], 0, false, Some(&struct_of(Class::Int128)));
        assert!(placed.is_empty());
        assert_eq!(
            ret,
            RetPlace::Regs(vec![(Int(0), 0, IrTy::I64), (Int(1), 8, IrTy::I64)])
        );
    }

    #[test]
    fn a_vector_takes_one_vector_register() {
        let v = wide(Class::Vector);
        for cc in [Cc::SysV, LINUX_ARM, APPLE] {
            assert_eq!(locs(cc, &[v.clone(), v.clone()]), [Float(0), Float(1)]);
        }
        let mut args = vec![v.clone(); 9];
        args.insert(8, i(8));
        assert_eq!(&locs(Cc::SysV, &args)[8..], [Int(0), at(0, 8), at(8, 8)]);
        assert_eq!(locs(Cc::Win64, &[v]), [Int(0)]);
    }

    #[test]
    fn an_x87_long_double_is_passed_on_the_stack_and_returned_in_st0() {
        let x = wide(Class::LongDouble);
        assert_eq!(
            locs(Cc::SysV, &[i(8), x, i(8)]),
            [Int(0), at(0, 8), at(8, 8), Int(1)]
        );
        let (_, ret) = plan(Cc::SysV, &[], 0, false, Some(&struct_of(Class::LongDouble)));
        assert_eq!(ret, RetPlace::Regs(vec![(AbiLoc::X87, 0, IrTy::V2I64)]));
    }

    #[test]
    fn packed_structs_and_unions() {
        // struct __attribute__((packed)) { char c; int n; }: off its alignment, so in memory on System V.
        let packed = st(5, &[(0, IrTy::Int(8)), (1, IrTy::I32)]);
        assert_eq!(locs(Cc::SysV, &[ArgKind::Struct(packed)]), [at(0, 8)]);
        // union { float f[2]; float g; } is two floats to AAPCS64.
        let union = st(8, &[(0, IrTy::F32), (4, IrTy::F32), (0, IrTy::F32)]);
        assert_eq!(
            locs(LINUX_ARM, &[ArgKind::Struct(union)]),
            [Float(0), Float(1)]
        );
        // Padding that fills the second eightbyte takes no register.
        let padded = st(16, &[(0, IrTy::F32)]);
        assert_eq!(locs(Cc::SysV, &[ArgKind::Struct(padded)]), [Float(0)]);
    }
}
