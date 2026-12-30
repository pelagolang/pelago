//! x86-64 assembly in Intel order (destination first), for the instructions listed in `instruction`.

use super::x86_vec::{self, Shape};
use super::{number, Isa, Kind, Named, Out};

pub(super) struct X86;

const R64: [&str; 16] = [
    "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13",
    "r14", "r15",
];
const R32: [&str; 16] = [
    "eax", "ecx", "edx", "ebx", "esp", "ebp", "esi", "edi", "r8d", "r9d", "r10d", "r11d", "r12d",
    "r13d", "r14d", "r15d",
];
const R16: [&str; 16] = [
    "ax", "cx", "dx", "bx", "sp", "bp", "si", "di", "r8w", "r9w", "r10w", "r11w", "r12w", "r13w",
    "r14w", "r15w",
];
const R8: [&str; 16] = [
    "al", "cl", "dl", "bl", "spl", "bpl", "sil", "dil", "r8b", "r9b", "r10b", "r11b", "r12b",
    "r13b", "r14b", "r15b",
];

const RAX: u8 = 0;
const RCX: u8 = 1;
const RDX: u8 = 2;
const RBX: u8 = 3;
const RSP: u8 = 4;
const RBP: u8 = 5;
const RSI: u8 = 6;
const RDI: u8 = 7;
const R11: u8 = 11;

/// The order registers are handed to operands that name none: the ones a block most rarely needs by
/// name come first.
const PICK: [u8; 14] = [6, 7, 8, 9, 10, 3, 12, 13, 14, 15, 1, 2, 0, 11];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Register {
    Gpr(u8, u8),
    Xmm(u8),
    Ymm(u8),
}

/// Looked up by the letters, without searching a table: this runs for every operand of every line.
fn register(name: &str) -> Option<Register> {
    use Register::{Gpr, Xmm, Ymm};
    let small = |d: &str, limit: u8| -> Option<u8> {
        let n = match d.as_bytes() {
            [a @ b'0'..=b'9'] => a - b'0',
            [b'1', b @ b'0'..=b'9'] => 10 + b - b'0',
            _ => return None,
        };
        (n < limit).then_some(n)
    };
    Some(match name.as_bytes() {
        [b'r', b'a', b'x'] => Gpr(0, 8),
        [b'r', b'c', b'x'] => Gpr(1, 8),
        [b'r', b'd', b'x'] => Gpr(2, 8),
        [b'r', b'b', b'x'] => Gpr(3, 8),
        [b'r', b's', b'p'] => Gpr(4, 8),
        [b'r', b'b', b'p'] => Gpr(5, 8),
        [b'r', b's', b'i'] => Gpr(6, 8),
        [b'r', b'd', b'i'] => Gpr(7, 8),
        [b'e', b'a', b'x'] => Gpr(0, 4),
        [b'e', b'c', b'x'] => Gpr(1, 4),
        [b'e', b'd', b'x'] => Gpr(2, 4),
        [b'e', b'b', b'x'] => Gpr(3, 4),
        [b'e', b's', b'p'] => Gpr(4, 4),
        [b'e', b'b', b'p'] => Gpr(5, 4),
        [b'e', b's', b'i'] => Gpr(6, 4),
        [b'e', b'd', b'i'] => Gpr(7, 4),
        [b'a', b'x'] => Gpr(0, 2),
        [b'c', b'x'] => Gpr(1, 2),
        [b'd', b'x'] => Gpr(2, 2),
        [b'b', b'x'] => Gpr(3, 2),
        [b's', b'p'] => Gpr(4, 2),
        [b'b', b'p'] => Gpr(5, 2),
        [b's', b'i'] => Gpr(6, 2),
        [b'd', b'i'] => Gpr(7, 2),
        [b'a', b'l'] => Gpr(0, 1),
        [b'c', b'l'] => Gpr(1, 1),
        [b'd', b'l'] => Gpr(2, 1),
        [b'b', b'l'] => Gpr(3, 1),
        [b's', b'p', b'l'] => Gpr(4, 1),
        [b'b', b'p', b'l'] => Gpr(5, 1),
        [b's', b'i', b'l'] => Gpr(6, 1),
        [b'd', b'i', b'l'] => Gpr(7, 1),
        [b'r', b'8' | b'9', ..] | [b'r', b'1', b'0'..=b'5', ..] => {
            let (digits, size) = match name.as_bytes().last() {
                Some(b'd') => (&name[1..name.len() - 1], 4),
                Some(b'w') => (&name[1..name.len() - 1], 2),
                Some(b'b') => (&name[1..name.len() - 1], 1),
                _ => (&name[1..], 8),
            };
            let n = small(digits, 16)?;
            if n < 8 {
                return None;
            }
            Gpr(n, size)
        }
        [b'x', b'm', b'm', ..] => Xmm(small(&name[3..], 16)?),
        [b'y', b'm', b'm', ..] => Ymm(small(&name[3..], 16)?),
        _ => return None,
    })
}

fn gpr_name(n: u8, size: u8) -> &'static str {
    let t = match size {
        1 => &R8,
        2 => &R16,
        4 => &R32,
        _ => &R64,
    };
    t[usize::from(n)]
}

#[derive(Clone, Debug, Default)]
struct Mem {
    base: Option<u8>,
    index: Option<(u8, u8)>,
    disp: i32,
    size: Option<u8>,
}

#[derive(Clone, Debug)]
enum Arg {
    Reg(u8, u8),
    Xmm(u8),
    Ymm(u8),
    Mem(Mem),
    Imm(i64),
    Label(String),
}

/// The encoding helpers.
trait Encode {
    fn writes(&mut self, a: &Arg);
    fn wrote(&mut self, regs: &[u8]);
    fn imm(&mut self, v: i64, size: u8);
    fn modrm(&mut self, prefix: &[u8], wide: bool, opcode: &[u8], reg: u8, rm: &Arg, byte: bool);
    fn sized(&mut self, size: u8, opcode: &[u8], reg: u8, rm: &Arg);
}

impl Encode for Out {
    fn writes(&mut self, a: &Arg) {
        match a {
            Arg::Reg(r, _) => self.int |= 1 << r,
            Arg::Xmm(r) | Arg::Ymm(r) => self.float |= 1 << r,
            _ => {}
        }
    }

