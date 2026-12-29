//! `@deprecated` across the commands: what warns, what stays silent, and what `pelago fix` rewrites.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn pelago(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .current_dir(dir)
        .env("PELAGO_CACHE_DIR", dir.join("cache"))
        .output()
        .unwrap()
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A fresh folder `app` holding `files`, inside a scratch folder that is returned.
fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-dep-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for (file, source) in files {
        let path = dir.join("app").join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, source).unwrap();
    }
    dir
}

/// The `line:column` of each `W0201`.
fn places(out: &str) -> Vec<String> {
    let mut lines = out.lines();
    let mut found = Vec::new();
    while let Some(line) = lines.next() {
        if line.contains("warning[W0201]") {
            let at = lines.next().unwrap_or_default();
            found.push(at.trim().trim_start_matches("--> ").replace('\\', "/"));
        }
    }
    found
}

const LIB: &str = r#"pub fn add(a: int, b: int, c: int) -> int = a + b + c

@deprecated("use `add`", since: "0.3.0")
pub fn plus(a: int, b: int = 2) -> int = add(a, b, 0)

pub fn bump(inout n: int) { n += 1 }

@deprecated
pub fn incr(inout n: int) = bump(n!)

pub struct meter {
    pub n: int = 0

    @deprecated("use `n`")
    pub m: int = 0

    pub fn get(self) -> int = self.n

    @deprecated
    pub fn value(self) -> int = self.get()
}

pub enum level {
    info
    @deprecated("same as info")
    chatty
}

@deprecated
pub type ruler = meter

pub const one = 1

@deprecated
pub const uno = one

@deprecated
pub fn both() -> int = plus(1, 1)
"#;

const SHIM: &str = "@deprecated(since: \"0.4.0\")\npub import { meter: gauge } = .lib\n";

const MAIN: &str = r#"import { plus, incr, meter, level, ruler, uno } = .lib
import { gauge } = .shim
import .lib

fn main() {
    var n = 1
    incr(n!)
    const r: ruler = meter { n: uno }
    print(plus(n) + plus(3, 4) + lib.plus(1, 1))
    print(meter { n: r.n }.value())
    print(gauge { n: 5 }.n + meter { m: 2 }.m)
    switch level.chatty {
        case .info: print(0)
        case .chatty: print(1)
    }
}

test "the old name still works" {
    assert(plus(1, 1) == 2)
}
"#;

const UNIT: &str = "import { plus } = ..lib\nfn main() { assert(plus(1, 1) == 2) }\n";

#[test]
fn uses_warn_and_the_silent_places_do_not() {
    let dir = project(
        "warn",
        &[
            ("lib.pel", LIB),
            ("shim.pel", SHIM),
            ("main.pel", MAIN),
            ("tests/old.pel", UNIT),
        ],
    );
    let out = pelago(&dir, &["check", "app"]);
    assert!(out.status.success(), "{}", text(&out));
    let found = places(&text(&out));
    // Every use is in `main.pel`: none inside `both`, the `test` block or `tests/`.
    assert!(
        found.iter().all(|p| p.starts_with("app/main.pel:")),
        "{found:?}"
    );
    for line in [1, 2, 7, 8, 9, 10, 11, 12, 14] {
        let prefix = format!("app/main.pel:{line}:");
        assert!(
            found.iter().any(|p| p.starts_with(&prefix)),
            "line {line}: {found:?}"
        );
    }
    let denied = pelago(&dir, &["check", "--deny-deprecated", "app"]);
    assert!(!denied.status.success());
}

#[test]
fn pelago_fix_rewrites_and_the_program_does_the_same() {
    let dir = project(
        "fix",
        &[("lib.pel", LIB), ("main.pel", &main_without_shim())],
    );
    let before = pelago(&dir, &["run", "--interp", "app"]);
    assert!(before.status.success(), "{}", text(&before));
    let shown = pelago(&dir, &["fix", "--diff", "app"]);
    assert!(text(&shown).contains("would change"), "{}", text(&shown));
    let fixed = pelago(&dir, &["fix", "app"]);
    assert!(fixed.status.success(), "{}", text(&fixed));
    let source = std::fs::read_to_string(dir.join("app/main.pel")).unwrap();
    for want in [
        "bump(n!)",
        "add(n, 2, 0) + add(3, 4, 0) + lib.add(1, 1, 0)",
        "const r: meter = meter { n: one }",
        ".get()",
    ] {
        assert!(source.contains(want), "{want}: {source}");
    }
    let after = pelago(&dir, &["run", "--interp", "app"]);
    assert!(after.status.success(), "{}\n{source}", text(&after));
    assert_eq!(before.stdout, after.stdout);
    let left = pelago(&dir, &["check", "--deny-deprecated", "app"]);
    assert!(left.status.success(), "{}\n{source}", text(&left));
}

