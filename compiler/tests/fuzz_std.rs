//! Stress programs for the standard library, run natively with the leak check on. The programs are in
//! `fuzz_std/`: damaged input to the parsers, and deadlines and cancellation with several workers.

use std::process::Command;

fn run(name: &str, want: &str) {
    let file = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fuzz_std")
        .join(name);
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "--native", "--leak-check"])
        .arg(&file)
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{name}: {}\n{err}", out.status);
    assert_eq!(String::from_utf8_lossy(&out.stdout), want, "{name}: {err}");
}

#[test]
fn damaged_input_neither_stops_nor_leaks() {
    let want: String = (0..6).map(|kind| format!("{kind} true true\n")).collect();
    run("damaged.pel", &(want + "true\n"));
}

#[test]
fn deadlines_and_cancellation_with_several_workers() {
    run("cancel.pel", "true\n8000\n");
}
