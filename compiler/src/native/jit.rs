//! The tiered runtime's engine (x86-64 Linux first): a program compiled function by function into
//! executable memory it owns, calling its functions through a table so a function can be replaced by
//! better code without touching the code that calls it.
//!
//! The memory is a window of address space ([`super::load::reserve`]):
//!
//! ```text
//!   ro      constants: strings, stop messages (grows while functions are compiled; the host writes it)
//!   data    the runtime's state, the program's static data, the function table, the counters, zeroed space
//!   code    the runtime, then one chunk per compiled function (append only, never modified)
//! ```
//!
//! Code is written while its pages are writable and executed only after they are made executable (W^X:
//! no page is ever both). A chunk is compiled against the runtime already in memory: its calls into the
//! runtime are absolute (`Asm::chunk_after`), and its calls to other functions go through the table
//! (`call [rip + slot]`). A function is replaced by storing the address of its new code in its slot.
//!
//! **Tiers.** Tier 1 is the unoptimised IR with every value in a frame slot and a counter that the
//! function adds one to on entry. A thread of the host reads the counters; a function that has been
//! called often enough is compiled again from the optimised module (the same pipeline `build` uses) and
//! its slot is switched to the new code, so the next call, from anywhere, runs it. Nothing speculates,
//! so no code is ever thrown away or has to hand its frame back to an older tier.
//!
//! **Semantics.** They are the IR's, so they do not depend on the tier: a tier only changes how the
//! same operations are compiled. The optimised module must have the same static data as the first one
//! (the optimiser never changes it); if it does not, tier 2 is not used.
//!
//! A running activation is never replaced (a long loop inside one call stays in the tier it started
//! in): moving a frame into optimised code needs a map between two different IRs, which the optimiser
//! does not keep.

use super::elf::Blob;
use super::gen::used_files;
use super::load::{protect, WINDOW_SIZE};
// The engine runs the host's own code: one code generator per architecture.
use super::Os;
#[cfg(target_arch = "aarch64")]
use super::{
    a64::{Asm, Sect, SectAddrs},
    gen_a64::Gen,
    rt_a64::{self as rt_arch, Runtime},
};
#[cfg(target_arch = "x86_64")]
use super::{
    gen::Gen,
    rt::{self as rt_arch, Runtime},
    x86::{Asm, Sect, SectAddrs},
};
use crate::ir::Module;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

// What memory is protected in: Apple Silicon has 16 KiB pages.
const PAGE: u64 = if cfg!(target_os = "macos") {
    0x4000
} else {
    0x1000
};
#[cfg(windows)]
const HOST_OS: Os = Os::Windows;
#[cfg(target_os = "linux")]
const HOST_OS: Os = Os::Linux;
#[cfg(target_os = "macos")]
const HOST_OS: Os = Os::MacOs;
/// Bytes of the import address table (Windows): every system function the runtime calls has a word.
#[cfg(windows)]
const IDATA_BYTES: u64 = super::pe::iat_slot(super::rt::IMPORTS.len() - 1) as u64 + 16;
#[cfg(not(windows))]
const IDATA_BYTES: u64 = 0;

/// Looks up the system functions the runtime calls and writes their addresses where its calls expect them.
#[cfg(windows)]
fn fill_imports(idata_at: u64) -> Result<(), String> {
    extern "system" {
        fn GetModuleHandleA(name: *const u8) -> isize;
        fn LoadLibraryA(name: *const u8) -> isize;
        fn GetProcAddress(module: isize, name: *const u8) -> usize;
    }
    // SAFETY: plain lookups with zero-terminated names; the words are inside the data pages made writable
    // by the caller.
    unsafe {
        let kernel = GetModuleHandleA(b"kernel32.dll\0".as_ptr());
        let advapi = LoadLibraryA(b"advapi32.dll\0".as_ptr());
        if kernel == 0 || advapi == 0 {
            return Err("cannot find the system libraries".into());
        }
        let last = super::rt::IMPORTS.len() - 1;
        for (i, name) in super::rt::IMPORTS.iter().enumerate() {
            let cname = format!("{name}\0");
            let addr = GetProcAddress(if i == last { advapi } else { kernel }, cname.as_ptr());
            if addr == 0 {
                return Err(format!("the system has no function `{name}`"));
            }
            let word = (idata_at + u64::from(super::pe::iat_slot(i))) as *mut usize;
            std::ptr::write_unaligned(word, addr);
        }
    }
    Ok(())
}
const PROT_R: i32 = 1;
const PROT_W: i32 = 2;
const PROT_X: i32 = 4;
/// Room for constants (the data the lowering makes is in `data`; this is for strings and messages).
const RO_CAPACITY: u64 = 8 << 20;
/// Functions the table has room for beyond the module's own (code the optimiser makes later).
const SPARE_SLOTS: usize = 256;
/// Calls after which a function is compiled again (`PELAGO_TIER2_AFTER` overrides it).
const HOT_CALLS: u32 = 1000;
/// Iterations of a loop after which its optimised variant is compiled (`PELAGO_OSR_AFTER` overrides it).
const OSR_ITERATIONS: u64 = 50_000;

