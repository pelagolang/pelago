//! AArch64 assembly, for the instructions listed in `instruction`. Immediates are written without `#`
//! (a `#` names an operand).

use super::{number, Isa, Kind, Named, Out};

pub(super) struct A64;

const SP: u8 = 31;
const XZR: u32 = 31;

/// A general register as a line writes it: its number, whether it is 64 bits, and whether 31 means `sp`.
#[derive(Clone, Copy)]
pub(super) struct Gpr {
    pub(super) n: u32,
    pub(super) wide: bool,
    sp: bool,
}

impl Gpr {
    /// A base register that an instruction moves.
    pub(super) fn address(n: u32) -> Gpr {
        Gpr {
            n,
            wide: true,
            sp: false,
        }
    }
}

pub(super) fn gpr(s: &str) -> Option<Gpr> {
    let g = |n, wide, sp| Some(Gpr { n, wide, sp });
    match s {
        "xzr" => return g(31, true, false),
        "wzr" => return g(31, false, false),
        "sp" => return g(31, true, true),
        "wsp" => return g(31, false, true),
        "lr" => return g(30, true, false),
        "fp" => return g(29, true, false),
        _ => {}
    }
    let (wide, digits) = match s.as_bytes().first()? {
        b'x' => (true, &s[1..]),
        b'w' => (false, &s[1..]),
        _ => return None,
    };
    let n = index(digits)?;
    (n <= 30).then_some(Gpr { n, wide, sp: false })
}

/// A scalar float register `dN` or `sN`: its number and whether it is double.
fn fpr(s: &str) -> Option<(u32, bool)> {
    let (double, digits) = match s.as_bytes().first()? {
        b'd' => (true, &s[1..]),
        b's' => (false, &s[1..]),
        _ => return None,
    };
    let n = index(digits)?;
    (n <= 31).then_some((n, double))
}

/// A register number: one or two digits, no leading zero.
fn index(digits: &str) -> Option<u32> {
    match digits.as_bytes() {
        [a @ b'0'..=b'9'] => Some(u32::from(a - b'0')),
        [a @ b'1'..=b'9', b @ b'0'..=b'9'] => Some(u32::from((a - b'0') * 10 + (b - b'0'))),
        _ => None,
    }
}

fn condition(s: &str) -> Option<u32> {
    Some(match s {
        "eq" => 0,
        "ne" => 1,
        "cs" | "hs" => 2,
        "cc" | "lo" => 3,
        "mi" => 4,
        "pl" => 5,
        "vs" => 6,
        "vc" => 7,
        "hi" => 8,
        "ls" => 9,
        "ge" => 10,
        "lt" => 11,
        "gt" => 12,
        "le" => 13,
        "al" => 14,
        _ => return None,
    })
}

/// Jump kinds: where the offset goes in the instruction.
const IMM26: u8 = 0;
const IMM19: u8 = 1;
const IMM14: u8 = 2;

/// The `N:immr:imms` fields of a logical immediate, when `v` is a repeated run of ones.
fn logical_imm(v: u64, wide: bool) -> Option<u32> {
    let v = if wide {
        v
    } else {
        let low = v & 0xffff_ffff;
        if v >> 32 != 0 && v >> 32 != 0xffff_ffff {
            return None;
        }
        low | low << 32
    };
    if v == 0 || v == u64::MAX {
        return None;
    }
    let mut size = 64;
    while size > 2 {
        let half = size / 2;
        let mask = (1u64 << half) - 1;
        if v & mask != (v >> half) & mask {
            break;
        }
        size = half;
    }
    let mask = u64::MAX >> (64 - size);
    let elem = v & mask;
    let ones = elem.count_ones();
    let run = (1u64 << ones) - 1;
    let rotation = (0..size).find(|r| {
        let back = if *r == 0 {
            run
        } else {
            (run >> r | run << (size - r)) & mask
        };
        back == elem
    })?;
    let n = u32::from(size == 64);
    let imms = (!(size * 2 - 1) & 0x3f) | (ones - 1);
    Some(n << 12 | rotation << 6 | imms)
}

const SYSTEM: [(&str, u32); 8] = [
    ("cntfrq_el0", 0x5f00),
    ("cntvct_el0", 0x5f02),
    ("tpidr_el0", 0x5e82),
    ("nzcv", 0x5a10),
    ("fpcr", 0x5a20),
    ("fpsr", 0x5a21),
    ("ctr_el0", 0x5801),
    ("dczid_el0", 0x5807),
];

/// `op0:op1:CRn:CRm:op2` of a system register, by name or as `s3_3_c14_c0_2`.
fn system(s: &str) -> Option<u32> {
    if let Some(found) = SYSTEM.iter().find(|r| r.0 == s) {
        return Some(found.1);
    }
    let mut parts = s.strip_prefix('s')?.split('_');
    let mut field = |prefix: &str, max: u32| -> Option<u32> {
        let v: u32 = parts.next()?.strip_prefix(prefix)?.parse().ok()?;
        (v <= max).then_some(v)
    };
    let op0 = field("", 3)?;
    let op1 = field("", 7)?;
    let crn = field("c", 15)?;
    let crm = field("c", 15)?;
    let op2 = field("", 7)?;
    (op0 >= 2).then(|| (op0 - 2) << 14 | op1 << 11 | crn << 7 | crm << 3 | op2)
}

