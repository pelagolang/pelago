//! Writes a Windows executable (PE32+, console subsystem) for x86-64 or ARM64 that imports a few
//! functions from `kernel32.dll` and `SystemFunction036` (`RtlGenRandom`) from `advapi32.dll`.
//!
//! Layout (file alignment 0x200, section alignment 0x1000, preferred image base 0x1_4000_0000). The image asks
//! to be loaded at a random address (`DYNAMIC_BASE`, `HIGH_ENTROPY_VA`), with relocations for the addresses
//! linked C data holds; only a linked object with an address that cannot be adjusted keeps it in place:
//!
//! ```text
//! headers   DOS header, PE signature, COFF header, optional header, section table
//! .text     code, entry point at its start
//! .rdata    constants
//! .data     initialised data, then zeroed space
//! .idata    import directory, name tables, and the import address table the code calls through
//! ```

use super::elf::Blob;
use super::rt::IMPORTS;
use super::x86::{Asm, SectAddrs};

pub const IMAGE_BASE: u64 = 0x1_4000_0000;
const SECT_ALIGN: u64 = 0x1000;
const FILE_ALIGN: u64 = 0x200;
const HEADERS: u64 = 0x200;

/// The imports from `kernel32.dll` come first; the last one, `RtlGenRandom`, is from `advapi32.dll`.
const KERNEL: usize = IMPORTS.len() - 1;

/// Offset of the first descriptor's lookup table inside `.idata`: three import descriptors (two real,
/// one null), then the two lookup tables, then the two address tables.
const DESCRIPTORS: u32 = 60;

/// Offset of the first import address table slot: after both lookup tables.
const fn iat_base() -> u32 {
    DESCRIPTORS + 8 * (KERNEL as u32 + 1) + 8 * 2
}

/// Offset of the n-th import's address slot in `.idata`; the code calls through it.
pub const fn iat_slot(n: usize) -> u32 {
    if n < KERNEL {
        iat_base() + 8 * n as u32
    } else {
        iat_base() + 8 * (KERNEL as u32 + 1) + 8 * (n - KERNEL) as u32
    }
}

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

struct W(Vec<u8>, usize);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn len(&self) -> usize {
        self.0.len() + self.1
    }

    /// Writes a blob of data, noting where its tail goes.
    fn blob(&mut self, b: &Blob) {
        self.0.extend_from_slice(&b.bytes);
        if b.tail > 0 {
            b.hole
                .store(self.0.len(), std::sync::atomic::Ordering::Relaxed);
            self.1 += b.tail as usize;
        }
    }

    fn pad_to(&mut self, n: usize) {
        while self.len() < n {
            self.0.push(0);
        }
    }
}

