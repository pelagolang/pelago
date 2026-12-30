//! `embedText`, `embedBytes` and `embedDir` through the `pelago` tool.

use std::path::{Path, PathBuf};
use std::process::Command;

fn folder(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-embed-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("app/web/sub")).unwrap();
    write(&dir, "app/web/index.html", b"hello\nworld\n");
    write(&dir, "app/web/sub/b.bin", b"\x00\x01\xff");
    write(&dir, "app/web/.hidden", b"x");
    write(&dir, "outside.txt", b"secret");
    dir
}

fn write(dir: &Path, name: &str, bytes: &[u8]) {
    std::fs::write(dir.join(name), bytes).unwrap();
}

fn pelago(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .current_dir(dir.join("app"))
        .env("PELAGO_CACHE_DIR", dir.join("cache"))
        .output()
        .unwrap();
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&out.stderr));
    (out.status.success(), text)
}

const PROGRAM: &str = r#"const page: str = meta embedText("web/index.html")
const logo: [byte..] = meta embedBytes("web/sub/b.bin")
const web: assets = meta embedDir("web")

meta fn widths() -> [int] { embedText("web/index.html").lines().map(w ~> w.len()).toList() }
const table = meta widths()

fn whole() -> [byte..] = logo
fn rest() -> [byte..] = logo[1..]
fn find(p: str) -> [byte..]? = web.bytes(p)
fn maybe() -> [byte..]? = logo
fn n(w: [byte..]) -> int = w.len()

fn main() {
    print(page.len(), logo, table)
    var own = copy logo
    own.push!(7)
    print(own, logo.len(), n(whole()), n(rest()))
    for i of 0..web.len() { print(web.path(i), web.bytesAt(i).len()) }
    print(web.text("sub/b.bin") ?? "not text", web.text("nope") ?? "none")
    print(find("sub/b.bin") != none, find("zz") != none, maybe() != none)
}
"#;

#[test]
fn files_and_folders_are_in_the_program() {
    let dir = folder("run");
    write(
        &dir,
        "app/m.pel",
        PROGRAM
            .replace("logo, table", "logo.len(), table")
            .as_bytes(),
    );
    let want = "12 3 [5, 5]\n[0, 1, 255, 7] 3 3 2\nindex.html 12\nsub/b.bin 3\nnot text none\ntrue false true\n";
    for args in [&["run", "m.pel"][..], &["run", "--interp", "m.pel"]] {
        let (ok, got) = pelago(&dir, args);
        assert!(ok, "{got}");
        assert_eq!(got, want, "{args:?}");
    }
}

#[test]
fn a_changed_file_is_seen_by_the_run_cache() {
    let dir = folder("cache");
    write(
        &dir,
        "app/m.pel",
        b"const p: str = meta embedText(\"web/index.html\")\nfn main() { print(p.len()) }\n",
    );
    assert_eq!(pelago(&dir, &["run", "--cache", "m.pel"]).1, "12\n");
    write(&dir, "app/web/index.html", b"new");
    assert_eq!(pelago(&dir, &["run", "--cache", "m.pel"]).1, "3\n");
}