fn barrier(s: &str) -> Option<u32> {
    Some(match s {
        "sy" => 15,
        "st" => 14,
        "ld" => 13,
        "ish" => 11,
        "ishst" => 10,
        "ishld" => 9,
        "nsh" => 7,
        "nshst" => 6,
        "nshld" => 5,
        "osh" => 3,
        "oshst" => 2,
        "oshld" => 1,
        _ => return None,
    })
}

/// The parts of the operand list: commas inside brackets do not split.
pub(super) fn split(rest: &str) -> Vec<&str> {
    let mut out = Vec::with_capacity(4);
    let (mut depth, mut from) = (0i32, 0);
    for (i, c) in rest.bytes().enumerate() {
        match c {
            b'[' | b'{' => depth += 1,
            b']' | b'}' => depth -= 1,
            b',' if depth == 0 => {
                out.push(rest[from..i].trim_ascii());
                from = i + 1;
            }
            _ => {}
        }
    }
    if !rest.trim_ascii().is_empty() {
        out.push(rest[from..].trim_ascii());
    }
    out
}

/// `lsl 3` and the like after a register.
fn shift(s: &str) -> Option<(u32, u32)> {
    let (name, amount) = s.split_once(' ')?;
    let kind = match name {
        "lsl" => 0,
        "lsr" => 1,
        "asr" => 2,
        "ror" => 3,
        _ => return None,
    };
    let v = number(amount.trim_ascii())?;
    (0..64).contains(&v).then_some((kind, v as u32))
}

fn same(regs: &[Gpr]) -> Result<bool, String> {
    let wide = regs[0].wide;
    if regs.iter().any(|r| r.wide != wide) {
        return Err("mix of `x` and `w` registers".into());
    }
    Ok(wide)
}

fn reg(s: &str) -> Result<Gpr, String> {
    gpr(s).ok_or_else(|| format!("`{s}` is not a register"))
}

/// A register that is not `sp`.
pub(super) fn zr(s: &str) -> Result<Gpr, String> {
    let r = reg(s)?;
    if r.sp {
        return Err("`sp` cannot be used here".into());
    }
    Ok(r)
}

/// A base address register.
pub(super) fn base(s: &str) -> Result<u32, String> {
    let r = reg(s)?;
    if !r.wide || (r.n == XZR && !r.sp) {
        return Err(format!("`{s}` cannot hold an address"));
    }
    Ok(r.n)
}

pub(super) fn emit(out: &mut Out, word: u32) {
    out.code.extend_from_slice(&word.to_le_bytes());
}

pub(super) fn wrote(out: &mut Out, r: Gpr) {
    if r.n != XZR {
        out.int |= 1 << r.n;
    }
}

pub(super) fn imm_in(s: &str, lo: i64, hi: i64) -> Result<i64, String> {
    match number(s) {
        Some(v) if (lo..=hi).contains(&v) => Ok(v),
        _ => Err(format!("`{s}` is not a number from {lo} to {hi}")),
    }
}

/// Loads and stores of one register.
fn load_store(out: &mut Out, name: &str, args: &[&str]) -> Result<(), String> {
    let bad = || format!("`{name}` does not take these operands");
    let [t, addr, rest @ ..] = args else {
        return Err(bad());
    };
    // size (log2 bytes), opc, and the register.
    let (size, opc, vector, n) = if let Some((n, double)) = fpr(t) {
        let load = match name {
            "ldr" => 1,
            "str" => 0,
            _ => return Err(bad()),
        };
        (if double { 3 } else { 2 }, load, 1, n)
    } else {
        let r = zr(t)?;
        let full = u32::from(r.wide) + 2;
        let (size, opc) = match name {
            "ldr" => (full, 1),
            "str" => (full, 0),
            "ldrb" if !r.wide => (0, 1),
            "strb" if !r.wide => (0, 0),
            "ldrh" if !r.wide => (1, 1),
            "strh" if !r.wide => (1, 0),
            "ldrsb" => (0, if r.wide { 2 } else { 3 }),
            "ldrsh" => (1, if r.wide { 2 } else { 3 }),
            "ldrsw" if r.wide => (2, 2),
            _ => return Err(bad()),
        };
        if opc != 0 {
            wrote(out, r);
        }
        (size, opc, 0, r.n)
    };
    if vector == 1 && opc == 1 {
        out.float |= 1 << n;
    }
    let head = size << 30 | 0b111 << 27 | vector << 26 | opc << 22 | n;
    let pre = addr.ends_with('!');
    let inner = addr
        .trim_end_matches('!')
        .strip_prefix('[')
        .and_then(|a| a.strip_suffix(']'))
        .ok_or_else(bad)?;
    let parts = split(inner);
    let rn = base(parts.first().copied().unwrap_or(""))?;
    let unscaled = |s: &str| imm_in(s, -256, 255).map(|v| (v as u32 & 0x1ff) << 12);
    let word = match (&parts[1..], rest, pre) {
        // `[x], imm`
        ([], [post], false) => head | unscaled(post)? | 0b01 << 10 | rn << 5,
        // `[x, imm]!`
        ([off], [], true) => head | unscaled(off)? | 0b11 << 10 | rn << 5,
        ([], [], false) => head | 1 << 24 | rn << 5,
        ([off], [], false) if number(off).is_some() => {
            let v = number(off).unwrap_or(0);
            let step = 1i64 << size;
            if v >= 0 && v % step == 0 && v / step < 4096 {
                head | 1 << 24 | ((v / step) as u32) << 10 | rn << 5
            } else {
                head | unscaled(off)? | rn << 5
            }
        }
        ([index, extend @ ..], [], false) => {
            let m = zr(index)?;
            if !m.wide {
                return Err("the index is an `x` register".into());
            }
            let scaled = match extend {
                [] => 0,
                [s] => match shift(s) {
                    Some((0, 0)) => 0,
                    Some((0, a)) if a == size => 1,
                    _ => {
                        return Err(format!(
                            "the index is shifted by `lsl {size}` or not at all"
                        ))
                    }
                },
                _ => return Err(bad()),
            };
            head | 1 << 21 | m.n << 16 | 0b011 << 13 | scaled << 12 | 0b10 << 10 | rn << 5
        }
        _ => return Err(bad()),
    };
    emit(out, word);
    if pre || !rest.is_empty() {
        wrote(
            out,
            Gpr {
                n: rn,
                wide: true,
                sp: false,
            },
        );
    }
    Ok(())
}

