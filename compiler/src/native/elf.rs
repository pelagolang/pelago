//! Writes an ELF64 executable or shared library for Linux x86-64 or AArch64.
//!
//! A program is position independent (`ET_DYN`, linked at address 0): the kernel places it at a random
//! address. The code only uses addresses relative to itself. The one exception is linked C data that holds
//! absolute addresses; in a dynamic program the loader adjusts those (`R_*_RELATIVE`), and a static program
//! does it itself before anything else ([`relocate_stub`]). A program is built for a fixed address
//! (`ET_EXEC`) only when `pelago run` loads it into its own process, or when a linked object needs one.
//!
//! Layout (one file, two loadable segments; the data follows the code in the file, a page later in memory):
//!
//! ```text
//! base      ELF header, program headers      |
//!           .text                            | segment 1: read + execute
//!           .rodata                          |
//! .data (a page later in memory), .bss (zeroed) | segment 2: read + write
//! (file end) section headers, symbols        (for gdb and objdump; the loader ignores them; only with `--symbols`)
//! ```

use super::x86::{Asm, SectAddrs};
use super::Arch;

pub const BASE: u64 = 0x40_0000;
const PAGE: u64 = 0x1000;
/// AArch64 kernels run with 4, 16 or 64 KiB pages: segments are aligned to the largest.
const PAGE_A64: u64 = 0x1_0000;
const EHDR: u64 = 64;
const PHDR: u64 = 56;
/// Where the code starts in the file: after the header and three program headers.
const TEXT_OFF: u64 = 0x100;

