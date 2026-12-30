//! The native backend: x86-64 machine code and
//! an ELF executable, straight from the IR, with no assembler, linker or libc.
//!
//! * [`x86`] encodes instructions.
//! * [`elf`] lays out and writes a static Linux executable.
//! * [`rt`] is the small runtime the generated code needs (start, write, stop, allocator).

/// The operating system the executable is built for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Os {
    Linux,
    Windows,
    /// Apple Silicon only (AArch64, `--arch=aarch64`).
    MacOs,
}

/// The processor the executable is built for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    /// The processor this compiler runs on, when it is one we can build for.
    pub fn host() -> Option<Arch> {
        if cfg!(target_arch = "x86_64") {
            Some(Arch::X86_64)
        } else if cfg!(target_arch = "aarch64") {
            Some(Arch::Aarch64)
        } else {
            None
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
        }
    }
}

impl Os {
    /// The system this compiler runs on, when it is one we can build for.
    pub fn host() -> Option<Os> {
        if cfg!(all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )) {
            Some(Os::Linux)
        } else if cfg!(all(
            target_os = "windows",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )) {
            Some(Os::Windows)
        } else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            Some(Os::MacOs)
        } else {
            None
        }
    }
}

/// The runtime routines a program can call. A routine nothing calls is left out of the executable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Uses {
    /// Buffered standard output (`print`); without it the start code sets up no buffer.
    pub print: bool,
    pub alloc: bool,
    pub free: bool,
    /// Decimal digits to a file (only the leak report, or a test program).
    pub write_u64: bool,
    pub realloc: bool,
    /// AArch64 only: copies that are not a few constant bytes.
    pub memcpy: bool,
    /// AArch64 only: float remainder.
    pub fmod: bool,
    /// Context switching (`CtxInit`, `CtxSwitch`).
    pub ctx: bool,
    /// The OS memory calls (`Op::Os`).
    pub os: bool,
    /// `OsKind::Io` (seek, terminal check, sync, resize): its routine is only linked when a program calls it.
    pub io: bool,
    /// `OsKind::ThreadStart`: the heap and the output buffer need their lock (AArch64 only; x86-64 always has it).
    pub threads: bool,
    /// `OsKind::State`: the library may trim memory, so the allocator can reuse spans that were given back (Linux x86-64).
    pub state: bool,
    /// The program loaded the C library: the offset of the loader-table word that holds its `exit`, which the
    /// program's exit goes through so that the library flushes what it buffered (`printf`) and runs its `atexit`s.
    pub c_exit: Option<u32>,
    /// Threads are made by the C library.
    pub c_threads: Option<CThreads>,
    /// C may call the program on threads of its own (see [`has_callbacks`]).
    pub callbacks: bool,
    /// A shared library: the start code is an initialiser that returns, and exported functions are
    /// entered under a lock.
    pub library: bool,
    /// A library without the export lock (see `Module::concurrent`).
    pub concurrent: bool,
}

/// What a program that talks to its process (arguments, descriptors, exit) cannot yet be built for.
pub const PROCESS_REFUSED: &str = "the operating system layer is not built for this target";

/// What a program that calls a foreign function cannot yet be built for.
pub const FOREIGN_REFUSED: &str =
    "calling foreign functions (`ext \"C\" fn`) is not built for this target yet";

/// What a library asks of the loader: the imports of its foreign functions, if it has any.
pub fn library_imports(m: &crate::ir::Module, lib_path: &[String]) -> elf::Dynamic {
    let mut dynamic = dynamic_imports(m, Os::Linux, &search_dirs(m, Os::Linux, lib_path, true));
    if !uses_foreign(m) {
        dynamic.libs.clear();
        dynamic.syms.clear();
    }
    dynamic
}

/// The module with its `@link`ed C objects and static libraries as ordinary foreign functions, and the paths
/// of those inputs: a static library leaves them for the C linker to resolve. `None` when there are none.
pub fn without_static(m: &crate::ir::Module) -> Option<(crate::ir::Module, Vec<String>)> {
    if !crate::link::has_static(m) {
        return None;
    }
    let mut plain = m.clone();
    let mut inputs = Vec::new();
    for f in &mut plain.foreign {
        if crate::link::is_static(f) {
            if let Some(path) = f.lib.take() {
                inputs.push(path[crate::link::STATIC.len()..].to_string());
            }
        }
    }
    inputs.sort();
    inputs.dedup();
    Some((plain, inputs))
}