    fn wrote(&mut self, regs: &[u8]) {
        for r in regs {
            self.int |= 1 << r;
        }
    }

    fn imm(&mut self, v: i64, size: u8) {
        self.code
            .extend_from_slice(&v.to_le_bytes()[..usize::from(size)]);
    }

    /// Prefixes, REX, opcode and the ModRM byte (with SIB and displacement) for `reg` and `rm`.
    fn modrm(&mut self, prefix: &[u8], wide: bool, opcode: &[u8], reg: u8, rm: &Arg, byte: bool) {
        self.code.extend_from_slice(prefix);
        let (x, b) = match rm {
            Arg::Reg(r, _) | Arg::Xmm(r) => (0, r >> 3),
            Arg::Mem(m) => (
                m.index.map_or(0, |(i, _)| i >> 3),
                m.base.map_or(0, |r| r >> 3),
            ),
            _ => (0, 0),
        };
        let rex = 0x40 | u8::from(wide) << 3 | (reg >> 3) << 2 | x << 1 | b;
        // `spl`, `bpl`, `sil` and `dil` exist only with a REX prefix.
        // For these opcodes the register field extends the opcode instead of naming a register.
        let extension = matches!(opcode, [0x80 | 0xc0 | 0xc6 | 0xd0 | 0xd2 | 0xf6 | 0xfe]);
        let low_byte =
            byte && ((!extension && reg >= 4) || matches!(rm, Arg::Reg(r, 1) if *r >= 4));
        if rex != 0x40 || low_byte {
            self.code.push(rex);
        }
        self.code.extend_from_slice(opcode);
        let reg = (reg & 7) << 3;
        match rm {
            Arg::Reg(r, _) | Arg::Xmm(r) => self.code.push(0xc0 | reg | (r & 7)),
            Arg::Mem(m) => {
                let scale = |s: u8| (s.trailing_zeros() as u8) << 6;
                let index = m.index.map_or(0x20, |(i, s)| scale(s) | (i & 7) << 3);
                let Some(base) = m.base else {
                    self.code.extend_from_slice(&[reg | 4, index | 5]);
                    self.code.extend_from_slice(&m.disp.to_le_bytes());
                    return;
                };
                let mode = if m.disp == 0 && base & 7 != 5 {
                    0
                } else if i8::try_from(m.disp).is_ok() {
                    0x40
                } else {
                    0x80
                };
                if m.index.is_some() || base & 7 == 4 {
                    self.code
                        .extend_from_slice(&[mode | reg | 4, index | (base & 7)]);
                } else {
                    self.code.push(mode | reg | (base & 7));
                }
                match mode {
                    0x40 => self.code.push(m.disp as u8),
                    0x80 => self.code.extend_from_slice(&m.disp.to_le_bytes()),
                    _ => {}
                }
            }
            _ => unreachable!("the operand shapes are checked before"),
        }
    }

    /// The usual integer instruction: the operand size picks the prefix, `REX.W` and the opcode's low bit.
    fn sized(&mut self, size: u8, opcode: &[u8], reg: u8, rm: &Arg) {
        let prefix: &[u8] = if size == 2 { &[0x66] } else { &[] };
        self.modrm(prefix, size == 8, opcode, reg, rm, size == 1);
    }
}

fn condition(s: &str) -> Option<u8> {
    Some(match s {
        "o" => 0,
        "no" => 1,
        "b" | "c" | "nae" => 2,
        "ae" | "nb" | "nc" => 3,
        "e" | "z" => 4,
        "ne" | "nz" => 5,
        "be" | "na" => 6,
        "a" | "nbe" => 7,
        "s" => 8,
        "ns" => 9,
        "p" | "pe" => 10,
        "np" | "po" => 11,
        "l" | "nge" => 12,
        "ge" | "nl" => 13,
        "le" | "ng" => 14,
        "g" | "nle" => 15,
        _ => return None,
    })
}

/// Instructions without operands: their bytes and the registers they write.
fn fixed(name: &str) -> Option<(&'static [u8], &'static [u8])> {
    Some(match name {
        "nop" => (&[0x90], &[]),
        "insb" => (&[0x6c], &[RDI]),
        "insw" => (&[0x66, 0x6d], &[RDI]),
        "insd" => (&[0x6d], &[RDI]),
        "outsb" => (&[0x6e], &[RSI]),
        "outsw" => (&[0x66, 0x6f], &[RSI]),
        "outsd" => (&[0x6f], &[RSI]),
        "rep insb" => (&[0xf3, 0x6c], &[RCX, RDI]),
        "rep insw" => (&[0x66, 0xf3, 0x6d], &[RCX, RDI]),
        "rep insd" => (&[0xf3, 0x6d], &[RCX, RDI]),
        "rep outsb" => (&[0xf3, 0x6e], &[RCX, RSI]),
        "rep outsw" => (&[0x66, 0xf3, 0x6f], &[RCX, RSI]),
        "rep outsd" => (&[0xf3, 0x6f], &[RCX, RSI]),
        "pause" => (&[0xf3, 0x90], &[]),
        "mfence" => (&[0x0f, 0xae, 0xf0], &[]),
        "lfence" => (&[0x0f, 0xae, 0xe8], &[]),
        "sfence" => (&[0x0f, 0xae, 0xf8], &[]),
        "rdtsc" => (&[0x0f, 0x31], &[RAX, RDX]),
        "rdtscp" => (&[0x0f, 0x01, 0xf9], &[RAX, RDX, RCX]),
        "cpuid" => (&[0x0f, 0xa2], &[RAX, RBX, RCX, RDX]),
        "xgetbv" => (&[0x0f, 0x01, 0xd0], &[RAX, RDX]),
        "syscall" => (&[0x0f, 0x05], &[RAX, RCX, R11]),
        "ud2" => (&[0x0f, 0x0b], &[]),
        "int3" => (&[0xcc], &[]),
        "cdq" => (&[0x99], &[RDX]),
        "cbw" => (&[0x66, 0x98], &[RAX]),
        "cwde" => (&[0x98], &[RAX]),
        "cdqe" => (&[0x48, 0x98], &[RAX]),
        "cwd" => (&[0x66, 0x99], &[RDX]),
        "cmc" => (&[0xf5], &[]),
        "std" => (&[0xfd], &[]),
        "sahf" => (&[0x9e], &[]),
        "lahf" => (&[0x9f], &[RAX]),
        "vzeroupper" => (&[0xc5, 0xf8, 0x77], &[]),
        "vzeroall" => (&[0xc5, 0xfc, 0x77], &[]),
        "rep lodsb" => (&[0xf3, 0xac], &[RAX, RCX, RSI]),
        "repe cmpsb" => (&[0xf3, 0xa6], &[RCX, RSI, RDI]),
        "repne scasb" => (&[0xf2, 0xae], &[RCX, RDI]),
        "rep movsd" => (&[0xf3, 0xa5], &[RCX, RSI, RDI]),
        "rep stosd" => (&[0xf3, 0xab], &[RCX, RDI]),
        "cqo" => (&[0x48, 0x99], &[RDX]),
        "clc" => (&[0xf8], &[]),
        "stc" => (&[0xf9], &[]),
        "cld" => (&[0xfc], &[]),
        "pushfq" => (&[0x9c], &[]),
        "popfq" => (&[0x9d], &[]),
        "rep movsb" => (&[0xf3, 0xa4], &[RCX, RSI, RDI]),
        "rep movsq" => (&[0xf3, 0x48, 0xa5], &[RCX, RSI, RDI]),
        "rep stosb" => (&[0xf3, 0xaa], &[RCX, RDI]),
        "rep stosq" => (&[0xf3, 0x48, 0xab], &[RCX, RDI]),
        _ => return None,
    })
}

