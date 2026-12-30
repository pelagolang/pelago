//! `pelbind` against real headers. On Linux with gcc installed, gcc is the referee: the preprocessed tokens of
//! each header must be the same as `gcc -E` gives. Users never need gcc.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::process::{Command, Output};

const HEADERS: &[&str] = &[
    "assert.h",
    "ctype.h",
    "errno.h",
    "fcntl.h",
    "limits.h",
    "math.h",
    "pthread.h",
    "signal.h",
    "stddef.h",
    "stdint.h",
    "stdio.h",
    "stdlib.h",
    "string.h",
    "sys/mman.h",
    "sys/socket.h",
    "sys/stat.h",
    "time.h",
    "ucontext.h",
    "unistd.h",
    "wchar.h",
    "zlib.h",
    "sqlite3.h",
];

fn pelbind(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pelbind"))
        .args(args)
        .output()
        .expect("pelbind runs")
}

/// Text without white space outside literals and without line markers, so that only the tokens are compared.
fn squeeze(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut quote = None;
        let mut escaped = false;
        for c in line.chars() {
            if let Some(q) = quote {
                out.push(c);
                if !escaped && c == q {
                    quote = None;
                }
                escaped = !escaped && c == '\\';
            } else if !c.is_whitespace() {
                out.push(c);
                if c == '"' || c == '\'' {
                    quote = Some(c);
                }
            }
        }
    }
    out
}

#[test]
fn system_headers_preprocess_as_gcc_does() {
    if Command::new("gcc").arg("--version").output().is_err() {
        eprintln!("skipped: gcc is not installed");
        return;
    }
    let mut compared = 0;
    for header in HEADERS {
        let source = format!("#include <{header}>\n");
        let file = std::env::temp_dir().join(format!(
            "pelbind-{}-{}.c",
            std::process::id(),
            header.replace('/', "-")
        ));
        std::fs::write(&file, source).expect("a temporary file");
        let gcc = Command::new("gcc")
            .args(["-E", "-P", "-std=gnu17", "-fcf-protection=none"])
            .arg(&file)
            .output()
            .expect("gcc runs");
        let _ = std::fs::remove_file(&file);
        // A header whose package is not installed here.
        if !gcc.status.success() {
            continue;
        }
        let ours = pelbind(&[header, "--preprocess-only"]);
        assert!(
            ours.status.success(),
            "{header}: {}",
            String::from_utf8_lossy(&ours.stderr)
        );
        let (ours, gcc) = (
            squeeze(&String::from_utf8_lossy(&ours.stdout)),
            squeeze(&String::from_utf8_lossy(&gcc.stdout)),
        );
        if ours != gcc {
            let at = ours
                .bytes()
                .zip(gcc.bytes())
                .take_while(|(a, b)| a == b)
                .count()
                .saturating_sub(40);
            let near = |s: &str| {
                String::from_utf8_lossy(&s.as_bytes()[at.min(s.len())..(at + 120).min(s.len())])
                    .into_owned()
            };
            panic!(
                "{header} differs\nours: {}\ngcc:  {}",
                near(&ours),
                near(&gcc)
            );
        }
        compared += 1;
    }
    assert!(compared > 0);
}

