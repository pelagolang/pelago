//! The assembler behind `asm` blocks. A block is assembled while it is checked, so every mistake in it
//! is a compile error, and what reaches the backends is finished machine code with the list of
//! registers that carry operands in and out.
//!
//! * Each line is one instruction or a label `name:`. Jumps go to labels of the same block, so the
//!   bytes work wherever they are copied.
//! * `#name` stands for the register of the operand `name`, at the width of its type.
//! * A register the block writes must be a changed operand (`x!`) or be named in `clobbers`.

mod a64;
mod a64_vec;
mod x86;
mod x86_vec;

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::HashMap;

/// The processor a block is written for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    pub fn from_name(s: &str) -> Option<Arch> {
        match s {
            "x86_64" => Some(Arch::X86_64),
            "aarch64" => Some(Arch::Aarch64),
            _ => None,
        }
    }
}

/// What an operand holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// An integer, a `bool` or a pointer of this many bytes.
    Int(u8),
    /// A float of this many bytes.
    Float(u8),
}

/// One operand, as the block declares it.
#[derive(Clone, Debug)]
pub struct Operand {
    pub name: String,
    pub pinned: Option<String>,
    pub changed: bool,
    pub kind: Kind,
}

/// The finished block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assembled {
    pub code: Vec<u8>,
    /// The register number of each operand, in the order given.
    pub registers: Vec<u8>,
    /// The general registers the block destroys (a bit each), operands included.
    pub int_used: u32,
    /// The same for the float and vector registers.
    pub float_used: u32,
}

/// Where a mistake is: a line of the block, one of the clobbers, an operand, or the block as a whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum At {
    Block,
    Line(usize),
    Operand(usize),
    Clobber(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub at: At,
    pub message: String,
}

impl Error {
    fn new(at: At, message: impl Into<String>) -> Error {
        Error {
            at,
            message: message.into(),
        }
    }
}

pub fn assemble(
    arch: Arch,
    operands: &[Operand],
    clobbers: &[String],
    lines: &[String],
) -> Result<Assembled, Vec<Error>> {
    match arch {
        Arch::X86_64 => run(&x86::X86, operands, clobbers, lines),
        Arch::Aarch64 => run(&a64::A64, operands, clobbers, lines),
    }
}

/// A register by name.
#[derive(Clone, Copy)]
pub(crate) struct Named {
    pub num: u8,
    pub float: bool,
}

/// What the lines have produced so far.
#[derive(Default)]
pub(crate) struct Out {
    pub code: Vec<u8>,
    /// General and float registers written.
    pub int: u32,
    pub float: u32,
    /// (where the instruction or its offset is, what kind of offset, label, line).
    pub jumps: Vec<(usize, u8, String, usize)>,
}

/// What differs between processors.
pub(crate) trait Isa {
    const NAME: &'static str;
    const STACK_POINTER: u8;
    /// General registers no operand or clobber may name.
    const RESERVED: u32;
    /// The order registers are handed to operands that name none.
    const PICK: &'static [u8];
    const FLOATS: u8;
    fn register(&self, name: &str) -> Option<Named>;
    fn register_name(&self, num: u8, kind: Kind) -> String;
    /// General registers the line's instruction uses without naming them.
    fn implicit(&self, line: &str) -> u32;
    fn line(&self, out: &mut Out, line: &str, number: usize) -> Result<(), String>;
    fn patch(&self, code: &mut [u8], at: usize, kind: u8, to: usize) -> Result<(), String>;
}

pub(crate) fn number(s: &str) -> Option<i64> {
    let (neg, s) = match s.strip_prefix('-') {
        Some(r) => (true, r.trim_ascii_start()),
        None => (false, s),
    };
    // Most operands are registers: leave before anything is allocated.
    if !s.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let s = if s.contains('_') {
        Cow::Owned(s.replace('_', ""))
    } else {
        Cow::Borrowed(s)
    };
    let v = if let Some(h) = s.strip_prefix("0x") {
        u64::from_str_radix(h, 16).ok()?
    } else if let Some(b) = s.strip_prefix("0b") {
        u64::from_str_radix(b, 2).ok()?
    } else {
        s.parse::<u64>().ok()?
    };
    Some(if neg {
        (v as i64).wrapping_neg()
    } else {
        v as i64
    })
}

