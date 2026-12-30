//! Writes a static library: the program as one relocatable object (ELF, COFF or Mach-O) in an `ar` archive,
//! for a C toolchain to link.
//!
//! The code is the same as a shared library's, and everything it refers to stays PC-relative, so the object
//! goes into a position independent program as it is. Only the exported functions are global. Each place the
//! code refers to in the constants or the data gets a local symbol of its own, so no format has to carry an
//! addend. A function of the system or of C that the code calls goes through a table word in the object's own
//! data, which the C linker fills with the function's address. The start code is listed where the C runtime
//! runs it before `main` (`.init_array`, `.CRT$XCU`, `__mod_init_func`).

use super::{Arch, Os};
use std::collections::BTreeMap;

/// A section of the object, in the order they are written.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Area {
    Text,
    Rodata,
    Data,
    /// The words that hold the addresses of functions from outside.
    Imports,
    /// One word: the address of the start code.
    Init,
    Bss,
}

const AREAS: [Area; 6] = [
    Area::Text,
    Area::Rodata,
    Area::Data,
    Area::Imports,
    Area::Init,
    Area::Bss,
];

/// How an instruction in the code refers to its target.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    /// x86-64: a 32-bit offset from the next instruction, with this many bytes of instruction after the field.
    Rel32 { after: usize },
    /// AArch64 `adrp`.
    Page21,
    /// AArch64 `add` of the low 12 bits.
    Lo12,
}

/// A reference from the code to another section, with its field still zero.
#[derive(Debug)]
pub struct Ref {
    pub at: usize,
    pub how: How,
    pub area: Area,
    pub offset: u64,
}

/// What a generated program is made of.
#[derive(Default)]
pub struct Program {
    pub code: Vec<u8>,
    pub refs: Vec<Ref>,
    pub rodata: Vec<u8>,
    pub data: Vec<u8>,
    /// Bytes that follow `data` and are not held here (embedded files the writer copies in).
    pub data_tail: u64,
    /// Zeroed bytes that follow the data.
    pub bss: u64,
    /// Exported functions: their C names and offsets in the code.
    pub exports: Vec<(String, u64)>,
    /// Functions from outside: the offset of the table word and the C name.
    pub imports: Vec<(u64, String)>,
    /// Offset in the code of what runs at start-up.
    pub init: u64,
}

struct Symbol {
    name: String,
    /// `None`: defined elsewhere.
    at: Option<(Area, u64)>,
    global: bool,
}

#[derive(Clone, Copy, PartialEq)]
enum Fix {
    Code(How),
    /// An 8-byte absolute address.
    Abs64,
}

struct Reloc {
    at: u64,
    symbol: usize,
    fix: Fix,
}

/// The format-independent form: the bytes of each section, the symbols (locals first, then defined globals
/// sorted by name, then undefined ones) and the relocations of each section.
struct Model {
    bytes: BTreeMap<Area, Vec<u8>>,
    /// What [`Program::data_tail`] says.
    tail: u64,
    bss: u64,
    symbols: Vec<Symbol>,
    relocs: BTreeMap<Area, Vec<Reloc>>,
}

const ALIGN: u64 = 64;

