//! `--cpu`: the levels a program can be built for.

use std::process::Command;

fn pelago(args: &[&str], source: &str, name: &str) -> (bool, String) {
    let file = std::env::temp_dir().join(format!("cpu_{name}_{}.pel", std::process::id()));
    std::fs::write(&file, source).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .arg(&file)
        .output()
        .unwrap();
    std::fs::remove_file(&file).ok();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.success(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

const PROGRAM: &str = "fn main() { print((2.5).floor(), (2.5).ceil(), (2.0).fma(3.0, 1.0)) }\n";

#[test]
#[cfg(target_arch = "x86_64")]
fn a_level_the_machine_has_gives_the_same_results() {
    let (ok, out) = pelago(&["run", "--cpu=native"], PROGRAM, "native");
    assert!(ok, "{out}");
    assert_eq!(out.trim(), "2 3 7");
    let (ok, out) = pelago(&["run", "--cpu=baseline"], PROGRAM, "baseline");
    assert!(ok, "{out}");
    assert_eq!(out.trim(), "2 3 7");
}

#[test]
fn levels_are_refused_where_they_cannot_work() {
    let (ok, out) = pelago(&["run", "--cpu=x86-64-v9"], PROGRAM, "unknown");
    assert!(!ok && out.contains("x86-64-v3"), "{out}");
    let (ok, out) = pelago(
        &["build", "--arch=aarch64", "--cpu=x86-64-v2"],
        PROGRAM,
        "arm",
    );
    assert!(!ok && out.contains("x86-64 level"), "{out}");
    let (ok, out) = pelago(&["build", "--arch=x86_64", "--cpu=armv8.2"], PROGRAM, "x86");
    assert!(!ok && out.contains("ARM64 level"), "{out}");
}