/// The one size of the register and memory operands, or why there is none.
fn size_of(args: &[&Arg]) -> Result<u8, String> {
    let mut size = None;
    for a in args {
        let s = match a {
            Arg::Reg(_, s) => Some(*s),
            Arg::Mem(m) => m.size,
            _ => None,
        };
        match (size, s) {
            (Some(a), Some(b)) if a != b => return Err("the operand sizes differ".into()),
            (None, s) => size = s,
            _ => {}
        }
    }
    size.ok_or_else(|| "say the size: `byte`, `word`, `dword` or `qword ptr [...]`".into())
}

fn fits(v: i64, size: u8) -> bool {
    match size {
        1 => (-128..=255).contains(&v),
        2 => (-32768..=65535).contains(&v),
        4 => (-(1 << 31)..1 << 32).contains(&v),
        _ => i32::try_from(v).is_ok(),
    }
}

fn instruction(out: &mut Out, name: &str, args: &[Arg], line: usize) -> Result<(), String> {
    use Arg::{Imm, Label, Mem as M, Reg, Xmm};
    let bad = || format!("`{name}` does not take these operands");
    let rm = |a: &Arg| matches!(a, Reg(..) | M(_));
    if let Some((bytes, written)) = fixed(name) {
        if !args.is_empty() {
            return Err(bad());
        }
        out.code.extend_from_slice(bytes);
        out.wrote(written);
        return Ok(());
    }
    if vector(out, name, args)? {
        return Ok(());
    }
    if let Some(n) = ["add", "or", "adc", "sbb", "and", "sub", "xor", "cmp"]
        .iter()
        .position(|x| *x == name)
    {
        let n = n as u8;
        let [d, s] = args else { return Err(bad()) };
        match (d, s) {
            (d, Reg(r, _)) if rm(d) => {
                let size = size_of(&[d, s])?;
                out.sized(size, &[n * 8 + u8::from(size > 1)], *r, d);
            }
            (Reg(r, _), M(_)) => {
                let size = size_of(&[d, s])?;
                out.sized(size, &[n * 8 + 2 + u8::from(size > 1)], *r, s);
            }
            (d, Imm(v)) if rm(d) => {
                let size = size_of(&[d])?;
                if !fits(*v, size) {
                    return Err(format!("{v} does not fit the operand"));
                }
                if size == 1 {
                    out.sized(1, &[0x80], n, d);
                    out.imm(*v, 1);
                } else if i8::try_from(*v).is_ok() {
                    out.sized(size, &[0x83], n, d);
                    out.imm(*v, 1);
                } else {
                    out.sized(size, &[0x81], n, d);
                    out.imm(*v, size.min(4));
                }
            }
            _ => return Err(bad()),
        }
        if name != "cmp" {
            out.writes(d);
        }
        return Ok(());
    }
    if let Some(n) = [("rol", 0), ("ror", 1), ("shl", 4), ("shr", 5), ("sar", 7)]
        .iter()
        .find(|x| x.0 == name)
        .map(|x| x.1)
    {
        let [d, s] = args else { return Err(bad()) };
        if !rm(d) {
            return Err(bad());
        }
        let size = size_of(&[d])?;
        let wide = u8::from(size > 1);
        match s {
            Imm(1) => out.sized(size, &[0xd0 + wide], n, d),
            Imm(v) if (0..64).contains(v) => {
                out.sized(size, &[0xc0 + wide], n, d);
                out.imm(*v, 1);
            }
            Reg(RCX, 1) => out.sized(size, &[0xd2 + wide], n, d),
            _ => return Err("the count is a number or `cl`".into()),
        }
        out.writes(d);
        return Ok(());
    }
    // One operand in ModRM, told apart by the register field.
    let group = match name {
        "inc" => Some((0xfe, 0)),
        "dec" => Some((0xfe, 1)),
        "not" => Some((0xf6, 2)),
        "neg" => Some((0xf6, 3)),
        "mul" => Some((0xf6, 4)),
        "imul" if args.len() == 1 => Some((0xf6, 5)),
        "div" => Some((0xf6, 6)),
        "idiv" => Some((0xf6, 7)),
        _ => None,
    };
    if let Some((opcode, n)) = group {
        let [d] = args else { return Err(bad()) };
        if !rm(d) {
            return Err(bad());
        }
        let size = size_of(&[d])?;
        out.sized(size, &[opcode + u8::from(size > 1)], n, d);
        if opcode == 0xf6 && n >= 4 {
            out.wrote(if size == 1 { &[RAX] } else { &[RAX, RDX] });
        } else {
            out.writes(d);
        }
        return Ok(());
    }
    if let Some(cc) = name.strip_prefix("cmov").and_then(condition) {
        let [d @ Reg(r, size), s] = args else {
            return Err(bad());
        };
        if !rm(s) || *size == 1 || size_of(&[d, s])? != *size {
            return Err(bad());
        }
        out.sized(*size, &[0x0f, 0x40 + cc], *r, s);
        out.writes(d);
        return Ok(());
    }
    if let Some(cc) = name.strip_prefix("set").and_then(condition) {
        let [d] = args else { return Err(bad()) };
        if !rm(d) || !matches!(d, Reg(_, 1) | M(_)) {
            return Err("`set` writes one byte".into());
        }
        out.modrm(&[], false, &[0x0f, 0x90 + cc], 0, d, true);
        out.writes(d);
        return Ok(());
    }
    let jump = if name == "jmp" {
        Some(vec![0xe9])
    } else {
        name.strip_prefix('j')
            .and_then(condition)
            .map(|cc| vec![0x0f, 0x80 + cc])
    };
    if let Some(opcode) = jump {
        let [Label(l)] = args else {
            return Err("a jump goes to a label of this block".into());
        };
        out.code.extend_from_slice(&opcode);
        out.jumps.push((out.code.len(), 0, l.clone(), line));
        out.imm(0, 4);
        return Ok(());
    }
    match (name, args) {
        ("mov", [d, s @ Reg(r, _)]) if rm(d) => {
            let size = size_of(&[d, s])?;
            out.sized(size, &[0x88 + u8::from(size > 1)], *r, d);
            out.writes(d);
        }
        ("mov", [d @ Reg(r, _), s @ M(_)]) => {
            let size = size_of(&[d, s])?;
            out.sized(size, &[0x8a + u8::from(size > 1)], *r, s);
            out.writes(d);
        }
        ("mov", [d @ Reg(r, size), Imm(v)]) => {
            let (r, size) = (*r, *size);
            if size == 8 && i32::try_from(*v).is_ok() {
                out.sized(8, &[0xc7], 0, d);
                out.imm(*v, 4);
            } else {
                if size < 8 && !fits(*v, size) {
                    return Err(format!("{v} does not fit the operand"));
                }
                if size == 2 {
                    out.code.push(0x66);
                }
                let rex = 0x40 | u8::from(size == 8) << 3 | r >> 3;
                if rex != 0x40 || (size == 1 && r >= 4) {
                    out.code.push(rex);
                }
                out.code.push(if size == 1 { 0xb0 } else { 0xb8 } + (r & 7));
                out.imm(*v, size);
            }
            out.writes(d);
        }
        ("mov", [d @ M(_), Imm(v)]) => {
            let size = size_of(&[d])?;
            if !fits(*v, size) {
                return Err(format!("{v} does not fit the operand"));
            }
            out.sized(size, &[0xc6 + u8::from(size > 1)], 0, d);
            out.imm(*v, size.min(4));
        }
        ("test", [d, s @ Reg(r, _)]) if rm(d) => {
            let size = size_of(&[d, s])?;
            out.sized(size, &[0x84 + u8::from(size > 1)], *r, d);
        }
        ("test", [d, Imm(v)]) if rm(d) => {
            let size = size_of(&[d])?;
            if !fits(*v, size) {
                return Err(format!("{v} does not fit the operand"));
            }
            out.sized(size, &[0xf6 + u8::from(size > 1)], 0, d);
            out.imm(*v, size.min(4));
        }
        ("lea", [d @ Reg(r, size), s @ M(_)]) if *size >= 4 => {
            out.sized(*size, &[0x8d], *r, s);
            out.writes(d);
        }
        ("imul", [d @ Reg(r, size), s]) if rm(s) && *size > 1 => {
            size_of(&[d, s])?;
            out.sized(*size, &[0x0f, 0xaf], *r, s);
            out.writes(d);
        }
        ("imul", [d @ Reg(r, size), s, Imm(v)]) if rm(s) && *size > 1 => {
            size_of(&[d, s])?;
            if !fits(*v, *size) {
                return Err(format!("{v} does not fit the operand"));
            }
            if i8::try_from(*v).is_ok() {
                out.sized(*size, &[0x6b], *r, s);
                out.imm(*v, 1);
            } else {
                out.sized(*size, &[0x69], *r, s);
                out.imm(*v, (*size).min(4));
            }
            out.writes(d);
        }
        ("movzx" | "movsx", [d @ Reg(r, size), s]) if rm(s) => {
            let from = size_of(&[s])?;
            if from >= *size || from > 2 {
                return Err(
                    "the source is a `byte` or `word` narrower than the destination".into(),
                );
            }
            let base = if name == "movzx" { 0xb6 } else { 0xbe };
            let prefix: &[u8] = if *size == 2 { &[0x66] } else { &[] };
            let low = from == 1;
            out.modrm(
                prefix,
                *size == 8,
                &[0x0f, base + u8::from(!low)],
                *r,
                s,
                low && matches!(s, Reg(n, _) if *n >= 4),
            );
            out.writes(d);
        }
        ("movsxd", [d @ Reg(r, 8), s]) if rm(s) && size_of(&[s])? == 4 => {
            out.modrm(&[], true, &[0x63], *r, s, false);
            out.writes(d);
        }
        ("xchg" | "xadd" | "cmpxchg", [d, s @ Reg(r, _)]) if rm(d) => {
            let size = size_of(&[d, s])?;
            let wide = u8::from(size > 1);
            match name {
                "xchg" => out.sized(size, &[0x86 + wide], *r, d),
                "xadd" => out.sized(size, &[0x0f, 0xc0 + wide], *r, d),
                _ => out.sized(size, &[0x0f, 0xb0 + wide], *r, d),
            }
            out.writes(d);
            if name == "cmpxchg" {
                out.wrote(&[RAX]);
            } else {
                out.writes(s);
            }
        }
        ("bsf" | "bsr" | "popcnt" | "lzcnt" | "tzcnt", [d @ Reg(r, size), s])
            if rm(s) && *size > 1 =>
        {
            size_of(&[d, s])?;
            let mut prefix = Vec::new();
            if *size == 2 {
                prefix.push(0x66);
            }
            if matches!(name, "popcnt" | "lzcnt" | "tzcnt") {
                prefix.push(0xf3);
            }
            let opcode = match name {
                "popcnt" => 0xb8,
                "bsf" | "tzcnt" => 0xbc,
                _ => 0xbd,
            };
            out.modrm(&prefix, *size == 8, &[0x0f, opcode], *r, s, false);
            out.writes(d);
        }
        ("bt" | "bts" | "btr" | "btc", [d, s]) if rm(d) => {
            let n = match name {
                "bt" => 0,
                "bts" => 1,
                "btr" => 2,
                _ => 3,
            };
            match s {
                Reg(r, _) => {
                    let size = size_of(&[d, s])?;
                    if size == 1 {
                        return Err(bad());
                    }
                    out.sized(size, &[0x0f, 0xa3 + n * 8], *r, d);
                }
                Imm(v) if (0..64).contains(v) => {
                    let size = size_of(&[d])?;
                    out.sized(size, &[0x0f, 0xba], 4 + n, d);
                    out.imm(*v, 1);
                }
                _ => return Err(bad()),
            }
            if name != "bt" {
                out.writes(d);
            }
        }
        ("shld" | "shrd", [d, s @ Reg(r, size), n]) if rm(d) && *size > 1 => {
            size_of(&[d, s])?;
            let base = if name == "shld" { 0xa4 } else { 0xac };
            match n {
                Imm(v) if (0..64).contains(v) => {
                    out.sized(*size, &[0x0f, base], *r, d);
                    out.imm(*v, 1);
                }
                Reg(RCX, 1) => out.sized(*size, &[0x0f, base + 1], *r, d),
                _ => return Err("the count is a number or `cl`".into()),
            }
            out.writes(d);
        }
        ("adcx" | "adox", [d @ Reg(r, size), s]) if rm(s) && *size >= 4 => {
            size_of(&[d, s])?;
            let p = if name == "adcx" { 0x66 } else { 0xf3 };
            out.modrm(&[p], *size == 8, &[0x0f, 0x38, 0xf6], *r, s, false);
            out.writes(d);
        }
        ("crc32", [d @ Reg(r, size), s]) if rm(s) && *size >= 4 => {
            let from = size_of(&[s])?;
            let mut prefix = Vec::new();
            if from == 2 {
                prefix.push(0x66);
            }
            prefix.push(0xf2);
            let low = from == 1;
            out.modrm(
                &prefix,
                *size == 8,
                &[0x0f, 0x38, 0xf0 + u8::from(!low)],
                *r,
                s,
                low && matches!(s, Reg(n, _) if *n >= 4),
            );
            out.writes(d);
        }
        ("movnti", [d @ M(_), Reg(r, size)]) if *size >= 4 => {
            out.sized(*size, &[0x0f, 0xc3], *r, d);
        }
        ("cmpxchg8b" | "cmpxchg16b", [d @ M(_)]) => {
            out.modrm(&[], name == "cmpxchg16b", &[0x0f, 0xc7], 1, d, false);
            out.wrote(&[RAX, RDX]);
        }
        ("prefetchnta" | "prefetcht0" | "prefetcht1" | "prefetcht2" | "clflush", [d @ M(_)]) => {
            let (opcode, n) = match name {
                "prefetchnta" => (0x18, 0),
                "prefetcht0" => (0x18, 1),
                "prefetcht1" => (0x18, 2),
                "prefetcht2" => (0x18, 3),
                _ => (0xae, 7),
            };
            out.modrm(&[], false, &[0x0f, opcode], n, d, false);
        }
        // Port input and output: the port is `dx` or a number up to 255.
        ("in", [d @ Reg(RAX, size), port]) if *size <= 4 => {
            port_io(out, 0xe4, *size, port).ok_or_else(bad)?;
            out.writes(d);
        }
        ("out", [port, Reg(RAX, size)]) if *size <= 4 => {
            port_io(out, 0xe6, *size, port).ok_or_else(bad)?;
        }
        ("bswap", [d @ Reg(r, size)]) if *size >= 4 => {
            let rex = 0x40 | u8::from(*size == 8) << 3 | r >> 3;
            if rex != 0x40 {
                out.code.push(rex);
            }
            out.code.extend_from_slice(&[0x0f, 0xc8 + (r & 7)]);
            out.writes(d);
        }
        ("rdrand" | "rdseed", [d @ Reg(_, size)]) if *size > 1 => {
            let n = if name == "rdrand" { 6 } else { 7 };
            out.sized(*size, &[0x0f, 0xc7], n, d);
            out.writes(d);
        }
        ("push", [Reg(r, 8)]) => {
            if *r >= 8 {
                out.code.push(0x41);
            }
            out.code.push(0x50 + (r & 7));
        }
        ("push", [Imm(v)]) if i32::try_from(*v).is_ok() => {
            out.code.push(0x68);
            out.imm(*v, 4);
        }
        ("pop", [d @ Reg(r, 8)]) => {
            if *r >= 8 {
                out.code.push(0x41);
            }
            out.code.push(0x58 + (r & 7));
            out.writes(d);
        }
        ("movq", [d @ Xmm(x), s @ (M(_) | Xmm(_))]) => {
            out.modrm(&[0xf3], false, &[0x0f, 0x7e], *x, s, false);
            out.writes(d);
        }
        ("movq", [d @ M(_), Xmm(x)]) => {
            out.modrm(&[0x66], false, &[0x0f, 0xd6], *x, d, false);
        }
        ("movd" | "movq", [d @ Xmm(x), s]) if rm(s) => {
            let size = if name == "movd" { 4 } else { 8 };
            if matches!(s, Reg(_, n) if *n != size) {
                return Err(bad());
            }
            out.modrm(&[0x66], size == 8, &[0x0f, 0x6e], *x, s, false);
            out.writes(d);
        }
        ("movd" | "movq", [d, Xmm(x)]) if rm(d) => {
            let size = if name == "movd" { 4 } else { 8 };
            if matches!(d, Reg(_, n) if *n != size) {
                return Err(bad());
            }
            out.modrm(&[0x66], size == 8, &[0x0f, 0x7e], *x, d, false);
            out.writes(d);
        }
        ("movss" | "movsd", [d @ Xmm(x), s @ (Xmm(_) | M(_))]) => {
            let p = if name == "movss" { 0xf3 } else { 0xf2 };
            out.modrm(&[p], false, &[0x0f, 0x10], *x, s, false);
            out.writes(d);
        }
        ("movss" | "movsd", [d @ M(_), Xmm(x)]) => {
            let p = if name == "movss" { 0xf3 } else { 0xf2 };
            out.modrm(&[p], false, &[0x0f, 0x11], *x, d, false);
        }
        _ => {
            const KNOWN: [&str; 20] = [
                "mov", "test", "lea", "imul", "movzx", "movsx", "movsxd", "xchg", "xadd",
                "cmpxchg", "bsf", "bsr", "popcnt", "lzcnt", "tzcnt", "bt", "bswap", "rdrand",
                "push", "pop",
            ];
            return Err(if KNOWN.contains(&name) {
                bad()
            } else {
                unknown(name)
            });
        }
    }
    Ok(())
}

