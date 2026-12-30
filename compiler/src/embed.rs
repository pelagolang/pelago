//! Executables that carry their program as IR and compile it when they start (`build --jit`).
//!
//! Such a file is the **runner** (`pelago-runner`: the code generator and no front end) followed by the
//! program ([`crate::ir::image`], already optimised), its length and a mark. `build` copies the runner and
//! appends; the runner reads its own file, compiles the whole program as `build` would and jumps to it.
//! Arguments, the environment and the standard streams are those of the process.
//!
//! There are no tiers here: the program is complete and optimised at build time, so compiling it again
//! while it runs could only give worse code for longer.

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
    all(target_os = "macos", target_arch = "aarch64"),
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
    let base = crate::native::load::reserve()?;
    let compiled = std::panic::catch_unwind(|| {
        crate::native::jit::load_whole(module, base, PROCESS).map(drop)
    });
    crate::native::load::release(base);
    compiled.unwrap_or_else(|_| Err("the compiler failed while compiling it".to_string()))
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
    Err("there is no JIT runner for this system".to_string())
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

/// Data blocks and what goes into each.
type Files<'a> = Vec<(u32, &'a [u8])>;

/// The program image and the embedded files that follow it, which were never read by the build: each with the
/// number of its data block. After them come the number and length of each, how many there are, and the length of
/// the image.
fn unpack(payload: &[u8]) -> Option<(&[u8], Files<'_>)> {
    fn last(b: &[u8]) -> Option<(&[u8], usize)> {
        let (rest, n) = b.split_last_chunk::<8>()?;
        Some((rest, usize::try_from(u64::from_le_bytes(*n)).ok()?))
    }
    let (rest, image_len) = last(payload)?;
    let (mut rest, count) = last(rest)?;
    let mut table = Vec::new();
    for _ in 0..count {
        let (r, len) = last(rest)?;
        let (r, block) = last(r)?;
        table.push((u32::try_from(block).ok()?, len));
        rest = r;
    }
    let image = rest.get(..image_len)?;
    let mut at = image_len;
    let mut files = Vec::new();
    for &(block, len) in table.iter().rev() {
        let end = at.checked_add(len)?;
        files.push((block, rest.get(at..end)?));
        at = end;
    }
    (at == rest.len()).then_some((image, files))
}

/// Writes `runner + program` to `out`, copying in the files `module` left on disk.
pub fn write_executable(
    program: &[u8],
    module: &crate::ir::Module,
    out: &Path,
) -> Result<u64, String> {
    let runner = runner()?;
    let mut file = std::fs::read(&runner).map_err(|e| format!("{}: {e}", runner.display()))?;
    if payload(&file).is_some() {
        return Err(format!("{} already holds a program", runner.display()));
    }
    file.extend_from_slice(program);
    let left_out = crate::native::used_files_on_disk(module);
    let mut trailer = Vec::new();
    for &(block, len) in &left_out {
        trailer.extend_from_slice(&u64::from(block).to_le_bytes());
        trailer.extend_from_slice(&len.to_le_bytes());
    }
    trailer.extend_from_slice(&(left_out.len() as u64).to_le_bytes());
    trailer.extend_from_slice(&(program.len() as u64).to_le_bytes());
    let files: u64 = left_out.iter().map(|f| f.1).sum();
    let payload = program.len() as u64 + files + trailer.len() as u64;
    trailer.extend_from_slice(&payload.to_le_bytes());
    trailer.extend_from_slice(MARK);
    if module.on_disk.values().any(|f| f.reads(out)) {
        return Err("the program embeds the file it would be written to".to_string());
    }
    let size = file.len() as u64 + files + trailer.len() as u64;
    // A new file, so one that is running is replaced and not written into.
    let _ = std::fs::remove_file(out);
    let written = (|| {
        use std::io::Write;
        let io = |e: std::io::Error| format!("{}: {e}", out.display());
        let mut made = std::fs::File::create(out).map_err(io)?;
        made.write_all(&file).map_err(io)?;
        for (block, _) in &left_out {
            module.on_disk[block].write_to(&mut made)?;
        }
        made.write_all(&trailer).map_err(io)
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(out);
        return Err(e);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("{}: {e}", out.display()))?;
    }
    Ok(size)
}