#[test]
fn wrong_usage_and_missing_headers() {
    assert_eq!(pelbind(&[]).status.code(), Some(2));
    assert_eq!(pelbind(&["x.h", "--nope"]).status.code(), Some(2));
    let missing = pelbind(&["no-such-header.h", "--preprocess-only"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("cannot find the header"));
    let cross = pelbind(&["stdio.h", "--preprocess-only", "--target", "macos"]);
    assert_eq!(cross.status.code(), Some(2));
}

/// Builds a C program that prints what gcc makes of every fact `pelbind --layouts` reported.
fn referee(header: &str, facts: &str) -> String {
    let mut body = String::new();
    for line in facts.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        body.push_str(&match f[0] {
            "S" => format!("printf(\"S\\t{0}\\t%zu\\t%zu\\n\", sizeof({0}), _Alignof({0}));\n", f[1]),
            "F" => format!("printf(\"F\\t{0}\\t{1}\\t%zu\\n\", __builtin_offsetof({0}, {1}));\n", f[1], f[2]),
            // A bit field has no address: set all its bits and look where they are.
            _ => format!(
                "{{ union {{ {0} v; unsigned char b[sizeof({0})]; }} u; memset(&u, 0, sizeof u); u.v.{1} = -1; \
                 size_t i = 0; while (i < sizeof u.b * 8 && !(u.b[i / 8] >> (i % 8) & 1)) i++; unsigned n = 0; \
                 for (size_t j = 0; j < sizeof u.b * 8; j++) n += u.b[j / 8] >> (j % 8) & 1; \
                 printf(\"B\\t{0}\\t{1}\\t%zu\\t%u\\n\", i, n); }}\n",
                f[1], f[2]
            ),
        });
    }
    format!("#include {header}\n#include <stdio.h>\n#include <string.h>\n#include <stddef.h>\nint main(void) {{\n{body}}}\n")
}

/// Compares the layouts of one header. False when the header is not installed.
fn layouts_agree(header: &str, label: &str) -> bool {
    let ours = pelbind(&[header, "--layouts"]);
    if !ours.status.success() {
        return false;
    }
    let ours = String::from_utf8_lossy(&ours.stdout).into_owned();
    let include = if std::path::Path::new(header).is_file() {
        format!("\"{header}\"")
    } else {
        format!("<{header}>")
    };
    let stem = std::env::temp_dir().join(format!("pelbind-layout-{}-{label}", std::process::id()));
    let (c, exe) = (stem.with_extension("c"), stem.with_extension("bin"));
    std::fs::write(&c, referee(&include, &ours)).expect("a temporary file");
    let built = Command::new("gcc")
        .args(["-w", "-std=gnu17", "-o"])
        .arg(&exe)
        .arg(&c)
        .output()
        .expect("gcc runs");
    assert!(
        built.status.success(),
        "{header}: {}",
        String::from_utf8_lossy(&built.stderr)
    );
    let theirs = Command::new(&exe).output().expect("the referee runs");
    let _ = (std::fs::remove_file(&c), std::fs::remove_file(&exe));
    let theirs = String::from_utf8_lossy(&theirs.stdout).into_owned();
    for (a, b) in ours.lines().zip(theirs.lines()) {
        assert_eq!(a, b, "{header}: pelbind (left) and gcc (right) differ");
    }
    assert_eq!(ours.lines().count(), theirs.lines().count(), "{header}");
    true
}

#[test]
fn system_structs_are_laid_out_as_gcc_does() {
    if Command::new("gcc").arg("--version").output().is_err() {
        eprintln!("skipped: gcc is not installed");
        return;
    }
    let compared = HEADERS
        .iter()
        .enumerate()
        .filter(|(i, h)| layouts_agree(h, &i.to_string()))
        .count();
    assert!(compared > 0);
}

