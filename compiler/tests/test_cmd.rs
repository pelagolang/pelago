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

#[test]
fn a_block_with_parameters_runs_with_generated_values_and_replays() {
    let dir = std::env::temp_dir().join(format!("pelago-test-cmd-{}-values", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("tests/props.pel"),
        "test \"all types\" (a: int, b: uint8, f: float, c: char, s: string, xs: [[int8]], o: int?, t: (bool, int), w: string from [\"x\", \"y\"], n: int from 3..6) {\n    assume(n != 4)\n    assert(n == 3 || n == 5)\n    assert(w == \"x\" || w == \"y\")\n}\ntest \"short lists\" (xs: [int]) {\n    assert(xs.len() < 5)\n}\ntest \"nothing left\" (n: int) {\n    assume(n == 12345)\n}\n",
    )
    .unwrap();
    // The same seed gives the same values in both engines.
    let (out, code) = pelago(&["--compare"], &dir);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("ok    tests.props: all types"), "{out}");
    assert!(
        out.contains("FAIL  tests.props: short lists  (after "),
        "{out}"
    );
    // Shrunk to the smallest list that fails.
    assert!(out.contains("      xs = [0, 0, 0, 0, 0]"), "{out}");
    assert!(out.contains("`assume` threw away"), "{out}");
    let token = out
        .split("--replay ")
        .nth(1)
        .unwrap()
        .lines()
        .next()
        .unwrap();
    let values = out.lines().find(|l| l.contains("xs = [")).unwrap();
    let (again, code) = pelago(&["--replay", token], &dir);
    assert_eq!(code, 1, "{again}");
    assert!(
        again.contains(values) && again.contains("1 test: 0 passed"),
        "{again}"
    );
    let (json, _) = pelago(&["--json", "--filter", "short", "--seed", "7"], &dir);
    assert!(json.contains("\"inputs\":[{\"name\":\"xs\""), "{json}");
    let (none, code) = pelago(&["--replay", "00000000-1.1"], &dir);
    assert_eq!(code, 1, "{none}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn types_make_their_own_values_with_derive_or_a_function() {
    let dir = std::env::temp_dir().join(format!("pelago-test-cmd-{}-derive", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    std::fs::write(
        dir.join("geo.pel"),
        "import std.gen\n\n@derive(arbitrary)\npub struct point { pub x: int8, pub y: int8 }\n\n@derive(arbitrary)\npub enum shape {\n    many([shape])\n    empty\n    dot(point)\n    tagged(at: point?, name: string, ids: set<int>, sizes: map<string, int>, r: int ! string)\n}\n",
    )
    .unwrap();
    std::fs::write(
        dir.join("tests/props.pel"),
        "import std.gen\nimport { point, shape } = ..geo\n\nfn digit(inout t: gen.tape) -> int = t.between!(0, 9)\n\nfn digits(inout t: gen.tape) -> [int] = t.list!(0, 20, digit)\n\n@cases(300)\ntest \"near\" (p: point) {\n    assert(p.x < 100)\n}\n\ntest \"small shapes\" (s: shape) {\n    const big = switch s {\n        case .many(xs): xs.len() > 1\n        default: false\n    }\n    assert(!big)\n}\n\n@replay(\"nonsense\")\ntest \"kept\" (n: int) {\n    assert(n == n)\n}\n\ntest \"generator\" (xs: [int] from digits) {\n    assert(xs.len() < 4)\n}\n",
    )
    .unwrap();
    let (out, code) = pelago(&["--compare"], &dir);
    assert_eq!(code, 1, "{out}");
    assert!(out.contains("p = point { x: 100, y: 0 }"), "{out}");
    assert!(out.contains("s = many([empty, empty])"), "{out}");
    assert!(out.contains("is not a token of this test"), "{out}");
    assert!(out.contains("xs = [0, 0, 0, 0]"), "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn std_properties_hold() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/props");
    let (out, code) = pelago(&[], &dir);
    assert_eq!(code, 0, "{out}");
    assert!(out.contains("0 failed"), "{out}");
}

#[test]
fn cases_that_are_each_within_the_step_limit_pass_together() {
    let dir = std::env::temp_dir().join(format!("pelago-test-cmd-{}-steps", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("tests")).unwrap();
    // Each case is well within the interpreter's limit and the cases together are far past it.
    std::fs::write(
        dir.join("tests/slow.pel"),
        "@cases(30)\ntest \"slow\" (n: int from 0..=9) {\n    var sum = 0\n    for i of 0..3_000_000 { sum += n }\n    assert(sum == n * 3_000_000)\n}\n",
    )
    .unwrap();
    let (out, code) = pelago(&["--interp"], &dir);
    assert_eq!(code, 0, "{out}");
    let _ = std::fs::remove_dir_all(&dir);
}
