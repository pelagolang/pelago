//! C object files and static libraries linked into a program by the compiler itself. The C is compiled here with
//! the machine's compiler (`CC`, else `clang`, else `cc`); without one the tests do nothing.

use pelago::native::{Arch, Os};
use std::path::{Path, PathBuf};
use std::process::Command;

fn tool(var: &str, names: &[&str]) -> Option<String> {
    let set = std::env::var(var).ok();
    set.into_iter()
        .chain(names.iter().map(|n| n.to_string()))
        .find(|n| {
            Command::new(n)
                .arg("--version")
                .output()
                .is_ok_and(|o| o.status.success())
        })
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-link-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Compiles `source` (a file under `tests/link`, or C text) to `dir/name.o`.
fn cc(dir: &Path, name: &str, source: &str, flags: &[&str]) -> bool {
    let Some(cc) = tool("CC", &["clang", "cc"]) else {
        eprintln!("no C compiler: skipped");
        return false;
    };
    let file = if source.ends_with(".c") {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/link")
            .join(source)
    } else {
        let f = dir.join(format!("{name}.c"));
        std::fs::write(&f, source).unwrap();
        f
    };
    let out = Command::new(cc)
        .args(["-O2", "-ffreestanding", "-fno-stack-protector"])
        .args(flags)
        .arg("-c")
        .arg(file)
        .arg("-o")
        .arg(dir.join(format!("{name}.o")))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}

fn archive(dir: &Path, name: &str, members: &[&str]) -> bool {
    let Some(ar) = tool("AR", &["llvm-ar", "ar"]) else {
        eprintln!("no archiver: skipped");
        return false;
    };
    let ok = Command::new(ar)
        .current_dir(dir)
        .args(["rcs", name])
        .args(members)
        .status()
        .unwrap();
    assert!(ok.success());
    true
}

/// Builds `src` in `dir`, runs the program, gives (success, stdout, stderr).
fn run(dir: &Path, src: &str, flags: &[&str]) -> (bool, String, String) {
    std::fs::write(dir.join("prog.pel"), src).unwrap();
    let exe = dir.join(if cfg!(windows) { "prog.exe" } else { "prog" });
    let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("build")
        .args(flags)
        .arg("-o")
        .arg(&exe)
        .arg(dir.join("prog.pel"))
        .output()
        .unwrap();
    let text = |b: &[u8]| String::from_utf8_lossy(b).replace("\r\n", "\n");
    if !built.status.success() {
        return (false, String::new(), text(&built.stderr));
    }
    let out = Command::new(&exe).output().unwrap();
    (out.status.success(), text(&out.stdout), text(&out.stderr))
}

const SHIM: &str = r#"
@link("shim.o")
ext "C" fn apply(which: int32, a: int32, b: int32) -> int32
@link("shim.o")
ext "C" fn name_length(i: int32) -> int32
@link("shim.o")
ext "C" fn bump() -> int32
@link("shim.o")
ext "C" fn frame(i: int32) -> int64
@link("shim.o")
ext "C" fn half(x: float64) -> float64

fn main() {
    print(unsafe { apply(0, 6, 7) })
    print(unsafe { apply(1, 6, 7) })
    print(unsafe { name_length(2) })
    print(unsafe { bump() })
    print(unsafe { bump() })
    print(unsafe { frame(70) })
    print(unsafe { half(3.0) })
}
"#;

#[test]
fn a_self_contained_object_is_linked_into_the_program() {
    for (i, flags) in [
        &[][..],
        &["-O0"],
        &["-ffunction-sections", "-fdata-sections"],
    ]
    .iter()
    .enumerate()
    {
        let dir = scratch(&format!("shim{i}"));
        if !cc(&dir, "shim", "shim.c", flags) {
            return;
        }
        let (ok, out, err) = run(&dir, SHIM, &[]);
        assert!(ok, "{flags:?}: {err}");
        assert_eq!(out, "13\n42\n4\n7\n10\n7\n4.5\n", "{flags:?}");
        // No library is loaded: on Linux the executable stays static.
        if cfg!(target_os = "linux") {
            let image = std::fs::read(dir.join("prog")).unwrap();
            assert!(!image.windows(7).any(|w| w == b"libc.so"));
        }
    }
}

#[test]
fn a_static_library_may_call_the_c_library_and_its_own_members() {
    let dir = scratch("archive");
    if !cc(&dir, "uses", "uses.c", &[])
        || !cc(&dir, "helper", "helper.c", &[])
        || !archive(&dir, "libuses.a", &["uses.o", "helper.o"])
    {
        return;
    }
    let src = r#"
@link("libuses.a")
ext "C" fn report(v: int32) -> int32

fn main() {
    print("start")
    print(unsafe { report(14) })
}
"#;
    let (ok, out, err) = run(&dir, src, &[]);
    assert!(ok, "{err}");
    // The order of the two streams' buffers is the C library's business.
    for line in ["start\n", "c says 42\n", "9\n"] {
        assert!(out.contains(line), "{out:?}");
    }
    // By its bare name, from a `--lib-path` directory that has no shared library of that name.
    if cfg!(windows) {
        std::fs::copy(dir.join("libuses.a"), dir.join("uses.lib")).unwrap();
    }
    let lib_path = format!("--lib-path={}", dir.display());
    let (ok, _, err) = run(&dir, &src.replace("libuses.a", "uses"), &[&lib_path]);
    assert!(ok, "{err}");
}

#[test]
fn what_cannot_be_linked_is_named() {
    let dir = scratch("errors");
    if !cc(
        &dir,
        "lost",
        "int nowhere(void); int f(void) { return nowhere(); }",
        &[],
    ) || !cc(&dir, "one", "int f(void) { return 1; }", &[])
        || !cc(
            &dir,
            "tls",
            "__thread int t; int f(void) { return t; }",
            &[],
        )
        || !cc(&dir, "two", "int f(void) { return 2; }", &[])
    {
        return;
    }
    let program = |lib: &str| {
        format!("@link(\"{lib}\")\next \"C\" fn f() -> int32\nfn main() {{ print(unsafe {{ f() }}) }}\n")
    };
    let fails = |src: &str, part: &str| {
        let (ok, _, err) = run(&dir, src, &[]);
        assert!(!ok && err.contains(part), "wanted `{part}`: {err}");
    };
    fails(&program("lost.o"), "undefined symbol `nowhere`, used by");
    fails(&program("tls.o"), "thread-local storage");
    fails(&program("none.o"), "no such file");
    fails(
        "@link(\"one.o\")\next \"C\" fn f() -> int32\n@link(\"two.o\")\next \"C\" fn g() -> int32\n\
         fn main() { print(unsafe { f() + g() }) }\n",
        "`f` is defined twice",
    );
}

#[test]
fn a_damaged_input_is_an_error_and_never_a_panic() {
    let dir = scratch("damaged");
    if !cc(&dir, "shim", "shim.c", &[]) || !archive(&dir, "libshim.a", &["shim.o"]) {
        return;
    }
    let (Some(os), Some(arch)) = (Os::host(), Arch::host()) else {
        return;
    };
    let object = std::fs::read(dir.join("shim.o")).unwrap();
    let library = std::fs::read(dir.join("libshim.a")).unwrap();
    let mut seed = 0x9E37_79B9_7F4A_7C15u64;
    let mut next = move |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % n as u64) as usize
    };
    for round in 0..3000 {
        let mut bytes = object.clone();
        for _ in 0..1 + round % 6 {
            let at = next(bytes.len());
            bytes[at] = next(256) as u8;
        }
        if round % 10 == 0 {
            bytes.truncate(next(bytes.len()));
        }
        let _ = pelago::link::read("damaged.o", &bytes, os, arch);
        let mut lib = library.clone();
        let at = next(lib.len().min(400));
        lib[at] = next(256) as u8;
        let _ = pelago::link::ar::members(&lib);
    }
}