/// `in` (`base` e4) or `out` (e6) through `al`, `ax` or `eax`.
fn port_io(out: &mut Out, base: u8, size: u8, port: &Arg) -> Option<()> {
    let wide = u8::from(size > 1);
    let (opcode, number) = match port {
        Arg::Reg(RDX, 2) => (base + 8 + wide, None),
        Arg::Imm(v @ 0..=255) => (base + wide, Some(*v)),
        _ => return None,
    };
    if size == 2 {
        out.code.push(0x66);
    }
    out.code.push(opcode);
    if let Some(v) = number {
        out.imm(v, 1);
    }
    Some(())
}

fn unknown(name: &str) -> String {
    format!("unknown x86_64 instruction `{name}`; its bytes can be written with `byte`")
}

/// `[base + index*scale + disp]`, the terms in any order.
fn memory(inner: &str, size: Option<u8>) -> Result<Mem, String> {
    let mut m = Mem {
        size,
        ..Mem::default()
    };
    let mut disp: i64 = 0;
    let text = if inner.contains('-') {
        std::borrow::Cow::Owned(inner.replace('-', "+-"))
    } else {
        std::borrow::Cow::Borrowed(inner)
    };
    for term in text.split('+').map(str::trim).filter(|t| !t.is_empty()) {
        if let Some(v) = number(term) {
            disp = disp.wrapping_add(v);
            continue;
        }
        let (name, scale) = match term.split_once('*') {
            Some((n, s)) => (n.trim_ascii(), number(s.trim_ascii())),
            None => (term, None),
        };
        let Some(Register::Gpr(r, 8)) = register(name) else {
            return Err(format!("`{term}` is not a 64-bit register or a number"));
        };
        match scale {
            None if m.base.is_none() => m.base = Some(r),
            None | Some(1 | 2 | 4 | 8) if m.index.is_none() && r != RSP => {
                m.index = Some((r, scale.unwrap_or(1) as u8));
            }
            _ => return Err(format!("`{inner}` is not an address this processor has")),
        }
    }
    m.disp = i32::try_from(disp).map_err(|_| "the displacement does not fit 32 bits")?;
    Ok(m)
}