#[test]
fn what_cannot_be_embedded_says_why() {
    let dir = folder("errors");
    write(&dir, "app/bad.bin", b"ab\xff");
    let cases = [
        ("meta embedText(\"web/nope.html\")", "no such file"),
        (
            "meta embedText(\"bad.bin\")",
            "not UTF-8 (byte 2); use `embedBytes`",
        ),
        ("meta embedText(\"web\")", "not a regular file"),
        ("meta embedText(\"/etc/hosts\")", "write a relative path"),
        ("meta embedText(\"../outside.txt\")", "leaves the package"),
        (
            "embedText(\"web/index.html\")",
            "write `meta embedText(...)`",
        ),
        ("meta embedText(\"web/#(1)\")", "plain text literal"),
    ];
    for (expr, want) in cases {
        write(
            &dir,
            "app/m.pel",
            format!("fn main() {{ print({expr}) }}\n").as_bytes(),
        );
        let (ok, got) = pelago(&dir, &["check", "m.pel"]);
        assert!(!ok && got.contains(want), "{expr}: {got}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_cannot_leave_the_package_unless_the_user_allows_it() {
    let dir = folder("outside");
    std::os::unix::fs::symlink(dir.join("outside.txt"), dir.join("app/web/link.txt")).unwrap();
    for expr in [
        "embedText(\"web/link.txt\")",
        "embedText(\"../outside.txt\")",
    ] {
        write(
            &dir,
            "app/m.pel",
            format!("fn main() {{ print(meta {expr}) }}\n").as_bytes(),
        );
        let (ok, got) = pelago(&dir, &["run", "m.pel"]);
        assert!(!ok && got.contains("--allow-embed-outside"), "{got}");
        let (ok, got) = pelago(&dir, &["run", "--allow-embed-outside", "m.pel"]);
        assert!(ok && got == "secret\n", "{got}");
        assert!(pelago(&dir, &["check", "--allow-embed-outside", "m.pel"]).0);
    }
    write(
        &dir,
        "app/m.pel",
        b"const w: assets = meta embedDir(\"web\")\nfn main() { print(w.len()) }\n",
    );
    assert!(!pelago(&dir, &["check", "m.pel"]).0);
}

#[test]
fn only_static_windows_are_returned() {
    let dir = folder("static");
    for body in [
        "fn f(w: [byte..]) -> [byte..] = w",
        "fn f(w: [byte..]) -> [byte..] { return w[0..1] }",
        "const d: [byte..] = [1, 2]\nfn f() -> [byte..] = d",
        "fn id<T>(x: T) -> T = x\nfn f(w: [byte..]) -> [byte..] = id(w)",
    ] {
        write(
            &dir,
            "app/m.pel",
            format!("{body}\nfn main() {{}}\n").as_bytes(),
        );
        let (ok, got) = pelago(&dir, &["check", "m.pel"]);
        assert!(!ok, "{body}: {got}");
    }
}

#[test]
fn a_dependency_embeds_from_its_own_folder_only() {
    let dir = folder("deps");
    let root = dir.join("app");
    for d in ["apps/a", "libs/library/data", "deps"] {
        std::fs::create_dir_all(root.join(d)).unwrap();
    }
    write(&root, "libs/library/data/one.txt", b"1");
    write(
        &root,
        "libs/library/x.pel",
        b"pub const data: assets = meta embedDir(\"data\")\n",
    );
    write(
        &root,
        "apps/a/main.pel",
        b"import library.x\nfn main() { print(x.data.len()) }\n",
    );
    write(
        &root,
        "deps/map.yaml",
        b"format: 1\n\nmembers:\n  apps/a:\n    imports:\n      library: member:libs/library\n  libs/library:\n    imports: {}\n",
    );
    let (ok, got) = pelago(&dir, &["run", "apps/a"]);
    assert!(ok && got == "1\n", "{got}");
    write(
        &root,
        "libs/library/x.pel",
        b"pub const data: str = meta embedText(\"../../apps/a/main.pel\")\n",
    );
    let (ok, got) = pelago(&dir, &["check", "apps/a"]);
    assert!(!ok && got.contains("leaves the package"), "{got}");
}

/// Bytes that differ from place to place, so that a shifted or cut block shows.
fn noise(n: usize) -> Vec<u8> {
    (0..n as u32)
        .map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect()
}

/// Files this large are copied into the executable from disk, not through the compiler.
#[test]
fn large_files_arrive_whole_in_a_build() {
    let dir = folder("large");
    let a = noise(200_001);
    let text = "é\u{1F600}".repeat(40_000);
    write(&dir, "app/web/a.bin", &a);
    write(&dir, "app/web/t.txt", text.as_bytes());
    write(&dir, "app/web/none", b"");
    let sum = |b: &[u8]| b.iter().map(|&x| u64::from(x)).sum::<u64>();
    let program = r#"const web: assets = meta embedDir("web")
const a: [byte..] = meta embedBytes("web/a.bin")
const t: str = meta embedText("web/t.txt")
const again: [byte..] = meta embedBytes("web/a.bin")
var counted = 0

fn sum(w: [byte..]) -> int {
    var s: int = 0
    for x of w { s += x to int }
    s
}

fn main() {
    counted += 1
    print(a.len(), sum(a), sum(again), t.len(), counted)
    for i of 0..web.len() { print(web.path(i), web.bytesAt(i).len(), sum(web.bytesAt(i))) }
}
"#;
    write(&dir, "app/m.pel", program.as_bytes());
    let mut want = format!("200001 {s} {s} {} 1\n", text.len(), s = sum(&a));
    for (name, bytes) in [
        ("a.bin", a.clone()),
        ("index.html", b"hello\nworld\n".to_vec()),
        ("none", Vec::new()),
        ("sub/b.bin", b"\x00\x01\xff".to_vec()),
        ("t.txt", text.clone().into_bytes()),
    ] {
        want += &format!("{name} {} {}\n", bytes.len(), sum(&bytes));
    }
    let exe = format!("m{}", std::env::consts::EXE_SUFFIX);
    for flags in [&[][..], &["--symbols"], &["--no-opt"]] {
        let mut args = vec!["build", "-o", &exe];
        args.extend(flags);
        args.push("m.pel");
        let (ok, got) = pelago(&dir, &args);
        assert!(ok, "{got}");
        let out = Command::new(dir.join("app").join(&exe)).output().unwrap();
        assert!(out.status.success(), "{flags:?}");
        assert_eq!(String::from_utf8_lossy(&out.stdout).replace('\r', ""), want);
    }
    // Writing the executable over a file it embeds would empty the file first.
    let (ok, got) = pelago(&dir, &["build", "-o", "web/a.bin", "m.pel"]);
    assert!(!ok && got.contains("the program embeds this file"), "{got}");
    assert_eq!(std::fs::read(dir.join("app/web/a.bin")).unwrap(), a);
    // A character cut in two by the end of a piece that was read is still one; a broken one is found.
    let mut bad = "é".repeat(100_000).into_bytes();
    bad[150_001] = b'x';
    write(&dir, "app/web/t.txt", &bad);
    let (ok, got) = pelago(&dir, &["check", "m.pel"]);
    assert!(!ok && got.contains("not UTF-8 (byte 150000)"), "{got}");
}

#[test]
fn hostile_files_are_refused_without_being_read() {
    let dir = folder("hostile");
    let big = std::fs::File::create(dir.join("app/big")).unwrap();
    big.set_len((256 << 20) + 1).unwrap();
    let check = |source: &str| {
        write(&dir, "app/m.pel", source.as_bytes());
        pelago(&dir, &["check", "m.pel"])
    };
    let (ok, got) = check("const a: [byte..] = meta embedBytes(\"big\")\nfn main() {}\n");
    assert!(!ok && got.contains("256 MiB"), "{got}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;
        assert!(Command::new("mkfifo")
            .arg(dir.join("app/pipe"))
            .status()
            .unwrap()
            .success());
        let (ok, got) = check("const a: [byte..] = meta embedBytes(\"pipe\")\nfn main() {}\n");
        assert!(!ok && got.contains("regular file"), "{got}");
        symlink(dir.join("outside.txt"), dir.join("app/web/out")).unwrap();
        let (ok, got) = check("const a: assets = meta embedDir(\"web\")\nfn main() {}\n");
        assert!(!ok && got.contains("leaves the package"), "{got}");
        std::fs::remove_file(dir.join("app/web/out")).unwrap();
        symlink(dir.join("app/web"), dir.join("app/web/sub/loop")).unwrap();
        let (ok, got) = check("const a: assets = meta embedDir(\"web\")\nfn main() {}\n");
        assert!(!ok && got.contains("leads back"), "{got}");
    }
}

/// `run`, `test`, a kept run and a shared library take large files from disk too.
#[test]
fn large_files_arrive_whole_however_the_program_is_run() {
    let dir = folder("ran");
    let a = noise(300_000);
    let sum: u64 = a.iter().map(|&x| u64::from(x)).sum();
    write(&dir, "app/a.bin", &a);
    let program = r#"const a: [byte..] = meta embedBytes("a.bin")

fn sum() -> int {
    var s: int = 0
    for x of a { s += x to int }
    s
}

fn main() { print(sum()) }

"#;
    write(&dir, "app/m.pel", program.as_bytes());
    let want = format!("{sum}\n");
    for args in [
        &["run", "m.pel"][..],
        &["run", "--cache", "m.pel"],
        &["run", "--cache", "m.pel"],
        &["run", "--tier=1", "m.pel"],
        &["run", "--interp", "m.pel"],
    ] {
        let (ok, got) = pelago(&dir, args);
        assert!(
            ok && got.replace('\r', "").ends_with(&want),
            "{args:?}: {got}"
        );
    }
    std::fs::create_dir_all(dir.join("app/pack/tests")).unwrap();
    write(&dir, "app/pack/tests/a.bin", &a);
    let test = program.replace(
        "fn main() { print(sum()) }",
        "test \"whole\" { assert(sum() == SUM) }",
    );
    write(
        &dir,
        "app/pack/tests/t.pel",
        test.replace("SUM", &sum.to_string()).as_bytes(),
    );
    for engine in [&["test", "pack"][..], &["test", "--interp", "pack"]] {
        let (ok, got) = pelago(&dir, engine);
        assert!(ok && got.contains("1 passed"), "{engine:?}: {got}");
    }
}

/// `--jit` executables and C libraries copy large files from disk as well.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn large_files_arrive_whole_in_jit_programs_and_c_libraries() {
    let dir = folder("other");
    let a = noise(300_001);
    let b = noise(70_000);
    let sum = |x: &[u8]| x.iter().map(|&v| u64::from(v)).sum::<u64>();
    write(&dir, "app/a.bin", &a);
    write(&dir, "app/b.bin", &b);
    let program = r#"const a: [byte..] = meta embedBytes("a.bin")
const b: [byte..] = meta embedBytes("b.bin")

fn sum(w: [byte..]) -> int {
    var s: int = 0
    for x of w { s += x to int }
    s
}
"#;
    write(
        &dir,
        "app/m.pel",
        format!("{program}fn main() {{ print(sum(a), sum(b)) }}\n").as_bytes(),
    );
    let (ok, got) = pelago(&dir, &["build", "--jit", "-o", "j", "m.pel"]);
    assert!(ok, "{got}");
    let out = Command::new(dir.join("app/j")).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        format!("{} {}\n", sum(&a), sum(&b))
    );
    write(
        &dir,
        "app/lib.pel",
        format!("{program}@export\nfn total() -> int = sum(a) + sum(b)\n").as_bytes(),
    );
    write(
        &dir,
        "app/c.c",
        b"#include <stdio.h>\nlong total(void);\nint main(void) { printf(\"%ld\\n\", total()); return 0; }\n",
    );
    let want = format!("{}\n", sum(&a) + sum(&b));
    for (flag, file) in [("--lib=static", "libm.a"), ("--lib", "libm.so")] {
        let (ok, got) = pelago(&dir, &["build", flag, "-o", file, "lib.pel"]);
        assert!(ok, "{got}");
        let built = Command::new("cc")
            .args(["c.c", file, "-o", "c"])
            .current_dir(dir.join("app"))
            .status()
            .unwrap();
        assert!(built.success(), "{flag}");
        let out = Command::new(dir.join("app/c"))
            .env("LD_LIBRARY_PATH", dir.join("app"))
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{flag}");
    }
}