fn pair(out: &mut Out, name: &str, args: &[&str]) -> Result<(), String> {
    let bad = || format!("`{name}` does not take these operands");
    let [a, b, addr, rest @ ..] = args else {
        return Err(bad());
    };
    let (a, b) = (zr(a)?, zr(b)?);
    let wide = same(&[a, b])?;
    let load = u32::from(name == "ldp");
    let pre = addr.ends_with('!');
    let inner = addr
        .trim_end_matches('!')
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .ok_or_else(bad)?;
    let parts = split(inner);
    let rn = base(parts.first().copied().unwrap_or(""))?;
    let step = if wide { 8 } else { 4 };
    let off = |s: &str| -> Result<u32, String> {
        let v = imm_in(s, -64 * step, 63 * step)?;
        if v % step != 0 {
            return Err(format!("`{s}` is not a multiple of {step}"));
        }
        Ok(((v / step) as u32 & 0x7f) << 15)
    };
    let (mode, imm) = match (&parts[1..], rest, pre) {
        ([], [post], false) => (0b001, off(post)?),
        ([o], [], true) => (0b011, off(o)?),
        ([], [], false) => (0b010, 0),
        ([o], [], false) => (0b010, off(o)?),
        _ => return Err(bad()),
    };
    let opc = if wide { 0b10 } else { 0 };
    emit(
        out,
        opc << 30 | 0b101 << 27 | mode << 23 | load << 22 | imm | b.n << 10 | rn << 5 | a.n,
    );
    if load == 1 {
        wrote(out, a);
        wrote(out, b);
    }
    if pre || !rest.is_empty() {
        wrote(
            out,
            Gpr {
                n: rn,
                wide: true,
                sp: false,
            },
        );
    }
    Ok(())
}

/// Exclusive, acquire/release and atomic memory operations: the address is a plain `[x]`.
fn atomic(out: &mut Out, name: &str, args: &[&str]) -> Option<Result<(), String>> {
    let (stem, suffix) = match name.strip_suffix(['b', 'h']) {
        Some(s) => (s, &name[name.len() - 1..]),
        None => (name, ""),
    };
    let order = |rest: &str| match rest {
        "" => Some((0, 0)),
        "a" => Some((1, 0)),
        "l" => Some((0, 1)),
        "al" => Some((1, 1)),
        _ => None,
    };
    enum Form {
        /// `ldxr t, [n]` and the ordered loads and stores.
        One { fixed: u32, load: bool },
        /// `stxr status, t, [n]`
        Status { fixed: u32 },
        /// `cas s, t, [n]` and `ldadd s, t, [n]`
        Two { fixed: u32, compare: bool },
    }
    let form = match stem {
        "ldxr" => Form::One {
            fixed: 0x085f_7c00,
            load: true,
        },
        "ldaxr" => Form::One {
            fixed: 0x085f_fc00,
            load: true,
        },
        "ldar" => Form::One {
            fixed: 0x08df_fc00,
            load: true,
        },
        "stlr" => Form::One {
            fixed: 0x089f_fc00,
            load: false,
        },
        "stxr" => Form::Status { fixed: 0x0800_7c00 },
        "stlxr" => Form::Status { fixed: 0x0800_fc00 },
        _ => {
            if let Some((a, l)) = stem.strip_prefix("cas").and_then(order) {
                Form::Two {
                    fixed: 0x08a0_7c00 | a << 22 | l << 15,
                    compare: true,
                }
            } else {
                let found = [
                    ("ldadd", 0),
                    ("ldclr", 1),
                    ("ldeor", 2),
                    ("ldset", 3),
                    ("swp", 8),
                ]
                .iter()
                .find_map(|(p, op)| Some((order(stem.strip_prefix(p)?)?, *op)))?;
                let ((a, l), op) = found;
                Form::Two {
                    fixed: 0x3820_0000 | a << 23 | l << 22 | op << 12,
                    compare: false,
                }
            }
        }
    };
    let bad = || format!("`{name}` does not take these operands");
    let address = |s: &str| {
        s.strip_prefix('[')
            .and_then(|x| x.strip_suffix(']'))
            .ok_or_else(bad)
            .and_then(|x| base(x.trim_ascii()))
    };
    let size = |r: Gpr| -> Result<u32, String> {
        match suffix {
            "b" if !r.wide => Ok(0),
            "h" if !r.wide => Ok(1),
            "" => Ok(2 + u32::from(r.wide)),
            _ => Err(bad()),
        }
    };
    Some((|| {
        match form {
            Form::One { fixed, load } => {
                let [t, a] = args else { return Err(bad()) };
                let t = zr(t)?;
                emit(out, size(t)? << 30 | fixed | address(a)? << 5 | t.n);
                if load {
                    wrote(out, t);
                }
            }
            Form::Status { fixed } => {
                let [s, t, a] = args else { return Err(bad()) };
                let (s, t) = (zr(s)?, zr(t)?);
                if s.wide {
                    return Err("the status is a `w` register".into());
                }
                emit(
                    out,
                    size(t)? << 30 | fixed | s.n << 16 | address(a)? << 5 | t.n,
                );
                wrote(out, s);
            }
            Form::Two { fixed, compare } => {
                let [s, t, a] = args else { return Err(bad()) };
                let (s, t) = (zr(s)?, zr(t)?);
                same(&[s, t])?;
                emit(
                    out,
                    size(t)? << 30 | fixed | s.n << 16 | address(a)? << 5 | t.n,
                );
                wrote(out, if compare { s } else { t });
            }
        }
        Ok(())
    })())
}

