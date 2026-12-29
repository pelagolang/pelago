//! `pelago test` through the real binary: blocks and `main` files in `tests/`, the program's own `main` left alone,
//! a directory of files, `--filter`, `--list` and the exit code.

use std::process::Command;

fn pelago(args: &[&str], dir: &std::path::Path) -> (String, i32) {
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("test")
        .args(args)
        .arg(dir)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

fn package(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-test-cmd-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("util.pel"),
        "pub fn twice(x: int) -> int = x * 2\n",
    )
    .unwrap();
    // A `test` block outside the tests folder is not a test.
    std::fs::write(
        dir.join("main.pel"),
        "import { twice } = .util\nfn main() {\n    print(twice(2))\n}\ntest \"stray\" {\n    assert(twice(1) == 3)\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("tests/maths.pel"),
        "import { twice } = ..util\n\ntest \"twice doubles\" {\n    assert(twice(4) == 8)\n}\n\ntest \"twice is wrong\" {\n    assert(twice(4) == 9)\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("tests/extra.pel"),
        "import { twice } = ..util\ntest \"one more\" {\n    assert(twice(1) == 2)\n}\n",
    )
    .unwrap();
    dir
}

#[test]
fn runs_each_block_in_the_tests_folder_and_reports_failures() {
    let dir = package("run");
    let (out, code) = pelago(&[], &dir);
    assert!(out.contains("ok    tests.maths: twice doubles"), "{out}");
    assert!(out.contains("FAIL  tests.maths: twice is wrong"), "{out}");
    assert!(out.contains("assertion failed at"), "{out}");
    assert!(out.contains("assert(twice(4) == 9)"), "{out}");
    assert!(out.contains("ok    tests.extra: one more"), "{out}");
    assert!(
        !out.contains("stray"),
        "blocks outside tests/ are not run: {out}"
    );
    // The program's own `main` did not run.
    assert!(!out.contains("\n4\n"), "{out}");
    assert!(out.contains("3 tests: 2 passed, 1 failed"), "{out}");
    assert_eq!(code, 1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn filter_list_and_exit_code() {
    let dir = package("filter");
    let (out, code) = pelago(&["--filter", "doubles"], &dir);
    assert!(out.contains("1 test: 1 passed, 0 failed"), "{out}");
    assert_eq!(code, 0);
    let (out, code) = pelago(&["--list"], &dir);
    assert_eq!(code, 0);
    assert_eq!(out.lines().count(), 3, "{out}");
    let (out, _) = pelago(&["--list", "--json"], &dir);
    assert!(out.starts_with("[{\"name\":"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_tests_file_without_blocks_is_one_test_through_its_main() {
    let dir = std::env::temp_dir().join(format!("pelago-test-cmd-{}-folder", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("util.pel"),
        "pub fn twice(x: int) -> int = x * 2\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("main.pel"),
        "import { twice } = .util\nfn main() {\n    print(twice(2))\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("tests/good.pel"),
        "import { twice } = ..util\nfn main() {\n    assert(twice(4) == 8)\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("tests/bad.pel"),
        "import { twice } = ..util\nfn main() {\n    assert(twice(4) == 9)\n}\n",
    )
    .unwrap();
    let (out, code) = pelago(&[], &dir);
    assert!(out.contains("ok    tests.good"), "{out}");
    assert!(out.contains("FAIL  tests.bad"), "{out}");
    assert!(
        !out.contains("\n4\n"),
        "the package's own main must not run: {out}"
    );
    assert_eq!(code, 1);
    let (out, _) = pelago(&["--filter", "good"], &dir);
    assert!(out.contains("1 test") && !out.contains("bad"), "{out}");
}

#[test]
fn both_engines_report_a_stop_the_same_way() {
    let dir = std::env::temp_dir().join(format!("pelago-test-cmd-{}-engines", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("tests/stops.pel"),
        "import std.os\n\ntest \"passes\" {\n    print(\"quiet\")\n}\ntest \"asserts\" {\n    print(\"before\")\n    assert(1 == 2)\n}\ntest \"exits\" {\n    os.exit(3)\n}\n",
    )
    .unwrap();
    let (interp, code) = pelago(&["--interp", "--json"], &dir);
    assert_eq!(code, 1, "{interp}");
    assert!(
        interp.contains("\"message\":\"assertion failed at "),
        "{interp}"
    );
    assert!(interp.contains("\"output\":\"before\\n\""), "{interp}");
    assert!(
        interp.contains("\"message\":\"exited with status 3\""),
        "{interp}"
    );
    // The default is native where `run` is, and `--compare` passes only what both see alike.
    for engine in [&[][..], &["--compare"][..]] {
        let args: Vec<&str> = engine.iter().copied().chain(["--json"]).collect();
        let (out, code) = pelago(&args, &dir);
        assert_eq!((out.as_str(), code), (interp.as_str(), 1), "{engine:?}");
    }
    let (_, code) = pelago(&["--native", "--interp"], &dir);
    assert_eq!(code, 2);
    let _ = std::fs::remove_dir_all(&dir);
}
