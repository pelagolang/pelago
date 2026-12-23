//! `build --lib=static`: a C program includes the header, links the archive with the system's own linker and
//! calls into it. The C is compiled with the machine's compiler (`CC`, else `clang`, else `cc`); without one
//! the tests do nothing.

use std::path::{Path, PathBuf};
use std::process::Command;

fn compiler() -> Option<String> {
    std::env::var("CC")
        .ok()
        .into_iter()
        .chain(["clang".to_string(), "cc".to_string()])
        .find(|c| {
            Command::new(c)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-staticlib-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn succeed(c: &mut Command) -> String {
    let out = c.output().unwrap();
    assert!(
        out.status.success(),
        "{c:?}: {}\n{}{}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n")
}

/// Builds `calc.pel` into a static library and `main.c` against it, runs that, gives its output.
fn run(dir: &Path, cc: &str, pel: &str, c: &str) -> String {
    std::fs::write(dir.join("calc.pel"), pel).unwrap();
    std::fs::write(dir.join("main.c"), c).unwrap();
    let library = if cfg!(windows) {
        "calc.lib"
    } else {
        "libcalc.a"
    };
    succeed(
        Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["build", "--lib=static", "calc.pel"])
            .current_dir(dir),
    );
    assert!(dir.join(library).exists() && dir.join("calc.h").exists());
    let exe = dir.join(if cfg!(windows) { "app.exe" } else { "app" });
    let mut link = Command::new(cc);
    link.current_dir(dir)
        .args(["main.c", library, "-o"])
        .arg(&exe);
    if cfg!(windows) {
        link.arg("-ladvapi32");
    } else {
        link.arg("-lm");
    }
    succeed(&mut link);
    succeed(&mut Command::new(&exe))
}

/// Strings, the heap, a global that lasts between calls, output and a function of the C library.
const CALC: &str = r#"
@link("m")
ext "C" fn cos(x: float64) -> float64

var calls = 0

@export
fn pl_add(a: int32, b: int32) -> int32 = a + b

@export
fn pl_count(n: int) -> int {
    calls += 1
    var xs = [1, 2, 3]
    xs.push!(n)
    print("sum #(xs[0] + xs[3]), call #(calls), cos #(unsafe { cos(0.0) })")
    xs.len() + calls
}
"#;

const MAIN: &str = r#"
#include <stdio.h>
#include "calc.h"
int main(void) {
    printf("%d\n", pl_add(2, 3));
    fflush(stdout);
    long long first = pl_count(40);
    long long second = pl_count(1);
    printf("%lld %lld\n", first, second);
    return 0;
}
"#;

#[test]
fn a_c_program_links_and_calls_a_static_library() {
    let Some(cc) = compiler() else {
        eprintln!("no C compiler: skipped");
        return;
    };
    let dir = scratch("calc");
    let out = run(&dir, &cc, CALC, MAIN);
    // The C program's own buffered output and the library's are separate streams.
    let mut lines: Vec<&str> = out.lines().collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        ["5", "5 6", "sum 2, call 2, cos 1", "sum 41, call 1, cos 1"]
    );
}

#[test]
fn a_static_library_carries_the_c_objects_it_links() {
    let Some(cc) = compiler() else {
        eprintln!("no C compiler: skipped");
        return;
    };
    let dir = scratch("carry");
    std::fs::write(dir.join("twice.c"), "int twice(int x) { return 2 * x; }\n").unwrap();
    succeed(
        Command::new(&cc)
            .args(["-O2", "-c", "twice.c", "-o", "twice.o"])
            .current_dir(&dir),
    );
    let out = run(
        &dir,
        &cc,
        "@link(\"twice.o\")\next \"C\" fn twice(x: int32) -> int32\n\n@export\nfn pl_four(x: int32) -> int32 = unsafe { twice(twice(x)) }\n",
        "#include <stdio.h>\n#include \"calc.h\"\nint main(void) { printf(\"%d\\n\", pl_four(10)); return 0; }\n",
    );
    assert_eq!(out, "40\n");
}

#[test]
fn a_library_of_another_kind_is_refused() {
    let dir = scratch("flag");
    std::fs::write(dir.join("calc.pel"), CALC).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "--lib=archive", "calc.pel"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
}

/// A Windows static library is its own `.lib`: the import library of a DLL must not be written over it.
#[test]
fn a_windows_static_library_is_not_an_import_library() {
    let dir = scratch("winstatic");
    std::fs::write(dir.join("calc.pel"), CALC).unwrap();
    succeed(
        Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["build", "--lib=static", "--target=windows", "calc.pel"])
            .current_dir(&dir),
    );
    let bytes = std::fs::read(dir.join("calc.lib")).unwrap();
    let marker = b"__IMPORT_DESCRIPTOR";
    assert!(!bytes.windows(marker.len()).any(|w| w == marker));
}

/// The header and the import library are named after the DLL, also one called `lib.dll`.
#[test]
fn a_windows_library_keeps_its_own_name() {
    let dir = scratch("winname");
    std::fs::write(dir.join("calc.pel"), CALC).unwrap();
    for name in ["lib", "library"] {
        succeed(
            Command::new(env!("CARGO_BIN_EXE_pelago"))
                .args(["build", "--lib", "--target=windows", "-o"])
                .args([&format!("{name}.dll"), "calc.pel"])
                .current_dir(&dir),
        );
        assert!(dir.join(format!("{name}.h")).exists());
        assert!(dir.join(format!("{name}.lib")).exists());
    }
}