/// A word of the program's data area that the program and the engine both use. `at` is inside the
/// window, 8-byte aligned, and writable for as long as the engine lives.
fn word<'a>(at: u64) -> &'a AtomicU64 {
    // SAFETY: as above; every access from the host is atomic.
    unsafe { &*(at as *const AtomicU64) }
}

fn up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// The functions `root` can call or take the address of, in module order.
fn reachable(m: &Module, root: usize) -> Vec<usize> {
    use crate::ir::Op;
    let mut seen = vec![false; m.funcs.len()];
    seen[root] = true;
    let mut stack = vec![root];
    while let Some(x) = stack.pop() {
        let f = &m.funcs[x];
        for &i in f.blocks.iter().flat_map(|b| b.insts.iter()) {
            if let Op::Call(c, _) | Op::FuncAddr(c) = &f.insts[i].op {
                if !seen[c.0 as usize] {
                    seen[c.0 as usize] = true;
                    stack.push(c.0 as usize);
                }
            }
        }
    }
    (0..m.funcs.len()).filter(|i| seen[*i]).collect()
}

/// Lays out a window: constants at `base`, then the data (and on Windows the import table), then the
/// code. The data and what comes before it are made writable and the data copied in. Gives where the
/// data, the import table and the code are.
fn map_data(base: u64, data: &Blob, bss: usize) -> Result<(u64, u64, u64), String> {
    let data_at = base + RO_CAPACITY;
    let data_len = data.bytes.len() as u64 + bss as u64;
    // Windows: the words the runtime's calls into the system go through (the import address table).
    let idata_at = up(data_at + data_len, PAGE);
    let idata_len = if cfg!(windows) {
        up(IDATA_BYTES, PAGE)
    } else {
        0
    };
    let code_at = up(idata_at + idata_len, 0x1_0000);
    if code_at + (1 << 20) > base + WINDOW_SIZE {
        return Err("the program's data does not fit its window".into());
    }
    protect(base, code_at - base, PROT_R | PROT_W)?;
    // SAFETY: the data pages were just made writable inside our window; the blob fits (checked above).
    unsafe {
        std::ptr::copy_nonoverlapping(data.bytes.as_ptr(), data_at as *mut u8, data.bytes.len());
    }
    #[cfg(windows)]
    fill_imports(idata_at)?;
    Ok((data_at, idata_at, code_at))
}

/// Compiles a whole program into the window at `base`, as `build` compiles it (callees before callers, so
/// that a call knows what its callee writes; direct calls), and gives the address of its start. Nothing
/// runs. This is what a `build --jit` executable does when it starts. `process` is as in [`JitOptions`].
pub fn load_whole(m: &Module, base: u64, process: bool) -> Result<usize, String> {
    load_whole_with(m, base, process, &[], |_, _| Ok(()))
}

/// Where the files of a program are aligned to, in the window and in the executable that carries them, so that
/// their pages can be mapped from it.
pub const FILE_ALIGN: u64 = if cfg!(target_arch = "aarch64") {
    0x1_0000
} else {
    PAGE
};

