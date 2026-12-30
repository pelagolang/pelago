//! Several targets in one file: what every target's bindings share is written once, and the rest goes under
//! `meta if target.os == ...`.
//!
//! The unit is a declaration as the formatter left it, a run of lines with no blank line between.

use super::target::{Arch, Os, Target};

fn os(o: Os) -> &'static str {
    match o {
        Os::Linux => "linux",
        Os::Windows => "windows",
        Os::MacOs => "macos",
    }
}

fn arch(a: Arch) -> &'static str {
    match a {
        Arch::X86_64 => "x86_64",
        Arch::Aarch64 => "aarch64",
    }
}

/// The condition that holds on the targets in `has` and on no other of `all`.
fn condition(has: &[usize], all: &[Target]) -> String {
    let mut terms = Vec::new();
    for system in [Os::Linux, Os::MacOs, Os::Windows] {
        let given: Vec<usize> = (0..all.len()).filter(|&i| all[i].os == system).collect();
        let held: Vec<usize> = given.iter().copied().filter(|i| has.contains(i)).collect();
        if held.is_empty() {
            continue;
        }
        if held.len() == given.len() {
            terms.push(format!("target.os == {}", os(system)));
        } else {
            for i in held {
                terms.push(format!(
                    "target.os == {} && target.arch == {}",
                    os(system),
                    arch(all[i].arch)
                ));
            }
        }
    }
    terms.join(" || ")
}

/// One file from each target's bindings, in the order the targets were given.
pub fn merge(outputs: &[String], targets: &[Target]) -> String {
    let mut banner = String::new();
    let mut imports: Vec<&str> = Vec::new();
    // Each declaration once, with the targets that have it, in an order that keeps every target's own.
    let mut blocks: Vec<(&str, Vec<usize>)> = Vec::new();
    for (i, text) in outputs.iter().enumerate() {
        let mut after = 0;
        for block in text.split("\n\n").map(|b| b.trim_end_matches('\n')) {
            if block.is_empty() {
                continue;
            }
            if block.starts_with("/// Written by pelbind") {
                if banner.is_empty() {
                    banner = block.to_string();
                }
                continue;
            }
            if block.starts_with("import ") {
                for line in block.lines() {
                    if !imports.contains(&line) {
                        imports.push(line);
                    }
                }
                continue;
            }
            match blocks.iter().position(|b| b.0 == block) {
                Some(at) => {
                    blocks[at].1.push(i);
                    after = after.max(at + 1);
                }
                None => {
                    blocks.insert(after, (block, vec![i]));
                    after += 1;
                }
            }
        }
    }
    let mut out = banner;
    out.push_str("\n\n");
    if !imports.is_empty() {
        out.push_str(&imports.join("\n"));
        out.push_str("\n\n");
    }
    let mut at = 0;
    while at < blocks.len() {
        let has = blocks[at].1.clone();
        if has.len() == targets.len() {
            out.push_str(blocks[at].0);
            out.push_str("\n\n");
            at += 1;
            continue;
        }
        // Neighbours of the same targets share one condition.
        out.push_str(&format!("meta if {} {{\n", condition(&has, targets)));
        while at < blocks.len() && blocks[at].1 == has {
            out.push_str(blocks[at].0);
            out.push_str("\n\n");
            at += 1;
        }
        out.push_str("}\n\n");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_differs_goes_under_a_condition() {
        let t = |os, arch| Target {
            os,
            arch,
            gnu: false,
        };
        let targets = [t(Os::Linux, Arch::X86_64), t(Os::Windows, Arch::X86_64)];
        let linux = "pub const A = 1\n\npub const L = 2\n\npub const Z = 3\n".to_string();
        let windows = "pub const A = 1\n\npub const W = 4\n\npub const Z = 3\n".to_string();
        let merged = merge(&[linux, windows], &targets);
        assert!(merged.contains("meta if target.os == linux {\npub const L = 2"));
        assert!(merged.contains("meta if target.os == windows {\npub const W = 4"));
        assert_eq!(merged.matches("pub const Z").count(), 1);
    }
}
