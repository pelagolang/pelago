//! `std.p256`, `std.p384` and `std.rsa` against published vectors (the programs in `tests/crypto/`). They run as
//! native programs: the interpreter would take minutes over the big-number work.

use std::process::Command;

#[test]
fn signatures_and_key_agreement_match_the_vectors() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/crypto");
    for name in ["p256", "p384", "rsa"] {
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--native"])
            .arg(dir.join(format!("{name}.pel")))
            .output()
            .expect("pelago runs");
        let expected = std::fs::read_to_string(dir.join(format!("{name}.out"))).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            expected,
            "{name}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