fn model(p: &Program, os: Os) -> Model {
    let prefix = if os == Os::MacOs { "_" } else { "" };
    // The zeroed part keeps its offsets from the data's start, modulo the alignment.
    let data_len = p.data.len() as u64 + p.data_tail;
    let lead = data_len % ALIGN;
    let mut symbols: Vec<Symbol> = Vec::new();
    let mut local: BTreeMap<(Area, u64), usize> = BTreeMap::new();
    let mut at = |symbols: &mut Vec<Symbol>, area: Area, offset: u64| -> usize {
        let (area, offset) = match area {
            Area::Data if offset >= data_len => (Area::Bss, offset - data_len + lead),
            a => (a, offset),
        };
        *local.entry((area, offset)).or_insert_with(|| {
            symbols.push(Symbol {
                name: format!("pl_{}", symbols.len()),
                at: Some((area, offset)),
                global: false,
            });
            symbols.len() - 1
        })
    };
    let mut text = Vec::new();
    for r in &p.refs {
        let symbol = at(&mut symbols, r.area, r.offset);
        text.push(Reloc {
            at: r.at as u64,
            symbol,
            fix: Fix::Code(r.how),
        });
    }
    let start = at(&mut symbols, Area::Text, p.init);
    let mut exports = p.exports.clone();
    exports.sort();
    for (name, offset) in exports {
        symbols.push(Symbol {
            name: format!("{prefix}{name}"),
            at: Some((Area::Text, offset)),
            global: true,
        });
    }
    let mut table = Vec::new();
    let mut size = 0;
    let mut named: BTreeMap<&str, usize> = BTreeMap::new();
    for (slot, name) in &p.imports {
        let symbol = *named.entry(name).or_insert_with(|| {
            symbols.push(Symbol {
                name: format!("{prefix}{name}"),
                at: None,
                global: true,
            });
            symbols.len() - 1
        });
        table.push(Reloc {
            at: *slot,
            symbol,
            fix: Fix::Abs64,
        });
        size = size.max(slot + 8);
    }
    let init = vec![Reloc {
        at: 0,
        symbol: start,
        fix: Fix::Abs64,
    }];
    let bytes = BTreeMap::from([
        (Area::Text, p.code.clone()),
        (Area::Rodata, p.rodata.clone()),
        (Area::Data, p.data.clone()),
        (Area::Imports, vec![0; size as usize]),
        (Area::Init, vec![0; 8]),
        (Area::Bss, Vec::new()),
    ]);
    Model {
        bytes,
        tail: p.data_tail,
        bss: if p.bss == 0 { lead } else { lead + p.bss },
        symbols,
        relocs: BTreeMap::from([
            (Area::Text, text),
            (Area::Imports, table),
            (Area::Init, init),
        ]),
    }
}

impl Model {
    fn size(&self, a: Area) -> u64 {
        match a {
            Area::Bss => self.bss,
            Area::Data => self.bytes[&a].len() as u64 + self.tail,
            a => self.bytes[&a].len() as u64,
        }
    }

    fn relocs(&self, a: Area) -> &[Reloc] {
        self.relocs.get(&a).map_or(&[], Vec::as_slice)
    }

    /// The names the archive's index lists for this object.
    fn defines(&self) -> Vec<String> {
        self.symbols
            .iter()
            .filter(|s| s.global && s.at.is_some())
            .map(|s| s.name.clone())
            .collect()
    }
}

#[derive(Default)]
struct W {
    buf: Vec<u8>,
    /// Where bytes were left out, and how many.
    hole: Option<(usize, u64)>,
}

impl W {
    fn u8(&mut self, v: u8) {
        self.buf.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.buf.extend_from_slice(b);
    }
    /// A name in a fixed field, zero filled.
    fn name(&mut self, n: &str, len: usize) {
        let mut b = n.as_bytes().to_vec();
        b.resize(len, 0);
        self.bytes(&b);
    }
    fn align(&mut self, to: usize) {
        while !self.len().is_multiple_of(to as u64) {
            self.buf.push(0);
        }
    }
    fn len(&self) -> u64 {
        self.buf.len() as u64 + self.hole.map_or(0, |h| h.1)
    }
    fn pad_to(&mut self, n: u64) {
        while self.len() < n {
            self.buf.push(0);
        }
    }
    /// Leaves room for `n` bytes that are not held here.
    fn leave_out(&mut self, n: u64) {
        if n > 0 {
            self.hole = Some((self.buf.len(), n));
        }
    }
    fn starting_with(n: usize) -> W {
        W {
            buf: vec![0; n],
            hole: None,
        }
    }
}

/// Appends `s` to a string table and gives its offset.
fn intern(table: &mut Vec<u8>, s: &str) -> u32 {
    let at = table.len() as u32;
    table.extend_from_slice(s.as_bytes());
    table.push(0);
    at
}

// ---- ELF ----------------------------------------------------------------------------------------------

