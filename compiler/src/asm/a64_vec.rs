//! NEON (Advanced SIMD) instructions on `v` registers with an arrangement (`v0.4s`), and the loads
//! and stores of the whole `q` registers.

use super::a64::{base, emit, gpr, imm_in, split, wrote, zr};
use super::{number, Out};

/// How a `v` register is cut up: `q` (128 bits or 64), and the element size as a power of two bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Arrangement {
    q: u32,
    size: u32,
}

fn register_number(digits: &str) -> Option<u32> {
    let n: u32 = digits.parse().ok()?;
    (n <= 31 && digits.len() == 1 + usize::from(n > 9)).then_some(n)
}

/// `v3.4s`
fn vreg(s: &str) -> Option<(u32, Arrangement)> {
    let (reg, shape) = s.strip_prefix('v')?.split_once('.')?;
    let (q, size) = match shape {
        "8b" => (0, 0),
        "16b" => (1, 0),
        "4h" => (0, 1),
        "8h" => (1, 1),
        "2s" => (0, 2),
        "4s" => (1, 2),
        "2d" => (1, 3),
        _ => return None,
    };
    Some((register_number(reg)?, Arrangement { q, size }))
}

/// `v3.s[1]`: the register, element size and index.
fn element(s: &str) -> Option<(u32, u32, u32)> {
    let (reg, rest) = s.strip_prefix('v')?.split_once('.')?;
    let (shape, index) = rest.strip_suffix(']')?.split_once('[')?;
    let size = match shape {
        "b" => 0,
        "h" => 1,
        "s" => 2,
        "d" => 3,
        _ => return None,
    };
    let index: u32 = index.parse().ok()?;
    (index < 16 >> size).then_some((register_number(reg)?, size, index))
}

fn float_wrote(out: &mut Out, n: u32) {
    out.float |= 1 << n;
}

/// Three registers of one arrangement: `(name, base word, which sizes, whether size is in the word)`.
enum Sizes {
    /// Any integer arrangement up to this element size.
    Upto(u32),
    /// Bytes only: bitwise operations.
    Bytes,
    /// `2s`, `4s` and `2d`; only the low size bit goes in the word.
    Float,
}

const THREE: [(&str, u32, Sizes); 30] = [
    ("add", 0x0e20_8400, Sizes::Upto(3)),
    ("sub", 0x2e20_8400, Sizes::Upto(3)),
    ("mul", 0x0e20_9c00, Sizes::Upto(2)),
    ("mla", 0x0e20_9400, Sizes::Upto(2)),
    ("mls", 0x2e20_9400, Sizes::Upto(2)),
    ("cmeq", 0x2e20_8c00, Sizes::Upto(3)),
    ("cmgt", 0x0e20_3400, Sizes::Upto(3)),
    ("cmge", 0x0e20_3c00, Sizes::Upto(3)),
    ("cmhi", 0x2e20_3400, Sizes::Upto(3)),
    ("cmhs", 0x2e20_3c00, Sizes::Upto(3)),
    ("smax", 0x0e20_6400, Sizes::Upto(2)),
    ("smin", 0x0e20_6c00, Sizes::Upto(2)),
    ("umax", 0x2e20_6400, Sizes::Upto(2)),
    ("umin", 0x2e20_6c00, Sizes::Upto(2)),
    ("addp", 0x0e20_bc00, Sizes::Upto(3)),
    ("uqadd", 0x2e20_0c00, Sizes::Upto(3)),
    ("uqsub", 0x2e20_2c00, Sizes::Upto(3)),
    ("and", 0x0e20_1c00, Sizes::Bytes),
    ("bic", 0x0e60_1c00, Sizes::Bytes),
    ("orr", 0x0ea0_1c00, Sizes::Bytes),
    ("eor", 0x2e20_1c00, Sizes::Bytes),
    ("fadd", 0x0e20_d400, Sizes::Float),
    ("fsub", 0x0ea0_d400, Sizes::Float),
    ("fmul", 0x2e20_dc00, Sizes::Float),
    ("fdiv", 0x2e20_fc00, Sizes::Float),
    ("fmax", 0x0e20_f400, Sizes::Float),
    ("fmin", 0x0ea0_f400, Sizes::Float),
    ("fmla", 0x0e20_cc00, Sizes::Float),
    ("fmls", 0x0ea0_cc00, Sizes::Float),
    ("fcmeq", 0x0e20_e400, Sizes::Float),
];