/// The `.idata` section placed at relative address `rva`, with the program's own imports after the runtime's
/// (`list`: library file and symbol); gives the bytes and where the import directory is (offset, size).
fn idata(rva: u32, list: &[(String, String)]) -> (Vec<u8>, u32, u32) {
    let lookup_k = DESCRIPTORS;
    let lookup_a = lookup_k + 8 * (KERNEL as u32 + 1);
    let iat_k = iat_slot(0);
    let iat_a = iat_slot(KERNEL);
    let names_at = iat_a + 8 * 2;
    // Names: one hint/name record per function, then the library names.
    let mut names: Vec<u8> = Vec::new();
    let mut name_rvas: Vec<u32> = Vec::new();
    for n in IMPORTS {
        if names.len() % 2 == 1 {
            names.push(0);
        }
        name_rvas.push(rva + names_at + names.len() as u32);
        names.extend_from_slice(&[0, 0]); // hint
        names.extend_from_slice(n.as_bytes());
        names.push(0);
    }
    let kernel_rva = rva + names_at + names.len() as u32;
    names.extend_from_slice(b"KERNEL32.dll\0");
    let advapi_rva = rva + names_at + names.len() as u32;
    names.extend_from_slice(b"ADVAPI32.dll\0");

    let mut w = W(Vec::new(), 0);
    // Import descriptor: lookup table, time stamp, forwarder chain, library name, address table.
    for (lookup, dll, iat) in [(lookup_k, kernel_rva, iat_k), (lookup_a, advapi_rva, iat_a)] {
        w.u32(rva + lookup);
        w.u32(0);
        w.u32(0);
        w.u32(dll);
        w.u32(rva + iat);
    }
    w.0.extend_from_slice(&[0; 20]); // the null descriptor
    debug_assert_eq!(w.0.len() as u32, DESCRIPTORS);
    // Lookup tables, then address tables, which start out the same: the loader overwrites the second.
    for _ in 0..2 {
        for part in [&name_rvas[..KERNEL], &name_rvas[KERNEL..]] {
            for r in part {
                w.u64(*r as u64);
            }
            w.u64(0);
        }
    }
    w.0.extend_from_slice(&names);
    if list.is_empty() {
        return (w.0, 0, DESCRIPTORS);
    }
    // The program's own libraries: for each, the address words and the lookup words (one run each, ended
    // by a zero), then the names, then a complete import directory (the first one is left unused).
    let (_, groups) = foreign_groups(list);
    while !w.0.len().is_multiple_of(8) {
        w.0.push(0);
    }
    let tables_at = w.0.len() as u32;
    let tables_len: u32 = groups
        .iter()
        .map(|g| 16 * (g.members.len() as u32 + 1))
        .sum();
    let mut extra: Vec<u8> = Vec::new();
    let names_base = rva + tables_at + tables_len;
    let mut hint_rvas: Vec<u32> = vec![0; list.len()];
    for g in &groups {
        for &i in &g.members {
            if extra.len() % 2 == 1 {
                extra.push(0);
            }
            hint_rvas[i] = names_base + extra.len() as u32;
            extra.extend_from_slice(&[0, 0]);
            extra.extend_from_slice(list[i].1.as_bytes());
            extra.push(0);
        }
    }
    let mut dll_rvas = Vec::new();
    for g in &groups {
        dll_rvas.push(names_base + extra.len() as u32);
        extra.extend_from_slice(g.dll.as_bytes());
        extra.push(0);
    }
    let mut t = W(Vec::new(), 0);
    let mut at = tables_at;
    let mut descs: Vec<(u32, u32, u32)> = Vec::new(); // lookup, name, address
    for (g, &dll) in groups.iter().zip(&dll_rvas) {
        let run = 8 * (g.members.len() as u32 + 1);
        for _ in 0..2 {
            for &i in &g.members {
                t.u64(hint_rvas[i] as u64);
            }
            t.u64(0);
        }
        descs.push((rva + at + run, dll, rva + at));
        at += 2 * run;
    }
    w.0.extend_from_slice(&t.0);
    w.0.extend_from_slice(&extra);
    while !w.0.len().is_multiple_of(4) {
        w.0.push(0);
    }
    let dir_at = w.0.len() as u32;
    let mut d = W(Vec::new(), 0);
    for (lookup, dll, iat) in [
        (rva + lookup_k, kernel_rva, rva + iat_k),
        (rva + lookup_a, advapi_rva, rva + iat_a),
    ]
    .into_iter()
    .chain(descs)
    {
        d.u32(lookup);
        d.u32(0);
        d.u32(0);
        d.u32(dll);
        d.u32(iat);
    }
    d.0.extend_from_slice(&[0; 20]);
    let dir_len = d.0.len() as u32;
    w.0.extend_from_slice(&d.0);
    (w.0, dir_at, dir_len)
}

/// Builds the x86-64 executable.
pub fn write(
    asm: &Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
) -> Result<Vec<u8>, String> {
    write_with(
        MACHINE_X86_64,
        asm.code.len(),
        |a| asm.finish(a),
        rodata,
        data,
        bss,
        imports,
        None,
        &asm.rebases,
        asm.fixed,
    )
}

/// What a DLL tells whoever loads it: its own name, and each function by name with its offset in the
/// code. The entry point is the start of the code, called as `DllMain`.
pub struct Dll {
    pub name: String,
    pub exports: Vec<(String, u64)>,
}