fn elf_object(m: &Model, arch: Arch) -> W {
    const NAMES: [&str; 6] = [
        ".text",
        ".rodata",
        ".data",
        ".data.pelago_imports",
        ".init_array",
        ".bss",
    ];
    let mut shnames = vec![0u8];
    let mut body = W::starting_with(64);
    // Each header: name, type, flags, offset, size, link, info, align, entry size.
    let mut headers: Vec<[u64; 9]> = vec![[0; 9]];
    for (i, a) in AREAS.iter().enumerate() {
        let (ty, flags, align) = match a {
            Area::Text => (1, 2 | 4, ALIGN),
            Area::Rodata => (1, 2, ALIGN),
            Area::Data => (1, 1 | 2, ALIGN),
            Area::Imports => (1, 1 | 2, 8),
            Area::Init => (14, 1 | 2, 8),
            Area::Bss => (8, 1 | 2, ALIGN),
        };
        body.align(align as usize);
        let at = body.len();
        if *a != Area::Bss {
            body.bytes(&m.bytes[a]);
        }
        if *a == Area::Data {
            body.leave_out(m.tail);
        }
        let name = u64::from(intern(&mut shnames, NAMES[i]));
        headers.push([name, ty, flags, at, m.size(*a), 0, 0, align, 0]);
    }
    let section_of = |a: Area| AREAS.iter().position(|x| *x == a).unwrap() as u16 + 1;
    let rela: Vec<Area> = AREAS
        .into_iter()
        .filter(|a| !m.relocs(*a).is_empty())
        .collect();
    let symtab_index = AREAS.len() as u64 + rela.len() as u64 + 2;
    for a in &rela {
        body.align(8);
        let at = body.len();
        for r in m.relocs(*a) {
            let (ty, addend): (u64, i64) = match (r.fix, arch) {
                (Fix::Abs64, Arch::X86_64) => (1, 0),
                (Fix::Abs64, Arch::Aarch64) => (257, 0),
                // R_X86_64_PC32 counts from the field, the instruction from its own end.
                (Fix::Code(How::Rel32 { after }), _) => (2, -4 - after as i64),
                (Fix::Code(How::Page21), _) => (275, 0),
                (Fix::Code(How::Lo12), _) => (277, 0),
            };
            body.u64(r.at);
            body.u64((r.symbol as u64 + 1) << 32 | ty);
            body.u64(addend as u64);
        }
        let i = section_of(*a) as usize - 1;
        let name = u64::from(intern(&mut shnames, &format!(".rela{}", NAMES[i])));
        let size = body.len() - at;
        let info = u64::from(section_of(*a));
        headers.push([name, 4, 0x40, at, size, symtab_index, info, 8, 24]);
    }
    let name = u64::from(intern(&mut shnames, ".note.GNU-stack"));
    headers.push([name, 1, 0, body.len(), 0, 0, 0, 1, 0]);

    let mut strings = vec![0u8];
    body.align(8);
    let at = body.len();
    body.bytes(&[0; 24]);
    let first_global = m.symbols.iter().position(|s| s.global).unwrap_or(0) as u64 + 1;
    for s in &m.symbols {
        body.u32(intern(&mut strings, &s.name));
        let (kind, section, value) = match s.at {
            Some((a, v)) => {
                let kind = match a {
                    Area::Text if s.global => 2,
                    Area::Text => 0,
                    _ => 0,
                };
                (kind, section_of(a), v)
            }
            None => (0, 0, 0),
        };
        body.u8(u8::from(s.global) << 4 | kind);
        body.u8(0);
        body.u16(section);
        body.u64(value);
        body.u64(0);
    }
    let name = u64::from(intern(&mut shnames, ".symtab"));
    let size = body.len() - at;
    let strtab_index = symtab_index + 1;
    headers.push([name, 2, 0, at, size, strtab_index, first_global, 8, 24]);
    let name = u64::from(intern(&mut shnames, ".strtab"));
    headers.push([name, 3, 0, body.len(), strings.len() as u64, 0, 0, 1, 0]);
    body.bytes(&strings);
    let name = u64::from(intern(&mut shnames, ".shstrtab"));
    headers.push([name, 3, 0, body.len(), shnames.len() as u64, 0, 0, 1, 0]);
    body.bytes(&shnames);
    body.align(8);
    let shoff = body.len();
    for [name, ty, flags, offset, size, link, info, align, entry] in &headers {
        body.u32(*name as u32);
        body.u32(*ty as u32);
        body.u64(*flags);
        body.u64(0);
        body.u64(*offset);
        body.u64(*size);
        body.u32(*link as u32);
        body.u32(*info as u32);
        body.u64(*align);
        body.u64(*entry);
    }
    let mut h = W::default();
    h.bytes(b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0");
    h.u16(1);
    h.u16(match arch {
        Arch::X86_64 => 62,
        Arch::Aarch64 => 183,
    });
    h.u32(1);
    h.u64(0);
    h.u64(0);
    h.u64(shoff);
    h.u32(0);
    h.u16(64);
    h.u16(0);
    h.u16(0);
    h.u16(64);
    h.u16(headers.len() as u16);
    h.u16(headers.len() as u16 - 1);
    body.buf[..64].copy_from_slice(&h.buf);
    body
}

// ---- COFF ---------------------------------------------------------------------------------------------

fn coff_object(m: &Model, arch: Arch) -> W {
    const SECTIONS: [(&str, u32); 6] = [
        (".text", 0x6070_0020),
        (".rdata", 0x4070_0040),
        (".data", 0xC070_0040),
        (".data$p", 0xC040_0040),
        (".CRT$XCU", 0x4040_0040),
        (".bss", 0xC070_0080),
    ];
    let present: Vec<usize> = (0..AREAS.len()).filter(|&i| m.size(AREAS[i]) > 0).collect();
    let number = |a: Area| {
        present
            .iter()
            .position(|&i| AREAS[i] == a)
            .map_or(0, |n| n as u16 + 1)
    };
    let mut body = W::starting_with(20 + 40 * present.len());
    let mut headers = W::default();
    for &i in &present {
        let a = AREAS[i];
        let mut bytes = m.bytes[&a].clone();
        let mut relocs = W::default();
        let n = m.relocs(a).len();
        // More relocations than the header's field holds: the first record carries the count.
        let overflow = n >= 0xFFFF;
        if overflow {
            relocs.u32(n as u32 + 1);
            relocs.u32(0);
            relocs.u16(0);
        }
        for r in m.relocs(a) {
            let ty: u16 = match (r.fix, arch) {
                (Fix::Abs64, Arch::X86_64) => 1,
                (Fix::Abs64, Arch::Aarch64) => 14,
                (Fix::Code(How::Rel32 { after }), _) => 4 + after as u16,
                (Fix::Code(How::Page21), _) => 4,
                (Fix::Code(How::Lo12), _) => 6,
            };
            // The addend is what the field holds; the code's fields are already zero.
            if r.fix == Fix::Abs64 {
                bytes[r.at as usize..r.at as usize + 8].fill(0);
            }
            relocs.u32(r.at as u32);
            relocs.u32(r.symbol as u32);
            relocs.u16(ty);
        }
        let raw = if a == Area::Bss {
            0
        } else {
            body.align(4);
            let at = body.len() as u32;
            body.bytes(&bytes);
            if a == Area::Data {
                body.leave_out(m.tail);
            }
            at
        };
        let reloc_at = if n == 0 { 0 } else { body.len() as u32 };
        body.bytes(&relocs.buf);
        let (name, flags) = SECTIONS[i];
        headers.name(name, 8);
        headers.u32(0);
        headers.u32(0);
        headers.u32(m.size(a) as u32);
        headers.u32(raw);
        headers.u32(reloc_at);
        headers.u32(0);
        headers.u16(if overflow { 0xFFFF } else { n as u16 });
        headers.u16(0);
        headers.u32(flags | if overflow { 0x0100_0000 } else { 0 });
    }
    let symbols_at = body.len() as u32;
    // The string table's first four bytes are its size.
    let mut strings = vec![0u8; 4];
    for s in &m.symbols {
        if s.name.len() <= 8 {
            body.name(&s.name, 8);
        } else {
            body.u32(0);
            body.u32(intern(&mut strings, &s.name));
        }
        let (section, value) = s.at.map_or((0, 0), |(a, v)| (number(a), v));
        body.u32(value as u32);
        body.u16(section);
        let function = s.global && matches!(s.at, Some((Area::Text, _)));
        body.u16(if function { 0x20 } else { 0 });
        body.u8(if s.global { 2 } else { 3 });
        body.u8(0);
    }
    let size = strings.len() as u32;
    strings[..4].copy_from_slice(&size.to_le_bytes());
    body.bytes(&strings);
    let mut h = W::default();
    h.u16(match arch {
        Arch::X86_64 => 0x8664,
        Arch::Aarch64 => 0xAA64,
    });
    h.u16(present.len() as u16);
    h.u32(0);
    h.u32(symbols_at);
    h.u32(m.symbols.len() as u32);
    h.u16(0);
    h.u16(0);
    h.bytes(&headers.buf);
    body.buf[..h.buf.len()].copy_from_slice(&h.buf);
    body
}

// ---- Mach-O (AArch64) ---------------------------------------------------------------------------------

fn macho_object(m: &Model) -> W {
    const SECTIONS: [(&str, &str, u32, u32); 6] = [
        ("__text", "__TEXT", 6, 0x8000_0400),
        ("__const", "__TEXT", 6, 0),
        ("__data", "__DATA", 6, 0),
        ("__pelago_imp", "__DATA", 3, 0),
        ("__mod_init_func", "__DATA", 3, 9),
        ("__bss", "__DATA", 6, 1),
    ];
    let segment = 72 + 80 * AREAS.len() as u32;
    let commands = segment + 24 + 24 + 80;
    let header = 32 + u64::from(commands);
    // Addresses, from zero; the zeroed section is last, so it takes no room in the file.
    let mut addr = [0u64; 6];
    let mut next = 0u64;
    for (i, a) in AREAS.iter().enumerate() {
        next = next.next_multiple_of(1 << SECTIONS[i].2);
        addr[i] = next;
        next += m.size(*a);
    }
    let start = header.next_multiple_of(ALIGN);
    let file_size = addr[5];
    let index = |a: Area| AREAS.iter().position(|x| *x == a).unwrap();
    let mut data = W::starting_with(start as usize);
    for a in AREAS.into_iter().filter(|a| *a != Area::Bss) {
        data.pad_to(start + addr[index(a)]);
        data.bytes(&m.bytes[&a]);
        if a == Area::Data {
            data.leave_out(m.tail);
        }
    }
    data.pad_to(start + file_size);
    data.align(8);
    let mut relocs = [(0u64, 0usize); 6];
    for (i, a) in AREAS.iter().enumerate() {
        let list = m.relocs(*a);
        if list.is_empty() {
            continue;
        }
        relocs[i] = (data.len(), list.len());
        for r in list {
            // type, pc relative, length (log2 of the bytes)
            let (ty, pcrel, length) = match r.fix {
                Fix::Abs64 => (0, 0, 3),
                Fix::Code(How::Page21) => (3, 1, 2),
                Fix::Code(_) => (4, 0, 2),
            };
            data.u32(r.at as u32);
            data.u32(r.symbol as u32 | pcrel << 24 | length << 25 | 1 << 27 | ty << 28);
        }
    }
    data.align(8);
    let symbols_at = data.len();
    let mut strings = vec![0u8];
    for s in &m.symbols {
        data.u32(intern(&mut strings, &s.name));
        let (kind, section, value) = match s.at {
            Some((a, v)) => {
                let i = index(a);
                (0x0E | u8::from(s.global), i as u8 + 1, addr[i] + v)
            }
            None => (0x01, 0, 0),
        };
        data.u8(kind);
        data.u8(section);
        data.u16(0);
        data.u64(value);
    }
    let strings_at = data.len();
    while !strings.len().is_multiple_of(8) {
        strings.push(0);
    }
    data.bytes(&strings);

    let locals = m.symbols.iter().filter(|s| !s.global).count() as u32;
    let defined = m.defines().len() as u32;
    let undefined = m.symbols.len() as u32 - locals - defined;
    let mut h = W::default();
    for v in [0xFEED_FACF, 0x0100_000C, 0, 1, 4, commands, 0, 0] {
        h.u32(v);
    }
    h.u32(0x19);
    h.u32(segment);
    h.name("", 16);
    h.u64(0);
    h.u64(next);
    h.u64(start);
    h.u64(file_size);
    h.u32(7);
    h.u32(7);
    h.u32(AREAS.len() as u32);
    h.u32(0);
    for (i, a) in AREAS.iter().enumerate() {
        let (sect, seg, align, flags) = SECTIONS[i];
        h.name(sect, 16);
        h.name(seg, 16);
        h.u64(addr[i]);
        h.u64(m.size(*a));
        h.u32(if *a == Area::Bss {
            0
        } else {
            (start + addr[i]) as u32
        });
        h.u32(align);
        h.u32(relocs[i].0 as u32);
        h.u32(relocs[i].1 as u32);
        h.u32(flags);
        h.u32(0);
        h.u32(0);
        h.u32(0);
    }
    // LC_BUILD_VERSION: macOS 11.0 and later.
    for v in [0x32, 24, 1, 0x000B_0000, 0x000B_0000, 0] {
        h.u32(v);
    }
    // LC_SYMTAB
    for v in [
        2,
        24,
        symbols_at as u32,
        m.symbols.len() as u32,
        strings_at as u32,
        strings.len() as u32,
    ] {
        h.u32(v);
    }
    // LC_DYSYMTAB
    h.u32(0x0B);
    h.u32(80);
    for v in [0, locals, locals, defined, locals + defined, undefined] {
        h.u32(v);
    }
    for _ in 0..12 {
        h.u32(0);
    }
    data.buf[..h.buf.len()].copy_from_slice(&h.buf);
    data
}

// ---- The archive --------------------------------------------------------------------------------------

/// One member of the archive and the global names it defines.
pub struct Member {
    pub name: String,
    pub bytes: Vec<u8>,
    /// Where in `bytes` something is left out, and how much.
    pub hole: Option<(usize, u64)>,
    pub defines: Vec<String>,
}

/// The object of a generated program, as an archive member.
pub fn object(p: &Program, os: Os, arch: Arch) -> Member {
    let m = model(p, os);
    let (name, out) = match os {
        Os::Linux => ("pelago.o", elf_object(&m, arch)),
        Os::Windows => ("pelago.obj", coff_object(&m, arch)),
        Os::MacOs => ("pelago.o", macho_object(&m)),
    };
    Member {
        name: name.to_string(),
        bytes: out.buf,
        hole: out.hole,
        defines: m.defines(),
    }
}

impl Member {
    /// Its size in the archive, with what is left out of it.
    fn len(&self) -> usize {
        self.bytes.len() + self.hole.map_or(0, |h| h.1 as usize)
    }
}

fn header(out: &mut Vec<u8>, name: &str, size: usize) {
    let h = format!("{name:<16}{:<12}{:<6}{:<6}{:<8}{size:<10}`\n", 0, 0, 0, 644);
    out.extend_from_slice(h.as_bytes());
}

/// Appends a member whose header name field is `name`.
fn push(out: &mut Vec<u8>, name: &str, body: &[u8]) {
    header(out, name, body.len());
    out.extend_from_slice(body);
    if body.len() % 2 == 1 {
        out.push(b'\n');
    }
}

fn padded(n: usize) -> usize {
    60 + n + n % 2
}

/// The `ar` archive of the members with the symbol index the system's linker asks for.
/// Also gives the place in the archive where a member left something out.
pub fn archive(os: Os, members: &[Member]) -> (Vec<u8>, Option<usize>) {
    match os {
        Os::MacOs => bsd_archive(members),
        Os::Linux | Os::Windows => sysv_archive(members, os == Os::Windows),
    }
}

/// GNU's form, and Windows's, which has a second, sorted index.
fn sysv_archive(members: &[Member], windows: bool) -> (Vec<u8>, Option<usize>) {
    // Names of more than 15 bytes go in a table of their own.
    let mut long = Vec::new();
    let names: Vec<String> = members
        .iter()
        .map(|m| {
            if m.name.len() < 16 {
                format!("{}/", m.name)
            } else {
                let at = long.len();
                long.extend_from_slice(m.name.as_bytes());
                long.extend_from_slice(if windows { b"\0" } else { b"/\n" });
                format!("/{at}")
            }
        })
        .collect();
    let symbols: Vec<(&str, usize)> = members
        .iter()
        .enumerate()
        .flat_map(|(i, m)| m.defines.iter().map(move |s| (s.as_str(), i)))
        .collect();
    let strings: usize = symbols.iter().map(|(s, _)| s.len() + 1).sum();
    let first = 4 + 4 * symbols.len() + strings;
    let second = 8 + 4 * members.len() + 2 * symbols.len() + strings;
    let mut at = 8 + padded(first);
    if windows {
        at += padded(second);
    }
    if !long.is_empty() {
        at += padded(long.len());
    }
    let offsets: Vec<u32> = members
        .iter()
        .map(|m| {
            let here = at as u32;
            at += padded(m.len());
            here
        })
        .collect();
    let mut out = b"!<arch>\n".to_vec();
    let mut index = (symbols.len() as u32).to_be_bytes().to_vec();
    for (_, i) in &symbols {
        index.extend_from_slice(&offsets[*i].to_be_bytes());
    }
    for (s, _) in &symbols {
        index.extend_from_slice(s.as_bytes());
        index.push(0);
    }
    push(&mut out, "/", &index);
    if windows {
        let mut sorted = symbols.clone();
        sorted.sort_unstable();
        let mut index = (members.len() as u32).to_le_bytes().to_vec();
        for o in &offsets {
            index.extend_from_slice(&o.to_le_bytes());
        }
        index.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
        for (_, i) in &sorted {
            index.extend_from_slice(&(*i as u16 + 1).to_le_bytes());
        }
        for (s, _) in &sorted {
            index.extend_from_slice(s.as_bytes());
            index.push(0);
        }
        push(&mut out, "/", &index);
    }
    if !long.is_empty() {
        push(&mut out, "//", &long);
    }
    let (mut hole, mut skipped) = (None, 0);
    for ((m, name), offset) in members.iter().zip(&names).zip(&offsets) {
        debug_assert_eq!((out.len() as u64 + skipped) as u32, *offset);
        header(&mut out, name, m.len());
        if let Some((at, len)) = m.hole {
            hole = Some(out.len() + at);
            skipped += len;
        }
        out.extend_from_slice(&m.bytes);
        if m.len() % 2 == 1 {
            out.push(b'\n');
        }
    }
    (out, hole)
}

/// macOS's form: names after the header, members on 8-byte boundaries, a `__.SYMDEF` index.
fn bsd_archive(members: &[Member]) -> (Vec<u8>, Option<usize>) {
    // The name's room, so that the body after the 60-byte header starts on a boundary of 8.
    let room = |name: &str| (name.len() + 4).next_multiple_of(8) - 4;
    let size = |name: &str, body: usize| 60 + room(name) + body.next_multiple_of(8);
    let mut symbols: Vec<(&str, usize)> = members
        .iter()
        .enumerate()
        .flat_map(|(i, m)| m.defines.iter().map(move |s| (s.as_str(), i)))
        .collect();
    symbols.sort_unstable();
    let strings: usize = symbols.iter().map(|(s, _)| s.len() + 1).sum();
    let strings = strings.next_multiple_of(8);
    let index_name = "__.SYMDEF";
    let index_len = 8 + 8 * symbols.len() + strings;
    let mut at = 8 + size(index_name, index_len);
    let offsets: Vec<u32> = members
        .iter()
        .map(|m| {
            let here = at as u32;
            at += size(&m.name, m.len());
            here
        })
        .collect();
    let mut table = Vec::new();
    let mut index = (8 * symbols.len() as u32).to_le_bytes().to_vec();
    for (s, i) in &symbols {
        index.extend_from_slice(&intern(&mut table, s).to_le_bytes());
        index.extend_from_slice(&offsets[*i].to_le_bytes());
    }
    table.resize(strings, 0);
    index.extend_from_slice(&(strings as u32).to_le_bytes());
    index.extend_from_slice(&table);
    let mut out = b"!<arch>\n".to_vec();
    let mut add = |name: &str, body: &[u8], len: usize| {
        let n = room(name);
        header(&mut out, &format!("#1/{n}"), n + len.next_multiple_of(8));
        let mut full = name.as_bytes().to_vec();
        full.resize(n, 0);
        out.extend_from_slice(&full);
        let start = out.len();
        out.extend_from_slice(body);
        out.resize(out.len() + len.next_multiple_of(8) - len, 0);
        start
    };
    add(index_name, &index, index.len());
    let mut hole = None;
    for m in members {
        let start = add(&m.name, &m.bytes, m.len());
        if let Some((at, _)) = m.hole {
            hole = Some(start + at);
        }
    }
    (out, hole)
}