/// Returns `false` when this is not a vector instruction.
pub(super) fn instruction(out: &mut Out, name: &str, args: &[&str]) -> Result<bool, String> {
    let bad = || format!("`{name}` does not take these operands");
    let vector = args
        .iter()
        .any(|a| vreg(a).is_some() || element(a).is_some() || a.starts_with('{'));
    let across = matches!(name, "addv" | "umaxv" | "uminv" | "smaxv" | "sminv");
    if !vector && !across {
        return Ok(false);
    }
    let word = match args {
        [d, n, m] if vreg(d).is_some() && vreg(m).is_some() && !matches!(name, "tbl" | "ext") => {
            let (Some((d, a)), Some((n, b)), Some((m, c))) = (vreg(d), vreg(n), vreg(m)) else {
                return Err(bad());
            };
            if a != b || a != c {
                return Err("the arrangements differ".into());
            }
            float_wrote(out, d);
            let same = if let Some((_, base, sizes)) = THREE.iter().find(|t| t.0 == name) {
                let size = match sizes {
                    Sizes::Upto(max) if a.size <= *max && (a.size < 3 || a.q == 1) => a.size << 22,
                    Sizes::Bytes if a.size == 0 => 0,
                    Sizes::Float if a.size >= 2 => (a.size - 2) << 22,
                    _ => return Err(bad()),
                };
                base | size
            } else {
                let op = match name {
                    "uzp1" => 1,
                    "trn1" => 2,
                    "zip1" => 3,
                    "uzp2" => 5,
                    "trn2" => 6,
                    "zip2" => 7,
                    _ => return Err(bad()),
                };
                0x0e00_0800 | a.size << 22 | op << 12
            };
            same | a.q << 30 | m << 16 | n << 5 | d
        }
        [d, n, m] if name == "tbl" => {
            let ((d, a), (m, c)) = (vreg(d).ok_or_else(bad)?, vreg(m).ok_or_else(bad)?);
            let table = n
                .strip_prefix('{')
                .and_then(|x| x.strip_suffix('}'))
                .and_then(|x| vreg(x.trim_ascii()))
                .ok_or_else(bad)?;
            if a != c || a.size != 0 || table.1 != (Arrangement { q: 1, size: 0 }) {
                return Err(bad());
            }
            float_wrote(out, d);
            0x0e00_0000 | a.q << 30 | m << 16 | table.0 << 5 | d
        }
        [d, n, m, index] if name == "ext" => {
            let ((d, a), (n, b), (m, c)) = (
                vreg(d).ok_or_else(bad)?,
                vreg(n).ok_or_else(bad)?,
                vreg(m).ok_or_else(bad)?,
            );
            if a != b || a != c || a.size != 0 {
                return Err(bad());
            }
            let index = imm_in(index, 0, if a.q == 1 { 15 } else { 7 })? as u32;
            float_wrote(out, d);
            0x2e00_0000 | a.q << 30 | m << 16 | index << 11 | n << 5 | d
        }
        [d, s] if name == "dup" => {
            let (d, a) = vreg(d).ok_or_else(bad)?;
            if a.size == 3 && a.q == 0 {
                return Err(bad());
            }
            float_wrote(out, d);
            if let Some((n, size, index)) = element(s) {
                if size != a.size {
                    return Err(bad());
                }
                let imm5 = (index << 1 | 1) << size;
                0x0e00_0400 | a.q << 30 | imm5 << 16 | n << 5 | d
            } else {
                let r = zr(s)?;
                if r.wide != (a.size == 3) {
                    return Err(bad());
                }
                0x0e00_0c00 | a.q << 30 | (1 << a.size) << 16 | r.n << 5 | d
            }
        }
        [d, s] if name == "umov" || (name == "mov" && element(s).is_some() && gpr(d).is_some()) => {
            let r = zr(d)?;
            let (n, size, index) = element(s).ok_or_else(bad)?;
            if r.wide != (size == 3) {
                return Err(bad());
            }
            wrote(out, r);
            let imm5 = (index << 1 | 1) << size;
            0x0e00_3c00 | u32::from(r.wide) << 30 | imm5 << 16 | n << 5 | r.n
        }
        [d, s] if (name == "ins" || name == "mov") && element(d).is_some() => {
            let (d, size, index) = element(d).ok_or_else(bad)?;
            let r = zr(s)?;
            if r.wide != (size == 3) {
                return Err(bad());
            }
            float_wrote(out, d);
            let imm5 = (index << 1 | 1) << size;
            0x4e00_1c00 | imm5 << 16 | r.n << 5 | d
        }
        [d, v] if name == "movi" => {
            let (d, a) = vreg(d).ok_or_else(bad)?;
            let v = number(v).ok_or_else(bad)?;
            float_wrote(out, d);
            let (op, cmode, imm8) = match (a.size, v) {
                (0, 0..=255) => (0, 0b1110, v as u32),
                (1, 0..=255) => (0, 0b1000, v as u32),
                (2, 0..=255) => (0, 0b0000, v as u32),
                (3, 0) if a.q == 1 => (1, 0b1110, 0),
                _ => return Err(format!("`movi` cannot make {v} here")),
            };
            0x0f00_0400
                | a.q << 30
                | op << 29
                | (imm8 >> 5) << 16
                | cmode << 12
                | (imm8 & 31) << 5
                | d
        }
        [d, s] if name == "mov" || name == "mvn" || name == "not" => {
            let ((d, a), (n, b)) = (vreg(d).ok_or_else(bad)?, vreg(s).ok_or_else(bad)?);
            if a != b || a.size != 0 {
                return Err(bad());
            }
            float_wrote(out, d);
            let base = if name == "mov" {
                0x0ea0_1c00 | n << 16
            } else {
                0x2e20_5800
            };
            base | a.q << 30 | n << 5 | d
        }
        [d, s] if across => {
            let (n, a) = vreg(s).ok_or_else(bad)?;
            let kind = d.as_bytes().first().copied();
            let want = *b"bhs";
            let d = d.get(1..).and_then(register_number).ok_or_else(bad)?;
            if a.size > 2 || kind != Some(want[a.size as usize]) || (a.size == 2 && a.q == 0) {
                return Err(bad());
            }
            let base = match name {
                "addv" => 0x0e31_b800,
                "smaxv" => 0x0e30_a800,
                "umaxv" => 0x2e30_a800,
                "sminv" => 0x0e31_a800,
                _ => 0x2e31_a800,
            };
            float_wrote(out, d);
            base | a.q << 30 | a.size << 22 | n << 5 | d
        }
        [d, s] if vreg(d).is_some() && vreg(s).is_some() => {
            let ((d, a), (n, b)) = (vreg(d).ok_or_else(bad)?, vreg(s).ok_or_else(bad)?);
            if a != b {
                return Err("the arrangements differ".into());
            }
            let wide = a.size < 3 || a.q == 1;
            let (base, size) = match name {
                "neg" if wide => (0x2e20_b800, a.size),
                "abs" if wide => (0x0e20_b800, a.size),
                "cnt" if a.size == 0 => (0x0e20_5800, 0),
                "rev64" if a.size < 3 => (0x0e20_0800, a.size),
                "rev32" if a.size < 2 => (0x2e20_0800, a.size),
                "rev16" if a.size == 0 => (0x0e20_1800, 0),
                // The float ones keep bit 23 set and take only the low size bit.
                "fneg" if a.size >= 2 => (0x2ea0_f800, a.size - 2),
                "fabs" if a.size >= 2 => (0x0ea0_f800, a.size - 2),
                "fsqrt" if a.size >= 2 => (0x2ea1_f800, a.size - 2),
                "scvtf" if a.size >= 2 => (0x0e21_d800, a.size - 2),
                "fcvtzs" if a.size >= 2 => (0x0ea1_b800, a.size - 2),
                _ => return Err(bad()),
            };
            float_wrote(out, d);
            base | a.q << 30 | size << 22 | n << 5 | d
        }
        [d, s, amount] if matches!(name, "shl" | "ushr" | "sshr") => {
            let ((d, a), (n, b)) = (vreg(d).ok_or_else(bad)?, vreg(s).ok_or_else(bad)?);
            if a != b || (a.size == 3 && a.q == 0) {
                return Err(bad());
            }
            let bits = 8i64 << a.size;
            let (base, field) = if name == "shl" {
                (0x0f00_5400, bits + imm_in(amount, 0, bits - 1)?)
            } else {
                let base = if name == "ushr" {
                    0x2f00_0400
                } else {
                    0x0f00_0400
                };
                (base, 2 * bits - imm_in(amount, 1, bits)?)
            };
            float_wrote(out, d);
            base | a.q << 30 | (field as u32) << 16 | n << 5 | d
        }
        [list, addr, rest @ ..] if matches!(name, "ld1" | "st1") => {
            let regs = list
                .strip_prefix('{')
                .and_then(|x| x.strip_suffix('}'))
                .ok_or_else(bad)?;
            let regs: Vec<(u32, Arrangement)> = regs
                .split(',')
                .map(|r| vreg(r.trim_ascii()))
                .collect::<Option<_>>()
                .ok_or_else(bad)?;
            let (first, a) = *regs.first().ok_or_else(bad)?;
            let follow = regs
                .iter()
                .enumerate()
                .all(|(i, r)| r.1 == a && r.0 == (first + i as u32) % 32);
            let opcode = match regs.len() {
                1 => 0b0111,
                2 => 0b1010,
                3 => 0b0110,
                4 => 0b0010,
                _ => return Err(bad()),
            };
            if !follow {
                return Err("the registers of a list follow one another".into());
            }
            let rn = addr
                .strip_prefix('[')
                .and_then(|x| x.strip_suffix(']'))
                .ok_or_else(bad)
                .and_then(|x| base(x.trim_ascii()))?;
            let load = u32::from(name == "ld1");
            let post = match rest {
                [] => 0,
                [step] => {
                    let bytes = (regs.len() as i64) * (8 << a.q);
                    imm_in(step, bytes, bytes)?;
                    wrote(out, super::a64::Gpr::address(rn));
                    1 << 23 | 31 << 16
                }
                _ => return Err(bad()),
            };
            if load == 1 {
                for (r, _) in &regs {
                    float_wrote(out, *r);
                }
            }
            0x0c00_0000
                | a.q << 30
                | load << 22
                | post
                | opcode << 12
                | a.size << 10
                | rn << 5
                | first
        }
        _ => return Err(bad()),
    };
    emit(out, word);
    Ok(true)
}