/// [`load_whole`] for a program whose embedded files are elsewhere: `files` gives the number and length of each
/// such data block, and `fill` puts the contents of the block at `files[i]` at the address it gets.
pub fn load_whole_with(
    m: &Module,
    base: u64,
    process: bool,
    files: &[(u32, u64)],
    mut fill: impl FnMut(usize, u64) -> Result<(), String>,
) -> Result<usize, String> {
    if !process && super::uses_process(m) {
        return Err(super::PROCESS_REFUSED.to_string());
    }
    let main_fn = m
        .funcs
        .iter()
        .position(|f| f.name == "main")
        .ok_or("no function `main`")?;
    let mut g = Gen::new(m);
    #[cfg(all(windows, target_arch = "x86_64"))]
    {
        g.win = true;
    }
    // As `build`, whatever the environment of the program says: its variables are not the compiler's.
    g.limit = Some(usize::MAX);
    g.quiet = true;
    let main_label = g.funcs[main_fn];
    let rt = rt_arch::emit_for(
        &mut g.a,
        &mut g.ro,
        &mut g.data,
        main_label,
        false,
        HOST_OS,
        super::Uses::of_for(m, HOST_OS),
        &used_files(m),
    );
    g.rt = Some(rt);
    let mut bss = g.place_data(!cfg!(windows));
    // The files go after everything else, each on pages of its own.
    let mut end = g.data.bytes.len() as u64 + bss as u64;
    let mut at = Vec::with_capacity(files.len());
    for &(block, len) in files {
        let start = up(end, FILE_ALIGN);
        end = start
            .checked_add(len)
            .filter(|&e| e < WINDOW_SIZE && len < WINDOW_SIZE)
            .ok_or("the program's data does not fit its window")?;
        let off = g.data_off.get_mut(block as usize).ok_or("no such data")?;
        *off = u32::try_from(start).map_err(|_| "the program's data does not fit its window")?;
        at.push(start);
    }
    if !files.is_empty() {
        bss = (up(end, FILE_ALIGN) - g.data.bytes.len() as u64) as usize;
    }
    let mut sets: Vec<Option<super::mir::RegSet>> = vec![None; m.funcs.len()];
    let mut mfuncs: Vec<Option<super::mir::MFunc>> = (0..m.funcs.len()).map(|_| None).collect();
    for i in super::clobber::order(m) {
        let (mf, w) = g.prepare(&m.funcs[i], &sets)?;
        sets[i] = Some(w);
        mfuncs[i] = Some(mf);
    }
    for (i, mf) in mfuncs.into_iter().enumerate() {
        let mf = mf.ok_or("a function was not prepared")?;
        #[cfg(target_arch = "x86_64")]
        super::gen::align_function(&mut g.a, &m.funcs[i].name, &mf);
        #[cfg(target_arch = "aarch64")]
        g.a.align(16);
        g.function(i, mf);
    }
    #[cfg(target_arch = "x86_64")]
    g.stop_stubs();
    if g.ro.bytes.len() as u64 > RO_CAPACITY {
        return Err("out of room for constants".into());
    }
    let (data_at, idata_at, code_at) = map_data(base, &g.data, bss)?;
    for (i, &start) in at.iter().enumerate() {
        fill(i, data_at + start)?;
    }
    // SAFETY: the constants' pages are writable and large enough (checked above).
    unsafe {
        std::ptr::copy_nonoverlapping(g.ro.bytes.as_ptr(), base as *mut u8, g.ro.bytes.len());
    }
    let code = g.a.finish(SectAddrs {
        front: (0, 0),
        text: code_at,
        rodata: base,
        data: data_at,
        idata: idata_at,
    })?;
    let len = up(code.len().max(1) as u64, PAGE);
    if code_at + len > base + WINDOW_SIZE {
        return Err("out of room for code".into());
    }
    protect(code_at, len, PROT_R | PROT_W)?;
    // SAFETY: the pages are in our window and writable until the protect below.
    unsafe { std::ptr::copy_nonoverlapping(code.as_ptr(), code_at as *mut u8, code.len()) };
    protect(code_at, len, PROT_R | PROT_X)?;
    // The constants are never written again.
    protect(base, RO_CAPACITY, PROT_R)?;
    Ok(code_at as usize)
}

/// What every chunk is compiled against.
struct Shared {
    rt: Runtime,
    rt_asm: Asm,
    ro: Blob,
    /// Bytes of `ro` already in memory.
    ro_written: usize,
    data_off: Vec<u32>,
    ro_at: u64,
    data_at: u64,
    code_at: u64,
    /// Where the next chunk goes (page aligned).
    cursor: u64,
    end: u64,
    /// Offsets in `.data` of the function table and of the entry counters.
    slots: u32,
    counters: u32,
    /// Where the system's functions are (Windows; 0 elsewhere).
    idata_at: u64,
}

