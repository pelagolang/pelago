//! Foreign functions (`ext "C" fn`) through the real binary: build, run, and what the executable looks like.
//! The programs use only what every system's C library has (`abs`, `strlen`, `pow`, ...), and the same source
//! runs on every target; a test runs where the machine can run the program.

use std::process::Command;

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Writes `src`, runs `pelago <args> file`, gives (stdout, stderr, status, directory).
fn pelago(args: &[&str], src: &str) -> (String, String, i32, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "pelago-ffi-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.pel");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .arg(&file)
        .current_dir(&dir)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
        dir,
    )
}

const NUMBERS: &str = r#"
@link("m")
ext "C" fn cos(x: float64) -> float64
@link("m")
ext "C" fn pow(x: float64, y: float64) -> float64
ext "C" fn abs(x: int32) -> int32
ext "C" fn llabs(x: int64) -> int64
ext "C" fn toupper(c: int32) -> int32
ext "C" fn strlen(s: ptr) -> int

fn cstr(s: str) -> ptr {
    const p = rtAlloc(s.len() + 1)
    var i = 0
    for b in s.bytes() {
        rtStoreByte(rtOffset(p, i), b)
        i += 1
    }
    p
}

fn main() {
    print(unsafe { cos(0.0) })
    print(unsafe { pow(2.0, 10.0) })
    print(unsafe { abs(-7) })
    print(unsafe { abs(-2147483647) })
    print(unsafe { llabs(-123456789012) })
    print(unsafe { toupper(97) })
    print(unsafe { strlen(cstr("pelagos")) })
}
"#;

const NUMBERS_OUT: &str = "1\n1024\n7\n2147483647\n123456789012\n65\n7\n";

/// A variadic call with an integer, a double and an address, and the library's `exit` flushing its buffers.
const VARIADIC: &str = r#"
ext "C" fn snprintf(buf: ptr, n: uint64, fmt: ptr, ...) -> int32
ext "C" fn printf(fmt: ptr, ...) -> int32

fn cstr(s: str) -> ptr {
    const p = rtAlloc(s.len() + 1)
    var i = 0
    for b in s.bytes() {
        rtStoreByte(rtOffset(p, i), b)
        i += 1
    }
    p
}

fn main() {
    const buf = rtAlloc(64)
    const n = unsafe { snprintf(buf, 64, cstr("v=%d %.2f %s"), 42, 2.5, cstr("ok")) }
    print(n)
    print(rtLoadByte(rtOffset(buf, 0)) to int)
    print(rtLoadByte(rtOffset(buf, 3)) to int)
    print(rtLoadByte(rtOffset(buf, 11)) to int)
    unsafe { printf(cstr("from C\n")) }
}
"#;

/// `inout` parameters: C gets the address of a copy and the copy is written back after the call.
const OUTPARAMS: &str = r#"
@link("m")
ext "C" fn frexp(x: float64, e!: int32) -> float64
@link("m")
ext "C" fn modf(x: float64, ip!: float64) -> float64

fn main() {
    var e: int32 = 0
    const m = unsafe { frexp(8.0, e!) }
    print(m)
    print(e)
    var ip = 0.0
    const f = unsafe { modf(3.75, ip!) }
    print(f)
    print(ip)
}
"#;

const OUTPARAMS_OUT: &str = "0.5\n4\n0.75\n3\n";

/// `std.ffi`: the C type aliases, a C string, and the error number.
const STD_FFI: &str = r#"
import std.ffi

ext "C" fn strlen(s: ptr) -> ffi.csize
ext "C" fn abs(x: ffi.cint) -> ffi.cint

fn main() {
    if ffi.cstr("pelago") is some(s) {
        print(unsafe { strlen(s.ptr()) })
    }
    print(unsafe { abs(-5) })
    print(ffi.cstr("a\0b") is none)
    print(ffi.errno())
}
"#;

const STD_FFI_OUT: &str = "6\n5\ntrue\n0\n";

/// `workers(4)` in a program that calls C: every worker must be a thread the C library knows, or `malloc`,
/// `errno` and `printf` on it fail. The tasks allocate on both heaps while they run.
const WORKERS: &str = r#"
import std.ffi

ext "C" fn malloc(n: int) -> ptr
ext "C" fn free(p: ptr)
ext "C" fn printf(fmt: ptr, ...) -> int32
ext "C" fn close(fd: int32) -> int32

fn work(k: int) -> task<int> {
    var n = k
    return spawn([sink n] () ~> {
        var good = 0
        var i = 0
        while i < 200 {
            const p = unsafe { malloc(64 + n) }
            var xs: [int] = []
            xs.push!(i)
            const failed = unsafe { close(-1) }
            if failed != 0 && ffi.errno() != 0 && xs[0] == i { good += 1 }
            unsafe { free(p) }
            i += 1
        }
        if ffi.cstr("") is some(s) {
            unsafe { printf(s.ptr()) }
        }
        good
    })
}