fn instruction(out: &mut Out, name: &str, args: &[&str], line: usize) -> Result<(), String> {
    let bad = || format!("`{name}` does not take these operands");
    let fixed = match name {
        "nop" => Some(0xd503_201f),
        "yield" => Some(0xd503_203f),
        "wfe" => Some(0xd503_205f),
        "wfi" => Some(0xd503_207f),
        "sev" => Some(0xd503_209f),
        "sevl" => Some(0xd503_20bf),
        "isb" => Some(0xd503_3fdf),
        "clrex" => Some(0xd503_3f5f),
        _ => None,
    };
    if let Some(word) = fixed {
        if !args.is_empty() {
            return Err(bad());
        }
        emit(out, word);
        return Ok(());
    }
    if let Some(r) = atomic(out, name, args) {
        return r;
    }
    if matches!(name, "ldr" | "str" | "ldp" | "stp")
        && args.first().is_some_and(|a| a.starts_with('q'))
    {
        return super::a64_vec::quad(out, name, args);
    }
    match name {
        "ldr" | "str" | "ldrb" | "strb" | "ldrh" | "strh" | "ldrsb" | "ldrsh" | "ldrsw" => {
            return load_store(out, name, args)
        }
        "ldp" | "stp" => return pair(out, name, args),
        "dmb" | "dsb" => {
            let [o] = args else { return Err(bad()) };
            let o = barrier(o).ok_or_else(|| format!("`{o}` is not a barrier option"))?;
            let base = if name == "dmb" {
                0xd503_30bf
            } else {
                0xd503_309f
            };
            emit(out, base | o << 8);
            return Ok(());
        }
        "svc" | "brk" => {
            let [v] = args else { return Err(bad()) };
            let v = imm_in(v, 0, 0xffff)? as u32;
            let base = if name == "svc" {
                0xd400_0001
            } else {
                0xd420_0000
            };
            emit(out, base | v << 5);
            return Ok(());
        }
        "mrs" => {
            let [t, s] = args else { return Err(bad()) };
            let t = zr(t)?;
            let s = system(s).ok_or_else(|| format!("`{s}` is not a system register"))?;
            emit(out, 0xd530_0000 | s << 5 | t.n);
            wrote(out, t);
            return Ok(());
        }
        "msr" => {
            let [s, t] = args else { return Err(bad()) };
            let t = zr(t)?;
            let s = system(s).ok_or_else(|| format!("`{s}` is not a system register"))?;
            emit(out, 0xd510_0000 | s << 5 | t.n);
            return Ok(());
        }
        _ => {}
    }
    if name == "ccmp" || name == "ccmn" {
        let [n, m, flags, c] = args else {
            return Err(bad());
        };
        let n = zr(n)?;
        let flags = imm_in(flags, 0, 15)? as u32;
        let c = condition(c).ok_or_else(bad)?;
        let (second, immediate) = match gpr(m) {
            Some(m) => {
                same(&[n, m])?;
                (m.n, 0)
            }
            None => (imm_in(m, 0, 31)? as u32, 1),
        };
        let op = u32::from(name == "ccmp") << 30;
        emit(
            out,
            u32::from(n.wide) << 31
                | op
                | 0x3a40_0000
                | second << 16
                | c << 12
                | immediate << 11
                | n.n << 5
                | flags,
        );
        return Ok(());
    }
    if name == "dc" || name == "ic" {
        let [what, t] = args else { return Err(bad()) };
        let t = zr(t)?;
        let word = match (name, *what) {
            ("dc", "cvau") => 0xd50b_7b20,
            ("dc", "cvac") => 0xd50b_7a20,
            ("dc", "civac") => 0xd50b_7e20,
            ("dc", "zva") => 0xd50b_7420,
            ("ic", "ivau") => 0xd50b_7520,
            _ => {
                return Err(format!(
                    "`{name} {what}` is not a cache instruction this takes"
                ))
            }
        };
        emit(out, word | t.n);
        return Ok(());
    }
    // Branches to a label of the block.
    let branch = if name == "b" {
        Some((0x1400_0000, IMM26, 0))
    } else if let Some(c) = name.strip_prefix("b.").and_then(condition) {
        Some((0x5400_0000 | c, IMM19, 0))
    } else if name == "cbz" || name == "cbnz" {
        let r = zr(args.first().copied().unwrap_or(""))?;
        let word = 0x3400_0000 | u32::from(r.wide) << 31 | u32::from(name == "cbnz") << 24 | r.n;
        Some((word, IMM19, 1))
    } else if name == "tbz" || name == "tbnz" {
        let r = zr(args.first().copied().unwrap_or(""))?;
        let bit = imm_in(
            args.get(1).copied().unwrap_or(""),
            0,
            if r.wide { 63 } else { 31 },
        )? as u32;
        let word = 0x3600_0000
            | (bit >> 5) << 31
            | u32::from(name == "tbnz") << 24
            | (bit & 31) << 19
            | r.n;
        Some((word, IMM14, 2))
    } else {
        None
    };
    if let Some((word, kind, at)) = branch {
        let (Some(label), true) = (args.get(at), args.len() == at + 1) else {
            return Err("a branch goes to a label of this block".into());
        };
        out.jumps
            .push((out.code.len(), kind, (*label).to_string(), line));
        emit(out, word);
        return Ok(());
    }
    if super::a64_vec::instruction(out, name, args)? {
        return Ok(());
    }
    if let Some(d) = args.first().and_then(|a| fpr(a)) {
        return float(out, name, d, &args[1..]);
    }
    let Some(first) = args.first() else {
        return Err(unknown(name));
    };
    let d = reg(first).map_err(|_| unknown(name))?;
    let sf = u32::from(d.wide) << 31;
    let width: u32 = if d.wide { 64 } else { 32 };
    let rest = &args[1..];
    // Aliases that are one operand short of the instruction behind them.
    match name {
        "cmp" | "cmn" | "tst" => {
            let real = match name {
                "cmp" => "subs",
                "cmn" => "adds",
                _ => "ands",
            };
            let z = if d.wide { "xzr" } else { "wzr" };
            let mut all = vec![z];
            all.extend_from_slice(args);
            let before = out.int;
            instruction(out, real, &all, line)?;
            out.int = before;
            return Ok(());
        }
        "neg" | "negs" | "mvn" => {
            let real = match name {
                "neg" => "sub",
                "negs" => "subs",
                _ => "orn",
            };
            let z = if d.wide { "xzr" } else { "wzr" };
            let mut all = vec![*first, z];
            all.extend_from_slice(rest);
            return instruction(out, real, &all, line);
        }
        _ => {}
    }
    let word = match (name, rest) {
        ("mov", [s]) => match gpr(s) {
            Some(m) => {
                same(&[d, m])?;
                if d.sp || m.sp {
                    sf | 0x1100_0000 | m.n << 5 | d.n
                } else {
                    sf | 0x2a00_03e0 | m.n << 16 | d.n
                }
            }
            None => {
                let v = number(s).ok_or_else(bad)? as u64;
                let v = if d.wide { v } else { v & 0xffff_ffff };
                let halves = (width / 16) as u64;
                let not = if d.wide { !v } else { !v & 0xffff_ffff };
                let one = |x: u64| (0..halves).find(|h| x & !(0xffff << (16 * h)) == 0);
                if let Some(h) = one(v) {
                    sf | 0x5280_0000
                        | (h as u32) << 21
                        | ((v >> (16 * h)) as u32 & 0xffff) << 5
                        | d.n
                } else if let Some(h) = one(not) {
                    sf | 0x1280_0000
                        | (h as u32) << 21
                        | ((not >> (16 * h)) as u32 & 0xffff) << 5
                        | d.n
                } else if let Some(f) = logical_imm(v, d.wide) {
                    sf | 0x3200_03e0 | f << 10 | d.n
                } else {
                    return Err(format!(
                        "`{s}` needs more than one instruction: use `movz` and `movk`"
                    ));
                }
            }
        },
        ("movz" | "movk" | "movn", [v, by @ ..]) => {
            let v = imm_in(v, 0, 0xffff)? as u32;
            let hw = match by {
                [] => 0,
                [s] => match shift(s) {
                    Some((0, a)) if a % 16 == 0 && a < width => a / 16,
                    _ => return Err(format!("`{s}` is not a shift this takes")),
                },
                _ => return Err(bad()),
            };
            let base = match name {
                "movn" => 0x1280_0000,
                "movz" => 0x5280_0000,
                _ => 0x7280_0000,
            };
            sf | base | hw << 21 | v << 5 | d.n
        }
        ("add" | "adds" | "sub" | "subs", [n, m, by @ ..]) => {
            let n = reg(n)?;
            let op =
                u32::from(name.starts_with("sub")) << 30 | u32::from(name.ends_with('s')) << 29;
            if let Some(m) = gpr(m) {
                same(&[d, n, m])?;
                let (kind, amount) = match by {
                    [] => (0, 0),
                    [s] => shift(s)
                        .filter(|x| x.0 < 3 && x.1 < width)
                        .ok_or_else(bad)?,
                    _ => return Err(bad()),
                };
                if d.sp || n.sp {
                    if kind != 0 || amount > 4 {
                        return Err(bad());
                    }
                    let option = if d.wide { 0b011 } else { 0b010 };
                    sf | op | 0x0b20_0000 | m.n << 16 | option << 13 | amount << 10 | n.n << 5 | d.n
                } else {
                    sf | op | 0x0b00_0000 | kind << 22 | m.n << 16 | amount << 10 | n.n << 5 | d.n
                }
            } else {
                same(&[d, n])?;
                let v = imm_in(m, 0, 4095)? as u32;
                let high = match by {
                    [] => 0,
                    [s] if shift(s) == Some((0, 12)) => 1,
                    _ => return Err(bad()),
                };
                sf | op | 0x1100_0000 | high << 22 | v << 10 | n.n << 5 | d.n
            }
        }
        ("and" | "orr" | "eor" | "ands" | "bic" | "orn" | "eon" | "bics", [n, m, by @ ..]) => {
            let n = zr(n)?;
            let (opc, invert) = match name {
                "and" => (0, 0),
                "bic" => (0, 1),
                "orr" => (1, 0),
                "orn" => (1, 1),
                "eor" => (2, 0),
                "eon" => (2, 1),
                "ands" => (3, 0),
                _ => (3, 1),
            };
            if let Some(m) = gpr(m) {
                same(&[d, n, m])?;
                let (kind, amount) = match by {
                    [] => (0, 0),
                    [s] => shift(s).filter(|x| x.1 < width).ok_or_else(bad)?,
                    _ => return Err(bad()),
                };
                sf | opc << 29
                    | 0x0a00_0000
                    | kind << 22
                    | invert << 21
                    | m.n << 16
                    | amount << 10
                    | n.n << 5
                    | d.n
            } else {
                same(&[d, n])?;
                if invert == 1 || !by.is_empty() {
                    return Err(bad());
                }
                let v = number(m).ok_or_else(bad)? as u64;
                let f = logical_imm(v, d.wide)
                    .ok_or_else(|| format!("`{m}` cannot be an immediate of `{name}`"))?;
                sf | opc << 29 | 0x1200_0000 | f << 10 | n.n << 5 | d.n
            }
        }
        ("lsl" | "lsr" | "asr" | "ror", [n, m]) => {
            let n = zr(n)?;
            let kind = match name {
                "lsl" => 0,
                "lsr" => 1,
                "asr" => 2,
                _ => 3,
            };
            if let Some(m) = gpr(m) {
                same(&[d, n, m])?;
                sf | 0x1ac0_2000 | m.n << 16 | kind << 10 | n.n << 5 | d.n
            } else {
                same(&[d, n])?;
                let a = imm_in(m, 0, i64::from(width) - 1)? as u32;
                let nbit = u32::from(d.wide) << 22;
                let top = width - 1;
                match name {
                    "lsl" => {
                        sf | 0x5300_0000
                            | nbit
                            | ((width - a) % width) << 16
                            | (top - a) << 10
                            | n.n << 5
                            | d.n
                    }
                    "lsr" => sf | 0x5300_0000 | nbit | a << 16 | top << 10 | n.n << 5 | d.n,
                    "asr" => sf | 0x1300_0000 | nbit | a << 16 | top << 10 | n.n << 5 | d.n,
                    _ => sf | 0x1380_0000 | nbit | n.n << 16 | a << 10 | n.n << 5 | d.n,
                }
            }
        }
        ("adc" | "adcs" | "sbc" | "sbcs", [n, m]) => {
            let (n, m) = (zr(n)?, zr(m)?);
            same(&[d, n, m])?;
            let op =
                u32::from(name.starts_with("sbc")) << 30 | u32::from(name.ends_with('s')) << 29;
            sf | op | 0x1a00_0000 | m.n << 16 | n.n << 5 | d.n
        }
        ("udiv" | "sdiv", [n, m]) => {
            let (n, m) = (zr(n)?, zr(m)?);
            same(&[d, n, m])?;
            sf | 0x1ac0_0800 | u32::from(name == "sdiv") << 10 | m.n << 16 | n.n << 5 | d.n
        }
        ("mul" | "mneg", [n, m]) => {
            let (n, m) = (zr(n)?, zr(m)?);
            same(&[d, n, m])?;
            sf | 0x1b00_7c00 | u32::from(name == "mneg") << 15 | m.n << 16 | n.n << 5 | d.n
        }
        ("madd" | "msub", [n, m, a]) => {
            let (n, m, a) = (zr(n)?, zr(m)?, zr(a)?);
            same(&[d, n, m, a])?;
            sf | 0x1b00_0000
                | u32::from(name == "msub") << 15
                | m.n << 16
                | a.n << 10
                | n.n << 5
                | d.n
        }
        ("umulh" | "smulh", [n, m]) => {
            let (n, m) = (zr(n)?, zr(m)?);
            if !same(&[d, n, m])? {
                return Err(bad());
            }
            let base = if name == "umulh" {
                0x9bc0_7c00
            } else {
                0x9b40_7c00
            };
            base | m.n << 16 | n.n << 5 | d.n
        }
        ("csel" | "csinc" | "csinv" | "csneg", [n, m, c]) => {
            let (n, m) = (zr(n)?, zr(m)?);
            same(&[d, n, m])?;
            let c = condition(c).ok_or_else(bad)?;
            let (op, o2) = match name {
                "csel" => (0, 0),
                "csinc" => (0, 1),
                "csinv" => (1, 0),
                _ => (1, 1),
            };
            sf | op << 30 | 0x1a80_0000 | m.n << 16 | c << 12 | o2 << 10 | n.n << 5 | d.n
        }
        ("cset" | "csetm", [c]) => {
            let c = condition(c).filter(|c| *c < 14).ok_or_else(bad)? ^ 1;
            let base = if name == "cset" {
                0x1a9f_07e0
            } else {
                0x5a9f_03e0
            };
            sf | base | c << 12 | d.n
        }
        ("clz" | "cls" | "rbit" | "rev" | "rev16" | "rev32", [n]) => {
            let n = zr(n)?;
            same(&[d, n])?;
            let op = match name {
                "rbit" => 0,
                "rev16" => 1,
                "rev32" if d.wide => 2,
                "rev" => 2 + u32::from(d.wide),
                "clz" => 4,
                "cls" => 5,
                _ => return Err(bad()),
            };
            sf | 0x5ac0_0000 | op << 10 | n.n << 5 | d.n
        }
        ("sxtb" | "sxth" | "sxtw" | "uxtb" | "uxth", [n]) => {
            let n = zr(n)?;
            let (signed, top) = match name {
                "sxtb" => (true, 7),
                "sxth" => (true, 15),
                "sxtw" => (true, 31),
                "uxtb" => (false, 7),
                _ => (false, 15),
            };
            if n.wide || (name == "sxtw" && !d.wide) || (!signed && d.wide) {
                return Err(bad());
            }
            let base = if signed { 0x1300_0000 } else { 0x5300_0000 };
            sf | base | u32::from(d.wide) << 22 | top << 10 | n.n << 5 | d.n
        }
        ("ubfx" | "sbfx" | "bfxil" | "ubfiz" | "sbfiz" | "bfi", [n, lsb, count]) => {
            let n = zr(n)?;
            same(&[d, n])?;
            let lsb = imm_in(lsb, 0, i64::from(width) - 1)? as u32;
            let count = imm_in(count, 1, i64::from(width - lsb))? as u32;
            let base = match name {
                "sbfx" | "sbfiz" => 0x1300_0000,
                "bfi" | "bfxil" => 0x3300_0000,
                _ => 0x5300_0000,
            };
            let (immr, imms) = if matches!(name, "ubfx" | "sbfx" | "bfxil") {
                (lsb, lsb + count - 1)
            } else {
                ((width - lsb) % width, count - 1)
            };
            sf | base | u32::from(d.wide) << 22 | immr << 16 | imms << 10 | n.n << 5 | d.n
        }
        ("extr", [n, m, lsb]) => {
            let (n, m) = (zr(n)?, zr(m)?);
            same(&[d, n, m])?;
            let lsb = imm_in(lsb, 0, i64::from(width) - 1)? as u32;
            sf | 0x1380_0000 | u32::from(d.wide) << 22 | m.n << 16 | lsb << 10 | n.n << 5 | d.n
        }
        ("cinc" | "cinv" | "cneg", [n, c]) => {
            let n = zr(n)?;
            same(&[d, n])?;
            let c = condition(c).filter(|c| *c < 14).ok_or_else(bad)? ^ 1;
            let (op, o2) = match name {
                "cinc" => (0, 1),
                "cinv" => (1, 0),
                _ => (1, 1),
            };
            sf | op << 30 | 0x1a80_0000 | n.n << 16 | c << 12 | o2 << 10 | n.n << 5 | d.n
        }
        ("smull" | "umull", [n, m]) => {
            let (n, m) = (zr(n)?, zr(m)?);
            if !d.wide || n.wide || m.wide {
                return Err(bad());
            }
            let base = if name == "smull" {
                0x9b20_7c00
            } else {
                0x9ba0_7c00
            };
            base | m.n << 16 | n.n << 5 | d.n
        }
        ("smaddl" | "umaddl" | "smsubl" | "umsubl", [n, m, a]) => {
            let (n, m, a) = (zr(n)?, zr(m)?, zr(a)?);
            if !d.wide || n.wide || m.wide || !a.wide {
                return Err(bad());
            }
            let base = if name.starts_with('s') {
                0x9b20_0000
            } else {
                0x9ba0_0000
            };
            let sub = u32::from(name.ends_with("subl")) << 15;
            base | sub | m.n << 16 | a.n << 10 | n.n << 5 | d.n
        }
        (
            "crc32b" | "crc32h" | "crc32w" | "crc32x" | "crc32cb" | "crc32ch" | "crc32cw"
            | "crc32cx",
            [n, m],
        ) => {
            let (n, m) = (zr(n)?, zr(m)?);
            let size = match name.as_bytes()[name.len() - 1] {
                b'b' => 0,
                b'h' => 1,
                b'w' => 2,
                _ => 3,
            };
            if d.wide || n.wide || m.wide != (size == 3) {
                return Err(bad());
            }
            let castagnoli = u32::from(name.starts_with("crc32c")) << 12;
            u32::from(size == 3) << 31
                | 0x1ac0_4000
                | castagnoli
                | size << 10
                | m.n << 16
                | n.n << 5
                | d.n
        }
        ("fmov", [s]) => {
            let (n, double) = fpr(s).ok_or_else(bad)?;
            if double != d.wide {
                return Err(bad());
            }
            let base = if double { 0x9e66_0000 } else { 0x1e26_0000 };
            base | n << 5 | d.n
        }
        _ => return Err(unknown(name)),
    };
    emit(out, word);
    // `add`, `sub` and the logical immediates can name `sp`; the zero register is not written.
    if !(d.n == XZR && !d.sp) {
        out.int |= 1 << d.n;
    }
    Ok(())
}

