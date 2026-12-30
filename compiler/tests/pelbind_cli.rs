//! `pelbind` against real headers. On Linux with gcc installed, gcc is the referee: the preprocessed tokens of
//! each header must be the same as `gcc -E` gives. Users never need gcc.

#![cfg(all(target_os = "linux", target_arch = "x86_64"))]

use std::process::{Command, Output};

const HEADERS: &[&str] = &[
    "assert.h",
    "ctype.h",
    "errno.h",
    "fcntl.h",
    "limits.h",
    "math.h",
    "pthread.h",
    "signal.h",
    "stddef.h",
    "stdint.h",
    "stdio.h",
    "stdlib.h",
    "string.h",
    "sys/mman.h",
    "sys/socket.h",
    "sys/stat.h",
    "time.h",
    "ucontext.h",
    "unistd.h",
    "wchar.h",
    "zlib.h",
    "sqlite3.h",
];

fn pelbind(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_pelbind"))
        .args(args)
        .output()
        .expect("pelbind runs")
}

/// Text without white space outside literals and without line markers, so that only the tokens are compared.
fn squeeze(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines().filter(|l| !l.starts_with('#')) {
        let mut quote = None;
        let mut escaped = false;
        for c in line.chars() {
            if let Some(q) = quote {
                out.push(c);
                if !escaped && c == q {
                    quote = None;
                }
                escaped = !escaped && c == '\\';
            } else if !c.is_whitespace() {
                out.push(c);
                if c == '"' || c == '\'' {
                    quote = Some(c);
                }
            }
        }
    }
    out
}

#[test]
fn system_headers_preprocess_as_gcc_does() {
    if Command::new("gcc").arg("--version").output().is_err() {
        eprintln!("skipped: gcc is not installed");
        return;
    }
    let mut compared = 0;
    for header in HEADERS {
        let source = format!("#include <{header}>\n");
        let file = std::env::temp_dir().join(format!(
            "pelbind-{}-{}.c",
            std::process::id(),
            header.replace('/', "-")
        ));
        std::fs::write(&file, source).expect("a temporary file");
        let gcc = Command::new("gcc")
            .args(["-E", "-P", "-std=gnu17", "-fcf-protection=none"])
            .arg(&file)
            .output()
            .expect("gcc runs");
        let _ = std::fs::remove_file(&file);
        // A header whose package is not installed here.
        if !gcc.status.success() {
            continue;
        }
        let ours = pelbind(&[header, "--preprocess-only"]);
        assert!(
            ours.status.success(),
            "{header}: {}",
            String::from_utf8_lossy(&ours.stderr)
        );
        let (ours, gcc) = (
            squeeze(&String::from_utf8_lossy(&ours.stdout)),
            squeeze(&String::from_utf8_lossy(&gcc.stdout)),
        );
        if ours != gcc {
            let at = ours
                .bytes()
                .zip(gcc.bytes())
                .take_while(|(a, b)| a == b)
                .count()
                .saturating_sub(40);
            let near = |s: &str| {
                String::from_utf8_lossy(&s.as_bytes()[at.min(s.len())..(at + 120).min(s.len())])
                    .into_owned()
            };
            panic!(
                "{header} differs\nours: {}\ngcc:  {}",
                near(&ours),
                near(&gcc)
            );
        }
        compared += 1;
    }
    assert!(compared > 0);
}

#[test]
fn wrong_usage_and_missing_headers() {
    assert_eq!(pelbind(&[]).status.code(), Some(2));
    assert_eq!(pelbind(&["x.h", "--nope"]).status.code(), Some(2));
    let missing = pelbind(&["no-such-header.h", "--preprocess-only"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&missing.stderr).contains("cannot find the header"));
    let cross = pelbind(&["stdio.h", "--preprocess-only", "--target", "macos"]);
    assert_eq!(cross.status.code(), Some(2));
}