/// Programs are position independent, so linked C data that holds addresses is adjusted at start: by the program
/// itself when it is static, by the loader when it calls the C library.
#[test]
#[cfg(target_os = "linux")]
fn linked_addresses_follow_a_program_that_moves() {
    let c = "static const char *const names[] = {\"ab\", \"cde\"};\n\
             static int inc(int a) { return a + 1; }\n\
             static int dbl(int a) { return a * 2; }\n\
             int (*ops[])(int) = {inc, dbl};\n\
             int run(int i) { int k = 0; while (names[i & 1][k]) k++; return ops[i & 1](k); }\n";
    let alone = "@link(\"t.o\")\next \"C\" fn run(i: int32) -> int32\n\
                 fn main() {\n    print(unsafe { run(0) })\n    print(unsafe { run(1) })\n}\n";
    let with_library = "@link(\"t.o\")\next \"C\" fn run(i: int32) -> int32\n\
                        ext \"C\" fn abs(i: int32) -> int32\n\
                        fn main() {\n    print(unsafe { run(0) })\n    print(unsafe { abs(-6) })\n}\n";
    // `ET_DYN` is 3, `ET_EXEC` is 2: C built without `-fPIC` keeps the program at its usual address.
    for (flags, kind) in [(&["-fPIC"][..], 3), (&["-fno-pic", "-fno-pie"], 2)] {
        let dir = scratch(&format!("moves{kind}"));
        if !cc(&dir, "t", c, flags) {
            return;
        }
        for (src, want) in [(alone, "3\n6\n"), (with_library, "3\n6\n")] {
            let (ok, out, err) = run(&dir, src, &[]);
            assert!(ok, "{flags:?}: {err}");
            assert_eq!(out, want, "{flags:?}");
            let image = std::fs::read(dir.join("prog")).unwrap();
            // x86-64 code built without `-fPIC` holds 4-byte addresses; AArch64 code does not.
            if cfg!(target_arch = "x86_64") {
                assert_eq!(image[16], kind, "{flags:?}");
            }
        }
    }
}