fn float(out: &mut Out, name: &str, d: (u32, bool), rest: &[&str]) -> Result<(), String> {
    let bad = || format!("`{name}` does not take these operands");
    if name == "ldr" || name == "str" {
        unreachable!("loads and stores are handled first");
    }
    let (n_d, double) = d;
    let kind = u32::from(double) << 22;
    let same_width = |s: &str| match fpr(s) {
        Some((n, w)) if w == double => Ok(n),
        _ => Err(bad()),
    };
    let word = match (name, rest) {
        ("fmov", [s]) => {
            if let Some(g) = gpr(s) {
                if g.wide != double {
                    return Err(bad());
                }
                let base = if double { 0x9e67_0000 } else { 0x1e27_0000 };
                base | g.n << 5 | n_d
            } else {
                0x1e20_4000 | kind | same_width(s)? << 5 | n_d
            }
        }
        ("fsqrt" | "fneg" | "fabs", [s]) => {
            let op = match name {
                "fabs" => 0x0000_c000,
                "fneg" => 0x0001_4000,
                _ => 0x0001_c000,
            };
            0x1e20_0000 | op | kind | same_width(s)? << 5 | n_d
        }
        ("fadd" | "fsub" | "fmul" | "fdiv", [a, b]) => {
            let op = match name {
                "fmul" => 0x0800,
                "fdiv" => 0x1800,
                "fadd" => 0x2800,
                _ => 0x3800,
            };
            0x1e20_0000 | kind | same_width(b)? << 16 | op | same_width(a)? << 5 | n_d
        }
        _ => return Err(unknown(name)),
    };
    emit(out, word);
    out.float |= 1 << n_d;
    Ok(())
}

