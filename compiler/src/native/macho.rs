//! Writes a macOS AArch64 executable (Mach-O): no library is loaded, no `libSystem`.
//! macOS 14 refuses a program without `dyld` (the kernel kills a static `LC_UNIXTHREAD` one), so the
//! file asks for `/usr/lib/dyld`, which sets the process up and calls the `LC_MAIN` entry; from there the
//! program talks to the kernel with system calls, like the Linux one.
//!
//! Apple Silicon refuses to run code that is not signed, so the file ends with an **ad-hoc code
//! signature**: a `CodeDirectory` that holds the SHA-256 of every 4096-byte page of the file before it
//! (no certificate, no requirements). The kernel checks the hashes when it maps the pages.
//!
//! Layout (pages are 16 KiB on Apple Silicon):
//!
//! ```text
//! __PAGEZERO  4 GiB of inaccessible address space, no file bytes (required of 64-bit programs)
//! __TEXT      file offset 0: the headers (one page), then the code, then the constants; r-x
//! __DATA      the initialised data, then zeroed space; rw-
//! __LINKEDIT  an empty chained-fixups table (dyld insists on one), then the code signature; r--
//! ```

use super::elf::Blob;
use super::x86::SectAddrs;

pub const IMAGE_BASE: u64 = 0x1_0000_0000;
const PAGE: u64 = 0x4000;
/// Where the code starts in the file and in memory (after the headers).
const CODE_AT: u64 = PAGE;

const LOAD_COMMANDS: u32 = 9;
const SEGMENT_SIZE: u32 = 72;
const FIXUPS_CMD_SIZE: u32 = 16;
const DYLD_CMD_SIZE: u32 = 32;
const BUILD_CMD_SIZE: u32 = 32;
const MAIN_CMD_SIZE: u32 = 24;
/// Size of the (empty) chained-fixups blob for four segments, padded to 8 bytes.
const FIXUPS_SIZE: u64 = 64;
const SIGNATURE_CMD_SIZE: u32 = 16;
const COMMANDS_SIZE: u32 = 4 * SEGMENT_SIZE
    + FIXUPS_CMD_SIZE
    + DYLD_CMD_SIZE
    + BUILD_CMD_SIZE
    + MAIN_CMD_SIZE
    + SIGNATURE_CMD_SIZE;

fn align_up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

struct W(Vec<u8>, usize);

