//! `isolate` contains a stop: the same program, built natively, gives the same results on every system.

use std::process::Command;

#[test]
fn a_stop_in_a_domain_leaves_the_program_running() {
    let program = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../bench/isolation/contain.pel"
    );
    let dir = std::env::temp_dir().join(format!("pelago-isolate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "--native", program])
        .current_dir(&dir)
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}{errors}");
    for line in [
        "file faults 100000",
        "holder faulted",
        "poisoned seen",
        "want 33393184",
        "threads 33393184",
    ] {
        assert!(text.lines().any(|l| l == line), "no `{line}` in:\n{text}");
    }
}

#[test]
fn values_sent_out_of_a_domain_outlive_it() {
    let program = concat!(env!("CARGO_MANIFEST_DIR"), "/../bench/isolation/doors.pel");
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "--native", program])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}{errors}");
    for i in [
        0, 1, 2, 10, 11, 12, 20, 21, 22, 30, 31, 32, 40, 41, 42, 69, 70, 71, 72, 80,
    ] {
        let line = format!("a word long enough to be on the heap, number {i}");
        assert!(text.lines().any(|l| l == line), "no `{line}` in:\n{text}");
    }
}

/// Each program adds one ingredient (values, stops, files, threads), so that a failure names what it needs. Every one
/// runs, and what each printed last says how far its tasks got.
#[test]
fn domains_on_several_threads() {
    let dir = std::env::temp_dir().join(format!("pelago-isolate-threads-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = String::new();
    for name in ["a_values", "b_stops", "c_files", "d_one_worker"] {
        let program = format!(
            "{}/../bench/isolation/threads/{name}.pel",
            env!("CARGO_MANIFEST_DIR")
        );
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--native", &program])
            .current_dir(&dir)
            .output()
            .unwrap();
        if !out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout);
            let tail: Vec<&str> = text.lines().rev().take(10).collect();
            let errors = String::from_utf8_lossy(&out.stderr);
            failures.push_str(&format!(
                "{name}: {}\nlast lines, newest first: {tail:?}\n{errors}\n",
                out.status
            ));
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failures.is_empty(), "{failures}");
}