fn argument(text: &str) -> Result<Arg, String> {
    let mut t = text.trim_ascii();
    // A register is by far the usual operand.
    if let Some(r) = register(t) {
        return Ok(match r {
            Register::Gpr(n, s) => Arg::Reg(n, s),
            Register::Xmm(n) => Arg::Xmm(n),
            Register::Ymm(n) => Arg::Ymm(n),
        });
    }
    let mut size = None;
    for (word, n) in [
        ("byte", 1),
        ("word", 2),
        ("dword", 4),
        ("qword", 8),
        ("xmmword", 16),
        ("ymmword", 32),
    ] {
        if let Some(rest) = t.strip_prefix(word) {
            if rest.starts_with([' ', '[']) {
                size = Some(n);
                t = rest.trim_ascii_start();
                t = t.strip_prefix("ptr").map_or(t, str::trim_ascii_start);
                break;
            }
        }
    }
    if let Some(inner) = t.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        return Ok(Arg::Mem(memory(inner, size)?));
    }
    if size.is_some() {
        return Err(format!("`{text}` needs an address in brackets"));
    }
    if let Some(v) = number(t) {
        return Ok(Arg::Imm(v));
    }
    if super::is_label(t) {
        return Ok(Arg::Label(t.to_string()));
    }
    Err(format!(
        "`{text}` is not a register, a number or an address"
    ))
}