impl W {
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
    fn name(&mut self, s: &str) {
        let mut n = s.as_bytes().to_vec();
        n.resize(16, 0);
        self.0.extend_from_slice(&n);
    }
    /// A `section_64` of `__TEXT`, where the file offset is the address.
    fn section(&mut self, name: &str, at: u64, size: u64, align: u32, flags: u32) {
        self.name(name);
        self.name("__TEXT");
        self.u64(at);
        self.u64(size);
        self.u32(at as u32);
        self.u32(align);
        self.u32(0); // relocations
        self.u32(0);
        self.u32(flags);
        for _ in 0..3 {
            self.u32(0);
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn segment(
        &mut self,
        name: &str,
        vmaddr: u64,
        vmsize: u64,
        fileoff: u64,
        filesize: u64,
        prot: u32,
    ) {
        self.u32(0x19); // LC_SEGMENT_64
        self.u32(SEGMENT_SIZE);
        self.name(name);
        self.u64(vmaddr);
        self.u64(vmsize);
        self.u64(fileoff);
        self.u64(filesize);
        self.u32(prot); // maximum protection
        self.u32(prot); // initial protection
        self.u32(0); // sections
        self.u32(0); // flags
    }
}

/// What a dynamic library tells whoever loads or links it: the name it is known by (looked for on the
/// run path), and each function by name with its offset in the code. The code at offset 0 is its
/// initialiser.
pub struct Dylib {
    pub name: String,
    pub exports: Vec<(String, u64)>,
}

const SECTION_SIZE: u32 = 80;
const SYSTEM_LIBRARY: &str = "/usr/lib/libSystem.B.dylib";

/// Builds the executable for the code of `asm` (the entry at offset 0), `rodata` and `data`; `bss`
/// zeroed bytes follow `data`.
pub fn write_a64(
    asm: &super::a64::Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
    rpaths: &[String],
) -> Result<Vec<u8>, String> {
    write_image(asm, rodata, data, bss, imports, rpaths, None)
}

/// Builds a dynamic library (see [`Dylib`]). Its image starts at address 0, has no `__PAGEZERO`, and
/// names its initialiser in the section `__init_offsets`.
pub fn write_a64_dylib(
    asm: &super::a64::Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
    rpaths: &[String],
    dylib: &Dylib,
) -> Result<Vec<u8>, String> {
    write_image(asm, rodata, data, bss, imports, rpaths, Some(dylib))
}

fn write_image(
    asm: &super::a64::Asm,
    rodata: &Blob,
    data: &Blob,
    bss: usize,
    imports: &[(String, String)],
    rpaths: &[String],
    dylib: Option<&Dylib>,
) -> Result<Vec<u8>, String> {
    let base = if dylib.is_some() { 0 } else { IMAGE_BASE };
    let ro_at = align_up(CODE_AT + asm.code.len() as u64, 16);
    // A library's one initialiser offset follows the constants.
    let init_at = align_up(ro_at + rodata.len() as u64, 4);
    let text_end = match dylib {
        Some(_) => init_at + 4,
        None => ro_at + rodata.len() as u64,
    };
    let text_size = align_up(text_end, PAGE);
    let data_vm = text_size;
    let data_file = align_up(data.len() as u64, PAGE);
    let data_mem = align_up(data.len() as u64 + bss as u64, PAGE).max(PAGE);
    // Foreign functions: the loader fills one word per import in a segment of its own, after `__DATA`, and
    // the libraries are loaded by `LC_LOAD_DYLIB` (ordinals from 1, in order of first use).
    let mut libs: Vec<&str> = Vec::new();
    for (lib, _) in imports {
        if !libs.contains(&lib.as_str()) {
            libs.push(lib);
        }
    }
    let got = !imports.is_empty();
    let got_vm = data_vm + data_mem;
    let got_size = if got { PAGE } else { 0 };
    // Newer loaders refuse a library that links no system library, though ours takes nothing from it.
    if dylib.is_some() && !libs.contains(&SYSTEM_LIBRARY) {
        libs.push(SYSTEM_LIBRARY);
    }
    let dylib_cmds: u32 = libs.iter().map(|l| dylib_cmd_size(l)).sum();
    let rpath_cmds: u32 = rpaths.iter().map(|p| rpath_cmd_size(p)).sum();
    let id_name = dylib.map(|d| format!("@rpath/{}", d.name));
    let (own_commands, own_size) = match &id_name {
        // __TEXT, __DATA and __LINKEDIT with __TEXT's two sections; fixups, export trie, own name,
        // the two symbol tables, build version, UUID and signature.
        Some(id) => (
            11,
            3 * SEGMENT_SIZE
                + 2 * SECTION_SIZE
                + FIXUPS_CMD_SIZE
                + 16
                + dylib_cmd_size(id)
                + 24
                + 80
                + BUILD_CMD_SIZE
                + 24
                + SIGNATURE_CMD_SIZE,
        ),
        None => (LOAD_COMMANDS, COMMANDS_SIZE),
    };
    let load_commands =
        own_commands + if got { 1 } else { 0 } + libs.len() as u32 + rpaths.len() as u32;
    let commands_size = own_size + if got { SEGMENT_SIZE } else { 0 } + dylib_cmds + rpath_cmds;
    if u64::from(32 + commands_size) > CODE_AT {
        return Err("the library search path is too long".to_string());
    }
    // The segments before `__IDATA`: `__PAGEZERO` (not in a library), `__TEXT`, `__DATA`.
    let before = if dylib.is_some() { 2 } else { 3 };
    // Absolute addresses in linked C data, which the loader moves with the program.
    let mut rebases = asm.rebases.clone();
    rebases.sort_unstable();
    if rebases.iter().any(|r| r % 4 != 0) {
        return Err("a linked object holds a misaligned address".to_string());
    }
    let fixups = if got || !rebases.is_empty() {
        fixups_with(imports, &libs, got_vm, data_vm, &rebases, before)
    } else {
        fixups(before + 1)
    };
    let fixups_size = fixups.len() as u64;
    let link_off = text_size + data_file + got_size;
    let code = asm.finish(SectAddrs {
        front: (0, 0),
        text: base + CODE_AT,
        rodata: base + ro_at,
        data: base + data_vm,
        idata: base + got_vm,
    })?;
    // What a library has in `__LINKEDIT` after the fixups: the export trie, the symbols, their names.
    let (trie, symbols, strings) = match dylib {
        Some(d) => export_tables(d),
        None => Default::default(),
    };
    let trie_off = link_off + fixups_size;
    let symbols_off = trie_off + trie.len() as u64;
    let strings_off = symbols_off + symbols.len() as u64;
    let linked = fixups_size + (trie.len() + symbols.len() + strings.len()) as u64;

    // The file up to the signature.
    let mut w = W(Vec::new(), 0);
    w.u32(0xFEED_FACF); // MH_MAGIC_64
    w.u32(0x0100_000C); // CPU_TYPE_ARM64
    w.u32(0); // CPU_SUBTYPE_ARM64_ALL
    w.u32(if dylib.is_some() { 6 } else { 2 }); // MH_DYLIB or MH_EXECUTE
    w.u32(load_commands);
    w.u32(commands_size);
    // MH_NOUNDEFS | MH_DYLDLINK | MH_TWOLEVEL, and MH_NO_REEXPORTED_DYLIBS or MH_PIE
    w.u32(if dylib.is_some() {
        0x0010_0085
    } else {
        0x0020_0085
    });
    w.u32(0);
    if dylib.is_some() {
        w.segment("__TEXT", base, text_size, 0, text_size, 5);
        // The segment's size and section count, patched in: the command holds its sections.
        let command = w.0.len() - SEGMENT_SIZE as usize;
        w.0[command + 4..command + 8]
            .copy_from_slice(&(SEGMENT_SIZE + 2 * SECTION_SIZE).to_le_bytes());
        w.0[command + 64..command + 68].copy_from_slice(&2u32.to_le_bytes());
        w.section("__text", CODE_AT, code.len() as u64, 4, 0x8000_0400);
        w.section("__init_offsets", init_at, 4, 2, 0x16); // S_INIT_FUNC_OFFSETS
    } else {
        w.segment("__PAGEZERO", 0, IMAGE_BASE, 0, 0, 0);
        w.segment("__TEXT", IMAGE_BASE, text_size, 0, text_size, 5);
    }
    w.segment("__DATA", base + data_vm, data_mem, data_vm, data_file, 3);
    // The signature is built last (it hashes everything before it), but its size is known now.
    if got {
        w.segment(
            "__IDATA",
            base + got_vm,
            got_size,
            text_size + data_file,
            got_size,
            3,
        );
    }
    let sig_off = match dylib {
        Some(_) => align_up(link_off + linked, 16),
        None => link_off + fixups_size,
    };
    let sig_len = signature_len(sig_off);
    let link_size = sig_off - link_off + sig_len;
    w.segment(
        "__LINKEDIT",
        base + got_vm + got_size,
        align_up(link_size, PAGE),
        link_off,
        link_size,
        1,
    );
    // LC_DYLD_CHAINED_FIXUPS: macOS 14 starts a program through dyld, which wants this table even
    // when, as here, there is nothing to fix up.
    w.u32(0x8000_0034);
    w.u32(FIXUPS_CMD_SIZE);
    w.u32(link_off as u32);
    w.u32(fixups_size as u32);
    if let Some(id) = &id_name {
        w.u32(0x8000_0033); // LC_DYLD_EXPORTS_TRIE
        w.u32(16);
        w.u32(trie_off as u32);
        w.u32(trie.len() as u32);
        dylib_cmd(&mut w, 0xD, id); // LC_ID_DYLIB
        w.u32(0x2); // LC_SYMTAB
        w.u32(24);
        w.u32(symbols_off as u32);
        w.u32((symbols.len() / 16) as u32);
        w.u32(strings_off as u32);
        w.u32(strings.len() as u32);
        w.u32(0xB); // LC_DYSYMTAB: every symbol is a defined, exported one
        w.u32(80);
        let n = (symbols.len() / 16) as u32;
        for v in [0, 0, 0, n, n, 0] {
            w.u32(v);
        }
        w.pad_to(w.0.len() + 48);
        w.u32(0x1B); // LC_UUID, from the code
        w.u32(24);
        w.0.extend_from_slice(&sha256(&code)[..16]);
    } else {
        // LC_LOAD_DYLINKER: the program is started by /usr/lib/dyld (it loads no library).
        w.u32(0xE);
        w.u32(DYLD_CMD_SIZE);
        w.u32(12);
        w.0.extend_from_slice(b"/usr/lib/dyld\0");
        w.pad_to(w.0.len() + 6);
    }
    for l in &libs {
        dylib_cmd(&mut w, 0xC, l); // LC_LOAD_DYLIB
    }
    // LC_RPATH: where `@rpath/` libraries are looked for, in order.
    for p in rpaths {
        let size = rpath_cmd_size(p);
        let end = w.0.len() + size as usize;
        w.u32(0x8000_001C);
        w.u32(size);
        w.u32(12);
        w.0.extend_from_slice(p.as_bytes());
        w.pad_to(end);
    }
    // LC_BUILD_VERSION: macOS 14.0, SDK 14.5, one tool (ld).
    w.u32(0x32);
    w.u32(BUILD_CMD_SIZE);
    w.u32(1);
    w.u32(0x000E_0000);
    w.u32(0x000E_0500);
    w.u32(1);
    w.u32(3);
    w.u32(0x041D_0C00);
    // LC_MAIN: dyld calls the entry like `main`; the program never returns, it exits by system call.
    if dylib.is_none() {
        w.u32(0x8000_0028);
        w.u32(MAIN_CMD_SIZE);
        w.u64(CODE_AT);
        w.u64(0);
    }
    w.u32(0x1D); // LC_CODE_SIGNATURE
    w.u32(SIGNATURE_CMD_SIZE);
    w.u32(sig_off as u32);
    w.u32(sig_len as u32);
    debug_assert_eq!(w.0.len() as u32, 32 + commands_size);
    w.pad_to(CODE_AT as usize);
    w.0.extend_from_slice(&code);
    w.pad_to(ro_at as usize);
    w.0.extend_from_slice(&rodata.bytes);
    if dylib.is_some() {
        w.pad_to(init_at as usize);
        w.u32(CODE_AT as u32);
    }
    w.pad_to(text_size as usize);
    w.blob(data);
    // Each rebased word becomes a link of its page's chain: the address, and the step to the next one.
    for (i, &r) in rebases.iter().enumerate() {
        let next = rebases
            .get(i + 1)
            .filter(|&&n| u64::from(n) / PAGE == u64::from(r) / PAGE)
            .map_or(0, |&n| u64::from(n - r) / 4);
        let at = text_size as usize + r as usize;
        let target = u64::from_le_bytes(w.0[at..at + 8].try_into().unwrap());
        w.0[at..at + 8].copy_from_slice(&(target | next << 51).to_le_bytes());
    }
    if got {
        w.pad_to((text_size + data_file) as usize);
        // One bind entry per import, chained four bytes apart in units of the stride (2 = eight bytes).
        for i in 0..imports.len() {
            let next = if i + 1 < imports.len() { 2u64 } else { 0 };
            w.u64(i as u64 | next << 51 | 1 << 63);
        }
    }
    w.pad_to(link_off as usize);
    w.0.extend_from_slice(&fixups);
    w.0.extend_from_slice(&trie);
    w.0.extend_from_slice(&symbols);
    w.0.extend_from_slice(&strings);
    w.pad_to(sig_off as usize);
    // With bytes left out, the file is signed once it is whole ([`sign_file`]).
    let sig = if data.tail > 0 {
        vec![0; sig_len as usize]
    } else {
        let pages = w.0.chunks(HASH_PAGE).flat_map(sha256).collect::<Vec<u8>>();
        signature(&pages, w.0.len(), text_size, dylib.is_none())
    };
    debug_assert_eq!(sig.len() as u64, sig_len);
    w.0.extend_from_slice(&sig);
    Ok(w.0)
}

/// The size of an `LC_RPATH` command for the directory `path`.
fn rpath_cmd_size(path: &str) -> u32 {
    (12 + path.len() as u32 + 1).div_ceil(8) * 8
}

/// The size of an `LC_LOAD_DYLIB` command for the library `name`.
fn dylib_cmd_size(name: &str) -> u32 {
    (24 + name.len() as u32 + 1).div_ceil(8) * 8
}

/// `LC_LOAD_DYLIB` (the library is loaded before the program starts) or `LC_ID_DYLIB` (this library's
/// own name). The version numbers are what the loader compares with the library's own: 1.0.0 is compatible
/// with every one.
fn dylib_cmd(w: &mut W, command: u32, name: &str) {
    let size = dylib_cmd_size(name);
    w.u32(command);
    w.u32(size);
    w.u32(24);
    w.u32(2);
    w.u32(0x0001_0000);
    w.u32(0x0001_0000);
    w.0.extend_from_slice(name.as_bytes());
    w.0.push(0);
    w.pad_to(w.0.len().div_ceil(8) * 8);
}

/// The chained-fixups table of a program with imports or rebases. The `before` segments ahead of `__IDATA`
/// end in `__DATA` (the rebases, at these offsets); then come `__IDATA` when there are imports (one bind
/// each) and `__LINKEDIT`, in the 64-bit pointer format. Each import names the library (by ordinal) and the
/// symbol, which on macOS carries the C compiler's leading underscore.
fn fixups_with(
    imports: &[(String, String)],
    libs: &[&str],
    got_vm: u64,
    data_vm: u64,
    rebases: &[u32],
    before: u32,
) -> Vec<u8> {
    let n = imports.len();
    let segments = before + u32::from(n > 0) + 1;
    let starts_at = 32u32;
    // Per segment with fixups: (index, offset in the image, the first fixup of each page).
    let mut chains: Vec<(usize, u64, Vec<u16>)> = Vec::new();
    if let Some(&last) = rebases.last() {
        let mut first = vec![0xFFFFu16; (u64::from(last) / PAGE) as usize + 1];
        for &r in rebases.iter().rev() {
            first[(u64::from(r) / PAGE) as usize] = (u64::from(r) % PAGE) as u16;
        }
        chains.push((before as usize - 1, data_vm, first));
    }
    if n > 0 {
        chains.push((before as usize, got_vm, vec![0]));
    }
    // `dyld_chained_starts_in_image`, then one `dyld_chained_starts_in_segment` per chain.
    let image_len = (4 + 4 * segments).next_multiple_of(8);
    let mut offsets = vec![0u32; segments as usize];
    let mut at = image_len;
    for (seg, _, first) in &chains {
        offsets[*seg] = at;
        at += (22 + 2 * first.len() as u32).next_multiple_of(8);
    }
    let imports_at = starts_at + at;
    let symbols_at = imports_at + 4 * n as u32;
    let mut names = vec![0u8];
    let mut entries = Vec::new();
    for (lib, sym) in imports {
        let ordinal = libs.iter().position(|l| l == lib).unwrap_or(0) as u32 + 1;
        entries.push(ordinal | ((names.len() as u32) << 9));
        names.push(b'_');
        names.extend_from_slice(sym.as_bytes());
        names.push(0);
    }
    let mut b = W(Vec::new(), 0);
    for v in [0, starts_at, imports_at, symbols_at, n as u32, 1, 0] {
        // version, starts offset, imports offset, symbols offset, import count, format (32-bit imports), symbol format
        b.u32(v);
    }
    b.pad_to(starts_at as usize);
    b.u32(segments);
    for o in &offsets {
        b.u32(*o);
    }
    for (seg, vm, first) in &chains {
        b.pad_to((starts_at + offsets[*seg]) as usize);
        b.u32(22 + 2 * first.len() as u32);
        b.0.extend_from_slice(&(PAGE as u16).to_le_bytes());
        b.0.extend_from_slice(&2u16.to_le_bytes()); // DYLD_CHAINED_PTR_64
        b.u64(*vm); // offset of the segment from the start of the image
        b.u32(0); // max valid pointer (unused by the 64-bit format)
        b.0.extend_from_slice(&(first.len() as u16).to_le_bytes());
        for f in first {
            b.0.extend_from_slice(&f.to_le_bytes());
        }
    }
    b.pad_to(imports_at as usize);
    for e in entries {
        b.u32(e);
    }
    b.0.extend_from_slice(&names);
    b.pad_to(b.0.len().div_ceil(8) * 8);
    b.0
}

/// The export trie, the symbol table and the string table of a library. Symbols carry the C compiler's
/// leading underscore.
fn export_tables(d: &Dylib) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let mut list: Vec<(String, u64)> = d
        .exports
        .iter()
        .map(|(name, offset)| (format!("_{name}"), CODE_AT + offset))
        .collect();
    list.sort();
    let entries: Vec<(&[u8], u64)> = list.iter().map(|(n, a)| (n.as_bytes(), *a)).collect();
    let mut trie = Vec::new();
    trie_node(&mut trie, &entries);
    trie.resize(trie.len().div_ceil(8) * 8, 0);
    let mut symbols = W(Vec::new(), 0);
    let mut strings = vec![b' ', 0];
    for (name, address) in &list {
        symbols.u32(strings.len() as u32);
        symbols.0.extend_from_slice(&[0x0F, 1, 0, 0]); // defined in section 1, external
        symbols.u64(*address);
        strings.extend_from_slice(name.as_bytes());
        strings.push(0);
    }
    strings.resize(strings.len().div_ceil(8) * 8, 0);
    (trie, symbols.0, strings)
}

/// Appends the trie node for the sorted, distinct `entries` (what is left of each name, its address), its
/// children after it. A node: the length of what it exports (flags and address), that, the number of
/// edges, and each edge's text and child offset. Offsets are written in five bytes, so a node's length is
/// known before its children are placed.
fn trie_node(out: &mut Vec<u8>, entries: &[(&[u8], u64)]) {
    let (here, rest) = match entries.first() {
        Some(([], address)) => (Some(*address), &entries[1..]),
        _ => (None, entries),
    };
    match here {
        Some(address) => {
            let mut info = vec![0]; // flags: an ordinary symbol
            uleb(&mut info, address);
            out.push(info.len() as u8);
            out.extend_from_slice(&info);
        }
        None => out.push(0),
    }
    // Names that begin with the same byte share an edge, as long as they agree.
    let mut groups = Vec::new();
    let mut from = 0;
    while from < rest.len() {
        let first = rest[from].0;
        let to = from
            + rest[from..]
                .iter()
                .take_while(|e| e.0[0] == first[0])
                .count();
        let mut common = first.len();
        for e in &rest[from + 1..to] {
            common = first[..common]
                .iter()
                .zip(e.0)
                .take_while(|(a, b)| a == b)
                .count();
        }
        groups.push((from, to, common));
        from = to;
    }
    out.push(groups.len() as u8);
    let mut slots = Vec::new();
    for &(from, _, common) in &groups {
        out.extend_from_slice(&rest[from].0[..common]);
        out.push(0);
        slots.push(out.len());
        out.extend_from_slice(&[0; 5]);
    }
    for (&(from, to, common), slot) in groups.iter().zip(slots) {
        let mut at = out.len() as u64;
        for (k, byte) in out[slot..slot + 5].iter_mut().enumerate() {
            *byte = (at & 0x7F) as u8 | if k < 4 { 0x80 } else { 0 };
            at >>= 7;
        }
        let children: Vec<(&[u8], u64)> = rest[from..to]
            .iter()
            .map(|(name, address)| (&name[common..], *address))
            .collect();
        trie_node(out, &children);
    }
}

fn uleb(out: &mut Vec<u8>, mut v: u64) {
    loop {
        let byte = (v & 0x7F) as u8;
        v >>= 7;
        out.push(byte | if v > 0 { 0x80 } else { 0 });
        if v == 0 {
            break;
        }
    }
}

/// A chained-fixups table (`dyld_chained_fixups_header`) for `segments` segments with no fixups and no
/// imports.
fn fixups(segments: u32) -> Vec<u8> {
    let mut b = W(Vec::new(), 0);
    for v in [0, 32, 56, 56, 0, 1, 0] {
        // version, starts offset, imports offset, symbols offset, import count, format, symbol format
        b.u32(v);
    }
    b.pad_to(32);
    b.u32(segments);
    for _ in 0..segments {
        b.u32(0); // no fixups in this one
    }
    b.pad_to(FIXUPS_SIZE as usize);
    b.0
}

// ---- The ad-hoc code signature ------------------------------------------------------------------------

const IDENT: &[u8] = b"pelago\0";
const CD_HEADER: usize = 88;
const HASH_PAGE: usize = 4096;

fn signature_len(code_limit: u64) -> u64 {
    let pages = (code_limit as usize).div_ceil(HASH_PAGE);
    (20 + CD_HEADER + IDENT.len() + 32 * pages) as u64
}

/// How much of a file one thread of [`sign_file`] holds at a time.
const SIGN_CHUNK: usize = 1 << 20;

/// Signs a Mach-O file that was written with room for its signature: the pages are read back and hashed on every
/// processor, a piece at a time, so a large embedded file takes no memory.
pub fn sign_file(path: &std::path::Path) -> std::io::Result<()> {
    use std::io::{Error, Read, Seek, SeekFrom, Write};
    let bad = || Error::other("not an image this compiler wrote");
    let mut file = std::fs::File::options().read(true).write(true).open(path)?;
    let mut head = vec![0; CODE_AT as usize];
    file.read_exact(&mut head)?;
    let word = |at: usize| -> std::io::Result<u32> {
        let b = head.get(at..at + 4).ok_or_else(bad)?;
        Ok(u32::from_le_bytes(b.try_into().map_err(|_| bad())?))
    };
    let (mut at, mut text_size, mut signed) = (32, 0, None);
    for _ in 0..word(16)? {
        let (command, size) = (word(at)?, word(at + 4)? as usize);
        // LC_SEGMENT_64 of `__TEXT`: its size in memory. LC_CODE_SIGNATURE: where the signature goes.
        if command == 0x19 && head.get(at + 8..at + 14) == Some(b"__TEXT") {
            text_size = u64::from(word(at + 32)?) | u64::from(word(at + 36)?) << 32;
        }
        if command == 0x1D {
            signed = Some(word(at + 8)? as usize);
        }
        at += size;
    }
    let limit = signed.ok_or_else(bad)?;
    let program = word(12)? == 2; // MH_EXECUTE
    let mut hashes = vec![0; limit.div_ceil(HASH_PAGE) * 32];
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let share = hashes.len().div_ceil(32).div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        let workers: Vec<_> = hashes
            .chunks_mut(share * 32)
            .enumerate()
            .map(|(k, out)| {
                scope.spawn(move || -> std::io::Result<()> {
                    let from = k * share * HASH_PAGE;
                    let mut file = std::fs::File::open(path)?;
                    file.seek(SeekFrom::Start(from as u64))?;
                    let mut buf = vec![0; SIGN_CHUNK];
                    let mut left = (out.len() / 32 * HASH_PAGE).min(limit - from);
                    for out in out.chunks_mut(SIGN_CHUNK / HASH_PAGE * 32) {
                        let n = left.min(SIGN_CHUNK);
                        file.read_exact(&mut buf[..n])?;
                        for (page, hash) in buf[..n].chunks(HASH_PAGE).zip(out.chunks_mut(32)) {
                            hash.copy_from_slice(&sha256(page));
                        }
                        left -= n;
                    }
                    Ok(())
                })
            })
            .collect();
        workers
            .into_iter()
            .try_for_each(|w| w.join().map_err(|_| bad())?)
    })?;
    file.seek(SeekFrom::Start(limit as u64))?;
    file.write_all(&signature(&hashes, limit, text_size, program))
}