impl Shared {
    /// Writes `bytes` at the cursor, makes them executable and moves the cursor to the next page.
    fn install(&mut self, bytes: &[u8]) -> Result<u64, String> {
        let at = self.cursor;
        let len = up(bytes.len().max(1) as u64, PAGE);
        if at + len > self.end {
            return Err("out of room for code".into());
        }
        protect(at, len, PROT_R | PROT_W)?;
        // SAFETY: the pages are in our window and writable until the protect below.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        protect(at, len, PROT_R | PROT_X)?;
        self.cursor = at + len;
        Ok(at)
    }

    /// Copies the constants added since the last time into memory.
    fn sync_ro(&mut self) -> Result<(), String> {
        let n = self.ro.bytes.len();
        if n as u64 > RO_CAPACITY {
            return Err("out of room for constants".into());
        }
        // SAFETY: the constants area is inside the window and writable.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.ro.bytes[self.ro_written..].as_ptr(),
                (self.ro_at + self.ro_written as u64) as *mut u8,
                n - self.ro_written,
            );
        }
        self.ro_written = n;
        Ok(())
    }

    fn slot_addr(&self, slot: u32) -> *mut u64 {
        (self.data_at + u64::from(self.slots) + 8 * u64::from(slot)) as *mut u64
    }

    fn counter_addr(&self, slot: u32) -> *const u32 {
        (self.data_at + u64::from(self.counters) + 4 * u64::from(slot)) as *const u32
    }

    /// Compiles function `fi` of `m` into a chunk of its own and puts it in table entry `slot`.
    /// `slot_map` gives the entry of each function of `m` (empty: its own number); `limit` is the
    /// registers the allocator may use; `count` adds the entry counter.
    fn compile(
        &mut self,
        m: &Module,
        fi: usize,
        slot: u32,
        slot_map: &[u32],
        limit: Option<usize>,
        count: bool,
    ) -> Result<u64, String> {
        let mut g = Gen::new_in(m, Asm::chunk_after(&self.rt_asm, self.code_at));
        #[cfg(target_arch = "x86_64")]
        {
            g.a.pad_jumps = true;
        }
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            g.win = true;
        }
        g.rt = Some(self.rt.clone());
        g.data_off = self.data_off.clone();
        g.slots = Some(self.slots);
        g.limit = limit;
        g.slot_map = slot_map.to_vec();
        g.counter = count.then(|| self.counters + 4 * slot);
        g.ro = std::mem::take(&mut self.ro);
        let none = vec![None; m.funcs.len()];
        let prepared = g.prepare(&m.funcs[fi], &none);
        let Ok((mf, _)) = prepared else {
            self.ro = std::mem::take(&mut g.ro);
            return Err(prepared.err().unwrap_or_default());
        };
        g.function(fi, mf);
        // x86-64 shares the stop routines of the module; AArch64 puts each function's own after it.
        #[cfg(target_arch = "x86_64")]
        g.stop_stubs();
        self.ro = std::mem::take(&mut g.ro);
        let chunk = std::mem::take(&mut g.a);
        let start = chunk
            .label_offset(g.funcs[fi])
            .ok_or("the function was not emitted")? as u64;
        let addrs = SectAddrs {
            front: (0, 0),
            text: self.cursor,
            rodata: self.ro_at,
            data: self.data_at,
            idata: self.idata_at,
        };
        let code = chunk.finish(addrs)?;
        // The constants first: the code may name what this function just added.
        self.sync_ro()?;
        let at = self.install(&code)?;
        if let Some(dir) = std::env::var_os("PELAGO_JIT_DUMP") {
            // For disassembly: `objdump -D -b binary -m i386:x86-64 --adjust-vma=<address> <file>`.
            let name = format!(
                "{}/{:x}-{}.bin",
                dir.to_string_lossy(),
                at,
                m.funcs[fi].name
            );
            let _ = std::fs::write(name, &code);
        }
        let entry = at + start;
        // After the code is in place, so a thread that sees the entry sees the code.
        word(self.slot_addr(slot) as u64).store(entry, Ordering::Release);
        Ok(entry)
    }
}