fn is_label(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Puts the registers of the operands in place of `#name`.
fn substitute<'a, I: Isa>(
    isa: &I,
    line: &'a str,
    operands: &[Operand],
    regs: &[u8],
) -> Result<Cow<'a, str>, String> {
    if !line.contains('#') {
        return Ok(Cow::Borrowed(line));
    }
    let mut out = String::new();
    let mut rest = line;
    while let Some(i) = rest.find('#') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let end = after
            .find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .unwrap_or(after.len());
        let name = &after[..end];
        let Some(k) = operands.iter().position(|o| o.name == name) else {
            return Err(if name.starts_with(|c: char| c.is_ascii_digit()) {
                format!("write the number without `#`: `{name}`")
            } else {
                format!("`{name}` is not an operand of this block")
            });
        };
        out.push_str(&isa.register_name(regs[k], operands[k].kind));
        rest = &after[end..];
    }
    out.push_str(rest);
    Ok(Cow::Owned(out))
}

/// Gives every operand its register: the one it names, or one that nothing else in the block speaks of.
fn assign<I: Isa>(
    isa: &I,
    operands: &[Operand],
    clobbered: (u32, u32),
    lines: &[String],
    errors: &mut Vec<Error>,
) -> Vec<u8> {
    let mut int = clobbered.0 | I::RESERVED;
    let mut float = clobbered.1;
    let mut regs = vec![u8::MAX; operands.len()];
    for (k, o) in operands.iter().enumerate() {
        let Some(name) = &o.pinned else { continue };
        let at = At::Operand(k);
        let is_float = matches!(o.kind, Kind::Float(_));
        let Some(r) = isa.register(name) else {
            let message = format!("`{name}` is not an {} register", I::NAME);
            errors.push(Error::new(at, message));
            continue;
        };
        if r.float != is_float {
            errors.push(Error::new(at, format!("`{name}` cannot hold this value")));
            continue;
        }
        if !is_float && I::RESERVED & 1 << r.num != 0 {
            errors.push(Error::new(at, format!("`{name}` is reserved")));
            continue;
        }
        // A clobbered register may still carry a value in: the block says it destroys it.
        let taken = operands[..k]
            .iter()
            .zip(&regs)
            .any(|(p, n)| *n == r.num && matches!(p.kind, Kind::Float(_)) == is_float);
        if taken {
            errors.push(Error::new(at, format!("two operands are in `{name}`")));
        }
        if is_float {
            float |= 1 << r.num;
        } else {
            int |= 1 << r.num;
        }
        regs[k] = r.num;
    }
    if operands.iter().all(|o| o.pinned.is_some()) {
        return regs;
    }
    // Registers the lines name themselves, or use without naming, are not free either.
    for line in lines {
        let words = line
            .as_bytes()
            .split(|b| !(b.is_ascii_alphanumeric() || *b == b'_' || *b == b'#'));
        for word in words {
            // Register names are short and start with a letter.
            if !(2..=5).contains(&word.len()) || !word[0].is_ascii_alphabetic() {
                continue;
            }
            match std::str::from_utf8(word).ok().and_then(|w| isa.register(w)) {
                Some(Named { num, float: false }) => int |= 1 << num,
                Some(Named { num, float: true }) => float |= 1 << num,
                None => {}
            }
        }
        int |= isa.implicit(line);
    }
    for (k, o) in operands.iter().enumerate() {
        if o.pinned.is_some() {
            continue;
        }
        let (found, taken) = match o.kind {
            Kind::Int(_) => (
                I::PICK.iter().copied().find(|r| int & 1 << r == 0),
                &mut int,
            ),
            Kind::Float(_) => ((0..I::FLOATS).find(|r| float & 1 << r == 0), &mut float),
        };
        match found {
            Some(n) => {
                *taken |= 1 << n;
                regs[k] = n;
            }
            None => errors.push(Error::new(At::Operand(k), "there is no register left")),
        }
    }
    regs
}

