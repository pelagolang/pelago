//! Build script: records the commit hash and date for `pelago --version`.
//!
//! `PELAGO_BUILD_VERSION` (set by the release workflows) overrides the crate version, so a nightly
//! can be called `0.2.0-nightly.20261126+abc1234` without editing `Cargo.toml`. Outside a git
//! checkout the commit and date are `unknown`. No dependencies: it shells out to `git`.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// A hash of every file that goes into the compiler. `pelago` hands a build to a `pelagoc` only when
/// both carry the same one.
fn hash_tree(dir: &std::path::Path, hasher: &mut DefaultHasher) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<_> = entries.filter_map(|e| Some(e.ok()?.path())).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            hash_tree(&path, hasher);
        } else if let Ok(bytes) = std::fs::read(&path) {
            path.hash(hasher);
            bytes.hash(hasher);
        }
    }
}

fn main() {
    let commit = std::env::var("PELAGO_BUILD_COMMIT")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["rev-parse", "--short=7", "HEAD"]))
        .unwrap_or_else(|| "unknown".into());
    let date = std::env::var("PELAGO_BUILD_DATE")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| git(&["show", "-s", "--format=%cs", "HEAD"]))
        .unwrap_or_else(|| "unknown".into());
    let version = std::env::var("PELAGO_BUILD_VERSION")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| std::env::var("CARGO_PKG_VERSION").unwrap_or_default());
    let mut hasher = DefaultHasher::new();
    (&commit, &version).hash(&mut hasher);
    for dir in ["src", "core", "std"] {
        hash_tree(std::path::Path::new(dir), &mut hasher);
        println!("cargo:rerun-if-changed={dir}");
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rustc-env=PELAGO_STAMP={:016x}", hasher.finish());
    println!("cargo:rustc-env=PELAGO_COMMIT={commit}");
    println!("cargo:rustc-env=PELAGO_COMMIT_DATE={date}");
    println!("cargo:rustc-env=PELAGO_VERSION={version}");
    println!("cargo:rerun-if-env-changed=PELAGO_BUILD_VERSION");
    println!("cargo:rerun-if-env-changed=PELAGO_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=PELAGO_BUILD_DATE");
    println!("cargo:rerun-if-changed=../.git/HEAD");
    println!("cargo:rerun-if-changed=../.git/refs");
}