/// `ldr`, `str`, `ldp` and `stp` of `q` registers.
pub(super) fn quad(out: &mut Out, name: &str, args: &[&str]) -> Result<(), String> {
    let bad = || format!("`{name}` does not take these operands");
    let q = |s: &str| {
        s.strip_prefix('q')
            .and_then(register_number)
            .ok_or_else(bad)
    };
    let pair = name.ends_with('p');
    let count = if pair { 2 } else { 1 };
    if args.len() <= count {
        return Err(bad());
    }
    let first = q(args[0])?;
    let second = if pair { q(args[1])? } else { 0 };
    let addr = args[count];
    let rest = &args[count + 1..];
    let load = u32::from(name.starts_with('l'));
    let pre = addr.ends_with('!');
    let inner = addr
        .trim_end_matches('!')
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .ok_or_else(bad)?;
    let parts = split(inner);
    let rn = base(parts.first().copied().unwrap_or(""))?;
    let offset = parts.get(1).copied();
    let writeback = pre || !rest.is_empty();
    let word = if pair {
        let scaled = |s: &str| -> Result<u32, String> {
            let v = imm_in(s, -1024, 1008)?;
            if v % 16 != 0 {
                return Err(format!("`{s}` is not a multiple of 16"));
            }
            Ok(((v / 16) as u32 & 0x7f) << 15)
        };
        let (mode, imm) = match (offset, rest, pre) {
            (None, [post], false) => (0b001, scaled(post)?),
            (Some(o), [], true) => (0b011, scaled(o)?),
            (None, [], false) => (0b010, 0),
            (Some(o), [], false) => (0b010, scaled(o)?),
            _ => return Err(bad()),
        };
        0xac00_0000 | mode << 23 | load << 22 | imm | second << 10 | rn << 5 | first
    } else {
        let head = 0x3c80_0000 | load << 22 | rn << 5 | first;
        let unscaled = |s: &str| imm_in(s, -256, 255).map(|v| (v as u32 & 0x1ff) << 12);
        match (offset, rest, pre) {
            (None, [post], false) => head | unscaled(post)? | 0b01 << 10,
            (Some(o), [], true) => head | unscaled(o)? | 0b11 << 10,
            (None, [], false) => head | 1 << 24,
            (Some(o), [], false) => match number(o) {
                Some(v) if v >= 0 && v % 16 == 0 && v < 4096 * 16 => {
                    head | 1 << 24 | ((v / 16) as u32) << 10
                }
                _ => head | unscaled(o)?,
            },
            _ => return Err(bad()),
        }
    };
    emit(out, word);
    if load == 1 {
        float_wrote(out, first);
        if pair {
            float_wrote(out, second);
        }
    }
    if writeback {
        wrote(out, super::a64::Gpr::address(rn));
    }
    Ok(())
}