/// Structs with bit fields, packing and alignment, made from a fixed seed.
fn random_structs(seed: u64) -> String {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut roll = move |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    const TYPES: &[&str] = &[
        "char",
        "short",
        "int",
        "unsigned",
        "long",
        "long long",
        "float",
        "double",
        "void *",
        "_Bool",
        "__int128",
        "long double",
    ];
    const BITS: &[(&str, u64)] = &[
        ("unsigned char", 8),
        ("short", 16),
        ("int", 32),
        ("unsigned", 32),
        ("long long", 64),
        ("_Bool", 1),
        ("unsigned long long", 64),
    ];
    const ATTRIBUTES: &[&str] = &[
        " __attribute__((packed))",
        " __attribute__((aligned(2)))",
        " __attribute__((aligned(8)))",
        " __attribute__((aligned(16)))",
    ];
    let mut source = String::new();
    for s in 0..25 {
        let mut fields = String::new();
        for f in 0..=roll(8) {
            match roll(10) {
                0..=3 => {
                    let (t, width) = BITS[roll(BITS.len() as u64) as usize];
                    let w = 1 + roll(width);
                    if roll(10) == 0 {
                        let w = if roll(2) == 0 { 0 } else { w };
                        fields.push_str(&format!("  {t} : {w};\n"));
                    } else {
                        fields.push_str(&format!("  {t} f{f} : {w};\n"));
                    }
                }
                4 if s > 0 => fields.push_str(&format!("  struct s{} f{f};\n", roll(s))),
                5 => fields.push_str(&format!(
                    "  union {{ {} a{f}; char b{f}[{}]; }};\n",
                    TYPES[roll(TYPES.len() as u64) as usize],
                    1 + roll(9)
                )),
                _ => {
                    let t = TYPES[roll(TYPES.len() as u64) as usize];
                    let array = if roll(5) == 0 {
                        format!("[{}]", 1 + roll(5))
                    } else {
                        String::new()
                    };
                    let attribute = if roll(7) == 0 {
                        ATTRIBUTES[roll(4) as usize]
                    } else {
                        ""
                    };
                    fields.push_str(&format!("  {t} f{f}{array}{attribute};\n"));
                }
            }
        }
        let attribute = if roll(7) == 0 {
            ATTRIBUTES[roll(4) as usize]
        } else {
            ""
        };
        let pack = (roll(5) == 0).then(|| 1 << roll(4));
        if let Some(p) = pack {
            source.push_str(&format!("#pragma pack(push, {p})\n"));
        }
        source.push_str(&format!(
            "struct{attribute} s{s} {{\n{fields}  char last;\n}};\n"
        ));
        if pack.is_some() {
            source.push_str("#pragma pack(pop)\n");
        }
    }
    source
}

#[test]
fn random_structs_are_laid_out_as_gcc_does() {
    if Command::new("gcc").arg("--version").output().is_err() {
        eprintln!("skipped: gcc is not installed");
        return;
    }
    for seed in 0..40 {
        let file =
            std::env::temp_dir().join(format!("pelbind-random-{}-{seed}.h", std::process::id()));
        std::fs::write(&file, random_structs(seed)).expect("a temporary file");
        assert!(
            layouts_agree(&file.to_string_lossy(), &format!("r{seed}")),
            "seed {seed} could not be read"
        );
        let _ = std::fs::remove_file(&file);
    }
}

/// Runs the `pelago` built beside `pelbind`.
fn pelago(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .output()
        .expect("pelago runs")
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pelbind-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("a temporary directory");
    dir
}

