//! GNU inline assembly to Pelago's `asm` blocks.
//!
//! Each operand goes through a variable of its own. On x86-64 the template is turned from AT&T order into
//! Intel order; on AArch64 only the operand references change. Anything not understood leaves the function
//! out: an instruction Pelago's assembler does not know is then rejected by the type check of the bindings,
//! so it is assembled here first.

use super::{Function, K};
use crate::asm::{Kind, Operand};
use crate::pelbind::body::E;
use crate::pelbind::body::{Asm, AsmOperand};
use crate::pelbind::emit::{Emitter, Mapped};
use crate::pelbind::target::Arch;

const PINNED: &[(char, &str)] = &[
    ('a', "rax"),
    ('b', "rbx"),
    ('c', "rcx"),
    ('d', "rdx"),
    ('S', "rsi"),
    ('D', "rdi"),
];

/// Instructions whose AT&T name has a size letter on the end.
const SUFFIXED: &[&str] = &[
    "mov", "add", "sub", "and", "or", "xor", "adc", "sbb", "cmp", "test", "inc", "dec", "neg",
    "not", "shl", "shr", "sar", "rol", "ror", "rcl", "rcr", "xchg", "xadd", "cmpxchg", "bsf",
    "bsr", "popcnt", "lzcnt", "tzcnt", "bswap", "bt", "bts", "btr", "btc", "lea", "imul", "mul",
    "div", "idiv", "in", "out", "push", "pop",
];

fn whole_register(name: &str) -> String {
    let n = name.trim_start_matches('%');
    for (full, parts) in [
        ("rax", ["eax", "ax", "al", "ah"]),
        ("rbx", ["ebx", "bx", "bl", "bh"]),
        ("rcx", ["ecx", "cx", "cl", "ch"]),
        ("rdx", ["edx", "dx", "dl", "dh"]),
        ("rsi", ["esi", "si", "sil", "sil"]),
        ("rdi", ["edi", "di", "dil", "dil"]),
    ] {
        if parts.contains(&n) {
            return full.to_string();
        }
    }
    n.to_string()
}

/// One operand as the template sees it.
struct Slot {
    name: String,
    bytes: u32,
    constant: Option<i128>,
    asm_name: Option<String>,
}

fn unreadable() -> String {
    "inline assembly that pelbind cannot translate".into()
}

/// `%0`, `%w1` or `%[name]`, as Pelago writes it.
fn reference(rest: &str, arch: Arch, slots: &[Slot]) -> Result<String, String> {
    let mut rest = rest;
    let mut wanted = None;
    if let Some(c @ ('b' | 'w' | 'k' | 'q' | 'x')) = rest.chars().next() {
        wanted = Some(match (arch, c) {
            (Arch::X86_64, 'b') => 1,
            (Arch::X86_64, 'w') => 2,
            (_, 'k') | (Arch::Aarch64, 'w') => 4,
            _ => 8,
        });
        rest = &rest[1..];
    }
    let slot = match rest.strip_prefix('[').and_then(|r| r.strip_suffix(']')) {
        Some(name) => slots.iter().find(|s| s.asm_name.as_deref() == Some(name)),
        None => rest.parse::<usize>().ok().and_then(|i| slots.get(i)),
    }
    .ok_or_else(unreadable)?;
    if let Some(v) = slot.constant {
        return Ok(v.to_string());
    }
    // `#name` is the register at the width of the operand's type, so a part of it cannot be named.
    if wanted.is_some_and(|w| w != slot.bytes.max(1)) {
        return Err("inline assembly that names part of an operand".into());
    }
    Ok(format!("#{}", slot.name))
}

fn att_operand(text: &str, slots: &[Slot]) -> Result<String, String> {
    let t = text.trim();
    if let Some(v) = t.strip_prefix('$') {
        return Ok(v.to_string());
    }
    if let Some(r) = t.strip_prefix("%%") {
        return Ok(r.to_string());
    }
    if let Some((disp, inner)) = t.strip_suffix(')').and_then(|t| t.split_once('(')) {
        let mut parts = inner.split(',').map(str::trim);
        let mut out = att_operand(parts.next().unwrap_or(""), slots)?;
        if let Some(index) = parts.next() {
            out = format!("{out}+{}", att_operand(index, slots)?);
            if let Some(scale) = parts.next() {
                out = format!("{out}*{scale}");
            }
        }
        if !disp.is_empty() {
            out = format!("{out}+{disp}");
        }
        return Ok(format!("[{out}]"));
    }
    match t.strip_prefix('%') {
        Some(r) if slots.is_empty() => Ok(r.to_string()),
        Some(r) => reference(r, Arch::X86_64, slots),
        None => Err(unreadable()),
    }
}