fn main_without_shim() -> String {
    r#"import { plus, incr, meter, ruler, uno } = .lib
import .lib

fn main() {
    var n = 1
    incr(n!)
    const r: ruler = meter { n: uno }
    print(plus(n) + plus(3, 4) + lib.plus(1, 1))
    print(meter { n: r.n }.value())
}
"#
    .to_string()
}

#[test]
fn a_body_that_would_change_the_behaviour_gives_no_fix() {
    let lib = r#"pub fn pair(a: int, b: int) -> int = a - b

@deprecated
pub fn swapped(a: int, b: int) -> int = pair(b, a)

@deprecated
pub fn twice(a: int) -> int = pair(a, a)

@deprecated
pub fn dropped(a: int, b: int) -> int = pair(a, 0)
"#;
    let main = "import { swapped, twice, dropped } = .lib\nfn main() { print(swapped(1, 2) + twice(3) + dropped(4, 5)) }\n";
    let dir = project("nofix", &[("lib.pel", lib), ("main.pel", main)]);
    let fixed = pelago(&dir, &["fix", "app"]);
    assert!(text(&fixed).contains("0 files changed"), "{}", text(&fixed));
}

#[test]
fn pelago_yaml_silences_a_name() {
    let dir = project(
        "allow",
        &[
            ("lib.pel", "@deprecated\npub fn f() -> int = 1\n"),
            (
                "main.pel",
                "import { f } = .lib\nfn main() { print(f()) }\n",
            ),
            (
                "pelago.yaml",
                "format: 1\ndeprecated:\n  allow:\n    - lib.f\n",
            ),
        ],
    );
    let out = pelago(&dir, &["check", "--deny-deprecated", "app"]);
    assert!(out.status.success(), "{}", text(&out));
    assert!(!text(&out).contains("W020"), "{}", text(&out));
}

#[test]
fn marking_a_declaration_does_not_change_the_public_interface() {
    let plain = "pub fn f() -> int = 1\npub struct s {\n    pub x: int\n}\n";
    let marked = "@deprecated(\"no\", since: \"1.0.0\")\npub fn f() -> int = 1\npub struct s {\n    @deprecated\n    pub x: int\n}\n";
    let a = project("api-a", &[("m.pel", plain)]);
    let b = project("api-b", &[("m.pel", marked)]);
    let (a, b) = (pelago(&a, &["api", "app"]), pelago(&b, &["api", "app"]));
    assert!(a.status.success() && b.status.success());
    assert_eq!(a.stdout, b.stdout);
}

#[test]
fn run_prints_the_warning_again_from_the_cache() {
    let dir = project(
        "cache",
        &[(
            "main.pel",
            "@deprecated\nfn f() -> int = 1\nfn main() { print(f()) }\n",
        )],
    );
    for _ in 0..2 {
        let out = pelago(&dir, &["run", "--cache", "app/main.pel"]);
        assert!(out.status.success(), "{}", text(&out));
        assert!(text(&out).contains("warning[W0201]"), "{}", text(&out));
    }
}

#[test]
fn the_wrong_place_and_wrong_arguments_are_errors() {
    for source in [
        "@deprecated(1)\nfn f() {}\nfn main() {}\n",
        "@deprecated(since: \"soon\")\nfn f() {}\nfn main() {}\n",
        "@deprecated(until: \"1.0.0\")\nfn f() {}\nfn main() {}\n",
        "fn main() {\n    @deprecated\n    const x = 1\n    print(x)\n}\n",
    ] {
        let dir = project("bad", &[("main.pel", source)]);
        let out = pelago(&dir, &["check", "app/main.pel"]);
        assert!(!out.status.success(), "{source}");
        assert!(text(&out).contains("E0124"), "{source}: {}", text(&out));
    }
}
