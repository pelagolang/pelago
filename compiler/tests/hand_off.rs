//! `pelago check`, `ir` and `build` with a `pelagoc` beside them, without one, and beside one from
//! another build.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// One test at a time: each writes programs and then runs them, and a process started by another
/// test in between can still hold one open, which Linux refuses with "text file busy".
static ONE: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    ONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A directory holding a copy of `pelago` and a small program.
fn install(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-hand-off-{}-{name}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(env!("CARGO_BIN_EXE_pelago"), dir.join(exe("pelago"))).unwrap();
    std::fs::write(dir.join("a.pel"), "fn main() {\n    print(\"hi\")\n}\n").unwrap();
    dir
}

fn exe(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

fn pelago(dir: &Path, args: &[&str]) -> Output {
    Command::new(dir.join(exe("pelago")))
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap()
}

/// The three commands, as text that should not depend on who compiled.
fn outputs(dir: &Path) -> Vec<(Option<i32>, String)> {
    let out = exe("out");
    [
        &["check", "a.pel"][..],
        &["ir", "a.pel"],
        &["build", "-o", &out, "a.pel"],
        &["check", "missing.pel"],
    ]
    .iter()
    .map(|args| {
        let o = pelago(dir, args);
        let text = [o.stdout, o.stderr].concat();
        (o.status.code(), String::from_utf8_lossy(&text).into_owned())
    })
    .collect()
}

#[test]
fn the_same_with_and_without_pelagoc() {
    let _one = alone();
    let dir = install("same");
    let without = outputs(&dir);
    assert_eq!(without[2].0, Some(0), "{without:?}");
    std::fs::copy(env!("CARGO_BIN_EXE_pelagoc"), dir.join(exe("pelagoc"))).unwrap();
    assert_eq!(outputs(&dir), without);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A shell script stands in for another build's `pelagoc`: it has no mark, so it must not run.
#[cfg(unix)]
#[test]
fn a_pelagoc_from_another_build_is_left_alone() {
    use std::os::unix::fs::PermissionsExt;
    let _one = alone();
    let dir = install("stale");
    let fake = dir.join("pelagoc");
    std::fs::write(&fake, "#!/bin/sh\nexit 42\n").unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = pelago(&dir, &["check", "a.pel"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The hand-off itself: a script that carries the mark is run, and its exit code comes back.
#[cfg(unix)]
#[test]
fn a_marked_pelagoc_is_run() {
    use std::os::unix::fs::PermissionsExt;
    let _one = alone();
    let dir = install("marked");
    let fake = dir.join("pelagoc");
    let script = format!(
        "#!/bin/sh\n# {}\necho \"$@\"\nexit 42\n",
        pelago::driver::MARK
    );
    std::fs::write(&fake, script).unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    let out = pelago(&dir, &["build", "--no-opt", "-o", "out", "a.pel"]);
    assert_eq!(out.status.code(), Some(42), "{out:?}");
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "--no-opt -o out a.pel\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