/// `{att|intel}` chooses by dialect: the template is read as AT&T.
fn att_only(template: &str) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some((before, after)) = rest.split_once('{') {
        let Some((choice, after)) = after.split_once('}') else {
            break;
        };
        out.push_str(before);
        out.push_str(choice.split('|').next().unwrap_or(""));
        rest = after;
    }
    out.push_str(rest);
    out
}

/// The lines of an AT&T template in Intel order.
fn intel(template: &str, slots: &[Slot]) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    let mut prefix = String::new();
    for line in template.split(['\n', ';']) {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        if matches!(word, "rep" | "repe" | "repne" | "lock") && rest.trim().is_empty() {
            prefix = format!("{word} ");
            continue;
        }
        if matches!(word, "rep" | "repe" | "repne" | "lock") {
            prefix = format!("{prefix}{word} ");
            let inner = intel(rest, slots)?;
            lines.extend(inner.into_iter().map(|l| format!("{prefix}{l}")));
            prefix.clear();
            continue;
        }
        let mut operands = Vec::new();
        let mut depth = 0;
        let mut from = 0;
        for (i, c) in rest.char_indices() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                ',' if depth == 0 => {
                    operands.push(att_operand(&rest[from..i], slots)?);
                    from = i + 1;
                }
                _ => {}
            }
        }
        if !rest.trim().is_empty() {
            operands.push(att_operand(&rest[from..], slots)?);
        }
        operands.reverse();
        let mut name = word.to_string();
        let mut size = "";
        if let Some(base) = word.get(..word.len() - 1) {
            if SUFFIXED.contains(&base) && !SUFFIXED.contains(&word) {
                name = base.to_string();
                size = match &word[word.len() - 1..] {
                    "b" => "byte ",
                    "w" => "word ",
                    "l" => "dword ",
                    "q" => "qword ",
                    _ => return Err(unreadable()),
                };
            }
        }
        // AT&T calls the 32-bit string moves "long", Intel "double word".
        for string in ["ins", "outs", "movs", "stos", "lods", "scas", "cmps"] {
            if name.strip_suffix('l') == Some(string) {
                name = format!("{string}d");
            }
        }
        for o in &mut operands {
            if o.starts_with('[') {
                *o = format!("{size}{o}");
            }
        }
        let operands = operands.join(", ");
        lines.push(format!("{prefix}{name} {operands}").trim_end().to_string());
        prefix.clear();
    }
    Ok(lines)
}

