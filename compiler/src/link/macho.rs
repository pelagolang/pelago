//! Mach-O 64-bit objects for ARM64. C names lose their leading underscore here.

use super::{Bind, Bytes, Def, How, Kind, Object, Reloc, Section, Symbol, MAX_SECTION};

pub fn read(data: &[u8]) -> Result<Object, String> {
    let b = Bytes(data);
    if b.u32(0)? != 0xFEED_FACF || b.u32(12)? != 1 {
        return Err(
            "not a Mach-O object file (LTO bitcode and universal files are not supported)"
                .to_string(),
        );
    }
    if b.u32(4)? != 0x0100_000C {
        return Err("built for another processor, not aarch64".to_string());
    }
    let ncmds = b.u32(16)?;
    let mut at = 32u64;
    let mut o = Object::default();
    // Mach-O section number (from 1) to ours, and each one's address in the object.
    let mut map: Vec<usize> = Vec::new();
    let mut addrs: Vec<u64> = Vec::new();
    let mut reloc_tables = Vec::new();
    let mut symtab = None;
    for _ in 0..ncmds {
        let (cmd, size) = (b.u32(at)?, u64::from(b.u32(at + 4)?));
        if size < 8 {
            return Err("a damaged load command".to_string());
        }
        if cmd == 2 {
            symtab = Some((b.u32(at + 8)?, b.u32(at + 12)?, b.u32(at + 16)?));
        }
        if cmd == 0x19 {
            let n = b.u32(at + 64)?;
            for k in 0..u64::from(n) {
                let h = at + 72 + 80 * k;
                let text = |r: &[u8]| {
                    let end = r.iter().position(|&c| c == 0).unwrap_or(r.len());
                    String::from_utf8_lossy(&r[..end]).into_owned()
                };
                let sect = text(b.get(h, 16)?);
                let seg = text(b.get(h + 16, 16)?);
                let addr = b.u64(h + 32)?;
                let size = b.u64(h + 40)?;
                let off = u64::from(b.u32(h + 48)?);
                let align = b.u32(h + 52)?;
                let (reloff, nreloc) = (u64::from(b.u32(h + 56)?), u64::from(b.u32(h + 60)?));
                let flags = b.u32(h + 64)?;
                addrs.push(addr);
                if seg == "__DWARF" || seg == "__LD" || sect == "__eh_frame" {
                    map.push(usize::MAX);
                    continue;
                }
                if size > MAX_SECTION || align > 16 {
                    return Err(format!(
                        "section `{sect}` has an unsupported size or alignment"
                    ));
                }
                if sect.starts_with("__objc") || seg == "__OBJC" {
                    return Err("Objective-C is not supported".to_string());
                }
                let ty = flags & 0xFF;
                let kind = match ty {
                    0x11..=0x15 => Kind::Tls,
                    0x9 | 0xA => Kind::Init,
                    0x1 | 0xC => Kind::Bss,
                    _ if flags & 0x8000_0400 != 0 => Kind::Text,
                    _ if seg == "__TEXT" => Kind::Rodata,
                    _ => Kind::Data,
                };
                let bytes = if ty == 0x1 || ty == 0xC {
                    Vec::new()
                } else {
                    b.get(off, size)?.to_vec()
                };
                map.push(o.sections.len());
                reloc_tables.push((o.sections.len(), reloff, nreloc));
                o.sections.push(Section {
                    name: sect,
                    kind,
                    align: 1 << align,
                    size,
                    bytes,
                    relocs: Vec::new(),
                    group: None,
                    with: Vec::new(),
                });
            }
        }
        at += size;
    }

    let Some((symoff, nsyms, stroff)) = symtab else {
        return Ok(o);
    };
    b.get(u64::from(symoff), u64::from(nsyms) * 16)?;
    for i in 0..u64::from(nsyms) {
        let at = u64::from(symoff) + 16 * i;
        let raw = b.cstr(u64::from(stroff) + u64::from(b.u32(at)?))?;
        let (ty, sect) = (b.u8(at + 4)?, usize::from(b.u8(at + 5)?));
        let desc = b.u16(at + 6)?;
        let value = b.u64(at + 8)?;
        let name = raw.strip_prefix('_').unwrap_or(&raw).to_string();
        let mut bind = if ty & 1 == 0 {
            Bind::Local
        } else if desc & 0xC0 != 0 {
            Bind::Weak
        } else {
            Bind::Global
        };
        let def = if ty & 0xE0 != 0 {
            // A debugger's entry.
            bind = Bind::Local;
            Def::Absolute(0)
        } else {
            match ty & 0xE {
                0 if value != 0 => Def::Common {
                    size: value,
                    align: 1 << ((desc >> 8) & 15),
                },
                0 => Def::Undefined,
                2 => Def::Absolute(value),
                0xE => match map.get(sect.wrapping_sub(1)) {
                    Some(&s) if s != usize::MAX => Def::In {
                        section: s,
                        value: value.wrapping_sub(addrs[sect - 1]),
                    },
                    _ => {
                        bind = Bind::Local;
                        Def::Absolute(0)
                    }
                },
                _ => return Err(format!("symbol `{name}` has an unsupported kind")),
            }
        };
        o.symbols.push(Symbol { name, bind, def });
    }

    // A relocation that names a section rather than a symbol gets a symbol of its own.
    let mut section_symbol = vec![usize::MAX; map.len()];
    for (s, reloff, n) in reloc_tables {
        b.get(reloff, n.saturating_mul(8))?;
        let mut pending: Option<i64> = None;
        for i in 0..n {
            let offset = u64::from(b.u32(reloff + 8 * i)?);
            let info = b.u32(reloff + 8 * i + 4)?;
            let index = (info & 0xFF_FFFF) as usize;
            let length = (info >> 25) & 3;
            let external = info & (1 << 27) != 0;
            let ty = info >> 28;
            // ADDEND: the next relocation's addend.
            if ty == 10 {
                pending = Some(i64::from(((index as u32) << 8) as i32 >> 8));
                continue;
            }
            let mut addend = pending.take().unwrap_or(0);
            let bytes = Bytes(&o.sections[s].bytes);
            let how = match (ty, length) {
                (0, 3) => {
                    addend += bytes.u64(offset)? as i64;
                    How::Abs64
                }
                (2, _) => How::Branch26,
                (3, _) => How::Page21,
                (4, _) => {
                    let w = bytes.u32(offset)?;
                    // An `add` is unscaled; a load or store scales by its size.
                    let scale = if w & 0x3B00_0000 == 0x3900_0000 {
                        let mut sc = (w >> 30) as u8;
                        if w & 0x0480_0000 == 0x0480_0000 {
                            sc += 4;
                        }
                        sc
                    } else {
                        0
                    };
                    How::Lo12 { scale }
                }
                (5, _) => How::GotPage21,
                (6, _) => How::GotLo12,
                (8 | 9, _) => {
                    return Err("uses thread-local storage, which is not supported yet".to_string())
                }
                _ => return Err(format!("relocation type {ty} is not supported")),
            };
            let symbol = if external {
                index
            } else {
                // Section relative: the field holds the address in the object.
                let k = index.wrapping_sub(1);
                let target = *map
                    .get(k)
                    .filter(|&&t| t != usize::MAX)
                    .ok_or("a relocation names no section")?;
                if how != How::Abs64 {
                    return Err(
                        "a section-relative relocation of this kind is not supported".to_string(),
                    );
                }
                addend -= addrs[k] as i64;
                if section_symbol[k] == usize::MAX {
                    section_symbol[k] = o.symbols.len();
                    o.symbols.push(Symbol {
                        name: o.sections[target].name.clone(),
                        bind: Bind::Local,
                        def: Def::In {
                            section: target,
                            value: 0,
                        },
                    });
                }
                section_symbol[k]
            };
            o.sections[s].relocs.push(Reloc {
                offset,
                symbol,
                how,
                addend,
            });
        }
    }
    Ok(o)
}
