//! The full text of what `pelago` prints for each program in `tests/diagnostics/`, one kind of error
//! each. `BLESS=1 cargo test --test diagnostics` rewrites the `.out` files after an intended change.

use std::path::Path;
use std::process::Command;

fn pelago(args: &[&str], file: &str) -> String {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/diagnostics");
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .arg(file)
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn every_program_prints_its_golden_text() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/diagnostics");
    let bless = std::env::var_os("BLESS").is_some();
    let mut seen = 0;
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "pel") {
            continue;
        }
        seen += 1;
        let file = path.file_name().unwrap().to_str().unwrap();
        // `ir --opt` also reports what only lowering and the optimiser find.
        let got = pelago(&["ir", "--opt"], file);
        let golden = path.with_extension("out");
        if bless {
            std::fs::write(&golden, &got).unwrap();
        }
        let want = std::fs::read_to_string(&golden).unwrap_or_default();
        assert_eq!(got, want.replace("\r\n", "\n"), "{file}");
    }
    assert!(seen >= 5);
}

#[test]
fn the_other_formats_and_bad_options() {
    let short = pelago(&["check", "--error-format=short"], "unknown_name.pel");
    assert!(
        short.starts_with("unknown_name.pel:3:11: error[E0201]: "),
        "{short}"
    );
    let json = pelago(&["check", "--error-format=json"], "unknown_name.pel");
    assert!(
        json.starts_with("{\"severity\":\"error\",\"code\":\"E0201\""),
        "{json}"
    );
    let coloured = pelago(&["check", "--color=always"], "unknown_name.pel");
    assert!(coloured.contains("\x1b["), "{coloured}");
    let bad = pelago(&["check", "--error-format=xml"], "unknown_name.pel");
    assert!(bad.contains("unknown value `xml`"), "{bad}");
}

#[test]
fn check_reports_broken_promises_as_build_does() {
    let got = pelago(&["check"], "leaf.pel");
    assert!(got.contains("error[E0601]"), "{got}");
    assert!(got.contains("note: a call to `f` is left here"), "{got}");
}