impl Isa for X86 {
    const NAME: &'static str = "x86_64";
    const STACK_POINTER: u8 = RSP;
    const RESERVED: u32 = 1 << RSP | 1 << RBP;
    const PICK: &'static [u8] = &PICK;
    const FLOATS: u8 = 16;

    fn register(&self, name: &str) -> Option<Named> {
        Some(match register(name)? {
            Register::Gpr(num, _) => Named { num, float: false },
            Register::Xmm(num) | Register::Ymm(num) => Named { num, float: true },
        })
    }

    fn register_name(&self, num: u8, kind: Kind) -> String {
        match kind {
            Kind::Int(size) => gpr_name(num, size).to_string(),
            Kind::Float(_) => format!("xmm{num}"),
        }
    }

    fn implicit(&self, line: &str) -> u32 {
        let mut words = line.split_ascii_whitespace();
        let first = words.next().unwrap_or("");
        let written: &[u8] = match first {
            "mul" | "imul" | "div" | "idiv" => &[RAX, RDX],
            "cmpxchg" => &[RAX],
            "lock" if words.next() == Some("cmpxchg") => &[RAX],
            "rep" | "repe" | "repne" => match words.next() {
                Some(second) => fixed(&format!("{first} {second}")).map_or(&[], |f| f.1),
                None => &[],
            },
            _ => fixed(first).map_or(&[], |f| f.1),
        };
        written.iter().fold(0, |m, r| m | 1 << r)
    }

    fn line(&self, out: &mut Out, line: &str, number_of_line: usize) -> Result<(), String> {
        let mut line = line;
        if let Some(rest) = line.strip_prefix("lock ") {
            out.code.push(0xf0);
            line = rest.trim_ascii();
        }
        let (mut name, mut rest) = line
            .split_once(|c: char| c.is_ascii_whitespace())
            .unwrap_or((line, ""));
        let repeated;
        if matches!(name, "rep" | "repe" | "repne") {
            repeated = format!("{name} {}", rest.trim_ascii());
            (name, rest) = (&repeated, "");
        }
        if name == "byte" {
            for b in rest.split(',') {
                match number(b.trim_ascii()) {
                    Some(v @ 0..=255) => out.code.push(v as u8),
                    _ => return Err(format!("`{}` is not a byte", b.trim_ascii())),
                }
            }
            return Ok(());
        }
        // No instruction has more than four operands, so none needs a list on the heap.
        let mut args = [const { Arg::Imm(0) }; 4];
        let mut count = 0;
        if !rest.trim_ascii().is_empty() {
            for a in rest.split(',') {
                let Some(slot) = args.get_mut(count) else {
                    return Err(format!("`{name}` has too many operands"));
                };
                *slot = argument(a)?;
                count += 1;
            }
        }
        instruction(out, name, &args[..count], number_of_line)
    }

