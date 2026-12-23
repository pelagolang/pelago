//! Executables that carry their program as IR and compile it while they run (`build --tiered`).
//!
//! Such a file is the **runner** (`pelago-runner`: the engine and no front end) followed by the program
//! ([`crate::ir::image`]), its length and a mark. `build` copies the runner and appends; the runner reads
//! its own file, and runs the program as `pelago run --tier=auto` would: the baseline tier first, hot
//! functions and loops optimised on a second thread. Arguments, the environment and the standard streams
//! are those of the process.

use std::path::{Path, PathBuf};

const MARK: &[u8; 8] = b"PELAGOTR";

/// The file name of the runner on this system.
pub const RUNNER: &str = if cfg!(windows) {
    "pelago-runner.exe"
} else {
    "pelago-runner"
};

/// Whether this system has the runner: the engine, and a way to hand it the process's arguments.
pub const SUPPORTED: bool = cfg!(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(
        windows,
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
));

/// Whether an embedded program may use arguments, files and its exit status: as for `build`, not on macOS.
pub const PROCESS: bool = cfg!(not(target_os = "macos"));

/// Compiles a program as the runner will, without running it, so that `build` refuses what the engine
/// cannot take instead of writing an executable that stops at once.
#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64"),
))]
pub fn check(module: &crate::ir::Module) -> Result<(), String> {
    let options = crate::native::jit::JitOptions {
        limit: usize::MAX,
        tiered: true,
        process: PROCESS,
    };
    let base = crate::native::load::reserve()?;
    let compiled = std::panic::catch_unwind(|| {
        crate::native::jit::Jit::start(module, base, options).map(drop)
    });
    crate::native::load::release(base);
    compiled.unwrap_or_else(|_| Err("the engine failed while compiling it".to_string()))
}

#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
pub fn check(_module: &crate::ir::Module) -> Result<(), String> {
    Err("there is no tiered runner for this system".to_string())
}

/// The program appended to an executable, if it has one.
pub fn payload(file: &[u8]) -> Option<&[u8]> {
    let rest = file.strip_suffix(MARK)?;
    let (rest, len) = rest.split_last_chunk::<8>()?;
    let len = usize::try_from(u64::from_le_bytes(*len)).ok()?;
    rest.len().checked_sub(len).map(|at| &rest[at..])
}

/// The runner beside this executable, or the one `PELAGO_RUNNER` names.
fn runner() -> Result<PathBuf, String> {
    if let Some(named) = std::env::var_os("PELAGO_RUNNER") {
        return Ok(named.into());
    }
    let beside = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .with_file_name(RUNNER);
    if beside.is_file() {
        Ok(beside)
    } else {
        Err(format!(
            "`{RUNNER}` is not beside pelago ({}); set PELAGO_RUNNER to its path",
            beside.display()
        ))
    }
}

/// Writes `runner + program` to `out`.
pub fn write_executable(program: &[u8], out: &Path) -> Result<u64, String> {
    let runner = runner()?;
    let mut file = std::fs::read(&runner).map_err(|e| format!("{}: {e}", runner.display()))?;
    if payload(&file).is_some() {
        return Err(format!("{} already holds a program", runner.display()));
    }
    file.extend_from_slice(program);
    file.extend_from_slice(&(program.len() as u64).to_le_bytes());
    file.extend_from_slice(MARK);
    // A new file, so one that is running is replaced and not written into.
    let _ = std::fs::remove_file(out);
    std::fs::write(out, &file).map_err(|e| format!("{}: {e}", out.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", out.display()))?;
    }
    Ok(file.len() as u64)
}

/// The runner's work: finds the program in its own file and runs it. Returns only on failure.
pub fn run_self() -> String {
    let file = match std::env::current_exe().and_then(std::fs::read) {
        Ok(f) => f,
        Err(e) => return format!("cannot read this executable: {e}"),
    };
    let Some(program) = payload(&file) else {
        return "this is the pelago runner; `pelago build --tiered` uses it".to_string();
    };
    match crate::ir::image::read(program) {
        Ok(module) => run(&module),
        Err(e) => e,
    }
}

#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64"),
))]
fn run(module: &crate::ir::Module) -> String {
    let problems = crate::ir::verify_module(module);
    if !problems.is_empty() {
        return "the program in this executable is damaged".to_string();
    }
    // `std.signal` refuses to start once there is a second thread, so a program with it gets no compiling
    // thread: everything is optimised before it starts.
    let alone = module.files.iter().any(|f| f == "signal");
    let options = crate::native::jit::JitOptions {
        limit: usize::MAX,
        tiered: !alone,
        process: PROCESS,
    };
    let base = match crate::native::load::reserve() {
        Ok(b) => b,
        Err(e) => return e,
    };
    let mut jit = match crate::native::jit::Jit::start(module, base, options) {
        Ok(j) => j,
        Err(e) => return e,
    };
    if alone || std::env::var_os("PELAGO_TIER_EAGER").is_some() {
        if let Err(e) = jit.force_tier2() {
            return e;
        }
    }
    let entry = jit.entry;
    jit.watch();
    // SAFETY: the entry is the runtime's start in memory made executable by `Jit::start`; it never returns.
    unsafe { enter(entry) }
}