/// A signature blob (all numbers big-endian) with one `CodeDirectory` for the `limit` bytes before it, whose
/// pages hash to `hashes`; `text_size` is the size of the `__TEXT` segment.
fn signature(hashes: &[u8], limit: usize, text_size: u64, program: bool) -> Vec<u8> {
    let pages = hashes.len() / 32;
    let cd_len = CD_HEADER + IDENT.len() + 32 * pages;
    let mut b: Vec<u8> = Vec::new();
    let be32 = |b: &mut Vec<u8>, v: u32| b.extend_from_slice(&v.to_be_bytes());
    let be64 = |b: &mut Vec<u8>, v: u64| b.extend_from_slice(&v.to_be_bytes());
    // SuperBlob: magic, length, count; one index entry (slot 0, the code directory) at offset 20.
    be32(&mut b, 0xFADE_0CC0);
    be32(&mut b, (20 + cd_len) as u32);
    be32(&mut b, 1);
    be32(&mut b, 0);
    be32(&mut b, 20);
    // CodeDirectory.
    be32(&mut b, 0xFADE_0C02);
    be32(&mut b, cd_len as u32);
    be32(&mut b, 0x0002_0400); // version
    be32(&mut b, 0x0002_0002); // CS_ADHOC | CS_LINKER_SIGNED
    be32(&mut b, (CD_HEADER + IDENT.len()) as u32); // hash offset
    be32(&mut b, CD_HEADER as u32); // identifier offset
    be32(&mut b, 0); // special slots
    be32(&mut b, pages as u32);
    be32(&mut b, limit as u32); // code limit
    b.push(32); // hash size
    b.push(2); // SHA-256
    b.push(0); // platform
    b.push(12); // log2 of the page size
    be32(&mut b, 0); // spare
    be32(&mut b, 0); // scatter offset
    be32(&mut b, 0); // team offset
    be32(&mut b, 0); // spare
    be64(&mut b, 0); // code limit, 64 bits
    be64(&mut b, 0); // executable segment: file offset
    be64(&mut b, text_size); // its size
    be64(&mut b, u64::from(program)); // CS_EXECSEG_MAIN_BINARY
    debug_assert_eq!(b.len(), 20 + CD_HEADER);
    b.extend_from_slice(IDENT);
    b.extend_from_slice(hashes);
    b
}