/// A growing block of constant or initial data.
#[derive(Default)]
pub struct Blob {
    pub bytes: Vec<u8>,
    /// How many of the first bytes are the runtime's state, which starts as zeros and needs no room in the file.
    pub front: usize,
    /// Bytes that follow `bytes` in memory and in the file, but are not held here: the image is written without
    /// them and the writer says where they belong in `hole`.
    pub tail: u64,
    pub hole: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Blob {
    /// Appends bytes (aligned to `align`, a power of two) and gives their offset.
    pub fn len(&self) -> usize {
        self.bytes.len() + self.tail as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Makes room for `len` bytes of the tail and gives their offset. Nothing may be `add`ed after.
    pub fn leave_out(&mut self, len: u64) -> u32 {
        if self.tail == 0 {
            self.add(&[], 16);
        }
        let at = self.len();
        self.tail += len.next_multiple_of(16);
        at as u32
    }

    pub fn add(&mut self, b: &[u8], align: usize) -> u32 {
        debug_assert_eq!(self.tail, 0, "nothing follows what was left out");
        while !self.bytes.len().is_multiple_of(align.max(1)) {
            self.bytes.push(0);
        }
        let at = self.bytes.len();
        self.bytes.extend_from_slice(b);
        at as u32
    }

    pub fn add_zero(&mut self, n: usize, align: usize) -> u32 {
        self.add(&vec![0; n], align)
    }
}

/// A named function in the code, for the symbol table.
pub struct Symbol {
    pub name: String,
    /// Offset in `.text`.
    pub offset: u64,
    pub size: u64,
}

/// Where each section ends up in memory.
#[derive(Clone, Copy, Debug)]
pub struct Layout {
    pub text: u64,
    pub rodata: u64,
    pub data: u64,
    pub bss: u64,
}

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// The addresses of the sections for the given sizes.
pub fn layout(text_len: usize, rodata_len: usize, data_len: usize) -> Layout {
    layout_for(Arch::X86_64, BASE, text_len, rodata_len, data_len)
}

fn page(arch: Arch) -> u64 {
    match arch {
        Arch::X86_64 => PAGE,
        Arch::Aarch64 => PAGE_A64,
    }
}

pub fn layout_for(
    arch: Arch,
    base: u64,
    text_len: usize,
    rodata_len: usize,
    data_len: usize,
) -> Layout {
    layout_at(arch, base, TEXT_OFF, text_len, rodata_len, data_len)
}

/// The same with the code starting `text_off` bytes into the file (a dynamic program has more program headers).
fn layout_at(
    arch: Arch,
    base: u64,
    text_off: u64,
    text_len: usize,
    rodata_len: usize,
    data_len: usize,
) -> Layout {
    let text = base + text_off;
    let rodata = align_up(text + text_len as u64, 16);
    let seg1_end = rodata + rodata_len as u64;
    // The data starts right after the read-only part in the file, and a page further on in
    // memory: the same offset modulo the page size, so the loader maps it without padding.
    let data = base + align_up(seg1_end - base, 16) + page(arch);
    Layout {
        text,
        rodata,
        data,
        bss: data + data_len as u64,
    }
}

/// What a program that calls foreign functions asks of the system's dynamic loader: the loader's path,
/// the libraries to load and the symbols to bind. Symbol `i` is bound into word `i` of a table in
/// the program's data (the code calls through it), with every binding done at start (`BIND_NOW`), so a
/// missing library or symbol is reported before the program runs.
pub struct Dynamic {
    pub libs: Vec<String>,
    pub syms: Vec<String>,
    /// The bytes of zeroed thread-local storage the program has (0: none).
    pub tls: usize,
    /// The directories searched for the libraries before the system's, joined with `:` (`DT_RUNPATH`; empty:
    /// none).
    pub runpath: String,
}

/// What makes the image a shared library instead of a program.
pub struct Shared {
    /// `DT_SONAME`: the file name the library goes by.
    pub name: String,
    /// The exported functions: name and offset in the code. The code at offset 0 is the initialiser.
    pub exports: Vec<(String, u64)>,
}

/// The program headers of a dynamic program: interpreter, three loads, dynamic, stack (and, with thread-local
/// storage, one for it; a position-independent one also names its own headers, `PT_PHDR`).
const DYN_PHNUM: u64 = 6;
/// Where its code starts in the file (after the headers and the interpreter's path).
const DYN_TEXT_OFF: u64 = 0x240;

fn interp_path(arch: Arch) -> &'static str {
    match arch {
        Arch::X86_64 => "/lib64/ld-linux-x86-64.so.2",
        Arch::Aarch64 => "/lib/ld-linux-aarch64.so.1",
    }
}

/// The tables the loader reads, the read-only ones (hash, symbols, strings, relocations) and the
/// writable ones (the dynamic array, then the table of bound addresses).
struct DynBlobs {
    ro: Vec<u8>,
    /// Offsets inside `ro`.
    rw_len: usize,
    got_off: usize,
    /// Where the symbol table, the strings and the hash table are inside `ro`, for the section headers.
    hash: (usize, usize),
    symtab: (usize, usize),
    strtab: (usize, usize),
}

fn dyn_blobs(
    arch: Arch,
    d: &Dynamic,
    shared: Option<(&Shared, u64)>,
    ro_at: u64,
    rw_at: u64,
    // Words that hold an address inside the image, as (where, the link-time value).
    relative: &[(u64, u64)],
    pie: bool,
) -> (DynBlobs, Vec<u8>) {
    let mut strtab: Vec<u8> = vec![0];
    let add = |s: &str, t: &mut Vec<u8>| {
        let at = t.len() as u32;
        t.extend_from_slice(s.as_bytes());
        t.push(0);
        at
    };
    let lib_names: Vec<u32> = d.libs.iter().map(|l| add(l, &mut strtab)).collect();
    let sym_names: Vec<u32> = d.syms.iter().map(|l| add(l, &mut strtab)).collect();
    let runpath = (!d.runpath.is_empty()).then(|| add(&d.runpath, &mut strtab));
    let soname = shared.map(|(s, _)| add(&s.name, &mut strtab));
    let exports: Vec<(u32, u64)> = shared.map_or(Vec::new(), |(s, text)| {
        s.exports
            .iter()
            .map(|(name, off)| (add(name, &mut strtab), text + off))
            .collect()
    });
    let n = d.syms.len();
    // The hash table has one bucket and no symbol the program defines: lookups from other objects
    // find nothing, as they should.
    // One bucket: every lookup walks the chain of the exported names (the imported ones are not looked up).
    let total = 1 + n + exports.len();
    let mut hash = W(Vec::new(), 0);
    hash.u32(1);
    hash.u32(total as u32);
    hash.u32(if exports.is_empty() { 0 } else { 1 + n as u32 });
    for i in 0..total {
        let next = if i > n && i + 1 < total { i + 1 } else { 0 };
        hash.u32(next as u32);
    }
    let mut symtab = W(vec![0; 24], 0);
    for &nm in &sym_names {
        symtab.u32(nm);
        symtab.0.push(0x12); // global function (undefined)
        symtab.0.push(0);
        symtab.u16(0);
        symtab.u64(0);
        symtab.u64(0);
    }
    for &(nm, value) in &exports {
        symtab.u32(nm);
        symtab.0.push(0x12); // global function, defined in section 1, `.text`
        symtab.0.push(0);
        symtab.u16(1);
        symtab.u64(value);
        symtab.u64(0);
    }
    let align8 = |v: &mut Vec<u8>| {
        while !v.len().is_multiple_of(8) {
            v.push(0);
        }
    };
    let mut ro = Vec::new();
    let hash_at = ro_at + ro.len() as u64;
    ro.extend_from_slice(&hash.0);
    align8(&mut ro);
    let symtab_at = ro_at + ro.len() as u64;
    ro.extend_from_slice(&symtab.0);
    align8(&mut ro);
    let strtab_at = ro_at + ro.len() as u64;
    ro.extend_from_slice(&strtab);
    align8(&mut ro);
    let rela_at = ro_at + ro.len() as u64;
    // The dynamic array: needed libraries, the tables, and the flags that ask for immediate binding.
    let dyn_entries =
        d.libs.len() + 12 + usize::from(runpath.is_some()) + 2 * usize::from(shared.is_some());
    let got_off = dyn_entries * 16;
    let glob_dat: u64 = match arch {
        Arch::X86_64 => 6,
        Arch::Aarch64 => 1025,
    };
    let mut rela = W(Vec::new(), 0);
    let relative_type: u64 = match arch {
        Arch::X86_64 => 8,
        Arch::Aarch64 => 1027,
    };
    for &(at, value) in relative {
        rela.u64(at);
        rela.u64(relative_type);
        rela.u64(value);
    }
    for i in 0..n {
        rela.u64(rw_at + got_off as u64 + 8 * i as u64);
        rela.u64(((i as u64 + 1) << 32) | glob_dat);
        rela.u64(0);
    }
    ro.extend_from_slice(&rela.0);
    let mut dynamic = W(Vec::new(), 0);
    let mut tag = |t: u64, v: u64| {
        dynamic.u64(t);
        dynamic.u64(v);
    };
    for &nm in &lib_names {
        tag(1, u64::from(nm));
    }
    if let Some(at) = runpath {
        tag(29, u64::from(at));
    }
    if let (Some(name), Some((_, text))) = (soname, shared) {
        tag(14, u64::from(name));
        tag(12, text); // DT_INIT: the start code
    }
    tag(4, hash_at);
    tag(5, strtab_at);
    tag(6, symtab_at);
    tag(10, strtab.len() as u64);
    tag(11, 24);
    tag(7, rela_at);
    tag(8, rela.0.len() as u64);
    tag(9, 24);
    tag(30, 8); // DF_BIND_NOW
    tag(0x6fff_fffb, 1 | if pie { 0x0800_0000 } else { 0 }); // DF_1_NOW, DF_1_PIE
    tag(0, 0);
    tag(0, 0);
    let mut rw = dynamic.0;
    debug_assert_eq!(rw.len(), got_off);
    rw.extend(std::iter::repeat_n(0u8, 8 * n));
    (
        DynBlobs {
            rw_len: rw.len(),
            got_off,
            hash: ((hash_at - ro_at) as usize, hash.0.len()),
            symtab: ((symtab_at - ro_at) as usize, symtab.0.len()),
            strtab: ((strtab_at - ro_at) as usize, strtab.len()),
            ro,
        },
        rw,
    )
}

/// Code that adds the address the program was loaded at to the `count` words listed at `table` (each entry the
/// word's link-time address, 4 bytes), then jumps to `entry`. It is placed at `at`; all are link-time addresses
/// of an image linked at 0. It runs before the program's start code, which only reads the stack pointer.
fn relocate_stub(arch: Arch, at: u64, table: u64, count: u32, entry: u64) -> Vec<u8> {
    let mut w = W(Vec::new(), 0);
    match arch {
        Arch::X86_64 => {
            let rel = |to: u64, end: u64| (to.wrapping_sub(end) as u32).to_le_bytes();
            w.0.extend_from_slice(&[0x48, 0x8D, 0x05]); // lea rax, [address 0]
            w.0.extend_from_slice(&rel(0, at + 7));
            w.0.extend_from_slice(&[0x48, 0x8D, 0x0D]); // lea rcx, [table]
            w.0.extend_from_slice(&rel(table, at + 14));
            w.0.push(0xBA); // mov edx, count
            w.u32(count);
            w.0.extend_from_slice(&[0x8B, 0x31]); // mov esi, [rcx]
            w.0.extend_from_slice(&[0x48, 0x01, 0x04, 0x30]); // add [rax+rsi], rax
            w.0.extend_from_slice(&[0x48, 0x83, 0xC1, 0x04]); // add rcx, 4
            w.0.extend_from_slice(&[0xFF, 0xCA]); // dec edx
            w.0.extend_from_slice(&[0x75, 0xF2]); // jnz back
            w.0.push(0xE9); // jmp entry
            let end = at + w.0.len() as u64 + 4;
            w.0.extend_from_slice(&rel(entry, end));
        }
        Arch::Aarch64 => {
            let adrp = |rd: u32, to: u64, pc: u64| {
                let pages = ((to >> 12).wrapping_sub(pc >> 12) as u32) & 0x1F_FFFF;
                0x9000_0000 | (pages & 3) << 29 | (pages >> 2) << 5 | rd
            };
            w.u32(adrp(9, 0, at)); // x9 = address 0
            w.u32(adrp(10, table, at + 4));
            w.u32(0x9100_0000 | ((table & 0xFFF) as u32) << 10 | 10 << 5 | 10); // add x10
            w.u32(0x5280_0000 | (count & 0xFFFF) << 5 | 11); // mov w11, count
            w.u32(0x72A0_0000 | (count >> 16) << 5 | 11);
            w.u32(0xB840_4400 | 10 << 5 | 12); // ldr w12, [x10], #4
            w.u32(0xF860_6800 | 12 << 16 | 9 << 5 | 13); // ldr x13, [x9, x12]
            w.u32(0x8B00_0000 | 9 << 16 | 13 << 5 | 13); // add x13, x13, x9
            w.u32(0xF820_6800 | 12 << 16 | 9 << 5 | 13); // str x13, [x9, x12]
            w.u32(0x7100_0400 | 11 << 5 | 11); // subs w11, w11, #1
            w.u32(0x5400_0001 | (-5i32 as u32 & 0x7_FFFF) << 5); // b.ne back
            let here = at + w.0.len() as u64;
            w.u32(0x1400_0000 | ((entry.wrapping_sub(here) >> 2) as u32 & 0x03FF_FFFF));
        }
    }
    w.0
}

struct W(Vec<u8>, usize);

impl W {
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    /// How long the file is so far, with what was left out of it.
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

/// Where the parts of a shared library are: address, file offset and size.
struct DynPlaces {
    text: (u64, u64, usize),
    rodata: (u64, u64, usize),
    /// The loader's read-only tables.
    tables: (u64, u64),
    dynamic: (u64, u64, usize),
    data: (u64, u64, usize),
    bss: (u64, usize),
}

/// The section headers of a shared library: what `ld` needs to link a program against it.
fn section_headers(w: &mut W, b: &DynBlobs, p: &DynPlaces, shoff_at: usize, shnum_at: usize) {
    let names: [&str; 9] = [
        ".text",
        ".rodata",
        ".hash",
        ".dynsym",
        ".dynstr",
        ".dynamic",
        ".data",
        ".bss",
        ".shstrtab",
    ];
    let mut strings = vec![0u8];
    let at: Vec<u32> = names
        .iter()
        .map(|n| {
            let at = strings.len() as u32;
            strings.extend_from_slice(n.as_bytes());
            strings.push(0);
            at
        })
        .collect();
    let strings_off = w.len() as u64;
    w.0.extend_from_slice(&strings);
    w.pad_to(align_up(w.len() as u64, 8) as usize);
    let off = w.len() as u64;
    let table = |part: (usize, usize)| {
        (
            p.tables.0 + part.0 as u64,
            p.tables.1 + part.0 as u64,
            part.1,
        )
    };
    // (type, flags, place, link, info, entry size)
    let sections = [
        (1, 6, p.text, 0, 0, 0),
        (1, 2, p.rodata, 0, 0, 0),
        (5, 2, table(b.hash), 4, 0, 4),
        (11, 2, table(b.symtab), 5, 1, 24),
        (3, 2, table(b.strtab), 0, 0, 0),
        (6, 3, p.dynamic, 5, 0, 16),
        (1, 3, p.data, 0, 0, 0),
        (
            8,
            3,
            (p.bss.0, p.data.1 + p.data.2 as u64, p.bss.1),
            0,
            0,
            0,
        ),
        (3, 0, (0, strings_off, strings.len()), 0, 0, 0),
    ];
    w.0.extend_from_slice(&[0; 64]);
    for (name, (ty, flags, (addr, file, size), link, info, entry)) in at.into_iter().zip(sections) {
        w.u32(name);
        w.u32(ty);
        w.u64(flags);
        w.u64(addr);
        w.u64(file);
        w.u64(size as u64);
        w.u32(link);
        w.u32(info);
        w.u64(8);
        w.u64(entry);
    }
    w.0[shoff_at..shoff_at + 8].copy_from_slice(&off.to_le_bytes());
    w.0[shnum_at..shnum_at + 2].copy_from_slice(&10u16.to_le_bytes());
    w.0[shnum_at + 2..shnum_at + 4].copy_from_slice(&9u16.to_le_bytes());
}

/// The same for AArch64 code.
pub fn write_a64_shared(
    asm: &super::a64::Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    dynamic: &Dynamic,
    shared: &Shared,
) -> Result<Vec<u8>, String> {
    write_with(
        (Arch::Aarch64, 0),
        asm.code.len(),
        |a| asm.finish(a),
        &asm.rebases,
        rodata,
        data,
        bss,
        None,
        Some(dynamic),
        Some(shared),
    )
}

/// A shared library (see [`Shared`]).
pub fn write_shared(
    asm: &Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    dynamic: &Dynamic,
    shared: &Shared,
) -> Result<Vec<u8>, String> {
    write_with(
        (Arch::X86_64, 0),
        asm.code.len(),
        |a| asm.finish(a),
        &asm.rebases,
        rodata,
        data,
        bss,
        None,
        Some(dynamic),
        Some(shared),
    )
}

/// Builds the executable: `asm` is the code (entry at offset 0), `rodata` and `data` the sections,
/// `bss` the zeroed bytes that follow `data`, `syms` the functions to name (`None`: no section
/// headers, symbols or string tables at all; the loader does not read them, and they are 0.6 to 0.8 KB).
pub fn write(
    asm: &Asm,
    base: u64,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    syms: Option<&[Symbol]>,
) -> Result<Vec<u8>, String> {
    write_with(
        (Arch::X86_64, base),
        asm.code.len(),
        |a| asm.finish(a),
        &asm.rebases,
        rodata,
        data,
        bss,
        syms,
        None,
        None,
    )
}

/// A program that calls foreign functions: dynamically linked, with the loader's tables (see [`Dynamic`]).
#[allow(clippy::too_many_arguments)]
pub fn write_dyn(
    asm: &Asm,
    base: u64,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    syms: Option<&[Symbol]>,
    dynamic: &Dynamic,
) -> Result<Vec<u8>, String> {
    write_with(
        (Arch::X86_64, base),
        asm.code.len(),
        |a| asm.finish(a),
        &asm.rebases,
        rodata,
        data,
        bss,
        syms,
        Some(dynamic),
        None,
    )
}

/// The same for AArch64 code.
#[allow(clippy::too_many_arguments)]
pub fn write_a64_dyn(
    asm: &super::a64::Asm,
    base: u64,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    syms: Option<&[Symbol]>,
    dynamic: &Dynamic,
) -> Result<Vec<u8>, String> {
    write_with(
        (Arch::Aarch64, base),
        asm.code.len(),
        |a| asm.finish(a),
        &asm.rebases,
        rodata,
        data,
        bss,
        syms,
        Some(dynamic),
        None,
    )
}

/// The same for AArch64 code.
pub fn write_a64(
    asm: &super::a64::Asm,
    base: u64,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    syms: Option<&[Symbol]>,
) -> Result<Vec<u8>, String> {
    write_with(
        (Arch::Aarch64, base),
        asm.code.len(),
        |a| asm.finish(a),
        &asm.rebases,
        rodata,
        data,
        bss,
        syms,
        None,
        None,
    )
}

/// `finish` turns the code into its final bytes once the addresses of the sections are known.
#[allow(clippy::too_many_arguments)]
fn write_with(
    (arch, base): (Arch, u64),
    code_len: usize,
    finish: impl FnOnce(SectAddrs) -> Result<Vec<u8>, String>,
    // Offsets in `data` of words holding absolute addresses, from linked C data.
    rebases: &[u32],
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    syms: Option<&[Symbol]>,
    dynamic: Option<&Dynamic>,
    shared: Option<&Shared>,
) -> Result<Vec<u8>, String> {
    let align = page(arch);
    let pie = shared.is_none() && base == 0;
    let relative = if pie || shared.is_some() {
        rebases
    } else {
        &[]
    };
    let text_off = if dynamic.is_some() {
        DYN_TEXT_OFF
    } else {
        TEXT_OFF
    };
    // The loader's read-only tables follow the constants, inside the first segment.
    // Neither the runtime's state in front of the data nor zeros at its end need bytes in the file: the loader's zeroed
    // memory after the rest holds them.
    let front = data.front.next_multiple_of(16).min(data.bytes.len());
    assert!(
        data.bytes[..front].iter().all(|&b| b == 0),
        "the state starts as zeros"
    );
    let rest = &data.bytes[front..];
    let kept = rest.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let mut bss = bss + if data.tail > 0 { 0 } else { rest.len() - kept };
    // What was left out follows the bytes, so their zeros stay.
    let kept = if data.tail > 0 { rest.len() } else { kept };
    let data = &Blob {
        bytes: rest[..kept].to_vec(),
        front: 0,
        tail: data.tail,
        hole: data.hole.clone(),
    };
    // A static program adjusts its own addresses: a stub after the code, and the list of words after the constants.
    let stub_at = code_len.next_multiple_of(4);
    let own_reloc = dynamic.is_none() && !relative.is_empty();
    let code_len = if own_reloc {
        stub_at + relocate_stub(arch, 0, 0, 0, 0).len()
    } else {
        code_len
    };
    let ro_table = rodata.bytes.len().next_multiple_of(4);
    let ro_len = if own_reloc {
        ro_table + 4 * relative.len()
    } else {
        rodata.bytes.len()
    };
    let shared_at = shared.map(|s| (s, base + text_off));
    let dyn_ro_at = align_up(ro_len as u64, 8);
    let tables = dynamic.map(|d| {
        // Sizes first: the addresses the tables hold depend on where they end up.
        let unplaced = vec![(0, 0); relative.len()];
        let probe = dyn_blobs(arch, d, shared_at, 0, 0, &unplaced, pie);
        probe.0.ro.len() as u64
    });
    let ro_total = ro_len + tables.map_or(0, |n| (dyn_ro_at - ro_len as u64 + n) as usize);
    let lay = layout_at(arch, base, text_off, code_len, ro_total, data.len());
    let state = (lay.data + (data.len() + bss) as u64).next_multiple_of(16);
    if front > 0 {
        bss = (state + front as u64 - lay.data) as usize - data.len();
    }
    // The writable tables (dynamic array, then the bound addresses) get a segment after the zeroed data.
    let rw_at = align_up(lay.data + data.len() as u64 + bss as u64, align);
    // The linked words with the link-time values they hold (zero bytes at the end of the data are not stored).
    let words: Vec<(u64, u64)> = relative
        .iter()
        .map(|&o| {
            let at = o as usize - front;
            let mut value = [0; 8];
            let held = data.bytes.get(at..).unwrap_or(&[]);
            let n = held.len().min(8);
            value[..n].copy_from_slice(&held[..n]);
            (lay.data + at as u64, u64::from_le_bytes(value))
        })
        .collect();
    let built = dynamic.map(|d| {
        dyn_blobs(
            arch,
            d,
            shared_at,
            lay.rodata + dyn_ro_at,
            rw_at,
            &words,
            pie,
        )
    });
    let got = built.as_ref().map_or(0, |(b, _)| rw_at + b.got_off as u64);
    let mut text = finish(SectAddrs {
        text: lay.text,
        rodata: lay.rodata,
        data: lay.data,
        idata: got,
        front: (front as u32, state),
    })?;
    let mut entry = lay.text;
    let mut table = Vec::new();
    if own_reloc {
        entry = lay.text + stub_at as u64;
        let at = lay.rodata + ro_table as u64;
        text.resize(stub_at, 0);
        text.extend(relocate_stub(arch, entry, at, words.len() as u32, lay.text));
        for &(word, _) in &words {
            table.extend_from_slice(&(word as u32).to_le_bytes());
        }
    }
    let ro_off = lay.rodata - base;
    let seg1_size = ro_off + ro_total as u64;
    let data_off = align_up(seg1_size, 16);

    let mut w = W(Vec::new(), 0);
    // ELF header
    w.0.extend_from_slice(&[0x7F, b'E', b'L', b'F', 2, 1, 1, 0]);
    w.0.extend_from_slice(&[0; 8]);
    // A shared library or a position-independent program is `ET_DYN`, linked at 0 and placed by the system.
    w.u16(if shared.is_some() || pie { 3 } else { 2 });
    w.u16(match arch {
        Arch::X86_64 => 62,
        Arch::Aarch64 => 183,
    });
    w.u32(1);
    w.u64(if shared.is_some() { 0 } else { entry });
    w.u64(EHDR); // program headers
    let shoff_at = w.0.len();
    w.u64(0); // section headers: patched below
    w.u32(0);
    w.u16(EHDR as u16);
    w.u16(PHDR as u16);
    // A program with thread-local storage has one more program header.
    let tls = dynamic.map_or(0, |d| d.tls as u64);
    // The loader finds where a program was put from `PT_PHDR`.
    let own_phdr = pie && dynamic.is_some();
    let phnum = dynamic.map_or(3, |_| {
        DYN_PHNUM + u64::from(tls > 0) + u64::from(own_phdr) - u64::from(shared.is_some())
    });
    w.u16(phnum as u16);
    w.u16(64); // section header size
    let shnum_at = w.0.len();
    w.u16(0);
    w.u16(0);
    // Program headers: code, data, and a note that the stack is not executable.
    let phdr =
        |w: &mut W, flags: u32, off: u64, vaddr: u64, filesz: u64, memsz: u64, align: u64| {
            w.u32(if flags == 0 { 0x6474_E551 } else { 1 });
            w.u32(flags);
            w.u64(off);
            w.u64(vaddr);
            w.u64(vaddr);
            w.u64(filesz);
            w.u64(memsz);
            w.u64(align);
        };
    let interp = interp_path(arch);
    let interp_off = EHDR + phnum * PHDR;
    // Where the writable segment sits in the file: after the data, a page boundary.
    let rw_off = align_up(data_off + data.len() as u64, align);
    if let (Some((b, _)), None) = (&built, shared) {
        if own_phdr {
            w.u32(6);
            w.u32(4);
            w.u64(EHDR);
            w.u64(base + EHDR);
            w.u64(base + EHDR);
            w.u64(phnum * PHDR);
            w.u64(phnum * PHDR);
            w.u64(8);
        }
        // PT_INTERP, read-only
        w.u32(3);
        w.u32(4);
        w.u64(interp_off);
        w.u64(base + interp_off);
        w.u64(base + interp_off);
        w.u64(interp.len() as u64 + 1);
        w.u64(interp.len() as u64 + 1);
        w.u64(1);
        let _ = b;
    }
    phdr(&mut w, 5, 0, base, seg1_size, seg1_size, align);
    phdr(
        &mut w,
        6,
        data_off,
        lay.data,
        data.len() as u64,
        data.len() as u64 + bss as u64,
        align,
    );
    if let Some((b, _)) = &built {
        // The writable tables, then PT_DYNAMIC over the first part of them.
        for (ty, len) in [(1u32, b.rw_len), (2, b.got_off)] {
            w.u32(ty);
            w.u32(6);
            w.u64(rw_off);
            w.u64(rw_at);
            w.u64(rw_at);
            w.u64(len as u64);
            w.u64(len as u64);
            w.u64(if ty == 1 { align } else { 8 });
        }
    }
    if tls > 0 {
        // PT_TLS: no initial bytes, `tls` zeroed bytes for each thread. The loader puts the block at a fixed
        // place from the thread pointer.
        w.u32(7);
        w.u32(4);
        w.u64(data_off);
        w.u64(lay.data);
        w.u64(lay.data);
        w.u64(0);
        w.u64(tls);
        w.u64(16);
    }
    // PT_GNU_STACK with flags 6 (read, write; no execute)
    w.u32(0x6474_E551);
    w.u32(6);
    for _ in 0..5 {
        w.u64(0);
    }
    w.u64(16);
    if dynamic.is_some() && shared.is_none() {
        w.pad_to(interp_off as usize);
        w.0.extend_from_slice(interp.as_bytes());
        w.0.push(0);
    }
    w.pad_to(text_off as usize);
    w.0.extend_from_slice(&text);
    w.pad_to(ro_off as usize);
    w.0.extend_from_slice(&rodata.bytes);
    if own_reloc {
        w.pad_to(ro_off as usize + ro_table);
        w.0.extend_from_slice(&table);
    }
    if let Some((b, _)) = &built {
        w.pad_to((ro_off + dyn_ro_at) as usize);
        w.0.extend_from_slice(&b.ro);
    }
    w.pad_to(data_off as usize);
    w.blob(data);
    if let Some((_, rw)) = &built {
        w.pad_to(rw_off as usize);
        w.0.extend_from_slice(rw);
    }

    // A linker reads a shared library through its section headers.
    if let (Some(_), Some((b, _))) = (shared, &built) {
        let at = DynPlaces {
            text: (lay.text, text_off, text.len()),
            rodata: (lay.rodata, ro_off, rodata.bytes.len()),
            tables: (lay.rodata + dyn_ro_at, ro_off + dyn_ro_at),
            dynamic: (rw_at, rw_off, b.got_off),
            data: (lay.data, data_off, data.bytes.len()),
            bss: (lay.bss, bss),
        };
        section_headers(&mut w, b, &at, shoff_at, shnum_at);
        return Ok(w.0);
    }

    // Section headers, symbols and names (for tools only).
    let Some(syms) = syms else {
        return Ok(w.0);
    };
    let mut shstr: Vec<u8> = vec![0];
    let name = |s: &str, tab: &mut Vec<u8>| -> u32 {
        let at = tab.len() as u32;
        tab.extend_from_slice(s.as_bytes());
        tab.push(0);
        at
    };
    let n_text = name(".text", &mut shstr);
    let n_ro = name(".rodata", &mut shstr);
    let n_data = name(".data", &mut shstr);
    let n_bss = name(".bss", &mut shstr);
    let n_symtab = name(".symtab", &mut shstr);
    let n_strtab = name(".strtab", &mut shstr);
    let n_shstr = name(".shstrtab", &mut shstr);

    let mut strtab: Vec<u8> = vec![0];
    let mut symtab = W(Vec::new(), 0);
    symtab.0.extend_from_slice(&[0; 24]);
    for s in syms {
        let n = name(&s.name, &mut strtab);
        symtab.u32(n);
        symtab.0.push(0x12); // global function
        symtab.0.push(0);
        symtab.u16(1); // .text
        symtab.u64(lay.text + s.offset);
        symtab.u64(s.size);
    }

    w.pad_to(align_up(w.len() as u64, 8) as usize);
    let symtab_off = w.len() as u64;
    w.0.extend_from_slice(&symtab.0);
    let strtab_off = w.len() as u64;
    w.0.extend_from_slice(&strtab);
    let shstr_off = w.len() as u64;
    w.0.extend_from_slice(&shstr);
    w.pad_to(align_up(w.len() as u64, 8) as usize);
    let sh_off = w.len() as u64;

    let sh = |w: &mut W,
              name: u32,
              ty: u32,
              flags: u64,
              addr: u64,
              off: u64,
              size: u64,
              link: u32,
              info: u32,
              align: u64,
              ent: u64| {
        w.u32(name);
        w.u32(ty);
        w.u64(flags);
        w.u64(addr);
        w.u64(off);
        w.u64(size);
        w.u32(link);
        w.u32(info);
        w.u64(align);
        w.u64(ent);
    };
    w.0.extend_from_slice(&[0; 64]);
    sh(
        &mut w,
        n_text,
        1,
        6,
        lay.text,
        text_off,
        text.len() as u64,
        0,
        0,
        16,
        0,
    );
    sh(
        &mut w,
        n_ro,
        1,
        2,
        lay.rodata,
        ro_off,
        rodata.len() as u64,
        0,
        0,
        16,
        0,
    );
    sh(
        &mut w,
        n_data,
        1,
        3,
        lay.data,
        data_off,
        data.len() as u64,
        0,
        0,
        16,
        0,
    );
    sh(
        &mut w,
        n_bss,
        8,
        3,
        lay.bss,
        data_off + data.len() as u64,
        bss as u64,
        0,
        0,
        16,
        0,
    );
    sh(
        &mut w,
        n_symtab,
        2,
        0,
        0,
        symtab_off,
        symtab.0.len() as u64,
        6,
        1,
        8,
        24,
    );
    sh(
        &mut w,
        n_strtab,
        3,
        0,
        0,
        strtab_off,
        strtab.len() as u64,
        0,
        0,
        1,
        0,
    );
    sh(
        &mut w,
        n_shstr,
        3,
        0,
        0,
        shstr_off,
        shstr.len() as u64,
        0,
        0,
        1,
        0,
    );

    w.0[shoff_at..shoff_at + 8].copy_from_slice(&sh_off.to_le_bytes());
    w.0[shnum_at..shnum_at + 2].copy_from_slice(&8u16.to_le_bytes());
    w.0[shnum_at + 2..shnum_at + 4].copy_from_slice(&7u16.to_le_bytes());
    Ok(w.0)
}
