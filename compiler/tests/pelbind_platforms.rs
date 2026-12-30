//! `pelbind` on Windows and macOS headers, with the platform's C compiler as the referee of struct layouts.
//! MinGW-w64's headers are read on any machine that has them; the Windows SDK and the macOS SDK only on their
//! own systems. Users never need a C compiler.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn run(program: &str, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .output()
        .unwrap_or_else(|e| panic!("{program}: {e}"))
}

fn pelbind(args: &[&str]) -> Output {
    run(env!("CARGO_BIN_EXE_pelbind"), args)
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pelbind-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    dir
}

/// Every size, alignment and offset `pelbind --layouts` reported, as assertions for a C compiler. Bit fields
/// have no constant expression to check.
fn assertions(header: &str, facts: &str) -> String {
    let mut c = format!("#include <{header}>\n#include <stddef.h>\n");
    for line in facts.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        // Types of the Microsoft compiler's own intrinsic headers on ARM64. Clang brings its own versions of
        // those headers, so it cannot say what MSVC makes of them.
        if f.get(1).is_some_and(|name| {
            ["__n8", "__n16", "__n32", "data512_t"]
                .iter()
                .any(|own| name.split([' ', '.']).any(|word| word == *own))
        }) {
            continue;
        }
        match f[0] {
            "S" => c.push_str(&format!(
                "_Static_assert(sizeof({0}) == {1} && _Alignof({0}) == {2}, \"{0}\");\n",
                f[1], f[2], f[3]
            )),
            // A header may also have a macro of a member's name, such as `SetPort`.
            "F" => c.push_str(&format!(
                "#undef {1}\n_Static_assert(offsetof({0}, {1}) == {2}, \"{0}.{1}\");\n",
                f[1], f[2], f[3]
            )),
            _ => {}
        }
    }
    c
}

/// Binds `header`, type checks the result and lets `compiler` check the layouts. Gives what went wrong, so
/// that one run reports every header.
fn agrees(header: &str, options: &[&str], compiler: &str, compiler_args: &[&str]) -> String {
    let dir = scratch(&header.replace(['/', '.'], "-"));
    let out = dir.join("bindings.pel");
    let out = out.to_str().expect("a UTF-8 path");
    let bound = pelbind(&[&[header, "-o", out], options].concat());
    let failed = |o: &Output| format!("{header}: {}\n", String::from_utf8_lossy(&o.stderr));
    if !bound.status.success() {
        return failed(&bound);
    }
    // Bindings for another system are compiled for it: `ffi.clong` has that system's width there.
    let checked = if options.contains(&"--target") {
        let mut source = std::fs::read_to_string(out).expect("the bindings");
        source.push_str("\nfn main() {}\n");
        std::fs::write(out, source).expect("write");
        let exe = dir.join("bindings.exe");
        let exe = exe.to_str().expect("a UTF-8 path");
        run(
            env!("CARGO_BIN_EXE_pelago"),
            &["build", "--target=windows", "-o", exe, out],
        )
    } else {
        run(env!("CARGO_BIN_EXE_pelago"), &["check", out])
    };
    if !checked.status.success() {
        return failed(&checked);
    }
    let layouts = pelbind(&[&[header, "--layouts"], options].concat());
    if !layouts.status.success() {
        return failed(&layouts);
    }
    let c = dir.join("layouts.c");
    std::fs::write(
        &c,
        assertions(header, &String::from_utf8_lossy(&layouts.stdout)),
    )
    .expect("write");
    let mut args = compiler_args.to_vec();
    // Every mismatch at once, not the first twenty.
    if compiler == "clang" {
        args.push("-ferror-limit=0");
    }
    args.extend(["-fsyntax-only", "-w", c.to_str().expect("a UTF-8 path")]);
    let compiled = run(compiler, &args);
    if !compiled.status.success() {
        return failed(&compiled);
    }
    let _ = std::fs::remove_dir_all(dir);
    String::new()
}

const MINGW: &str = "/usr/x86_64-w64-mingw32";

#[test]
fn mingw_headers() {
    let gcc = "x86_64-w64-mingw32-gcc";
    if !Path::new(MINGW).join("include/windows.h").is_file()
        || Command::new(gcc).arg("--version").output().is_err()
    {
        eprintln!("skipped: MinGW-w64 is not installed");
        return;
    }
    let windows = ["--target", "windows", "--sysroot", MINGW];
    let mut failures = String::new();
    for header in ["stdio.h", "stdlib.h", "string.h"] {
        failures += &agrees(header, &windows, gcc, &[]);
    }
    for header in ["windows.h", "winsock2.h"] {
        failures += &agrees(header, &[&windows[..], &["--allow", ""]].concat(), gcc, &[]);
    }
    assert!(failures.is_empty(), "{failures}");
}

#[test]
#[cfg(target_os = "windows")]
fn windows_sdk_headers() {
    // clang reads the SDK the way MSVC does.
    if Command::new("clang").arg("--version").output().is_err() {
        eprintln!("skipped: clang is not installed");
        return;
    }
    let mut failures = String::new();
    for header in ["stdio.h", "stdlib.h", "string.h"] {
        failures += &agrees(header, &[], "clang", &[]);
    }
    for header in ["windows.h", "winsock2.h"] {
        failures += &agrees(header, &["--allow", ""], "clang", &[]);
    }
    assert!(failures.is_empty(), "{failures}");
}

#[test]
#[cfg(target_os = "macos")]
fn macos_sdk_headers() {
    let mut failures = String::new();
    for header in [
        "stdio.h",
        "stdlib.h",
        "string.h",
        "math.h",
        "time.h",
        "unistd.h",
        "fcntl.h",
        "signal.h",
        "pthread.h",
        "sys/socket.h",
        "sys/stat.h",
        "sys/mman.h",
        "sqlite3.h",
        "zlib.h",
    ] {
        failures += &agrees(header, &[], "clang", &[]);
    }
    assert!(failures.is_empty(), "{failures}");
}