/// Builds an x86-64 DLL.
pub fn write_dll(
    asm: &Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
    dll: &Dll,
) -> Result<Vec<u8>, String> {
    write_with(
        MACHINE_X86_64,
        asm.code.len(),
        |a| asm.finish(a),
        rodata,
        data,
        bss,
        imports,
        Some(dll),
        &asm.rebases,
        false,
    )
}

/// The same for ARM64 code.
pub fn write_a64_dll(
    asm: &super::a64::Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
    dll: &Dll,
) -> Result<Vec<u8>, String> {
    write_with(
        MACHINE_ARM64,
        asm.code.len(),
        |a| asm.finish(a),
        rodata,
        data,
        bss,
        imports,
        Some(dll),
        &asm.rebases,
        false,
    )
}

/// The export table, placed at `rva`: the directory, the functions' addresses, the names' addresses and
/// ordinals (sorted by name, as the loader searches them), then the strings.
fn edata(rva: u32, text_rva: u32, dll: &Dll) -> Vec<u8> {
    let mut list: Vec<&(String, u64)> = dll.exports.iter().collect();
    list.sort_by(|a, b| a.0.cmp(&b.0));
    let n = list.len() as u32;
    let functions = 40;
    let names = functions + 4 * n;
    let ordinals = names + 4 * n;
    let strings_at = ordinals + 2 * n;
    let mut strings = Vec::new();
    let mut name_rvas = Vec::new();
    for text in std::iter::once(&dll.name).chain(list.iter().map(|e| &e.0)) {
        name_rvas.push(rva + strings_at + strings.len() as u32);
        strings.extend_from_slice(text.as_bytes());
        strings.push(0);
    }
    let mut w = W(Vec::new(), 0);
    for word in [
        0,
        0,
        0,
        name_rvas[0],
        1,
        n,
        n,
        rva + functions,
        rva + names,
        rva + ordinals,
    ] {
        w.u32(word);
    }
    for (_, offset) in &list {
        w.u32(text_rva + *offset as u32);
    }
    for r in &name_rvas[1..] {
        w.u32(*r);
    }
    for k in 0..n {
        w.u16(k as u16);
    }
    w.0.extend_from_slice(&strings);
    w.0
}

/// The same for ARM64 code.
pub fn write_a64(
    asm: &super::a64::Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
) -> Result<Vec<u8>, String> {
    write_with(
        MACHINE_ARM64,
        asm.code.len(),
        |a| asm.finish(a),
        rodata,
        data,
        bss,
        imports,
        None,
        &asm.rebases,
        false,
    )
}

const MACHINE_X86_64: u16 = 0x8664;
const MACHINE_ARM64: u16 = 0xAA64;

