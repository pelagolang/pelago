//! `check` of several projects at once, and `test --cache`, through the real binary.

use std::path::{Path, PathBuf};
use std::process::Command;

fn scratch(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("pelago-mono-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn pelago(dir: &Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    let text = [out.stdout, out.stderr].concat();
    (out.status.success(), String::from_utf8_lossy(&text).into())
}

#[test]
fn several_projects_are_checked_at_once_and_each_is_named() {
    let d = scratch("check");
    write(&d.join("good/main.pel"), "fn main() {\n    print(1)\n}\n");
    write(&d.join("bad/main.pel"), "fn main() {\n    print(nope)\n}\n");
    let (ok, out) = pelago(&d, &["check", "good", "bad"]);
    assert!(!ok, "{out}");
    assert!(out.contains("checked good: ok"), "{out}");
    assert!(out.contains("checked bad: failed"), "{out}");
    assert!(
        out.replace('\\', "/").contains("--> bad/main.pel:2:"),
        "{out}"
    );
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_test_runs_again_only_when_code_it_reaches_changes() {
    let d = scratch("test");
    let lib = |three: &str| {
        format!("pub fn two() -> int {{\n    return 2\n}}\npub fn three() -> int {{\n    return {three}\n}}\n")
    };
    write(&d.join("p/lib.pel"), &lib("3"));
    let tests = "import { two, three } = ..lib\n\ntest \"two\" {\n    assert(two() == 2)\n}\ntest \"three\" {\n    assert(three() == 3)\n}\n";
    write(&d.join("p/tests/t.pel"), tests);
    let run = || pelago(&d, &["test", "--cache", "passes", "p"]).1;
    assert!(!run().contains("unchanged"));
    assert_eq!(run().matches("(unchanged)").count(), 2);
    write(&d.join("p/lib.pel"), &lib("1 + 2"));
    let out = run();
    assert!(out.contains("two (unchanged)"), "{out}");
    assert!(!out.contains("three (unchanged)"), "{out}");
    // A new test in front renumbers the others without running them again.
    write(
        &d.join("p/tests/t.pel"),
        &tests.replace(
            "test \"two\"",
            "test \"new\" {\n    assert(true)\n}\ntest \"two\"",
        ),
    );
    let out = run();
    assert_eq!(out.matches("(unchanged)").count(), 2, "{out}");
    let _ = std::fs::remove_dir_all(&d);
}
