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