/// `finish` turns the code into its final bytes once the addresses of the sections are known.
#[allow(clippy::too_many_arguments)]
fn write_with(
    machine: u16,
    code_len: usize,
    finish: impl FnOnce(SectAddrs) -> Result<Vec<u8>, String>,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
    dll: Option<&Dll>,
    rebases: &[u32],
    fixed: bool,
) -> Result<Vec<u8>, String> {
    let text_rva = SECT_ALIGN;
    let ro_rva = align_up(text_rva + code_len as u64, SECT_ALIGN);
    let data_rva = align_up(ro_rva + (rodata.len() as u64).max(1), SECT_ALIGN);
    let data_mem = data.len() as u64 + bss as u64;
    let id_rva = align_up(data_rva + data_mem.max(1), SECT_ALIGN);
    let (id, dir_at, dir_len) = idata(id_rva as u32, imports);
    // The system moves the image (ARM64 requires it): the import section ends with a relocation table. Our code is position independent and the loader fills in the import table, so only
    // linked C data holds addresses to fix; without any there is one block of padding.
    let arm = machine == MACHINE_ARM64;
    let mut id = id;
    let mut reloc = (0u32, 0u32);
    // A DLL always moves: it shares the address space with whatever loads it.
    let moves = arm || dll.is_some() || !fixed;
    if moves {
        while !id.len().is_multiple_of(4) {
            id.push(0);
        }
        let blocks = relocation_blocks(text_rva as u32, data_rva as u32, rebases);
        reloc = (id_rva as u32 + id.len() as u32, blocks.len() as u32);
        id.extend_from_slice(&blocks);
    }
    let mut exports = (0u32, 0u32);
    if let Some(dll) = dll {
        while !id.len().is_multiple_of(4) {
            id.push(0);
        }
        let rva = id_rva as u32 + id.len() as u32;
        let table = edata(rva, text_rva as u32, dll);
        exports = (rva, table.len() as u32);
        id.extend_from_slice(&table);
    }
    let image_size = align_up(id_rva + id.len() as u64, SECT_ALIGN);
    let text = finish(SectAddrs {
        front: (0, 0),
        text: IMAGE_BASE + text_rva,
        rodata: IMAGE_BASE + ro_rva,
        data: IMAGE_BASE + data_rva,
        idata: IMAGE_BASE + id_rva,
    })?;

    // Raw file layout.
    let text_raw = HEADERS;
    let ro_raw = text_raw + align_up(text.len() as u64, FILE_ALIGN);
    let data_raw = ro_raw + align_up(rodata.len() as u64, FILE_ALIGN);
    let id_raw = data_raw + align_up(data.len() as u64, FILE_ALIGN);

    let mut w = W(Vec::new(), 0);
    // DOS header: "MZ" and the offset of the PE header at 0x3C.
    w.u16(0x5A4D);
    w.pad_to(0x3C);
    w.u32(0x40);
    w.pad_to(0x40);
    // PE signature and COFF header.
    w.0.extend_from_slice(b"PE\0\0");
    w.u16(machine);
    w.u16(4); // sections
    w.u32(0); // time stamp
    w.u32(0);
    w.u32(0);
    w.u16(240); // size of the optional header
                // Executable, can handle addresses above 2 GB (and, if it cannot move, no relocations).
    w.u16(match (dll, moves) {
        (Some(_), _) => 0x2022,
        (None, true) => 0x0022,
        (None, false) => 0x0023,
    });
    // Optional header (PE32+).
    w.u16(0x20B);
    w.u8(14);
    w.u8(0);
    w.u32(align_up(text.len() as u64, FILE_ALIGN) as u32); // size of code
    w.u32(
        (align_up(rodata.len() as u64, FILE_ALIGN)
            + align_up(data.len() as u64, FILE_ALIGN)
            + id.len() as u64) as u32,
    );
    w.u32(bss as u32);
    w.u32(text_rva as u32); // entry point
    w.u32(text_rva as u32); // base of code
    w.u64(IMAGE_BASE);
    w.u32(SECT_ALIGN as u32);
    w.u32(FILE_ALIGN as u32);
    w.u16(6); // operating system version 6.0
    w.u16(0);
    w.u16(0);
    w.u16(0);
    w.u16(6); // subsystem version
    w.u16(0);
    w.u32(0);
    w.u32(image_size as u32);
    w.u32(HEADERS as u32);
    w.u32(0); // checksum
    w.u16(3); // console
              // Terminal server aware, no-execute compatible; a movable image asks for a random address
              // (dynamic base) anywhere in 64 bits (high entropy).
    w.u16(if moves { 0x8160 } else { 0x8100 });
    w.u64(0x10_0000); // stack reserve
    w.u64(0x1000);
    w.u64(0x10_0000); // heap reserve
    w.u64(0x1000);
    w.u32(0);
    w.u32(16); // data directories
    for i in 0..16 {
        match i {
            0 => {
                w.u32(exports.0);
                w.u32(exports.1);
            }
            1 => {
                w.u32(id_rva as u32 + dir_at);
                w.u32(dir_len);
            }
            5 if moves => {
                w.u32(reloc.0);
                w.u32(reloc.1);
            }
            12 => {
                w.u32((id_rva) as u32 + iat_slot(0));
                w.u32(8 * (IMPORTS.len() as u32 + 2));
            }
            _ => {
                w.u32(0);
                w.u32(0);
            }
        }
    }
    // Section table.
    let section =
        |w: &mut W, name: &[u8], vsize: u64, rva: u64, raw_size: u64, raw: u64, flags: u32| {
            let mut n = name.to_vec();
            n.resize(8, 0);
            w.0.extend_from_slice(&n);
            w.u32(vsize as u32);
            w.u32(rva as u32);
            w.u32(raw_size as u32);
            w.u32(if raw_size == 0 { 0 } else { raw as u32 });
            w.u32(0);
            w.u32(0);
            w.u16(0);
            w.u16(0);
            w.u32(flags);
        };
    section(
        &mut w,
        b".text",
        text.len() as u64,
        text_rva,
        align_up(text.len() as u64, FILE_ALIGN),
        text_raw,
        0x6000_0020,
    );
    section(
        &mut w,
        b".rdata",
        rodata.len() as u64,
        ro_rva,
        align_up(rodata.len() as u64, FILE_ALIGN),
        ro_raw,
        0x4000_0040,
    );
    section(
        &mut w,
        b".data",
        data_mem,
        data_rva,
        align_up(data.len() as u64, FILE_ALIGN),
        data_raw,
        0xC000_0040,
    );
    section(
        &mut w,
        b".idata",
        id.len() as u64,
        id_rva,
        align_up(id.len() as u64, FILE_ALIGN),
        id_raw,
        0xC000_0040,
    );
    w.pad_to(HEADERS as usize);
    w.0.extend_from_slice(&text);
    w.pad_to(ro_raw as usize);
    w.0.extend_from_slice(&rodata.bytes);
    w.pad_to(data_raw as usize);
    w.blob(data);
    w.pad_to(id_raw as usize);
    w.0.extend_from_slice(&id);
    w.pad_to((id_raw + align_up(id.len() as u64, FILE_ALIGN)) as usize);
    Ok(w.0)
}