/// The table words a static library's code calls through, each with the name the C linker is to put there.
fn import_words(m: &crate::ir::Module, os: Os) -> Vec<(u64, String)> {
    let mut words = Vec::new();
    if os == Os::Windows {
        for (n, name) in rt::IMPORTS.iter().enumerate() {
            words.push((u64::from(pe::iat_slot(n)), (*name).to_string()));
        }
    }
    let list = import_list(m, os);
    let slots = match os {
        Os::Windows => pe::foreign_slots(&list),
        _ => (0..list.len() as u32).map(|i| 8 * i).collect(),
    };
    if uses_foreign(m) {
        words.extend(
            slots
                .into_iter()
                .zip(list)
                .map(|(at, (_, s))| (u64::from(at), s)),
        );
    }
    words
}

/// The archive of a static library: the program's object, then the objects of the C inputs it links.
fn static_library(
    m: &crate::ir::Module,
    mut program: obj::Program,
    inputs: &[String],
    os: Os,
    arch: Arch,
) -> Result<Vec<u8>, String> {
    // Only the table words the code uses name a symbol, so nothing else has to be there at link time.
    let used: std::collections::HashSet<u64> = program
        .refs
        .iter()
        .filter(|r| r.area == obj::Area::Imports)
        .map(|r| r.offset)
        .collect();
    program.imports = import_words(m, os);
    program.imports.retain(|(at, _)| used.contains(at));
    let mut members = vec![obj::object(&program, os, arch)];
    for path in inputs {
        members.extend(crate::link::members(path, os, arch)?);
    }
    let (archive, hole) = obj::archive(os, &members);
    if let Some(at) = hole {
        m.hole.store(at, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(archive)
}

/// What a shared library cannot yet be.
pub fn check_library(m: &crate::ir::Module) -> Result<(), String> {
    if m.exports.is_empty() {
        return Err("a library needs at least one `@export` function".to_string());
    }
    if starts_threads(m) {
        return Err("a library cannot start threads yet".to_string());
    }
    if m.concurrent {
        check_concurrent(m)?;
    }
    Ok(())
}

/// The callers of a concurrent library run Pelago code at the same time, so no export may reach anything they
/// would share without knowing: a module `var`, or the scheduler behind tasks, channels, locks and generators.
fn check_concurrent(m: &crate::ir::Module) -> Result<(), String> {
    use crate::ir::Op;
    // Set while the library is loaded, or counted atomically.
    let safe = |v: &crate::ir::SharedVar| {
        v.package == "core"
            && ["rtWorkers", "rtSched", "rtHosted", "rtArenaEpoch"].contains(&v.name.as_str())
    };
    for export in &m.exports {
        let mut seen = vec![false; m.funcs.len()];
        let mut next: Vec<usize> = Vec::new();
        next.extend(m.funcs.iter().position(|f| f.name == export.func));
        while let Some(x) = next.pop() {
            if std::mem::replace(&mut seen[x], true) {
                continue;
            }
            let f = &m.funcs[x];
            for &i in f.blocks.iter().flat_map(|b| &b.insts) {
                match f.insts[i].op {
                    Op::Call(c, _) | Op::FuncAddr(c) => next.push(c.0 as usize),
                    Op::DataAddr(d) => {
                        let shared = m.shared_vars.iter().find(|v| v.data == d);
                        let Some(v) = shared.filter(|v| !safe(v)) else {
                            continue;
                        };
                        let what = match v.package.as_str() {
                            "core" => "uses tasks, channels, locks or generators, which a concurrent library cannot yet".to_string(),
                            "std" => format!("reaches `{}` of the standard library, which concurrent callers cannot share yet", v.name),
                            _ => format!("uses the module `var` `{}`, which every caller would share: make it a `const` holding `atomic`", v.name),
                        };
                        return Err(format!("`{}` {what}", export.symbol));
                    }
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

/// Whether the module calls a foreign function.
/// A program with C code in it (a library's or one linked in) gives its tasks bigger stacks: the word
/// `rtCallsC` reads (`core/tasks.pel`) is set in a copy of the module. `None`: nothing to change.
pub fn mark_calls_c(m: &crate::ir::Module) -> Option<crate::ir::Module> {
    use crate::ir::Op;
    let words = m.words? as usize;
    let calls = m
        .funcs
        .iter()
        .flat_map(|f| &f.insts)
        .any(|i| matches!(&i.op, Op::CallForeign(..)));
    calls.then(|| {
        let mut m = m.clone();
        m.data[words][CALLS_C_WORD * 8] = 1;
        m
    })
}

const CALLS_C_WORD: usize = 3;

pub fn uses_foreign(m: &crate::ir::Module) -> bool {
    use crate::ir::Op;
    // A function that is linked into the program asks nothing of the system's loader.
    m.foreign.iter().any(|f| !crate::link::is_static(f))
        && m.funcs
            .iter()
            .flat_map(|f| &f.insts)
            .any(|i| matches!(&i.op, Op::CallForeign(..) | Op::ForeignAddr(_)))
}

/// The file the loader should open for a library named in the program (`@link("m")`; none: the system's C
/// library): a bare name gets the system's usual spelling, a name with a `.` or `/` is used as written. On
/// macOS a library that is not the system's is looked for in the program's search path (`@rpath`, see
/// [`search_dirs`]), which ends with `/usr/lib`.
pub fn library_file(lib: Option<&str>, os: Os) -> String {
    let named = |n: &str| n.contains('.') || n.contains('/');
    match (os, lib) {
        (Os::MacOs, Some(n)) if named(n) && !n.contains('/') => format!("@rpath/{n}"),
        (_, Some(n)) if named(n) => n.to_string(),
        (Os::Linux, None | Some("c")) => "libc.so.6".to_string(),
        (Os::Linux, Some("m")) => "libm.so.6".to_string(),
        (Os::Linux, Some("dl")) => "libdl.so.2".to_string(),
        (Os::Linux, Some("pthread")) => "libpthread.so.0".to_string(),
        (Os::Linux, Some(n)) => format!("lib{n}.so"),
        (Os::MacOs, None | Some("c" | "m" | "dl" | "pthread" | "System")) => {
            "/usr/lib/libSystem.B.dylib".to_string()
        }
        (Os::MacOs, Some(n)) => format!("@rpath/lib{n}.dylib"),
        (Os::Windows, None | Some("c" | "m")) => "ucrtbase.dll".to_string(),
        (Os::Windows, Some(n)) => format!("{n}.dll"),
    }
}

/// Where the loader looks for libraries before the system's own places, on Linux and macOS: the program's own
/// directory (`beside`, for a program that is kept, when it names a library that is not the system's), then the
/// directories given with `--lib-path`. Windows always looks beside the program, and takes no list.
pub fn search_dirs(
    m: &crate::ir::Module,
    os: Os,
    lib_path: &[String],
    beside: bool,
) -> Vec<String> {
    if os == Os::Windows || !uses_foreign(m) {
        return Vec::new();
    }
    let libs: Vec<String> = m
        .foreign
        .iter()
        .filter(|g| !crate::link::is_static(g))
        .map(|g| library_file(g.lib.as_deref(), os))
        .collect();
    let own = libs.iter().any(|l| match os {
        Os::MacOs => l.starts_with("@rpath/"),
        _ => {
            !l.contains('/')
                && !matches!(
                    l.as_str(),
                    "libc.so.6" | "libm.so.6" | "libdl.so.2" | "libpthread.so.0"
                )
        }
    });
    let mut dirs = Vec::new();
    if beside && own {
        let here = if os == Os::MacOs {
            "@loader_path"
        } else {
            "$ORIGIN"
        };
        dirs.push(here.to_string());
    }
    dirs.extend_from_slice(lib_path);
    if os == Os::MacOs && libs.iter().any(|l| l.starts_with("@rpath/")) {
        dirs.push("/usr/lib".to_string());
    }
    dirs
}

/// What the loader is asked for, one entry per foreign function of the module and one more at the end: the
/// C library's `exit` (see `Uses::c_exit`). Each is the library file and the symbol.
pub fn import_list(m: &crate::ir::Module, os: Os) -> Vec<(String, String)> {
    let mut v: Vec<(String, String)> = m
        .foreign
        .iter()
        .filter(|g| !is_indirect(g) && !crate::link::is_static(g))
        .map(|g| (library_file(g.lib.as_deref(), os), g.symbol.clone()))
        .collect();
    // A program that also starts threads makes them with the C library's functions (see [`CThreads`]).
    if os != Os::Windows && threaded(m) {
        let lib = library_file(Some("pthread"), os);
        let mac: &[&str] = if os == Os::MacOs {
            &MAC_THREAD_IMPORTS
        } else {
            &[]
        };
        for name in LINUX_THREAD_IMPORTS.iter().chain(mac) {
            v.push((lib.clone(), (*name).to_string()));
        }
    }
    v.push((library_file(None, os), "exit".to_string()));
    v
}

/// The imports of a Windows program, or none when it calls no foreign function.
pub fn windows_imports(m: &crate::ir::Module) -> Vec<(String, String)> {
    if uses_foreign(m) {
        import_list(m, Os::Windows)
    } else {
        Vec::new()
    }
}

/// The imports of a macOS program, or none when it calls no foreign function.
pub fn macos_imports(m: &crate::ir::Module) -> Vec<(String, String)> {
    if uses_foreign(m) {
        import_list(m, Os::MacOs)
    } else {
        Vec::new()
    }
}

/// Whether C can call a function of a program on a thread the program did not make: a program (not a
/// library) that gives C a function. The runtime then works as it does with several threads from the start.
pub fn has_callbacks(m: &crate::ir::Module) -> bool {
    use crate::ir::{Op, OsKind};
    m.exports.is_empty()
        && uses_foreign(m)
        && m.funcs
            .iter()
            .flat_map(|f| &f.insts)
            .any(|i| matches!(&i.op, Op::Os(OsKind::CallbackLeave, ..)))
}

/// Whether more than one thread may run the program's code.
fn threaded(m: &crate::ir::Module) -> bool {
    starts_threads(m) || has_callbacks(m)
}

/// Whether the module starts operating system threads.
fn starts_threads(m: &crate::ir::Module) -> bool {
    use crate::ir::{Op, OsKind};
    m.funcs
        .iter()
        .flat_map(|f| &f.insts)
        .any(|i| matches!(&i.op, Op::Os(OsKind::ThreadStart, ..)))
}

const LINUX_THREAD_IMPORTS: [&str; 2] = ["pthread_create", "pthread_detach"];
const MAC_THREAD_IMPORTS: [&str; 3] = [
    "pthread_key_create",
    "pthread_setspecific",
    "pthread_getspecific",
];

/// The C library's thread functions, for a program that calls foreign functions and starts threads (Linux and
/// macOS; Windows threads are the system's own). There the thread register belongs to the C library, and a
/// thread it did not make cannot call into it, so threads are made with `pthread_create`. On Linux the runtime's
/// per-thread block is thread-local storage of the program; on macOS a `pthread` key finds the thread's words.
/// Each field is the offset of the function's word in the table the loader fills.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CThreads {
    pub create: u32,
    pub detach: u32,
    pub key_create: u32,
    pub set_specific: u32,
    pub get_specific: u32,
}

/// The [`CThreads`] of a program, when it needs them.
fn c_threads(m: &crate::ir::Module, os: Os) -> Option<CThreads> {
    if os == Os::Windows || !uses_foreign(m) || !threaded(m) {
        return None;
    }
    let slots = foreign_slots(m, os);
    let first = m.foreign.len();
    let mac = |k: usize| if os == Os::MacOs { slots[first + k] } else { 0 };
    Some(CThreads {
        create: slots[first],
        detach: slots[first + 1],
        key_create: mac(2),
        set_specific: mac(3),
        get_specific: mac(4),
    })
}

/// The offset of each import's word in the table the loader fills (`Sect::Idata`), in the order of
/// [`import_list`]. One word of 8 bytes each, except on Windows where each library's words are one run.
pub fn foreign_slots(m: &crate::ir::Module, os: Os) -> Vec<u32> {
    let list = import_list(m, os);
    let slots: Vec<u32> = match os {
        Os::Windows => pe::foreign_slots(&list),
        _ => (0..list.len() as u32).map(|i| 8 * i).collect(),
    };
    // One per foreign function of the module (unused for one that is `@indirect` or linked in), then the
    // extra imports.
    let mut rest = slots.into_iter();
    let mut out: Vec<u32> = m
        .foreign
        .iter()
        .map(|g| match is_indirect(g) || crate::link::is_static(g) {
            true => 0,
            false => rest.next().expect("one slot per import"),
        })
        .collect();
    out.extend(rest);
    out
}

/// A foreign entry whose address the program gives at the call (`@indirect`).
fn is_indirect(g: &crate::ir::ForeignFn) -> bool {
    g.locs.contains(&crate::ir::AbiLoc::Target)
}

/// The loader's side of a program's foreign functions on Linux: the libraries (each once, in order of first
/// use) and one symbol per import.
pub fn dynamic_imports(m: &crate::ir::Module, os: Os, search: &[String]) -> elf::Dynamic {
    let list = import_list(m, os);
    let mut libs: Vec<String> = Vec::new();
    for (f, _) in &list {
        if !libs.contains(f) {
            libs.push(f.clone());
        }
    }
    let tls = if os == Os::Linux && c_threads(m, os).is_some() {
        rt::TB_SIZE
    } else {
        0
    };
    elf::Dynamic {
        tls,
        runpath: search.join(":"),
        libs,
        syms: list.into_iter().map(|(_, s)| s).collect(),
    }
}

/// Whether the module uses `OsKind::Write`, `Read`, `Exit` or `Argv`.
pub fn uses_process(m: &crate::ir::Module) -> bool {
    use crate::ir::Op;
    m.funcs
        .iter()
        .flat_map(|f| &f.insts)
        .any(|i| matches!(&i.op, Op::Os(k, ..) if k.is_process()))
}

impl Uses {
    /// Every routine: what the hand-written test programs may call.
    pub const ALL: Uses = Uses {
        print: true,
        alloc: true,
        free: true,
        write_u64: true,
        realloc: true,
        memcpy: true,
        fmod: true,
        ctx: true,
        os: true,
        io: true,
        threads: true,
        state: true,
        c_exit: None,
        c_threads: None,
        callbacks: false,
        library: false,
        concurrent: false,
    };

    /// The same, and for a program that calls foreign functions the place of the C library's `exit`.
    pub fn of_for(m: &crate::ir::Module, os: Os) -> Uses {
        let mut u = Uses::of(m);
        if uses_foreign(m) {
            u.c_exit = foreign_slots(m, os).last().copied();
            u.c_threads = c_threads(m, os);
        }
        u.callbacks = has_callbacks(m);
        u.concurrent = m.concurrent;
        u.threads |= u.callbacks;
        u
    }

    /// The routines the module's instructions can call (a little too many is fine, too few is not).
    pub fn of(m: &crate::ir::Module) -> Uses {
        use crate::ir::{BinOp, Op};
        let mut u = Uses::default();
        for f in &m.funcs {
            // Only the instructions a block still holds: the optimiser leaves the ones it removed in
            // `insts`, and counting them linked a `free` routine into a program that never frees.
            for i in f
                .blocks
                .iter()
                .flat_map(|b| b.insts.iter())
                .map(|&n| &f.insts[n])
            {
                match &i.op {
                    Op::Print(..) => u.print = true,
                    Op::Alloc(_) => u.alloc = true,
                    Op::Free(..) => u.free = true,
                    Op::Realloc(..) => u.realloc = true,
                    Op::MemCopy(..) => u.memcpy = true,
                    Op::CtxInit(..) | Op::CtxSwitch(..) => u.ctx = true,
                    Op::Os(k, ..) => {
                        u.os = true;
                        if *k == crate::ir::OsKind::Io {
                            u.io = true;
                        }
                        if *k == crate::ir::OsKind::ThreadStart {
                            u.threads = true;
                        }
                        if *k == crate::ir::OsKind::State {
                            u.state = true;
                        }
                        // Opening a file builds a block for the path on Windows.
                        if *k == crate::ir::OsKind::Open {
                            u.alloc = true;
                            u.free = true;
                        }
                    }
                    Op::Bin(BinOp::Rem, a, _) if f.ty(*a).is_float() => u.fmod = true,
                    _ => {}
                }
            }
        }
        u
    }
}

pub mod a64;
pub mod a64_emit;
pub mod a64_mir;
pub mod a64_select;
pub mod clobber;
pub mod confine;
pub mod elf;
pub mod exec;
pub mod gen;
pub mod gen_a64;
pub mod implib;
#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
pub mod jit;
#[cfg(target_os = "linux")]
pub mod load;
#[cfg(windows)]
#[path = "load_win.rs"]
pub mod load;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[path = "load_mac.rs"]
pub mod load;
pub mod macho;
pub mod mir;
pub mod obj;
pub mod outcome;
#[cfg(target_os = "linux")]
pub mod outcome_fork;
pub mod pe;
pub mod place;
pub mod ralloc;
pub mod regs;
pub mod rt;
pub mod rt_a64;
pub mod x86;
pub mod x86_emit;
pub mod x86_mir;
pub mod x86_select;

#[cfg(test)]
mod a64_golden;
#[cfg(test)]
mod ralloc_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod x86_golden;

/// The module's data blocks with those no function takes the address of emptied: pruning removes functions after their
/// strings were added. The numbers of the blocks stay. Only for a whole program; the JIT adds functions later.
pub(super) fn used_data(m: &crate::ir::Module) -> Vec<&[u8]> {
    let mut used = vec![false; m.data.len()];
    for f in &m.funcs {
        for b in &f.blocks {
            for &i in &b.insts {
                if let crate::ir::Op::DataAddr(d) = f.insts[i].op {
                    used[d as usize] = true;
                }
            }
        }
    }
    m.data
        .iter()
        .zip(used)
        .map(|(b, u)| if u { b.as_slice() } else { &[][..] })
        .collect()
}

/// The files still on disk that some function takes the address of: number and length, in the order they are written.
pub(crate) fn used_files_on_disk(m: &crate::ir::Module) -> Vec<(u32, u64)> {
    let used = |d: u32| {
        m.funcs.iter().any(|f| {
            f.blocks.iter().any(|b| {
                b.insts
                    .iter()
                    .any(|&i| matches!(f.insts[i].op, crate::ir::Op::DataAddr(x) if x == d))
            })
        })
    };
    m.on_disk
        .iter()
        .filter(|(&i, _)| used(i))
        .map(|(&i, f)| (i, f.len()))
        .collect()
}

/// Places the module's static data in the `.data` blob and gives the offset of each block. With `bss`, the blocks that are
/// all zero go last and are left out of the blob (the loader gives zeroed memory right after it, ELF `.bss`): the
/// executable is smaller by their size. Gives the offsets and the number of zeroed bytes that follow the blob.
pub(super) fn place_module_data<B: AsRef<[u8]>>(
    blocks: &[B],
    data: &mut elf::Blob,
    bss: bool,
    files: &[(u32, u64)],
) -> (Vec<u32>, usize) {
    let mut offs = vec![0u32; blocks.len()];
    let zero = |b: &[u8]| bss && b.iter().all(|&x| x == 0);
    for (i, b) in blocks.iter().enumerate() {
        if !zero(b.as_ref()) {
            offs[i] = data.add(b.as_ref(), 16);
        }
    }
    for &(i, len) in files {
        offs[i as usize] = data.leave_out(len);
    }
    let start = data.len().next_multiple_of(16);
    if data.tail == 0 {
        data.add(&[], 16);
    }
    let mut end = start;
    for (i, b) in blocks.iter().enumerate() {
        if zero(b.as_ref()) && !files.iter().any(|f| f.0 as usize == i) {
            end = end.div_ceil(16) * 16;
            offs[i] = end as u32;
            end += b.as_ref().len();
        }
    }
    (offs, end - start)
}