fn unknown(name: &str) -> String {
    format!("unknown aarch64 instruction `{name}`; its bytes can be written with `word`")
}

impl Isa for A64 {
    const NAME: &'static str = "aarch64";
    const STACK_POINTER: u8 = SP;
    /// The platform's `x18`, the frame and link registers, and the stack pointer.
    const RESERVED: u32 = 1 << 18 | 1 << 29 | 1 << 30 | 1 << SP;
    const PICK: &'static [u8] = &[
        9, 10, 11, 12, 13, 14, 15, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 8, 7, 6, 5, 4, 3, 2, 1,
        0, 16, 17,
    ];
    const FLOATS: u8 = 32;

    fn register(&self, name: &str) -> Option<Named> {
        if let Some(r) = gpr(name) {
            // The zero register holds nothing, so no operand can be in it.
            return (r.n != XZR || r.sp).then_some(Named {
                num: r.n as u8,
                float: false,
            });
        }
        let vector = |n: &str| {
            let digits = n.strip_prefix(['v', 'q'])?;
            let v: u8 = digits.parse().ok()?;
            (v <= 31 && digits.len() == 1 + usize::from(v > 9)).then_some(v)
        };
        let num = fpr(name).map(|(n, _)| n as u8).or_else(|| vector(name))?;
        Some(Named { num, float: true })
    }

    fn register_name(&self, num: u8, kind: Kind) -> String {
        match kind {
            Kind::Int(size) if size <= 4 => format!("w{num}"),
            Kind::Int(_) => format!("x{num}"),
            Kind::Float(4) => format!("s{num}"),
            Kind::Float(_) => format!("d{num}"),
        }
    }

    fn implicit(&self, _line: &str) -> u32 {
        0
    }

    fn line(&self, out: &mut Out, line: &str, number_of_line: usize) -> Result<(), String> {
        let (name, rest) = line
            .split_once(|c: char| c.is_ascii_whitespace())
            .unwrap_or((line, ""));
        if name == "word" {
            for w in rest.split(',') {
                match number(w.trim_ascii()) {
                    Some(v) if u32::try_from(v).is_ok() => emit(out, v as u32),
                    _ => return Err(format!("`{}` is not a 32-bit word", w.trim_ascii())),
                }
            }
            return Ok(());
        }
        instruction(out, name, &split(rest), number_of_line)
    }

    fn patch(&self, code: &mut [u8], at: usize, kind: u8, to: usize) -> Result<(), String> {
        let offset = (to as i64 - at as i64) / 4;
        let (bits, shift) = match kind {
            IMM26 => (26, 0),
            IMM19 => (19, 5),
            _ => (14, 5),
        };
        let limit = 1i64 << (bits - 1);
        if !(-limit..limit).contains(&offset) {
            return Err("the label is too far for this branch".into());
        }
        let field = (offset as u32 & ((1 << bits) - 1)) << shift;
        let word = u32::from_le_bytes([code[at], code[at + 1], code[at + 2], code[at + 3]]) | field;
        code[at..at + 4].copy_from_slice(&word.to_le_bytes());
        Ok(())
    }
}