    fn patch(&self, code: &mut [u8], at: usize, _kind: u8, to: usize) -> Result<(), String> {
        let rel = to as i64 - (at as i64 + 4);
        code[at..at + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        Ok(())
    }
}

/// `VEX`-prefixed encoding: `reg`, the extra source `v`, and `rm`.
#[allow(clippy::too_many_arguments)]
fn vex(
    out: &mut Out,
    pp: u8,
    map: u8,
    wide: bool,
    long: bool,
    opcode: u8,
    reg: u8,
    v: u8,
    rm: &Arg,
) {
    let (x, b) = match rm {
        Arg::Reg(r, _) | Arg::Xmm(r) | Arg::Ymm(r) => (0, r >> 3),
        Arg::Mem(m) => (
            m.index.map_or(0, |(i, _)| i >> 3),
            m.base.map_or(0, |r| r >> 3),
        ),
        _ => (0, 0),
    };
    let r = reg >> 3;
    let tail = (!v & 15) << 3 | u8::from(long) << 2 | pp;
    if x == 0 && b == 0 && map == 1 && !wide {
        out.code.extend_from_slice(&[0xc5, (r ^ 1) << 7 | tail]);
    } else {
        out.code.extend_from_slice(&[
            0xc4,
            (r ^ 1) << 7 | (x ^ 1) << 6 | (b ^ 1) << 5 | map,
            u8::from(wide) << 7 | tail,
        ]);
    }
    // The opcode and ModRM are the ones of any instruction; the prefixes are all above.
    let rm = match rm {
        Arg::Reg(r, s) => Arg::Reg(r & 7, *s),
        Arg::Xmm(r) | Arg::Ymm(r) => Arg::Xmm(r & 7),
        Arg::Mem(m) => Arg::Mem(Mem {
            base: m.base.map(|r| r & 7),
            index: m.index.map(|(i, s)| (i & 7, s)),
            ..m.clone()
        }),
        other => other.clone(),
    };
    out.modrm(&[], false, &[opcode], reg & 7, &rm, false);
}

fn legacy(out: &mut Out, pp: u8, map: u8, opcode: u8, reg: u8, rm: &Arg) {
    let prefix: &[u8] = match pp {
        x86_vec::P66 => &[0x66],
        x86_vec::F3 => &[0xf3],
        x86_vec::F2 => &[0xf2],
        _ => &[],
    };
    let opcodes: &[u8] = match map {
        x86_vec::M1 => &[0x0f, opcode],
        x86_vec::M2 => &[0x0f, 0x38, opcode],
        _ => &[0x0f, 0x3a, opcode],
    };
    out.modrm(prefix, false, opcodes, reg, rm, false);
}

/// The vector instructions of `x86_vec`, the element shifts and the moves between register files.
/// `false` when `name` is none of them.
fn vector(out: &mut Out, name: &str, args: &[Arg]) -> Result<bool, String> {
    use Arg::{Imm, Mem as M, Reg, Xmm, Ymm};
    let bad = || format!("`{name}` does not take these operands");
    let (avx, base) = match name.strip_prefix('v') {
        Some(rest) => (true, rest),
        None => (false, name),
    };
    let long = args.iter().any(|a| matches!(a, Ymm(_)));
    let num = |a: &Arg| match a {
        Xmm(r) if !long => Some(*r),
        Ymm(r) if avx => Some(*r),
        _ => None,
    };
    let source = |a: &Arg| matches!(a, M(_)) || num(a).is_some();
    let byte = |v: i64| u8::try_from(v).map_err(|_| "the number is from 0 to 255".to_string());

    if matches!(base, "movd" | "movq") {
        let wide = base == "movq";
        let size = if wide { 8 } else { 4 };
        match args {
            // `movq` between vector registers or with memory has its own, shorter opcodes.
            [d @ Xmm(x), s @ (M(_) | Xmm(_))] if wide => {
                if avx {
                    vex(out, 2, 1, false, false, 0x7e, *x, 0, s);
                } else {
                    out.modrm(&[0xf3], false, &[0x0f, 0x7e], *x, s, false);
                }
                out.writes(d);
            }
            [d @ M(_), Xmm(x)] if wide => {
                if avx {
                    vex(out, 1, 1, false, false, 0xd6, *x, 0, d);
                } else {
                    out.modrm(&[0x66], false, &[0x0f, 0xd6], *x, d, false);
                }
            }
            [d @ Xmm(x), s @ (Reg(..) | M(_))] => {
                if matches!(s, Reg(_, n) if *n != size) {
                    return Err(bad());
                }
                if avx {
                    vex(out, 1, 1, wide, false, 0x6e, *x, 0, s);
                } else {
                    out.modrm(&[0x66], wide, &[0x0f, 0x6e], *x, s, false);
                }
                out.writes(d);
            }
            [d @ (Reg(..) | M(_)), Xmm(x)] => {
                if matches!(d, Reg(_, n) if *n != size) {
                    return Err(bad());
                }
                if avx {
                    vex(out, 1, 1, wide, false, 0x7e, *x, 0, d);
                } else {
                    out.modrm(&[0x66], wide, &[0x0f, 0x7e], *x, d, false);
                }
                out.writes(d);
            }
            _ => return Err(bad()),
        }
        return Ok(true);
    }
    // Scalar moves: with memory they are moves, between registers they merge with a second source.
    if matches!(base, "movss" | "movsd") && !args.is_empty() {
        let pp = if base == "movss" {
            x86_vec::F3
        } else {
            x86_vec::F2
        };
        match args {
            [d @ Xmm(x), s @ M(_)] => {
                if avx {
                    vex(out, pp, 1, false, false, 0x10, *x, 0, s);
                } else {
                    legacy(out, pp, 1, 0x10, *x, s);
                }
                out.writes(d);
            }
            [d @ M(_), Xmm(x)] => {
                if avx {
                    vex(out, pp, 1, false, false, 0x11, *x, 0, d);
                } else {
                    legacy(out, pp, 1, 0x11, *x, d);
                }
            }
            [d @ Xmm(x), s @ Xmm(_)] if !avx => {
                legacy(out, pp, 1, 0x10, *x, s);
                out.writes(d);
            }
            [d @ Xmm(x), Xmm(a), s @ Xmm(_)] if avx => {
                vex(out, pp, 1, false, false, 0x10, *x, *a, s);
                out.writes(d);
            }
            _ => return Err(bad()),
        }
        return Ok(true);
    }
    if matches!(base, "pmovmskb" | "movmskps" | "movmskpd") {
        let [d @ Reg(r, 4 | 8), s] = args else {
            return Err(bad());
        };
        if num(s).is_none() {
            return Err(bad());
        }
        let (pp, opcode) = match base {
            "pmovmskb" => (1, 0xd7),
            "movmskpd" => (1, 0x50),
            _ => (0, 0x50),
        };
        if avx {
            vex(out, pp, 1, false, long, opcode, *r, 0, s);
        } else {
            legacy(out, pp, 1, opcode, *r, s);
        }
        out.writes(d);
        return Ok(true);
    }
    // Between a general register and a scalar float.
    if let Some((pp, opcode, to_float)) = match base {
        "cvtsi2ss" => Some((x86_vec::F3, 0x2a, true)),
        "cvtsi2sd" => Some((x86_vec::F2, 0x2a, true)),
        "cvttss2si" => Some((x86_vec::F3, 0x2c, false)),
        "cvttsd2si" => Some((x86_vec::F2, 0x2c, false)),
        "cvtss2si" => Some((x86_vec::F3, 0x2d, false)),
        "cvtsd2si" => Some((x86_vec::F2, 0x2d, false)),
        _ => None,
    } {
        let (d, a, s) = match args {
            [d, s] if !(avx && to_float) => (d, 0, s),
            [d, Xmm(a), s] if avx && to_float => (d, *a, s),
            _ => return Err(bad()),
        };
        let (reg, wide) = match (to_float, d, s) {
            (true, Xmm(x), Reg(_, n @ (4 | 8))) => (*x, *n == 8),
            (true, Xmm(x), M(m)) => (*x, size_of(&[&M(m.clone())])? == 8),
            (false, Reg(r, n @ (4 | 8)), Xmm(_) | M(_)) => (*r, *n == 8),
            _ => return Err(bad()),
        };
        if avx {
            vex(out, pp, 1, wide, false, opcode, reg, a, s);
        } else {
            let p = if pp == x86_vec::F3 { 0xf3 } else { 0xf2 };
            out.modrm(&[p], wide, &[0x0f, opcode], reg, s, false);
        }
        out.writes(d);
        return Ok(true);
    }
    if let Some(&(_, opcode, field)) = x86_vec::SHIFTS.iter().find(|s| s.0 == base) {
        let (d, s, count) = match args {
            [d, Imm(v)] if !avx => (d, d, *v),
            [d, s, Imm(v)] if avx => (d, s, *v),
            _ => return Err(bad()),
        };
        let (Some(dn), Some(sn)) = (num(d), num(s)) else {
            return Err(bad());
        };
        if avx {
            vex(out, 1, 1, false, long, opcode, field, dn, s);
        } else {
            legacy(out, 1, 1, opcode, field, &Xmm(sn));
        }
        out.imm(i64::from(byte(count)?), 1);
        out.writes(d);
        return Ok(true);
    }
    let Some(row) = x86_vec::find(base) else {
        return Ok(false);
    };
    // Whole-register forms exist only for the packed instructions.
    let scalar =
        !row.name.starts_with('p') && (row.name.ends_with("ss") || row.name.ends_with("sd"));
    let narrow = scalar || matches!(row.name, "comisd" | "comiss" | "ucomisd" | "ucomiss");
    if long && (narrow || row.name.starts_with("aes")) {
        return Err(bad());
    }
    let (mut d, mut a, mut s, mut imm) = (None, 0, None, None);
    match (row.shape, args) {
        (Shape::Move { store }, [dst @ M(_), src]) => {
            let Some(r) = num(src) else { return Err(bad()) };
            if avx {
                vex(out, row.pp, row.map, false, long, store, r, 0, dst);
            } else {
                legacy(out, row.pp, row.map, store, r, dst);
            }
            return Ok(true);
        }
        (Shape::Move { .. } | Shape::Unary | Shape::Flags, [x, y]) => (d, s) = (Some(x), Some(y)),
        (Shape::UnaryImm, [x, y, Imm(v)]) => (d, s, imm) = (Some(x), Some(y), Some(*v)),
        (Shape::Binary, [x, y]) if !avx => (d, s) = (Some(x), Some(y)),
        (Shape::BinaryImm, [x, y, Imm(v)]) if !avx => (d, s, imm) = (Some(x), Some(y), Some(*v)),
        (Shape::Binary, [x, y, z]) if avx => {
            (d, a, s) = (Some(x), num(y).ok_or_else(bad)?, Some(z));
        }
        (Shape::BinaryImm, [x, y, z, Imm(v)]) if avx => {
            (d, a, s, imm) = (Some(x), num(y).ok_or_else(bad)?, Some(z), Some(*v));
        }
        _ => {}
    }
    let (Some(d), Some(s)) = (d, s) else {
        return Err(bad());
    };
    let Some(r) = num(d) else { return Err(bad()) };
    if !source(s) {
        return Err(bad());
    }
    // Between two registers, a move written the other way round can need a shorter prefix.
    let swapped = match (row.shape, num(s)) {
        (Shape::Move { store }, Some(from)) if avx && from >= 8 && r < 8 => Some((store, from)),
        _ => None,
    };
    if let Some((store, from)) = swapped {
        vex(out, row.pp, row.map, false, long, store, from, 0, d);
    } else if avx {
        vex(out, row.pp, row.map, false, long, row.opcode, r, a, s);
    } else {
        legacy(out, row.pp, row.map, row.opcode, r, s);
    }
    if let Some(v) = imm {
        out.imm(i64::from(byte(v)?), 1);
    }
    if row.shape != Shape::Flags {
        out.writes(d);
    }
    Ok(true)
}
