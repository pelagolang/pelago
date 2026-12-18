//! The `pelagoc` compiler binary: check, emit the IR, write an executable.

use std::process::Command;

fn pelagoc() -> Command {
    Command::new(env!("CARGO_BIN_EXE_pelagoc"))
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pelagoc-test-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn version_names_pelagoc() {
    let out = pelagoc().arg("--version").output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("pelagoc "));
}

#[test]
fn check_and_emit_ir() {
    let dir = scratch("check");
    let file = dir.join("a.pel");
    std::fs::write(&file, "fn main() {\n    print(\"hi\")\n}\n").unwrap();
    let out = pelagoc().arg("--check").arg(&file).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let out = pelagoc().arg("--emit=ir").arg(&file).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).contains("fn main"));
    std::fs::write(&file, "fn main() { let x: int = \"s\" }\n").unwrap();
    let out = pelagoc().arg("--check").arg(&file).output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn builds_an_executable() {
    let dir = scratch("build");
    let file = dir.join("a.pel");
    let exe = dir.join(if cfg!(windows) { "a.exe" } else { "a" });
    std::fs::write(&file, "fn main() {\n    print(\"hello\")\n}\n").unwrap();
    let out = pelagoc().arg("-o").arg(&exe).arg(&file).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    let run = Command::new(&exe).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&run.stdout).trim_end(), "hello");
    let _ = std::fs::remove_dir_all(&dir);
}