fn main() {
    print(workers(4))
    var ts: [task<int>] = []
    var k = 0
    while k < 32 {
        ts.push!(work(k))
        k += 1
    }
    var total = 0
    while ts.len() > 0 {
        const t = ts.remove!(0)
        total += t.join!!()
    }
    print(total)
    if ffi.cstr("from C\n") is some(s) {
        unsafe { printf(s.ptr()) }
    }
}
"#;

const WORKERS_OUT: &str = "4\n6400\nfrom C\n";

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux_x86_64 {
    use super::*;

    #[test]
    fn calls_run_through_the_loader() {
        for flags in [&["run"][..], &["run", "--spawn"]] {
            let (out, err, code, _) = pelago(flags, NUMBERS);
            assert_eq!(out, NUMBERS_OUT, "{flags:?}: {err}");
            assert_eq!(code, 0);
        }
    }

    #[test]
    fn a_variadic_call_and_the_c_library_exit() {
        let (out, err, code, _) = pelago(&["run"], VARIADIC);
        assert_eq!(code, 0, "{err}");
        // The C library's own buffer is written when the program ends, so it comes last.
        assert_eq!(out, "12\n118\n50\n107\nfrom C\n", "{err}");
    }

    #[test]
    fn inout_parameters_are_copied_in_and_out() {
        let (out, err, code, _) = pelago(&["run"], OUTPARAMS);
        assert_eq!(out, OUTPARAMS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn workers_are_threads_of_the_c_library() {
        for flag in [&["run"][..], &["run", "--no-opt"][..]] {
            let (out, err, code, _) = pelago(flag, WORKERS);
            assert_eq!(out, WORKERS_OUT, "{err}");
            assert_eq!(code, 0);
        }
    }

    #[test]
    fn std_ffi_works() {
        let (out, err, code, _) = pelago(&["run"], STD_FFI);
        assert_eq!(out, STD_FFI_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn only_programs_with_foreign_calls_are_dynamic() {
        let (_, err, code, dir) = pelago(&["build", "-o", "dyn"], NUMBERS);
        assert_eq!(code, 0, "{err}");
        let bytes = std::fs::read(dir.join("dyn")).unwrap();
        assert!(
            has_interp(&bytes),
            "a program with foreign calls needs the loader"
        );
        let (_, err, code, dir) = pelago(
            &["build", "-o", "stat"],
            "fn main() {\n    print(1 + 1)\n}\n",
        );
        assert_eq!(code, 0, "{err}");
        let bytes = std::fs::read(dir.join("stat")).unwrap();
        assert!(!has_interp(&bytes), "a static program must stay static");
    }

    /// Whether the ELF file has a `PT_INTERP` program header.
    fn has_interp(b: &[u8]) -> bool {
        let phoff = u64::from_le_bytes(b[32..40].try_into().unwrap()) as usize;
        let phnum = u16::from_le_bytes(b[56..58].try_into().unwrap()) as usize;
        (0..phnum).any(|i| {
            u32::from_le_bytes(b[phoff + 56 * i..phoff + 56 * i + 4].try_into().unwrap()) == 3
        })
    }
}

/// Linux AArch64 programs: directly on an ARM Linux machine, else under `qemu-aarch64` with the cross C
/// library (`apt install qemu-user libc6-arm64-cross`); skipped where neither is there.
#[cfg(target_os = "linux")]
mod linux_aarch64 {
    use super::*;

    fn runner() -> Option<Vec<&'static str>> {
        if cfg!(target_arch = "aarch64") {
            return Some(vec![]);
        }
        let qemu = Command::new("qemu-aarch64")
            .arg("--version")
            .output()
            .ok()?;
        (qemu.status.success() && std::path::Path::new("/usr/aarch64-linux-gnu").exists())
            .then(|| vec!["qemu-aarch64", "-L", "/usr/aarch64-linux-gnu"])
    }

    fn run_built(src: &str) -> Option<(String, String, i32)> {
        let runner = runner()?;
        let (_, err, code, dir) = pelago(&["build", "--arch=aarch64", "-o", "prog"], src);
        assert_eq!(code, 0, "{err}");
        let exe = dir.join("prog");
        let mut cmd = match runner.split_first() {
            Some((first, rest)) => {
                let mut c = Command::new(first);
                c.args(rest).arg(&exe);
                c
            }
            None => Command::new(&exe),
        };
        let out = cmd.output().unwrap();
        Some((
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap_or(-1),
        ))
    }

    #[test]
    fn calls_run_through_the_loader() {
        let Some((out, err, code)) = run_built(NUMBERS) else {
            return;
        };
        assert_eq!(out, NUMBERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn inout_parameters_are_copied_in_and_out() {
        let Some((out, err, code)) = run_built(OUTPARAMS) else {
            return;
        };
        assert_eq!(out, OUTPARAMS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn workers_are_threads_of_the_c_library() {
        let Some((out, err, code)) = run_built(WORKERS) else {
            return;
        };
        assert_eq!(out, WORKERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn std_ffi_works() {
        let Some((out, err, code)) = run_built(STD_FFI) else {
            return;
        };
        assert_eq!(out, STD_FFI_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn a_variadic_call_and_the_c_library_exit() {
        let Some((out, err, code)) = run_built(VARIADIC) else {
            return;
        };
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "12\n118\n50\n107\nfrom C\n", "{err}");
    }
}

/// Windows programs (x64 and ARM64 alike): the same numbers through the loader's import table, and a variadic
/// call, whose floats the Windows rules put in integer registers too. `ucrtbase.dll` exports `_snprintf`;
/// `printf` is only a header function there, so this program leaves it out.
#[cfg(windows)]
mod windows {
    use super::*;

    #[test]
    fn inout_parameters_are_copied_in_and_out() {
        let (out, err, code, _) = pelago(&["run"], OUTPARAMS);
        assert_eq!(out, OUTPARAMS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn std_ffi_works() {
        let (out, err, code, _) = pelago(&["run"], STD_FFI);
        assert_eq!(out, STD_FFI_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn calls_run_through_the_import_table() {
        for flags in [&["run"][..], &["run", "--native"][..]] {
            let (out, err, code, _) = pelago(flags, NUMBERS);
            assert_eq!(out, NUMBERS_OUT, "{flags:?}: {err}");
            assert_eq!(code, 0);
        }
    }

    /// `ucrtbase.dll` exports no `printf` family function that takes `...` and returns text (they are header
    /// functions there), so the call with six arguments, two on the stack, goes to the library's own
    /// `va_list` entry; a variadic call (`_open`, which fails on a missing file) checks the plain variadic path; no
    /// exported variadic of the library takes a float, so that path is only read, not run.
    #[test]
    fn six_arguments_and_a_variadic_float() {
        let src = r#"
ext "C" fn __stdio_common_vsprintf(opts: uint64, buf: ptr, n: uint64, fmt: ptr, loc: ptr, args: ptr) -> int32
ext "C" fn _open(path: ptr, flags: int32, ...) -> int32

fn cstr(s: str) -> ptr {
    const p = rtAlloc(s.len() + 1)
    var i = 0
    for b in s.bytes() {
        rtStoreByte(rtOffset(p, i), b)
        i += 1
    }
    p
}

fn main() {
    const buf = rtAlloc(64)
    const va = rtAlloc(24)
    rtStoreInt(va, 42)
    rtStoreFloat(rtOffset(va, 8), 2.5)
    rtStorePtr(rtOffset(va, 16), cstr("ok"))
    const n = unsafe { __stdio_common_vsprintf(0, buf, 64, cstr("v=%d %.2f %s"), rtNull(), va) }
    print(n)
    print(rtLoadByte(rtOffset(buf, 0)) to int)
    print(rtLoadByte(rtOffset(buf, 3)) to int)
    print(rtLoadByte(rtOffset(buf, 11)) to int)
    print(unsafe { _open(cstr("no-such-dir\\no-such-file"), 0, 0) })
}
"#;
        let (out, err, code, _) = pelago(&["run"], src);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "12\n118\n50\n107\n-1\n", "{err}");
    }
}

/// macOS programs (Apple Silicon): built to a file and run, as the loader (dyld) sets up the library words.
/// The variadic call passes its arguments on the stack, as Apple's convention has it.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod macos {
    use super::*;

    fn run_built(src: &str) -> (String, String, i32) {
        let (_, err, code, dir) = pelago(&["build", "-o", "prog"], src);
        assert_eq!(code, 0, "{err}");
        let out = Command::new(dir.join("prog")).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap_or(-1),
        )
    }

    #[test]
    fn calls_run_through_the_loader() {
        let (out, err, code) = run_built(NUMBERS);
        assert_eq!(out, NUMBERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn a_variadic_call_and_the_c_library_exit() {
        let (out, err, code) = run_built(VARIADIC);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "12\n118\n50\n107\nfrom C\n", "{err}");
    }

    #[test]
    fn workers_are_threads_of_the_c_library() {
        let (out, err, code) = run_built(WORKERS);
        assert_eq!(out, WORKERS_OUT, "{err}");
        assert_eq!(code, 0);
    }
}

#[test]
fn the_interpreter_says_why_it_cannot_call_foreign_code() {
    let (out, err, code, _) = pelago(&["run", "--interp"], NUMBERS);
    assert_eq!(out, "");
    assert!(err.contains("foreign function"), "{err}");
    assert_ne!(code, 0);
}