#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64"),
)))]
fn run(_module: &crate::ir::Module) -> String {
    "this system has no tiered runner".to_string()
}

/// Windows: the runtime asks the system for the command line itself.
#[cfg(all(windows, any(target_arch = "x86_64", target_arch = "aarch64")))]
unsafe fn enter(entry: usize) -> ! {
    let start: extern "C" fn() -> ! = std::mem::transmute(entry);
    start()
}

/// macOS: the start code is called as `dyld` calls it, with the argument count and pointers (none: programs
/// that read them are refused), and it writes the count in the word before them.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
unsafe fn enter(entry: usize) -> ! {
    let mut block = [0u64; 3];
    let start: extern "C" fn(u64, *mut u64) -> ! = std::mem::transmute(entry);
    start(0, block.as_mut_ptr().add(1))
}

/// Linux: the runtime's start reads what the kernel leaves at the stack pointer (the argument count, the
/// arguments, the environment), so the same is put on the stack again before jumping to it.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
unsafe fn enter(entry: usize) -> ! {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStringExt;
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    // Rust ignores SIGPIPE (13); a built program leaves it as the system has it.
    signal(13, 0);
    // The program lives as long as the process, so these are never freed.
    let text =
        |bytes: Vec<u8>| CString::new(bytes).map_or(c"".as_ptr() as u64, |s| s.into_raw() as u64);
    let args: Vec<u64> = std::env::args_os().map(|a| text(a.into_vec())).collect();
    let mut block = vec![args.len() as u64];
    block.extend(args);
    block.push(0);
    for (name, value) in std::env::vars_os() {
        let mut both = name.into_vec();
        both.push(b'=');
        both.extend(value.into_vec());
        block.push(text(both));
    }
    // The end of the environment, then an empty auxiliary vector.
    block.extend([0, 0, 0]);
    let block = block.leak();
    #[cfg(target_arch = "x86_64")]
    std::arch::asm!(
        "sub rsp, {size}",
        "and rsp, -16",
        "mov rdi, rsp",
        "cld",
        "rep movsq",
        "jmp {entry}",
        size = in(reg) block.len() * 8,
        entry = in(reg) entry,
        in("rsi") block.as_ptr(),
        in("rcx") block.len(),
        options(noreturn)
    );
    #[cfg(target_arch = "aarch64")]
    std::arch::asm!(
        "mov {at}, sp",
        "sub {at}, {at}, {size}",
        "and {at}, {at}, #-16",
        "mov sp, {at}",
        "2:",
        "ldr {word}, [{from}], #8",
        "str {word}, [{at}], #8",
        "subs {words}, {words}, #1",
        "b.ne 2b",
        "br {entry}",
        at = out(reg) _,
        word = out(reg) _,
        from = inout(reg) block.as_ptr() => _,
        words = inout(reg) block.len() => _,
        size = in(reg) block.len() * 8,
        entry = in(reg) entry,
        options(noreturn)
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_payload_is_found_only_behind_its_mark() {
        let mut file = b"runner".to_vec();
        assert_eq!(payload(&file), None);
        file.extend_from_slice(b"program");
        file.extend_from_slice(&7u64.to_le_bytes());
        file.extend_from_slice(MARK);
        assert_eq!(payload(&file), Some(&b"program"[..]));
        let at = file.len() - 16;
        file[at] = 200;
        assert_eq!(payload(&file), None);
    }

    #[test]
    fn a_program_reads_back_and_damage_is_refused() {
        let mut program = crate::package::Program::with_core();
        program.add_package(
            "app",
            &[("main", "fn main() {\n    print(\"hi #(6 * 7)\")\n}\n")],
        );
        let resolved = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &resolved);
        let module = crate::lower::lower(&program, &resolved, &typed).module;
        let bytes = crate::ir::image::write(&module).unwrap();
        let back = crate::ir::image::read(&bytes).unwrap();
        assert_eq!(
            crate::ir::print_module(&back),
            crate::ir::print_module(&module)
        );
        assert_eq!(back.data, module.data);
        assert_eq!(back.files, module.files);
        for at in [0, 5, bytes.len() / 2, bytes.len() - 1] {
            let mut bad = bytes.clone();
            bad[at] ^= 1;
            assert!(crate::ir::image::read(&bad).is_err(), "byte {at}");
        }
        assert!(crate::ir::image::read(&bytes[..bytes.len() / 2]).is_err());
        assert!(crate::ir::image::read(&[]).is_err());
    }
}