/// The base relocation blocks for 8-byte addresses at these offsets of `.data` (one block per 4 KiB page).
fn relocation_blocks(text_rva: u32, data_rva: u32, rebases: &[u32]) -> Vec<u8> {
    let mut at: Vec<u32> = rebases.iter().map(|&o| data_rva + o).collect();
    at.sort_unstable();
    let mut b = W(Vec::new(), 0);
    if at.is_empty() {
        b.u32(text_rva); // page
        b.u32(12); // size of the block
        b.u16(0); // IMAGE_REL_BASED_ABSOLUTE: padding
        b.u16(0);
    }
    for page in at.chunk_by(|a, b| a & !0xFFF == b & !0xFFF) {
        b.u32(page[0] & !0xFFF);
        b.u32(8 + 2 * (page.len() as u32).next_multiple_of(2));
        for &r in page {
            b.u16(0xA000 | (r & 0xFFF) as u16); // IMAGE_REL_BASED_DIR64
        }
        if page.len() % 2 == 1 {
            b.u16(0);
        }
    }
    b.0
}

/// Where each import's address word is in `.idata`, for imports given as (library file, symbol) in the program's
/// order. The loader fills one run of words per library, so the words are grouped by library, after the ones of
/// the runtime's own imports; two imports of the same library name are in one run.
pub fn foreign_slots(list: &[(String, String)]) -> Vec<u32> {
    let (_, groups) = foreign_groups(list);
    let mut out = vec![0; list.len()];
    let mut at = fixed_len();
    for g in &groups {
        for (k, &i) in g.members.iter().enumerate() {
            out[i] = at + 8 * k as u32;
        }
        at += 8 * (g.members.len() as u32 + 1) * 2;
    }
    out
}

struct Group {
    dll: String,
    /// Indexes into the import list.
    members: Vec<usize>,
}

/// The imports grouped by library (the case of the file name does not matter to Windows, but groups are kept
/// by exact name: a program that spells it two ways gets two runs, which is harmless).
fn foreign_groups(list: &[(String, String)]) -> (usize, Vec<Group>) {
    let mut groups: Vec<Group> = Vec::new();
    for (i, (dll, _)) in list.iter().enumerate() {
        match groups.iter_mut().find(|g| &g.dll == dll) {
            Some(g) => g.members.push(i),
            None => groups.push(Group {
                dll: dll.clone(),
                members: vec![i],
            }),
        }
    }
    (list.len(), groups)
}

/// Length of the part of `.idata` that does not depend on the program (what `idata` builds).
fn fixed_len() -> u32 {
    (idata(0, &[]).0.len() as u32).div_ceil(8) * 8
}
