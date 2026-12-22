//! The YAML reader written in Pelago (`examples/programs/yaml_reader.pel`), through the real binary.

use std::process::Command;

fn read(tag: &str, text: &str) -> String {
    let file = std::env::temp_dir().join(format!("pelago-yaml-{tag}-{}.yaml", std::process::id()));
    std::fs::write(&file, text).unwrap();
    let program = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../examples/programs/yaml_reader.pel"
    );
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", program, "--"])
        .arg(&file)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&file);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The first line names the file.
    let text = String::from_utf8_lossy(&out.stdout).replace('\r', "");
    text.split_once('\n')
        .map_or(String::new(), |t| t.1.to_string())
}

#[test]
fn the_reader_prints_the_tree() {
    let got = read("tree", "a: 1\nb:\n  - 'it''s'\n  - k: true # note\né: {}\n");
    let want = "\"a\" @0 @3\n  int 1\n\"b\" @5 @10\n  list\n  - @12\n    str \"it's\"\n  - @24\n    map\n    \"k\" @24 @27\n      bool true\n\"é\" @39 @43\n  map\n";
    assert_eq!(got, want);
}

#[test]
fn the_reader_names_the_line_and_column_of_an_error() {
    assert_eq!(
        read("dup", "a: 1\na: 2\n"),
        "error 2:1: duplicate key `a`\n"
    );
}
