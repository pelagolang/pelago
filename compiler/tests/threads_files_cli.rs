//! Several threads opening files at once: the system routines allocate, so they must not do it unlocked.

use std::process::Command;

const PROGRAM: &str = r#"
import std.fs
import std.io

fn open(i: int) -> int {
    switch fs.create("threads-#(i).txt") {
        case ok(_): 1
        case err(_): 0
    }
}

fn main() {
    workers(4)
    const total = atomic(0)
    scope s {
        for t of 0..8 {
            s.spawn(() ~> {
                for i in 0..3000 { total.add(open(t)) }
            })
        }
    }
    print(total.load())
}
"#;

#[test]
fn files_opened_from_several_threads() {
    let dir = std::env::temp_dir().join(format!("pelago-threads-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("p.pel"), PROGRAM).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "--native", "p.pel"])
        .current_dir(&dir)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}{errors}");
    assert_eq!(text.trim(), "24000", "{errors}");
}
