//! ELF64 relocatable objects, x86-64 and AArch64.

use super::{is_noise, Bind, Bytes, Def, How, Kind, Object, Reloc, Section, Symbol, MAX_SECTION};
use crate::native::Arch;

struct Header {
    name: u32,
    ty: u32,
    flags: u64,
    offset: u64,
    size: u64,
    link: u32,
    info: u32,
    align: u64,
}

pub fn read(data: &[u8], arch: Arch) -> Result<Object, String> {
    let b = Bytes(data);
    if b.get(0, 4)? != b"\x7fELF" {
        return Err("not an ELF object file".to_string());
    }
    if b.u8(4)? != 2 || b.u8(5)? != 1 || b.u16(16)? != 1 {
        return Err("not a 64-bit little-endian relocatable object".to_string());
    }
    let machine = match arch {
        Arch::X86_64 => 62,
        Arch::Aarch64 => 183,
    };
    if b.u16(18)? != machine {
        return Err(format!("built for another processor, not {}", arch.name()));
    }
    let shoff = b.u64(40)?;
    let mut shnum = u64::from(b.u16(60)?);
    let mut shstrndx = u64::from(b.u16(62)?);
    if shnum == 0 && shoff != 0 {
        shnum = b.u64(shoff + 32)?;
    }
    if shstrndx == 0xFFFF {
        shstrndx = u64::from(b.u32(shoff + 40)?);
    }
    if shnum > 1 << 20 {
        return Err("too many sections".to_string());
    }
    b.get(shoff, shnum * 64)?;
    let mut hs = Vec::new();
    for i in 0..shnum {
        let at = shoff + 64 * i;
        hs.push(Header {
            name: b.u32(at)?,
            ty: b.u32(at + 4)?,
            flags: b.u64(at + 8)?,
            offset: b.u64(at + 24)?,
            size: b.u64(at + 32)?,
            link: b.u32(at + 40)?,
            info: b.u32(at + 44)?,
            align: b.u64(at + 48)?,
        });
    }
    let str_at = |table: u64, off: u32| -> Result<String, String> {
        let t = hs.get(table as usize).ok_or("a damaged string table")?;
        b.cstr(t.offset.saturating_add(u64::from(off)))
    };

    let mut o = Object::default();
    // ELF section index to ours.
    let mut map = vec![usize::MAX; hs.len()];
    for (i, h) in hs.iter().enumerate() {
        let name = str_at(shstrndx, h.name)?;
        const ALLOC: u64 = 2;
        if h.flags & ALLOC == 0 || is_noise(&name) {
            continue;
        }
        if h.size > MAX_SECTION || h.align > 1 << 16 || (h.align != 0 && !h.align.is_power_of_two())
        {
            return Err(format!(
                "section `{name}` has an unsupported size or alignment"
            ));
        }
        let kind = if h.flags & 0x400 != 0 {
            Kind::Tls
        } else if matches!(h.ty, 14..=16)
            || [".ctors", ".dtors", ".init", ".fini"]
                .iter()
                .any(|p| name.starts_with(p))
        {
            Kind::Init
        } else if h.ty == 8 {
            Kind::Bss
        } else if h.flags & 4 != 0 {
            Kind::Text
        } else if h.flags & 1 != 0 {
            Kind::Data
        } else {
            Kind::Rodata
        };
        let bytes = if h.ty == 8 {
            Vec::new()
        } else {
            b.get(h.offset, h.size)?.to_vec()
        };
        map[i] = o.sections.len();
        o.sections.push(Section {
            name,
            kind,
            align: h.align.max(1),
            size: h.size,
            bytes,
            relocs: Vec::new(),
            group: None,
            with: Vec::new(),
        });
    }

    let Some(symtab) = hs.iter().position(|h| h.ty == 2) else {
        return Ok(o);
    };
    let st = &hs[symtab];
    b.get(st.offset, st.size)?;
    for i in 0..st.size / 24 {
        let at = st.offset + 24 * i;
        let info = b.u8(at + 4)?;
        let shndx = b.u16(at + 6)?;
        let value = b.u64(at + 8)?;
        let size = b.u64(at + 16)?;
        let mut name = str_at(u64::from(st.link), b.u32(at)?)?;
        if info & 15 == 10 {
            return Err(format!(
                "`{name}` is an indirect function (ifunc), which is not supported"
            ));
        }
        let mut bind = match info >> 4 {
            0 => Bind::Local,
            2 => Bind::Weak,
            _ => Bind::Global,
        };
        let def = match shndx {
            0 => Def::Undefined,
            0xFFF1 => Def::Absolute(value),
            0xFFF2 => Def::Common {
                size,
                align: value.clamp(1, 1 << 16).next_power_of_two(),
            },
            n if n >= 0xFF00 => return Err("too many sections".to_string()),
            n => match map.get(n as usize) {
                Some(&s) if s != usize::MAX => Def::In { section: s, value },
                // A symbol of a section that is not loaded (debug information).
                _ => {
                    bind = Bind::Local;
                    name.clear();
                    Def::Absolute(0)
                }
            },
        };
        o.symbols.push(Symbol { name, bind, def });
    }

    for h in &hs {
        // SHT_GROUP: a flag word, then the member sections.
        if h.ty == 17 && h.size >= 4 {
            b.get(h.offset, h.size)?;
            if b.u32(h.offset)? & 1 == 0 {
                continue;
            }
            let sig = o
                .symbols
                .get(h.info as usize)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            let mut members = Vec::new();
            for k in 1..h.size / 4 {
                let n = b.u32(h.offset + 4 * k)? as usize;
                if let Some(&s) = map.get(n).filter(|&&s| s != usize::MAX) {
                    members.push(s);
                }
            }
            for &s in &members {
                o.sections[s].group = Some(sig.clone());
                o.sections[s].with = members.clone();
            }
        }
        if h.ty == 9 || h.ty == 4 {
            let Some(&target) = map.get(h.info as usize).filter(|&&s| s != usize::MAX) else {
                continue;
            };
            if h.ty == 9 {
                return Err("relocations without addends are not supported".to_string());
            }
            b.get(h.offset, h.size)?;
            for i in 0..h.size / 24 {
                let at = h.offset + 24 * i;
                let offset = b.u64(at)?;
                let info = b.u64(at + 8)?;
                let addend = b.u64(at + 16)? as i64;
                let ty = info as u32;
                if ty == 0 {
                    continue;
                }
                let how = match arch {
                    Arch::X86_64 => match ty {
                        1 => How::Abs64,
                        2 | 4 => How::Rel32,
                        9 | 41 | 42 => How::GotRel32,
                        10 => How::Abs32,
                        11 => How::Abs32S,
                        24 => How::Rel64,
                        19..=23 => return Err(tls()),
                        _ => return Err(unsupported(ty)),
                    },
                    Arch::Aarch64 => match ty {
                        257 => How::Abs64,
                        258 => How::Abs32,
                        260 => How::Rel64,
                        261 => How::Rel32,
                        275 => How::Page21,
                        277 => How::Lo12 { scale: 0 },
                        278 => How::Lo12 { scale: 0 },
                        282 | 283 => How::Branch26,
                        284 => How::Lo12 { scale: 1 },
                        285 => How::Lo12 { scale: 2 },
                        286 => How::Lo12 { scale: 3 },
                        299 => How::Lo12 { scale: 4 },
                        311 => How::GotPage21,
                        312 => How::GotLo12,
                        512..=573 => return Err(tls()),
                        _ => return Err(unsupported(ty)),
                    },
                };
                o.sections[target].relocs.push(Reloc {
                    offset,
                    symbol: (info >> 32) as usize,
                    how,
                    addend,
                });
            }
        }
    }
    Ok(o)
}

fn tls() -> String {
    "uses thread-local storage, which is not supported yet".to_string()
}

fn unsupported(ty: u32) -> String {
    format!("relocation type {ty} is not supported")
}
