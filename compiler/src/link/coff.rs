//! COFF objects (x86-64 and ARM64) and the short records of Windows import libraries.

use super::{
    is_noise, Bind, Bytes, Def, How, Input, Kind, Object, Reloc, Section, Symbol, MAX_SECTION,
};
use crate::native::Arch;

fn machine(arch: Arch) -> u16 {
    match arch {
        Arch::X86_64 => 0x8664,
        Arch::Aarch64 => 0xAA64,
    }
}

pub fn read(data: &[u8], arch: Arch) -> Result<Input, String> {
    let b = Bytes(data);
    let (mach, nsec) = (b.u16(0)?, b.u16(2)?);
    if mach == 0 && nsec == 0xFFFF {
        if b.u16(4)? >= 1 {
            return Err("a `/bigobj` or LTO object, which is not supported".to_string());
        }
        if b.u16(6)? != machine(arch) {
            return Err(format!("built for another processor, not {}", arch.name()));
        }
        let symbol = b.cstr(20)?;
        let dll = b.cstr(20 + symbol.len() as u64 + 1)?;
        return Ok(Input::Import { dll, symbol });
    }
    if mach != machine(arch) {
        return Err(format!(
            "not a COFF object for {} (LTO bitcode is not supported)",
            arch.name()
        ));
    }
    let symoff = u64::from(b.u32(8)?);
    let nsym = u64::from(b.u32(12)?);
    b.get(symoff, nsym * 18)?;
    let strings = symoff + nsym * 18;
    let name_at = |at: u64| -> Result<String, String> {
        if b.u32(at)? == 0 {
            b.cstr(strings + u64::from(b.u32(at + 4)?))
        } else {
            let raw = b.get(at, 8)?;
            let end = raw.iter().position(|&c| c == 0).unwrap_or(8);
            Ok(String::from_utf8_lossy(&raw[..end]).into_owned())
        }
    };

    let mut o = Object::default();
    let mut map = vec![usize::MAX; nsec as usize];
    let mut comdat = vec![false; nsec as usize];
    let mut reloc_tables = Vec::new();
    for i in 0..nsec {
        let at = 20 + u64::from(b.u16(16)?) + 40 * u64::from(i);
        let raw = b.get(at, 8)?;
        let end = raw.iter().position(|&c| c == 0).unwrap_or(8);
        let mut name = String::from_utf8_lossy(&raw[..end]).into_owned();
        if let Some(off) = name.strip_prefix('/').and_then(|n| n.parse::<u64>().ok()) {
            name = b.cstr(strings + off)?;
        }
        let size = u64::from(b.u32(at + 16)?);
        let ptr = u64::from(b.u32(at + 20)?);
        let rptr = u64::from(b.u32(at + 24)?);
        let mut nreloc = u64::from(b.u16(at + 32)?);
        let flags = b.u32(at + 36)?;
        // Removed from the image, or information only, or discardable.
        if flags & 0x0200_0A00 != 0 || is_noise(&name) {
            continue;
        }
        if size > MAX_SECTION {
            return Err(format!("section `{name}` is too large"));
        }
        let zero = flags & 0x80 != 0;
        let align = match (flags >> 20) & 15 {
            0 => 16,
            n => 1 << (n - 1),
        };
        let kind = if name.starts_with(".tls") {
            Kind::Tls
        } else if name.starts_with(".CRT$X")
            || name.starts_with(".ctors")
            || name.starts_with(".dtors")
        {
            Kind::Init
        } else if zero {
            Kind::Bss
        } else if flags & 0x2000_0020 != 0 {
            Kind::Text
        } else if flags & 0x8000_0000 != 0 {
            Kind::Data
        } else {
            Kind::Rodata
        };
        let bytes = if zero {
            Vec::new()
        } else {
            b.get(ptr, size)?.to_vec()
        };
        let mut first = 0;
        if flags & 0x0100_0000 != 0 {
            // More than 65535 relocations: the first one holds the count.
            nreloc = u64::from(b.u32(rptr)?);
            first = 1;
        }
        comdat[i as usize] = flags & 0x1000 != 0;
        map[i as usize] = o.sections.len();
        reloc_tables.push((o.sections.len(), rptr, first, nreloc));
        o.sections.push(Section {
            name,
            kind,
            align,
            size,
            bytes,
            relocs: Vec::new(),
            group: None,
            with: Vec::new(),
        });
    }

    // Symbol table index (auxiliary records included) to ours.
    let mut sym_of = vec![usize::MAX; nsym as usize];
    // For a COMDAT section: (selection, associated section number).
    let mut select = vec![(0u8, 0u16); nsec as usize];
    let mut i = 0;
    while i < nsym {
        let at = symoff + 18 * i;
        let name = name_at(at)?;
        let value = u64::from(b.u32(at + 8)?);
        let sec = b.u16(at + 12)? as i16;
        let class = b.u8(at + 16)?;
        let aux = u64::from(b.u8(at + 17)?);
        let k = sec as usize;
        let mut bind = if class == 2 {
            Bind::Global
        } else {
            Bind::Local
        };
        let mut def = match sec {
            0 if value > 0 && class == 2 => Def::Common {
                size: value,
                align: value.min(32).next_power_of_two(),
            },
            0 => Def::Undefined,
            -1 => Def::Absolute(value),
            -2 => Def::Absolute(0),
            _ => match map.get(k.wrapping_sub(1)) {
                Some(&s) if s != usize::MAX => Def::In { section: s, value },
                _ => {
                    bind = Bind::Local;
                    Def::Absolute(0)
                }
            },
        };
        if sec > 0 && k <= nsec as usize {
            if class == 3 && aux > 0 && value == 0 && comdat[k - 1] && select[k - 1].0 == 0 {
                select[k - 1] = (b.u8(at + 18 + 14)?, b.u16(at + 18 + 12)?);
            } else if class == 2
                && comdat[k - 1]
                && select[k - 1].0 != 5
                && map[k - 1] != usize::MAX
            {
                let s = &mut o.sections[map[k - 1]];
                // "No duplicates" sections stay ungrouped, so two definitions are reported.
                if s.group.is_none() && select[k - 1].0 != 1 {
                    s.group = Some(name.clone());
                }
            }
        }
        // Weak external: the auxiliary record names the symbol to use when nothing else defines it.
        if class == 105 {
            bind = Bind::Weak;
            def = Def::Undefined;
        }
        sym_of[i as usize] = o.symbols.len();
        o.symbols.push(Symbol { name, bind, def });
        i += 1 + aux;
    }
    for (k, &(sel, assoc)) in select.iter().enumerate() {
        // Associative: lives with the section it names.
        if sel == 5 && map[k] != usize::MAX {
            if let Some(&lead) = map
                .get((assoc as usize).wrapping_sub(1))
                .filter(|&&s| s != usize::MAX)
            {
                let mine = map[k];
                o.sections[mine].group = o.sections[lead].group.clone();
                o.sections[lead].with.push(mine);
            }
        }
    }

    for (s, rptr, first, n) in reloc_tables {
        b.get(rptr, n.saturating_mul(10))?;
        for i in first..n {
            let at = rptr + 10 * i;
            let offset = u64::from(b.u32(at)?);
            let symbol = *sym_of
                .get(b.u32(at + 4)? as usize)
                .filter(|&&k| k != usize::MAX)
                .ok_or("a relocation names no symbol")?;
            let ty = b.u16(at + 8)?;
            let bytes = Bytes(&o.sections[s].bytes);
            let wide = || bytes.u64(offset).map(|v| v as i64);
            let narrow = || bytes.u32(offset).map(|v| i64::from(v as i32));
            let insn = || bytes.u32(offset);
            let (how, addend) = match (arch, ty) {
                (_, 0) => continue,
                (Arch::X86_64, 1) => (How::Abs64, wide()?),
                (Arch::X86_64, 2) => (How::Abs32, narrow()?),
                (Arch::X86_64, 3) => (How::Rva32, narrow()?),
                (Arch::X86_64, 4..=9) => (How::Rel32, narrow()? - 4 - i64::from(ty - 4)),
                (Arch::Aarch64, 1) => (How::Abs32, narrow()?),
                (Arch::Aarch64, 2) => (How::Rva32, narrow()?),
                (Arch::Aarch64, 3) => (How::Branch26, i64::from(((insn()? << 6) as i32) >> 4)),
                (Arch::Aarch64, 4) => {
                    let w = insn()?;
                    let imm = ((w >> 29) & 3) | ((w >> 3) & 0x1F_FFFC);
                    (How::Page21, i64::from(((imm << 11) as i32) >> 11))
                }
                (Arch::Aarch64, 6) => (How::Lo12 { scale: 0 }, i64::from((insn()? >> 10) & 0xFFF)),
                (Arch::Aarch64, 7) => {
                    let w = insn()?;
                    let mut scale = (w >> 30) as u8;
                    // A 128-bit vector load or store.
                    if w & 0x0480_0000 == 0x0480_0000 {
                        scale += 4;
                    }
                    (How::Lo12 { scale }, i64::from((w >> 10) & 0xFFF) << scale)
                }
                (Arch::Aarch64, 14) => (How::Abs64, wide()?),
                (Arch::Aarch64, 17) => (How::Rel32, narrow()? - 4),
                (Arch::X86_64, 11 | 12) | (Arch::Aarch64, 8..=11) => {
                    return Err("uses thread-local storage, which is not supported yet".to_string())
                }
                _ => return Err(format!("relocation type {ty} is not supported")),
            };
            o.sections[s].relocs.push(Reloc {
                offset,
                symbol,
                how,
                addend,
            });
        }
    }
    Ok(Input::Object(o))
}
