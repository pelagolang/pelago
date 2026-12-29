//! Runs every page in `docs/errors/`: the program under "This fails" reports exactly the page's
//! code, and the one under "Fixed" reports nothing.
//!
//! A program is one or more ```` ```pelago ```` blocks; `fail` marks the failing one and `file=`
//! names a file other than `main.pel`.

use pelago::codes::Code;
use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The files of the failing program, or of the fixed one.
fn program(page: &str, failing: bool) -> Vec<(String, String)> {
    let mut files = Vec::new();
    let mut lines = page.lines();
    while let Some(line) = lines.next() {
        let Some(info) = line.strip_prefix("```pelago") else {
            continue;
        };
        let body: String = lines
            .by_ref()
            .take_while(|l| *l != "```")
            .map(|l| format!("{l}\n"))
            .collect();
        let words: Vec<&str> = info.split_whitespace().collect();
        if words.contains(&"fail") == failing {
            let name = words.iter().find_map(|w| w.strip_prefix("file="));
            files.push((name.unwrap_or("main.pel").to_string(), body));
        }
    }
    files
}

/// Compiles the files in `dir`: the codes reported, whether it succeeded, and what was printed.
fn compile(code: Code, files: &[(String, String)], dir: &Path) -> (BTreeSet<Code>, bool, String) {
    std::fs::create_dir_all(dir).unwrap();
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut command = Command::new(env!("CARGO_BIN_EXE_pelago"));
    // Warnings of the front end are printed by `check`; `metaNote` and lowering errors need `build`.
    if code.as_str().starts_with('W') && code != Code::MetaNote {
        command.arg("check");
    } else {
        command.args(["build", "-o"]).arg(dir.join("out.bin"));
    }
    if files.len() == 1 {
        command.arg(dir.join(&files[0].0));
    } else {
        command.arg(dir);
    }
    let out = command.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let found = Code::ALL
        .iter()
        .copied()
        .filter(|c| {
            text.contains(&format!("error[{c}]")) || text.contains(&format!("warning[{c}]"))
        })
        .collect();
    (found, out.status.success(), text)
}

fn check_page(code: Code, root: &Path) -> Result<(), String> {
    let page = code.page();
    let title = format!("# {code}: {}\n", code.title());
    if !page.replace("\r\n", "\n").starts_with(&title) {
        return Err(format!("{code}: the page must start with {title:?}"));
    }
    let failing = program(page, true);
    let fixed = program(page, false);
    if failing.is_empty() || fixed.is_empty() {
        return Err(format!(
            "{code}: the page needs a failing and a fixed program"
        ));
    }
    let warning = code.as_str().starts_with('W');
    let (found, ok, text) = compile(code, &failing, &root.join(code.as_str()).join("fail"));
    if found != BTreeSet::from([code]) || ok != warning {
        return Err(format!(
            "{code}: the failing program gives {found:?}\n{text}"
        ));
    }
    let (found, ok, text) = compile(code, &fixed, &root.join(code.as_str()).join("ok"));
    if !found.is_empty() || !ok {
        return Err(format!("{code}: the fixed program gives {found:?}\n{text}"));
    }
    Ok(())
}

#[test]
fn every_code_has_a_page_that_tells_the_truth() {
    let root = std::env::temp_dir().join(format!("pelago-error-pages-{}", std::process::id()));
    let next = AtomicUsize::new(0);
    let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
    let wrong: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .map(|_| {
                scope.spawn(|| {
                    let mut wrong = Vec::new();
                    while let Some(&code) = Code::ALL.get(next.fetch_add(1, Ordering::Relaxed)) {
                        wrong.extend(check_page(code, &root).err());
                    }
                    wrong
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|w| w.join().unwrap())
            .collect()
    });
    let _ = std::fs::remove_dir_all(&root);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