impl Emitter<'_> {
    pub(super) fn asm(&mut self, f: &mut Function, a: &Asm) -> Mapped<()> {
        let x86 = self.target.arch == Arch::X86_64;
        let arch = if x86 { "x86_64" } else { "aarch64" };
        let mut slots: Vec<Slot> = Vec::new();
        // For each variable of the block: the type, the first value, the register and whether it changes.
        let mut variables: Vec<(String, String, Option<&str>, bool)> = Vec::new();
        let mut back = Vec::new();
        let outputs = a.outputs.len();
        let operands: Vec<&AsmOperand> = a.outputs.iter().chain(&a.inputs).collect();
        for (i, o) in operands.iter().enumerate() {
            let output = i < outputs;
            let letters = o.constraint.trim_start_matches(['=', '+', '&', '%']);
            // An input tied to an output starts that variable off.
            if let Ok(tied) = letters.parse::<usize>() {
                if output || tied >= outputs {
                    return Err(unreadable());
                }
                let k = self.kind(&operands[tied].value.ty)?;
                let v = self.converted(f, &o.value, k)?;
                variables[tied].1 = v;
                slots.push(Slot {
                    name: slots[tied].name.clone(),
                    bytes: slots[tied].bytes,
                    constant: None,
                    asm_name: o.name.clone(),
                });
                continue;
            }
            let k = self.kind(&o.value.ty)?;
            let bytes = match k {
                K::Int(bits, _) if bits <= 64 => bits.div_ceil(8),
                K::Bool => 1,
                K::Ptr => 8,
                _ => return Err("inline assembly over a value that is not an integer".into()),
            };
            let pinned = if x86 {
                PINNED
                    .iter()
                    .find(|(c, _)| letters.contains(*c))
                    .map(|p| p.1)
            } else {
                None
            };
            let any = letters.contains(['r', 'q', 'g']);
            if pinned.is_none() && !any {
                let constant = match &o.value.kind {
                    E::Int(v) if letters.contains(['i', 'n', 'N']) => Some(*v),
                    _ => return Err(format!("inline assembly with the constraint `{letters}`")),
                };
                slots.push(Slot {
                    name: String::new(),
                    bytes,
                    constant,
                    asm_name: o.name.clone(),
                });
                variables.push((String::new(), String::new(), None, false));
                continue;
            }
            let name = f.temporary();
            let start = if output && !o.constraint.starts_with('+') {
                self.zero(k)?
            } else {
                self.converted(f, &o.value, k)?
            };
            if output {
                back.push((self.place(f, &o.value)?, name.clone()));
            }
            slots.push(Slot {
                name: name.clone(),
                bytes,
                constant: None,
                asm_name: o.name.clone(),
            });
            variables.push((self.type_text(k)?, start, pinned, output));
        }
        let lines = if x86 {
            // Without operand lists `%` names a register and nothing else.
            let used: &[Slot] = if operands.is_empty() { &[] } else { &slots };
            intel(&att_only(&a.template), used)?
        } else {
            let mut lines = Vec::new();
            for line in a.template.split(['\n', ';']) {
                let mut out = String::new();
                let mut parts = line.trim().split('%');
                out.push_str(parts.next().unwrap_or(""));
                for part in parts {
                    let end = part
                        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '[' || c == ']'))
                        .unwrap_or(part.len());
                    let written = &part[..end];
                    // `%w0` is the low half of a register, which Pelago picks by the operand's type.
                    out.push_str(&reference(written, self.target.arch, &slots)?);
                    out.push_str(&part[end..]);
                }
                if !out.is_empty() {
                    lines.push(out);
                }
            }
            lines
        };
        let mut head = Vec::new();
        for (slot, (ty, start, pinned, changed)) in slots.iter().zip(&variables) {
            if ty.is_empty() {
                continue;
            }
            f.line(format!("var {}: {ty} = {start}", slot.name));
            let mark = if *changed { "!" } else { "" };
            let register = pinned.map_or(String::new(), |r| format!(" in {r}"));
            head.push(format!("{}{mark}{register}", slot.name));
        }
        let mut clobbers: Vec<String> = Vec::new();
        for c in &a.clobbers {
            let c = whole_register(c);
            if !matches!(c.as_str(), "cc" | "memory") && !clobbers.contains(&c) {
                clobbers.push(c);
            }
        }
        // A line Pelago's assembler refuses would break the whole file of bindings, so it is tried first.
        let declared: Vec<Operand> = slots
            .iter()
            .zip(&variables)
            .filter(|(_, v)| !v.0.is_empty())
            .map(|(slot, v)| Operand {
                name: slot.name.clone(),
                pinned: v.2.map(String::from),
                changed: v.3,
                kind: Kind::Int(slot.bytes as u8),
            })
            .collect();
        let machine = if x86 {
            crate::asm::Arch::X86_64
        } else {
            crate::asm::Arch::Aarch64
        };
        if let Err(e) = crate::asm::assemble(machine, &declared, &clobbers, &lines) {
            let why = e.first().map_or("", |e| &e.message);
            return Err(format!(
                "inline assembly that Pelago cannot assemble: {why}"
            ));
        }
        let head = if head.is_empty() {
            String::new()
        } else {
            format!(" ({})", head.join(", "))
        };
        let clobbers = if clobbers.is_empty() {
            String::new()
        } else {
            format!(" clobbers ({})", clobbers.join(", "))
        };
        f.line("unsafe {");
        f.line(format!("    asm {arch}{head}{clobbers} {{"));
        for line in &lines {
            f.line(format!("        \"{line}\""));
        }
        f.line("    }");
        f.line("}");
        for (place, name) in back {
            self.write(&place, f, &name)?;
        }
        Ok(())
    }
}