/// The message for an instruction that writes a register nothing allows it to.
fn unallowed<I: Isa>(
    isa: &I,
    line: &str,
    operands: &[Operand],
    regs: &[u8],
    extra: (u32, u32),
) -> String {
    let name = line.split_ascii_whitespace().next().unwrap_or("");
    let float = extra.0 == 0;
    let num = if float { extra.1 } else { extra.0 }.trailing_zeros() as u8;
    let kind = if float { Kind::Float(8) } else { Kind::Int(8) };
    let reg = isa.register_name(num, kind);
    let holds = operands
        .iter()
        .zip(regs)
        .find(|(o, r)| matches!(o.kind, Kind::Float(_)) == float && **r == num);
    match holds {
        Some((o, _)) => format!(
            "`{name}` writes `{reg}`, which holds `{}`: pass it as `{0}!`, or add `{reg}` to `clobbers`",
            o.name
        ),
        None => format!("`{name}` writes `{reg}`: add it to `clobbers`"),
    }
}

fn run<I: Isa>(
    isa: &I,
    operands: &[Operand],
    clobbers: &[String],
    lines: &[String],
) -> Result<Assembled, Vec<Error>> {
    let mut errors = Vec::new();
    let mut clobbered = (0u32, 0u32);
    for (k, c) in clobbers.iter().enumerate() {
        let at = At::Clobber(k);
        match isa.register(c) {
            Some(Named { num, float: false }) if I::RESERVED & 1 << num != 0 => {
                errors.push(Error::new(at, format!("`{c}` is reserved")));
            }
            Some(Named { num, float: false }) => clobbered.0 |= 1 << num,
            Some(Named { num, float: true }) => clobbered.1 |= 1 << num,
            None => errors.push(Error::new(
                at,
                format!("`{c}` is not an {} register", I::NAME),
            )),
        }
    }
    let regs = assign(isa, operands, clobbered, lines, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut operand_regs = (0u32, 0u32);
    // The stack pointer may move, as long as the block puts it back.
    let mut may_write = (clobbered.0 | 1 << I::STACK_POINTER, clobbered.1);
    for (o, r) in operands.iter().zip(&regs) {
        let bit = 1u32 << r;
        let float = matches!(o.kind, Kind::Float(_));
        if float {
            operand_regs.1 |= bit;
        } else {
            operand_regs.0 |= bit;
        }
        if o.changed {
            if float {
                may_write.1 |= bit;
            } else {
                may_write.0 |= bit;
            }
        }
    }

    let mut out = Out {
        code: Vec::with_capacity(lines.len() * 4),
        ..Out::default()
    };
    let mut labels: HashMap<&str, usize> = HashMap::new();
    let mut written = (0u32, 0u32);
    for (i, raw) in lines.iter().enumerate() {
        let at = At::Line(i);
        let line = raw.trim_ascii();
        if let Some(label) = line.strip_suffix(':') {
            if !is_label(label) {
                errors.push(Error::new(at, format!("`{label}` is not a label name")));
            } else if labels.insert(label, out.code.len()).is_some() {
                errors.push(Error::new(
                    at,
                    format!("the label `{label}` is there twice"),
                ));
            }
            continue;
        }
        if line.is_empty() {
            continue;
        }
        let line = match substitute(isa, line, operands, &regs) {
            Ok(l) => l,
            Err(m) => {
                errors.push(Error::new(at, m));
                continue;
            }
        };
        (out.int, out.float) = (0, 0);
        if let Err(m) = isa.line(&mut out, &line, i) {
            errors.push(Error::new(at, m));
        }
        let extra = (out.int & !may_write.0, out.float & !may_write.1);
        if extra != (0, 0) {
            let message = unallowed(isa, &line, operands, &regs, extra);
            errors.push(Error::new(at, message));
        }
        written = (written.0 | out.int, written.1 | out.float);
    }
    for (at, kind, label, line) in std::mem::take(&mut out.jumps) {
        let done = match labels.get(label.as_str()) {
            Some(to) => isa.patch(&mut out.code, at, kind, *to),
            None => Err(format!("there is no label `{label}` in this block")),
        };
        if let Err(m) = done {
            errors.push(Error::new(At::Line(line), m));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    Ok(Assembled {
        code: out.code,
        registers: regs,
        int_used: (clobbered.0 | written.0 | operand_regs.0) & !(1 << I::STACK_POINTER),
        float_used: clobbered.1 | written.1 | operand_regs.1,
    })
}