/// How the engine compiles.
#[derive(Clone, Copy, Debug)]
pub struct JitOptions {
    /// Registers per class for tier 1 (0 keeps every value in a frame slot).
    pub limit: usize,
    /// Count calls and replace hot functions with optimised code.
    pub tiered: bool,
    /// The caller gives the start-up block, so the program may use arguments, files and its exit status.
    pub process: bool,
}

/// A program in memory.
pub struct Jit {
    m1: Module,
    /// The functions as they were (no counting code) with the loop variants: what the optimiser starts from.
    base: Option<Module>,
    /// The loops that can move to optimised code, and whether each has.
    osr: Vec<crate::ir::opt::osr::OsrLoop>,
    sh: Shared,
    /// Tier of each table entry: 0 not compiled, 1 baseline, 2 optimised.
    tier: Vec<u8>,
    /// The functions of `m1` the program can reach (the entries that count).
    live: Vec<usize>,
    /// The optimised module and the entry of each of its functions, built when the first function is hot.
    m2: Option<(Module, Vec<u32>)>,
    /// Entries given out so far (functions of `m1` first, then the ones only the optimised module has).
    next_slot: u32,
    gave_up: bool,
    opts: JitOptions,
    verbose: bool,
    /// The program's entry: the runtime's start.
    pub entry: usize,
}

impl Jit {
    /// Maps the runtime, the data and a first compile of every function `main` can reach. Nothing runs.
    /// `base` comes from [`super::load::reserve`].
    pub fn start(plain: &Module, base: u64, opts: JitOptions) -> Result<Jit, String> {
        let mut plain = plain.clone();
        crate::ir::opt::baseline(&mut plain);
        // With tiers, the loops get counters and optimised variants (see `ir::opt::osr`).
        let planned = opts.tiered.then(|| crate::ir::opt::osr::plan(&plain));
        let m = planned.as_ref().map_or(&plain, |p| &p.baseline);
        if !opts.process && super::uses_process(m) {
            return Err(super::PROCESS_REFUSED.to_string());
        }
        let main_fn = m
            .funcs
            .iter()
            .position(|f| f.name == "main")
            .ok_or("no function `main`")?;
        let mut g = Gen::new(m);
        #[cfg(all(windows, target_arch = "x86_64"))]
        {
            g.win = true;
        }
        let main_label = g.funcs[main_fn];
        let rt = rt_arch::emit_for(
            &mut g.a,
            &mut g.ro,
            &mut g.data,
            main_label,
            false,
            HOST_OS,
            super::Uses::ALL,
            &used_files(m),
        );
        g.rt = Some(rt.clone());
        let nslots = m.funcs.len() + SPARE_SLOTS;
        let slots = g.data.add_zero(8 * nslots, 8);
        let counters = g.data.add_zero(4 * nslots, 8);
        let bss = g.place_data(!cfg!(windows));
        // `_start` calls `main` straight; here that call lands on a jump through the table.
        #[cfg(target_arch = "x86_64")]
        {
            g.a.align(16, 15);
            g.a.bind(main_label);
            g.a.jmp_mem_sect(Sect::Data, slots + 8 * main_fn as u32);
        }
        #[cfg(target_arch = "aarch64")]
        {
            g.a.align(16);
            g.a.bind(main_label);
            g.a.load_sect(super::a64::X16, Sect::Data, slots + 8 * main_fn as u32);
            g.a.br(super::a64::X16);
        }

        let (data_at, idata_at, code_at) = map_data(base, &g.data, bss)?;
        let ro_at = base;
        let addrs = SectAddrs {
            front: (0, 0),
            text: code_at,
            rodata: ro_at,
            data: data_at,
            idata: idata_at,
        };
        let rt_code = g.a.finish(addrs)?;
        let mut sh = Shared {
            rt,
            rt_asm: std::mem::take(&mut g.a),
            ro: std::mem::take(&mut g.ro),
            ro_written: 0,
            data_off: std::mem::take(&mut g.data_off),
            ro_at,
            data_at,
            code_at,
            cursor: code_at,
            end: base + WINDOW_SIZE,
            slots,
            counters,
            idata_at,
        };
        sh.install(&rt_code)?;
        let live = reachable(m, main_fn);
        let mut tier = vec![0u8; nslots];
        for &fi in &live {
            sh.compile(m, fi, fi as u32, &[], Some(opts.limit), opts.tiered)?;
            tier[fi] = 1;
        }
        sh.sync_ro()?;
        Ok(Jit {
            m1: m.clone(),
            base: planned.as_ref().map(|p| p.base.clone()),
            osr: planned
                .as_ref()
                .map(|p| p.loops.clone())
                .unwrap_or_default(),
            entry: code_at as usize,
            sh,
            tier,
            live,
            m2: None,
            next_slot: m.funcs.len() as u32,
            gave_up: false,
            opts,
            verbose: std::env::var_os("PELAGO_TIER_VERBOSE").is_some(),
        })
    }