/// SHA-256 (FIPS 180-4), with the processor's own instructions where it has them: a large program is hashed page by
/// page on every build.
fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let whole = data.len() - data.len() % 64;
    let compress = compression();
    compress(&mut h, &data[..whole]);
    let mut end = [0u8; 128];
    let rest = data.len() - whole;
    end[..rest].copy_from_slice(&data[whole..]);
    end[rest] = 0x80;
    let len = if rest < 56 { 64 } else { 128 };
    end[len - 8..len].copy_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    compress(&mut h, &end[..len]);
    let mut out = [0u8; 32];
    for (o, x) in out.chunks_mut(4).zip(h) {
        o.copy_from_slice(&x.to_be_bytes());
    }
    out
}

/// Mixes whole 64-byte blocks into the state.
type Compress = fn(&mut [u32; 8], &[u8]);

fn compression() -> Compress {
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sha")
        && std::arch::is_x86_feature_detected!("ssse3")
        && std::arch::is_x86_feature_detected!("sse4.1")
    {
        // SAFETY: the processor was just asked for each feature the function is compiled with.
        return |h, blocks| unsafe { compress_x86(h, blocks) };
    }
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("sha2") {
        // SAFETY: as above.
        return |h, blocks| unsafe { compress_a64(h, blocks) };
    }
    compress_plain
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn compress_plain(h: &mut [u32; 8], blocks: &[u8]) {
    for block in blocks.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, c) in block.chunks(4).enumerate() {
            w[i] = u32::from_be_bytes([c[0], c[1], c[2], c[3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *x = x.wrapping_add(y);
        }
    }
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sha,ssse3,sse4.1")]
unsafe fn compress_x86(h: &mut [u32; 8], blocks: &[u8]) {
    use std::arch::x86_64::*;
    // The instructions want the state as ABEF and CDGH.
    let abcd = _mm_shuffle_epi32(_mm_loadu_si128(h.as_ptr().cast()), 0xB1);
    let efgh = _mm_shuffle_epi32(_mm_loadu_si128(h.as_ptr().add(4).cast()), 0x1B);
    let mut abef = _mm_alignr_epi8(abcd, efgh, 8);
    let mut cdgh = _mm_blend_epi16(efgh, abcd, 0xF0);
    let swap = _mm_set_epi64x(0x0c0d_0e0f_0809_0a0b, 0x0405_0607_0001_0203);
    for block in blocks.as_chunks::<64>().0 {
        let (was_abef, was_cdgh) = (abef, cdgh);
        let mut w: [__m128i; 4] = std::array::from_fn(|i| {
            _mm_shuffle_epi8(_mm_loadu_si128(block.as_ptr().add(16 * i).cast()), swap)
        });
        // Sixteen groups of four rounds; from the fifth on, the four words are made from the last sixteen.
        for i in 0..16 {
            if i >= 4 {
                let mixed = _mm_add_epi32(
                    _mm_sha256msg1_epu32(w[i % 4], w[(i + 1) % 4]),
                    _mm_alignr_epi8(w[(i + 3) % 4], w[(i + 2) % 4], 4),
                );
                w[i % 4] = _mm_sha256msg2_epu32(mixed, w[(i + 3) % 4]);
            }
            let k = _mm_loadu_si128(K.as_ptr().add(4 * i).cast());
            let sum = _mm_add_epi32(w[i % 4], k);
            cdgh = _mm_sha256rnds2_epu32(cdgh, abef, sum);
            abef = _mm_sha256rnds2_epu32(abef, cdgh, _mm_shuffle_epi32(sum, 0x0E));
        }
        abef = _mm_add_epi32(abef, was_abef);
        cdgh = _mm_add_epi32(cdgh, was_cdgh);
    }
    let feba = _mm_shuffle_epi32(abef, 0x1B);
    let dchg = _mm_shuffle_epi32(cdgh, 0xB1);
    _mm_storeu_si128(h.as_mut_ptr().cast(), _mm_blend_epi16(feba, dchg, 0xF0));
    _mm_storeu_si128(h.as_mut_ptr().add(4).cast(), _mm_alignr_epi8(dchg, feba, 8));
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "sha2")]
unsafe fn compress_a64(h: &mut [u32; 8], blocks: &[u8]) {
    use std::arch::aarch64::*;
    let mut abcd = vld1q_u32(h.as_ptr());
    let mut efgh = vld1q_u32(h.as_ptr().add(4));
    for block in blocks.as_chunks::<64>().0 {
        let (was_abcd, was_efgh) = (abcd, efgh);
        let mut w: [uint32x4_t; 4] = std::array::from_fn(|i| {
            vreinterpretq_u32_u8(vrev32q_u8(vld1q_u8(block.as_ptr().add(16 * i))))
        });
        for i in 0..16 {
            if i >= 4 {
                let mixed = vsha256su0q_u32(w[i % 4], w[(i + 1) % 4]);
                w[i % 4] = vsha256su1q_u32(mixed, w[(i + 2) % 4], w[(i + 3) % 4]);
            }
            let sum = vaddq_u32(w[i % 4], vld1q_u32(K.as_ptr().add(4 * i)));
            let before = abcd;
            abcd = vsha256hq_u32(abcd, efgh, sum);
            efgh = vsha256h2q_u32(efgh, before, sum);
        }
        abcd = vaddq_u32(abcd, was_abcd);
        efgh = vaddq_u32(efgh, was_efgh);
    }
    vst1q_u32(h.as_mut_ptr(), abcd);
    vst1q_u32(h.as_mut_ptr().add(4), efgh);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// The processor's instructions and the plain code agree, at every length around the block boundaries.
    #[test]
    fn sha256_is_the_same_with_and_without_instructions() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7 + i / 251) as u8).collect();
        for blocks in [0, 1, 2, 5, 78] {
            let start = [1, 2, 3, 4, 5, 6, 7, 8];
            let (mut a, mut b) = (start, start);
            compression()(&mut a, &data[..64 * blocks]);
            compress_plain(&mut b, &data[..64 * blocks]);
            assert_eq!(a, b, "{blocks} blocks");
        }
    }

    #[test]
    fn sha256_matches_the_standard_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(
                b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
            )),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    /// `dyld` reads as many load commands as the header counts: one short and it never sees the last,
    /// the code signature.
    #[test]
    fn the_header_counts_every_load_command() {
        let word = |f: &[u8], at: usize| u32::from_le_bytes(f[at..at + 4].try_into().unwrap());
        let asm = || {
            let mut a = super::super::a64::Asm::default();
            a.code = vec![0xC0, 0x03, 0x5F, 0xD6];
            a
        };
        let dylib = Dylib {
            name: "libx.dylib".to_string(),
            exports: vec![("f".to_string(), 0)],
        };
        let imports = [("libc.dylib".to_string(), "abs".to_string())];
        let (none, blob) = (Blob::default(), Blob::default());
        for image in [
            write_a64(&asm(), &blob, &none, 0, &[], &[]),
            write_a64(&asm(), &blob, &none, 0, &imports, &["@loader_path".into()]),
            write_a64_dylib(&asm(), &blob, &none, 0, &[], &[], &dylib),
            write_a64_dylib(&asm(), &blob, &none, 0, &imports, &[], &dylib),
        ] {
            let image = image.unwrap();
            let (mut at, mut last) = (32, 0);
            for _ in 0..word(&image, 16) {
                last = word(&image, at);
                if last == 0x2 {
                    assert_eq!(word(&image, at + 8) % 8, 0, "the symbol table is aligned");
                }
                at += word(&image, at + 4) as usize;
            }
            assert_eq!(at, 32 + word(&image, 20) as usize);
            assert_eq!(last, 0x1D); // LC_CODE_SIGNATURE
        }
    }
}