#[test]
fn bindings_for_system_headers_type_check() {
    if Command::new("gcc").arg("--version").output().is_err() {
        eprintln!("skipped: gcc is not installed");
        return;
    }
    let dir = scratch("headers");
    for header in HEADERS {
        let out = dir.join(format!("{}.pel", header.replace(['/', '.'], "_")));
        let made = pelbind(&[header, "-o", out.to_str().unwrap()]);
        // A header whose package is not installed here.
        if !made.status.success() {
            assert!(
                String::from_utf8_lossy(&made.stderr).contains("cannot find the header"),
                "{header}: {}",
                String::from_utf8_lossy(&made.stderr)
            );
            continue;
        }
        let mut text = std::fs::read_to_string(&out).unwrap();
        text.push_str("\nfn main() {}\n");
        std::fs::write(&out, text).unwrap();
        let checked = pelago(&["check", out.to_str().unwrap()]);
        assert!(
            checked.status.success(),
            "{header}: {}",
            String::from_utf8_lossy(&checked.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn bindings_call_a_c_library() {
    if Command::new("gcc").arg("--version").output().is_err() {
        eprintln!("skipped: gcc is not installed");
        return;
    }
    let dir = scratch("calls");
    let library = dir.join("libfeatures.so");
    let built = Command::new("gcc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&library)
        .arg("tests/pelbind/features.c")
        .output()
        .expect("gcc runs");
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let out = dir.join("app.pel");
    let made = pelbind(&[
        "tests/pelbind/features.h",
        "--link",
        "features",
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        made.status.success(),
        "{}",
        String::from_utf8_lossy(&made.stderr)
    );
    // `--check` agrees with what was just written.
    let again = pelbind(&[
        "tests/pelbind/features.h",
        "--link",
        "features",
        "--check",
        "-o",
        out.to_str().unwrap(),
    ]);
    assert_eq!(again.status.code(), Some(0));
    let mut text = std::fs::read_to_string(&out).unwrap();
    // The layout test becomes a function the program calls.
    text = text.replace(
        "test \"structs are laid out as C lays them out\" {",
        "fn layouts() {",
    );
    let program = std::fs::read_to_string("tests/pelbind/main.pel").unwrap();
    text.push_str(&program.replace("fn main() {", "fn main() {\n    layouts()"));
    std::fs::write(&out, text).unwrap();
    let ran = pelago(&[
        "run",
        "--native",
        &format!("--lib-path={}", dir.display()),
        out.to_str().unwrap(),
    ]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        std::fs::read_to_string("tests/pelbind/main.out").unwrap()
    );
    let _ = std::fs::remove_dir_all(dir);
}

/// Functions written in a header do in Pelago what they do in C.
#[test]
fn translated_inline_functions_behave_as_in_c() {
    if Command::new("gcc").arg("--version").output().is_err() {
        eprintln!("skipped: gcc is not installed");
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pelbind");
    let tmp = scratch("inline");
    let out = tmp.join("inline.pel");
    let header = dir.join("inline.h");
    let bound = pelbind(&[header.to_str().unwrap(), "-o", out.to_str().unwrap()]);
    assert!(
        bound.status.success(),
        "{}",
        String::from_utf8_lossy(&bound.stderr)
    );
    let exe = tmp.join("inline_c");
    let built = Command::new("gcc")
        .args(["-w", "-o"])
        .arg(&exe)
        .arg(dir.join("inline.c"))
        .status()
        .expect("gcc runs");
    assert!(built.success());
    let expected = Command::new(&exe).output().expect("the C program runs");
    let mut program = std::fs::read_to_string(&out).unwrap();
    program.push_str(&std::fs::read_to_string(dir.join("inline_main.pel")).unwrap());
    std::fs::write(&out, program).unwrap();
    let ran = pelago(&["run", "--native", out.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&expected.stdout)
    );
    let _ = std::fs::remove_dir_all(tmp);
}

/// GNU assembly in AT&T order becomes `asm` blocks in Intel order.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn inline_assembly_is_translated() {
    let tmp = scratch("asm");
    let header = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pelbind/assembly.h");
    let out = tmp.join("assembly.pel");
    let bound = pelbind(&[header.to_str().unwrap(), "-o", out.to_str().unwrap()]);
    assert!(
        bound.status.success(),
        "{}",
        String::from_utf8_lossy(&bound.stderr)
    );
    let mut program = std::fs::read_to_string(&out).unwrap();
    assert!(!program.contains("Left out"), "{program}");
    // A `use` comes before the declarations.
    let declarations = program.find("pub ").expect("a declaration");
    program.insert_str(declarations, "use std.ffi\n\n");
    program.push_str(
        "\nfn main() {\n    var xs: [uint32; 3] = [7, 9, 11]\n    unsafe {\n        pause_twice()\n        \
         print(swap32(0x01020304), addx(40, 2), load(ffi.address(inout xs[0])), ticks() > 0)\n    }\n}\n",
    );
    std::fs::write(&out, program).unwrap();
    let ran = pelago(&["run", "--native", out.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "67305985 42 9 true\n");
    // Port input and output need privileges to run, so these are only checked.
    let out = tmp.join("io.pel");
    let bound = pelbind(&["sys/io.h", "-o", out.to_str().unwrap()]);
    assert!(
        bound.status.success(),
        "{}",
        String::from_utf8_lossy(&bound.stderr)
    );
    let mut ports = std::fs::read_to_string(&out).unwrap();
    assert!(
        ports.contains("\"in #t1, #t2\"") && ports.contains("\"rep insb\""),
        "{ports}"
    );
    ports.push_str("\nfn main() {}\n");
    std::fs::write(&out, ports).unwrap();
    let checked = pelago(&["check", out.to_str().unwrap()]);
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let _ = std::fs::remove_dir_all(tmp);
}

/// Function-like macros become functions, typed by their casts or by `pelbind.yaml`.
#[test]
fn macros_are_translated_with_hints() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pelbind");
    let tmp = scratch("macros");
    let out = tmp.join("macros.pel");
    std::fs::copy(dir.join("macros.yaml"), tmp.join("pelbind.yaml")).unwrap();
    let header = dir.join("macros.h");
    let bound = pelbind(&[header.to_str().unwrap(), "-o", out.to_str().unwrap()]);
    assert!(
        bound.status.success(),
        "{}",
        String::from_utf8_lossy(&bound.stderr)
    );
    let mut program = std::fs::read_to_string(&out).unwrap();
    program.push_str(
        "\nfn main() {\n    var a: int32 = 1\n    var b: int32 = 2\n    SWAP(inout a, inout b)\n    \
         var c: int32 = 5\n    print(HTONS(4660), SQUARE(-7), MAKE_ID(1, 2), a, b, INC(inout c), c, \
         CLAMP(12, 0, 10))\n    const big: uint32 = 16877\n    print(MIN(c, a), IS_DIR(big), IS_DIR(a))\n}\n",
    );
    std::fs::write(&out, program).unwrap();
    let ran = pelago(&["run", "--native", out.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&ran.stdout),
        "13330 49 65538 2 1 5 6 10\n2 true false\n"
    );
    let _ = std::fs::remove_dir_all(tmp);
}

/// SQLite and zlib, used through wrappers without `unsafe`.
#[cfg(target_os = "linux")]
#[test]
fn wrappers_need_no_unsafe() {
    for (name, header, expected) in [
        (
            "sqlite",
            "/usr/include/sqlite3.h",
            "true\ntrue\n7 some(\"seven\")\ntrue some(\"near \"nonsense\": syntax error\")\n",
        ),
        (
            "zlib",
            "/usr/include/zlib.h",
            "true\ntrue\n1000 true\n5\n5 104\n",
        ),
    ] {
        if !std::path::Path::new(header).is_file() {
            assert!(
                std::env::var_os("CI").is_none(),
                "CI installs {name}'s headers"
            );
            eprintln!("skipped: {header} is not installed");
            continue;
        }
        let from = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/pelbind")
            .join(name);
        let tmp = scratch(name);
        for file in ["pelbind.yaml", "main.pel"] {
            std::fs::copy(from.join(file), tmp.join(file)).unwrap();
        }
        std::fs::write(tmp.join("pelago.yaml"), "format: 1\n").unwrap();
        let raw = tmp.join(format!("{name}.pel"));
        // The programs import the raw bindings as `.sqlite` or `.zlib`.
        let bound = pelbind(&[
            "--config",
            tmp.join("pelbind.yaml").to_str().unwrap(),
            "-o",
            raw.to_str().unwrap(),
            "--wrappers",
            tmp.join("safe.pel").to_str().unwrap(),
        ]);
        assert!(
            bound.status.success(),
            "{}",
            String::from_utf8_lossy(&bound.stderr)
        );
        let main = std::fs::read_to_string(tmp.join("main.pel")).unwrap();
        assert!(!main.contains("unsafe"), "{name}");
        let ran = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--native", "."])
            .current_dir(&tmp)
            .output()
            .unwrap();
        assert!(
            ran.status.success(),
            "{}",
            String::from_utf8_lossy(&ran.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&ran.stdout), expected, "{name}");
        let _ = std::fs::remove_dir_all(tmp);
    }
}

/// Two targets give one file: what differs goes under `meta if`.
#[test]
fn several_targets_share_one_file() {
    let mingw = "/usr/x86_64-w64-mingw32";
    if !cfg!(target_os = "linux") || !std::path::Path::new(mingw).is_dir() {
        eprintln!("skipped: needs Linux and MinGW-w64's headers");
        return;
    }
    let tmp = scratch("multi");
    let header = tmp.join("multi.h");
    std::fs::write(
        &header,
        "#ifdef _WIN32\nint win_only(void);\n#else\nint unix_only(void);\n#endif\nstruct s { long n; };\nint both(struct s *s);\n",
    )
    .unwrap();
    let out = tmp.join("multi.pel");
    let bound = pelbind(&[
        header.to_str().unwrap(),
        "--target",
        "linux",
        "--target",
        "windows",
        "--sysroot",
        mingw,
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        bound.status.success(),
        "{}",
        String::from_utf8_lossy(&bound.stderr)
    );
    let mut source = std::fs::read_to_string(&out).unwrap();
    assert!(
        source.contains("meta if target.os == windows {")
            && source.matches("fn both(").count() == 1,
        "{source}"
    );
    source.push_str("\nfn main() {}\n");
    std::fs::write(&out, source).unwrap();
    let checked = pelago(&["check", out.to_str().unwrap()]);
    assert!(
        checked.status.success(),
        "{}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn thread_local_variables_are_bound() {
    let tmp = scratch("threadlocal");
    let header = tmp.join("t.h");
    std::fs::write(&header, "__thread int counter;\n").unwrap();
    let path = header.to_str().unwrap();
    let bound = pelbind(&[path]);
    let text = String::from_utf8_lossy(&bound.stdout);
    assert!(
        text.contains("@threadLocal\npub ext \"C\" var counter"),
        "{text}"
    );
    let bound = pelbind(&[path, "--target=windows"]);
    let text = String::from_utf8_lossy(&bound.stdout);
    assert!(!text.contains("@threadLocal"), "{text}");
}

#[test]
fn big_integers_cross_by_value() {
    let tmp = scratch("bitint");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/pelbind");
    let library = tmp.join(if cfg!(target_os = "macos") {
        "libbitint.dylib"
    } else {
        "libbitint.so"
    });
    // Only clang has `_BitInt` on every architecture this runs on.
    let built = std::process::Command::new("clang")
        .args(["-shared", "-fPIC", "-O1", "-o"])
        .arg(&library)
        .arg(dir.join("bitint.c"))
        .output();
    if cfg!(windows) || !built.is_ok_and(|o| o.status.success()) {
        return;
    }
    let out = tmp.join("bitint.pel");
    let header = dir.join("bitint.h");
    let bound = pelbind(&[
        header.to_str().unwrap(),
        "--link",
        library.to_str().unwrap(),
        "-o",
        out.to_str().unwrap(),
    ]);
    assert!(
        bound.status.success(),
        "{}",
        String::from_utf8_lossy(&bound.stderr)
    );
    let mut program = std::fs::read_to_string(&out).unwrap();
    program.push_str(
        "\nfn main() {\n    unsafe {\n        print(narrow(2047), low(63))\n        \
         print(twice(bitint128 { words: [21, 0] }).words[0])\n        \
         const big = wide(5, ubitint200 { words: [1, 2, 3, 4] })\n        \
         print(big.words[0], big.words[3])\n    }\n}\n",
    );
    std::fs::write(&out, program).unwrap();
    let ran = pelago(&["run", "--native", out.to_str().unwrap()]);
    assert!(
        ran.status.success(),
        "{}",
        String::from_utf8_lossy(&ran.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "-2048 31\n42\n6 4\n");
}