/// The runner's work: finds the program in its own file and runs it. Returns only on failure.
pub fn run_self() -> String {
    // On Linux the file that is running, also if its path now holds another one.
    let this = if cfg!(target_os = "linux") {
        Ok(PathBuf::from("/proc/self/exe"))
    } else {
        std::env::current_exe()
    };
    let file = match this.and_then(std::fs::read) {
        Ok(f) => f,
        Err(e) => return format!("cannot read this executable: {e}"),
    };
    let Some(program) = payload(&file) else {
        return "this is the pelago runner; `pelago build --jit` uses it".to_string();
    };
    let Some((image, files)) = unpack(program) else {
        return "the program in this executable is damaged".to_string();
    };
    match crate::ir::image::read(image) {
        Ok(mut module) => {
            for (block, bytes) in files {
                let Some(data) = module.data.get_mut(block as usize) else {
                    return "the program in this executable is damaged".to_string();
                };
                *data = bytes.to_vec();
            }
            run(&module)
        }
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
    let entry = match load(module) {
        Ok(entry) => entry,
        Err(e) => return e,
    };
    // SAFETY: the entry is the runtime's start in memory made executable by `load_whole`; it never returns.
    unsafe { enter(entry) }
}

/// Checks a program read from a file and compiles it into memory, giving the address of its start. A file
/// someone made by hand can hold what no build would: that is an error here too, not a crash.
#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64"),
))]
fn load(module: &crate::ir::Module) -> Result<usize, String> {
    const DAMAGED: &str = "the program in this executable is damaged";
    let hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(|_| {}));
    let loaded = std::panic::catch_unwind(|| {
        if !crate::ir::verify_module(module).is_empty() {
            return Err(DAMAGED.to_string());
        }
        let base = crate::native::load::reserve()?;
        crate::native::jit::load_whole(module, base, PROCESS)
    });
    std::panic::set_hook(hook);
    loaded.unwrap_or_else(|_| Err(DAMAGED.to_string()))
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
    "this system has no JIT runner".to_string()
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
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    // Rust ignores SIGPIPE (13); a built program leaves it as the system has it.
    signal(13, 0);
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
        "mov x9, sp",
        "sub x9, x9, x16",
        "and x9, x9, #-16",
        "mov sp, x9",
        "mov x10, x14",
        "mov x11, x15",
        "2:",
        "ldr x12, [x10], #8",
        "str x12, [x9], #8",
        "subs x11, x11, #1",
        "b.ne 2b",
        "br x13",
        // Fixed registers, so that none of them is one the lines above write.
        in("x13") entry,
        in("x14") block.as_ptr(),
        in("x15") block.len(),
        in("x16") block.len() * 8,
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

    /// Changes a few bytes of a program, gives it a correct checksum again (as someone making a file by
    /// hand would) and loads it: every outcome but a crash of the loader is fine. Nothing is run.
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    #[test]
    fn a_made_up_program_does_not_crash_the_loader() {
        let mut program = crate::package::Program::with_core();
        program.add_package(
            "app",
            &[("main", "fn main() {\n    var xs = [1, 2, 3]\n    xs.push!(4)\n    var m = [\"a\": 1]\n    for x in xs { print(\"#(x) #(m.len())\") }\n}\n")],
        );
        let resolved = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &resolved);
        let mut module = crate::lower::lower(&program, &resolved, &typed).module;
        crate::ir::opt::optimize(&mut module, crate::ir::opt::Options::default());
        crate::ir::opt::prune(&mut module, &["main"]);
        let bytes = crate::ir::image::write(&module).unwrap();
        let body = bytes.len() - 8;
        let mut state = 0x2545_f491_4f6c_dd1du64;
        let mut next = |n: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n as u64) as usize
        };
        let rounds = std::env::var("PELAGO_FUZZ")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(400);
        for _ in 0..rounds {
            let mut bad = bytes[..body].to_vec();
            for _ in 0..1 + next(4) {
                // Past the magic number and the format, which are checked first.
                let at = 12 + next(body - 12);
                bad[at] = match next(3) {
                    0 => bad[at].wrapping_add(1),
                    1 => bad[at] ^ (1 << next(8)),
                    _ => next(256) as u8,
                };
            }
            let sum = crate::ir::image::fnv_all(&bad);
            bad.extend_from_slice(&sum.to_le_bytes());
            if let Ok(module) = crate::ir::image::read(&bad) {
                if let Ok(entry) = load(&module) {
                    assert!(entry != 0);
                }
            }
        }
    }
}