/// Variables of a linked object: set ones, zeroed ones and tentative ones, seen alike from both sides.
#[test]
fn a_linked_objects_variables_are_shared() {
    let dir = scratch("vars");
    let c = "int set = 7; int zeroed; int common_one; static int here = 5; int *at = &here;\n\
             long total(void) { return set + 10 * zeroed + 100 * common_one + 1000 * *at; }\n";
    if !cc(&dir, "vars", c, &["-fcommon"]) {
        return;
    }
    let src = r#"
@link("vars.o") ext "C" var set: int32
@link("vars.o") ext "C" var zeroed: int32
@link("vars.o") ext "C" var common_one: int32
@link("vars.o") ext "C" var at: ptr
@link("vars.o") ext "C" fn total() -> int64

fn main() {
    unsafe {
        print(set, zeroed, common_one, total())
        set += 1
        zeroed = 2
        common_one = 3
        print(set, total())
    }
}
"#;
    for flags in [&[][..], &["--no-opt"]] {
        let (ok, out, err) = run(&dir, src, flags);
        assert!(ok, "{flags:?}: {err}");
        assert_eq!(out, "7 0 0 5007\n8 5328\n", "{flags:?}");
    }
}

/// What moves with a library: tables of function and string addresses, a pointer into zeroed data, and a call of
/// the C library.
const MOVES: &str = r#"
#include <stdint.h>
#include <string.h>
static int32_t twice(int32_t x) { return 2 * x; }
static int32_t thrice(int32_t x) { return 3 * x; }
static int32_t (*const ops[])(int32_t) = { twice, thrice };
static const char *const names[] = { "a", "bcd", "efghi" };
int32_t counts[1000];
int32_t *cursor = &counts[3];
int32_t apply(int32_t w, int32_t x) { return ops[w](x); }
int32_t name_length(int32_t i) { return (int32_t)strlen(names[i]); }
int32_t bump(int32_t by) { *cursor += by; return counts[3]; }
"#;

/// Loads the library the way a plugin is loaded, so that no import library is needed.
const HOST: &str = r#"
#include <stdint.h>
#include <stdio.h>
#ifdef _WIN32
#include <windows.h>
#else
#include <dlfcn.h>
#endif
int main(int argc, char **argv) {
#ifdef _WIN32
    int32_t (*go)(int32_t) = (int32_t (*)(int32_t))(void *)GetProcAddress(LoadLibraryA(argv[1]), "pl_go");
#else
    int32_t (*go)(int32_t) = (int32_t (*)(int32_t))dlsym(dlopen(argv[1], RTLD_NOW), "pl_go");
#endif
    int a = go(1);
    printf("%d %d\n", a, (int)go(2));
    return 0;
}
"#;

#[test]
fn a_shared_library_links_c_objects_that_move_with_it() {
    for (i, flags) in [&["-O2"][..], &["-O0"]].iter().enumerate() {
        let dir = scratch(&format!("shared{i}"));
        if !cc(&dir, "moves", MOVES, flags) {
            return;
        }
        let pel = r#"
@link("moves.o")
ext "C" fn apply(w: int32, x: int32) -> int32
@link("moves.o")
ext "C" fn name_length(i: int32) -> int32
@link("moves.o")
ext "C" fn bump(by: int32) -> int32

@export
fn pl_go(x: int32) -> int32 = unsafe { apply(0, x) + apply(1, x) * 100 + name_length(2) * 10000 + bump(x) * 100000 }
"#;
        std::fs::write(dir.join("calc.pel"), pel).unwrap();
        let library = dir.join(if cfg!(windows) {
            "calc.dll"
        } else if cfg!(target_os = "macos") {
            "libcalc.dylib"
        } else {
            "libcalc.so"
        });
        let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["build", "--lib", "calc.pel"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        std::fs::write(dir.join("host.c"), HOST).unwrap();
        let Some(compiler) = tool("CC", &["clang", "cc", "gcc"]) else {
            return;
        };
        let host = dir.join(if cfg!(windows) { "host.exe" } else { "host" });
        let mut link = Command::new(compiler);
        link.current_dir(&dir).arg("host.c").arg("-o").arg(&host);
        if cfg!(target_os = "linux") {
            link.arg("-ldl");
        }
        assert!(link.status().unwrap().success());
        let out = Command::new(&host).arg(&library).output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
            "150302 350604\n",
            "{flags:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// Code that holds a fixed address cannot be put where a library lands.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_position_dependent_object_is_refused_in_a_shared_library() {
    let dir = scratch("fixed");
    if !cc(
        &dir,
        "fixed",
        "static int t[4]; long f(int i) { return (long)&t[i]; }",
        &["-fno-pic", "-mcmodel=small"],
    ) {
        return;
    }
    let pel = "@link(\"fixed.o\")\next \"C\" fn f(i: int32) -> int64\n@export\nfn g() -> int64 = unsafe { f(1) }\n";
    std::fs::write(dir.join("calc.pel"), pel).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "--lib", "calc.pel"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success() && err.contains("-fPIC"), "{err}");
}