    /// Compiles every function and every loop variant as optimised code now, before the program runs (for
    /// tests: what the thread does at some point, done at the first moment).
    pub fn force_tier2(&mut self) -> Result<(), String> {
        for fi in self.live.clone() {
            self.promote(fi)?;
        }
        for l in self.osr.clone() {
            if self.tier[l.variant] != 0 {
                continue;
            }
            self.promote(l.variant)?;
            self.publish_variant(&l);
        }
        Ok(())
    }

    fn data_word(&self, block: u32) -> &'static AtomicU64 {
        word(self.sh.data_at + u64::from(self.sh.data_off[block as usize]))
    }

    /// Stores a compiled variant's address where its loop looks for it.
    fn publish_variant(&self, l: &crate::ir::opt::osr::OsrLoop) {
        let entry = word(self.sh.slot_addr(l.variant as u32) as u64).load(Ordering::Relaxed);
        self.data_word(l.target).store(entry, Ordering::Release);
    }

    /// Hands the engine to a thread of its own that watches the counters and compiles what is hot. The
    /// program runs meanwhile; the thread ends with the process.
    pub fn watch(self) {
        if !self.opts.tiered {
            return;
        }
        fn setting<T: std::str::FromStr>(name: &str, or: T) -> T {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(or)
        }
        let hot = setting("PELAGO_TIER2_AFTER", HOT_CALLS);
        let after = setting("PELAGO_OSR_AFTER", OSR_ITERATIONS);
        let mut jit = self;
        let _ = std::thread::Builder::new()
            .name("pelago-tier2".into())
            .stack_size(256 << 20)
            .spawn(move || {
                // Often at first; a program that has run a while with nothing new to do is looked
                // at less, so that a long-lived one is not woken a thousand times a second.
                let mut idle = 0u32;
                while !jit.gave_up {
                    let wait = if idle < 200 { 1 } else { 10 };
                    std::thread::sleep(std::time::Duration::from_millis(wait));
                    // A bug in the code generator must not take the program down: the code that runs stays.
                    let worked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        jit.poll(hot, after)
                    }));
                    match worked {
                        Ok(true) => idle = 0,
                        Ok(false) => idle = idle.saturating_add(1),
                        Err(_) => return,
                    }
                }
            });
    }

    /// Looks at the counters once and compiles the functions that passed `hot` calls and the loops that
    /// passed `after` iterations. Gives whether there was anything to compile.
    fn poll(&mut self, hot: u32, after: u64) -> bool {
        let mut worked = false;
        for k in 0..self.osr.len() {
            let l = self.osr[k].clone();
            if self.tier[l.variant] != 0
                || self.data_word(l.counter).load(Ordering::Relaxed) < after
                || !self.allowed(&self.m1.funcs[l.func].name)
            {
                continue;
            }
            worked = true;
            match self.promote(l.variant) {
                Ok(()) => {
                    self.publish_variant(&l);
                    if self.verbose {
                        eprintln!(
                            "[tier] loop of {} -> tier 2 (OSR)",
                            self.m1.funcs[l.func].name
                        );
                    }
                }
                Err(e) => {
                    if self.verbose {
                        eprintln!("[tier] loop of {}: {e}", self.m1.funcs[l.func].name);
                    }
                    self.tier[l.variant] = 3;
                }
            }
        }
        let live = self.live.clone();
        for fi in live {
            if self.tier[fi] != 1 {
                continue;
            }
            // SAFETY: the counter is a 4-byte word in the data area; the program only adds to it.
            let counter = unsafe { &*(self.sh.counter_addr(fi as u32) as *const AtomicU32) };
            let calls = counter.load(Ordering::Relaxed);
            if calls >= hot && self.allowed(&self.m1.funcs[fi].name) {
                worked = true;
                if let Err(e) = self.promote(fi) {
                    if self.verbose {
                        eprintln!("[tier] {}: stays at tier 1: {e}", self.m1.funcs[fi].name);
                    }
                    self.tier[fi] = 3; // given up
                }
            }
        }
        worked
    }

    /// `PELAGO_TIER2_ONLY=a,b` limits tier 2 to those functions (for finding a bad one).
    fn allowed(&self, name: &str) -> bool {
        match std::env::var("PELAGO_TIER2_ONLY") {
            Ok(list) => list.split(',').any(|n| n == name),
            Err(_) => true,
        }
    }

    /// The optimised module, and the table entry of each of its functions.
    fn optimised(&mut self) -> Result<(), String> {
        if self.m2.is_some() {
            return Ok(());
        }
        let mut m2 = self.base.clone().unwrap_or_else(|| self.m1.clone());
        let options = crate::ir::opt::Options {
            new_data: false,
            ..Default::default()
        };
        crate::ir::opt::optimize(&mut m2, options);
        let mut roots: Vec<&str> = vec!["main"];
        roots.extend(
            self.osr
                .iter()
                .map(|l| self.m1.funcs[l.variant].name.as_str()),
        );
        crate::ir::opt::prune(&mut m2, &roots);
        // The code of both tiers shares the static data: it must be the same data (the first module
        // may have more, at the end: the loop counters).
        if m2.data.len() > self.m1.data.len() || m2.data[..] != self.m1.data[..m2.data.len()] {
            self.gave_up = true;
            return Err("the optimiser changed the static data".into());
        }
        let mut by_name: HashMap<&str, u32> = HashMap::new();
        for (i, f) in self.m1.funcs.iter().enumerate() {
            by_name.entry(f.name.as_str()).or_insert(i as u32);
        }
        let mut map = Vec::with_capacity(m2.funcs.len());
        let mut seen = std::collections::HashSet::new();
        for f in &m2.funcs {
            if !seen.insert(f.name.as_str()) {
                self.gave_up = true;
                return Err("two functions have the same name".into());
            }
            let slot = match by_name.get(f.name.as_str()) {
                Some(s) => *s,
                None => {
                    let s = self.next_slot;
                    if s as usize >= self.tier.len() {
                        self.gave_up = true;
                        return Err("no room in the function table".into());
                    }
                    self.next_slot += 1;
                    s
                }
            };
            map.push(slot);
        }
        self.m2 = Some((m2, map));
        Ok(())
    }

    /// Compiles function `fi` of the first module again from the optimised one.
    fn promote(&mut self, fi: usize) -> Result<(), String> {
        self.optimised()?;
        let (m2, map) = self.m2.take().ok_or("no optimised module")?;
        let result = self.promote_in(&m2, &map, fi);
        self.m2 = Some((m2, map));
        result
    }

    fn promote_in(&mut self, m2: &Module, map: &[u32], fi: usize) -> Result<(), String> {
        let name = &self.m1.funcs[fi].name;
        // Inlined everywhere: no call reaches it any more, so nothing is left to replace.
        let Some(j) = m2.funcs.iter().position(|f| &f.name == name) else {
            self.tier[fi] = 2;
            return Ok(());
        };
        let t = std::time::Instant::now();
        // The functions only the optimised module has get code before anything can call them.
        for (k, f) in m2.funcs.iter().enumerate() {
            let s = map[k] as usize;
            if s >= self.m1.funcs.len() && self.tier[s] == 0 {
                self.sh.compile(m2, k, s as u32, map, None, false)?;
                self.tier[s] = 2;
                if self.verbose {
                    eprintln!("[tier] new function {} -> tier 2", f.name);
                }
            }
        }
        self.sh.compile(m2, j, fi as u32, map, None, false)?;
        self.tier[fi] = 2;
        if self.verbose {
            eprintln!(
                "[tier] {} -> tier 2 ({} us)",
                self.m1.funcs[fi].name,
                t.elapsed().as_micros()
            );
        }
        Ok(())
    }
}
