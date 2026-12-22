//! `build --cache` keeps what the optimiser made of each function (`.pmir` files). A build that uses them
//! must write the same executable as one that does not.

use std::path::Path;
use std::process::Command;

const PROGRAM: &str = r##"fn twice(x: int) -> int {
    var t = 0
    for k in 0..10 {
        if k % 3 == 0 {
            t += x * k
        }
    }
    return t
}

fn main() {
    var sum = 0
    sum += twice(2)
    print("#sum\n")
}
"##;

/// Builds `source` with and without the cache, and gives the cached build's report.
fn build_both(dir: &Path, source: &str) -> String {
    std::fs::write(dir.join("p.pel"), source).unwrap();
    let build = |args: &[&str], out: &str| {
        let got = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .arg("build")
            .args(args)
            .args(["-o", out, "p.pel"])
            .current_dir(dir)
            .env("PELAGO_CACHE_DIR", dir.join("cache"))
            .env_remove("PELAGO_CACHE")
            .output()
            .unwrap();
        assert!(got.status.success(), "{got:?}");
        (
            std::fs::read(dir.join(out)).unwrap(),
            String::from_utf8_lossy(&got.stderr).into_owned(),
        )
    };
    let (plain, _) = build(&[], "plain");
    let (cached, report) = build(&["--cache", "--timings"], "cached");
    assert_eq!(plain, cached, "the cache changed the executable");
    report
}

#[test]
fn a_build_from_the_cache_is_the_same_build() {
    if pelago::native::Os::host().is_none() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("pelago-mircache-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    build_both(&dir, PROGRAM);
    let again = build_both(&dir, PROGRAM);
    assert!(again.contains("reused, 0 optimised"), "{again}");
    // Lines added above a function move it: what it compiles to is still found, with the new locations.
    let moved = build_both(&dir, &format!("\n\n\n{PROGRAM}"));
    assert!(moved.contains("reused, 0 optimised"), "{moved}");
    build_both(&dir, &PROGRAM.replace("x * k", "x + k"));
    // Damaged files are ignored.
    for entry in std::fs::read_dir(dir.join("cache").join("mir")).unwrap() {
        let path = entry.unwrap().path();
        let mut bytes = std::fs::read(&path).unwrap();
        let half = bytes.len() / 2;
        bytes.truncate(half);
        std::fs::write(path, bytes).unwrap();
    }
    build_both(&dir, PROGRAM);
    std::fs::remove_dir_all(&dir).unwrap();
}
