//! `pelago capabilities <dir>`: what a package's source can reach (network, files, processes, ...).
//!
//! It reads source only and follows no calls: an import of a `std` module counts whether or not it is used,
//! and so does every `target.os` branch. It is meant to report too much rather than too little. It is a
//! review aid, not a sandbox: `unsafe`, `c` and `syscall` mean the package can do anything.
//!
//! Counted: imports of `std` modules (`MODULES`), the `core` intrinsics that user code can name, `unsafe`
//! and `ext`. The files under `tests/` are not part of what a user of the package gets and are left out.

use std::collections::{BTreeMap, HashSet};
use std::path::Path;

use crate::ast::*;
use crate::span::{LineIndex, Span};
use crate::visit::{self, Visitor};

/// Every capability, in the order they are printed.
pub const NAMES: [&str; 9] = [
    "net", "files", "process", "env", "clock", "random", "unsafe", "c", "syscall",
];

/// The `std` modules that give a capability, by their path under `std`. A test keeps this in step with the
/// sources of `std`.
const MODULES: &[(&str, &[&str])] = &[
    ("net.dns", &["net"]),
    ("net.sys", &["net"]),
    ("net.tcp", &["net"]),
    ("net.udp", &["net"]),
    ("http", &["net", "files", "clock", "random"]),
    ("tls", &["net", "files", "clock", "random"]),
    ("x509", &["files"]),
    ("password", &["random"]),
    ("bcrypt", &["random"]),
    ("fs", &["files"]),
    ("zone", &["files", "env"]),
    ("timefmt", &["files", "env"]),
    ("process", &["process"]),
    ("signal", &["process"]),
    ("env", &["env"]),
    ("os", &["env", "process"]),
    ("os.linux", &["syscall"]),
    ("os.macos", &["syscall"]),
    ("os.windows", &["c"]),
    ("ffi", &["c"]),
    ("ffi.library", &["c"]),
    ("time", &["clock"]),
    ("random", &["random"]),
    ("csprng", &["random"]),
];

/// What naming a `core` intrinsic gives. Anything else spelled `rtX` works on raw memory.
fn intrinsic(name: &str) -> Option<&'static str> {
    let rest = name.strip_prefix("rt")?;
    if !rest.starts_with(|c: char| c.is_ascii_uppercase()) {
        return None;
    }
    Some(match rest {
        "OsOpen" | "OsClose" | "OsRead" | "OsWrite" | "OsFs" | "OsDents" | "OsIo" => "files",
        "OsArgv" => "env",
        "OsExit" => "process",
        "OsClock" | "OsSleep" => "clock",
        "OsRandom" => "random",
        "Syscall" => "syscall",
        _ => "unsafe",
    })
}

/// The first place a capability was seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    /// The file, relative to the package, with `/` on every system.
    pub file: String,
    pub line: u32,
    /// What gives it: `std.fs`, `unsafe`, `ext`, `rtOsOpen`.
    pub what: String,
}

/// The capabilities of the package in `dir`, each with where it was first seen.
pub fn of_package(dir: &Path) -> Result<BTreeMap<&'static str, Site>, String> {
    let mut files = Vec::new();
    crate::package::collect_files(dir, dir, &mut files)?;
    files.sort();
    files.retain(|(module, _)| module != "tests" && !module.starts_with("tests."));
    let mut parsed = Vec::new();
    let mut own = HashSet::new();
    for (module, src) in &files {
        let (p, lex_errors) = crate::parser::parse_source(src);
        let first = lex_errors
            .iter()
            .map(|e| e.span)
            .chain(p.errors.iter().map(|e| e.span))
            .next();
        if let Some(span) = first {
            let line = LineIndex::new(src).line_col(src, span.start).0;
            return Err(format!("{module}:{line}: does not parse"));
        }
        let mut defined = Defined {
            src,
            names: &mut own,
        };
        defined.visit_file(&p.file);
        parsed.push(p.file);
    }
    let mut found = BTreeMap::new();
    for ((module, src), file) in files.iter().zip(&parsed) {
        let mut scan = Scan {
            src,
            file: format!("{}.pel", module.replace('.', "/")),
            lines: LineIndex::new(src),
            own: &own,
            found: &mut found,
        };
        scan.visit_file(file);
    }
    Ok(found)
}

/// The names the package gives its own functions, which are not intrinsics however they are spelled.
struct Defined<'a> {
    src: &'a str,
    names: &'a mut HashSet<String>,
}

impl Visitor for Defined<'_> {
    fn visit_fn(&mut self, f: &FnDecl) {
        self.names.insert(f.name.text(self.src).to_string());
        visit::walk_fn(self, f);
    }
}

struct Scan<'a> {
    src: &'a str,
    file: String,
    lines: LineIndex,
    own: &'a HashSet<String>,
    found: &'a mut BTreeMap<&'static str, Site>,
}

impl Scan<'_> {
    fn add(&mut self, capability: &'static str, span: Span, what: &str) {
        let line = self.lines.line_col(self.src, span.start).0;
        self.found.entry(capability).or_insert_with(|| Site {
            file: self.file.clone(),
            line: line as u32,
            what: what.to_string(),
        });
    }

    /// `path` is what an import names, such as `std.fs` or `std.net`: itself and everything under it.
    fn import(&mut self, path: &[&str], span: Span) {
        let Some((&"std", under)) = path.split_first() else {
            return;
        };
        let under = under.join(".");
        for (module, capabilities) in MODULES {
            let named = under.is_empty()
                || *module == under
                || module
                    .strip_prefix(under.as_str())
                    .is_some_and(|r| r.starts_with('.') && under != "os")
                // `import { read } = std.fs` names something inside a module.
                || under
                    .strip_prefix(module)
                    .is_some_and(|r| r.starts_with('.') && *module != "os");
            if named {
                for c in *capabilities {
                    self.add(c, span, &format!("std.{module}"));
                }
            }
        }
    }
}

impl Visitor for Scan<'_> {
    fn visit_item(&mut self, i: &Item) {
        if i.mods.is_ext {
            self.add("c", i.span, "ext");
        }
        if i.mods.is_unsafe {
            self.add("unsafe", i.span, "unsafe");
        }
        if let ItemKind::Import(imp) = &i.kind {
            if imp.levels == 0 {
                let path: Vec<&str> = imp.path.segments.iter().map(|s| s.text(self.src)).collect();
                match &imp.kind {
                    ImportKind::Names { names, glob } if !*glob => {
                        for n in names {
                            let mut full = path.clone();
                            full.push(n.name.text(self.src));
                            self.import(&full, i.span);
                        }
                    }
                    _ => self.import(&path, i.span),
                }
            }
        }
        visit::walk_item(self, i);
    }

    fn visit_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Unsafe(_) => self.add("unsafe", e.span, "unsafe"),
            ExprKind::Name(id) => {
                let name = id.text(self.src);
                if !self.own.contains(name) {
                    if let Some(c) = intrinsic(name) {
                        self.add(c, e.span, name);
                    }
                }
            }
            _ => {}
        }
        visit::walk_expr(self, e);
    }
}

/// One line for each capability: `name<TAB>file:line<TAB>what`.
pub fn text(found: &BTreeMap<&'static str, Site>) -> String {
    NAMES
        .iter()
        .filter_map(|n| found.get(n).map(|s| (n, s)))
        .map(|(n, s)| format!("{n}\t{}:{}\t{}\n", s.file, s.line, s.what))
        .collect()
}

/// `{"capabilities":[{"name":..,"file":..,"line":..,"from":..}]}`.
pub fn json(found: &BTreeMap<&'static str, Site>) -> String {
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    let list: Vec<String> = NAMES
        .iter()
        .filter_map(|n| found.get(n).map(|s| (n, s)))
        .map(|(n, s)| {
            format!(
                "{{\"name\":\"{n}\",\"file\":\"{}\",\"line\":{},\"from\":\"{}\"}}",
                quote(&s.file),
                s.line,
                quote(&s.what)
            )
        })
        .collect();
    format!("{{\"capabilities\":[{}]}}", list.join(","))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(name: &str, src: &str) -> Vec<&'static str> {
        let dir = std::env::temp_dir().join(format!("pelago-caps-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tests")).unwrap();
        std::fs::write(dir.join("m.pel"), src).unwrap();
        std::fs::write(
            dir.join("tests/t.pel"),
            "import std.process\nfn main() {}\n",
        )
        .unwrap();
        let found = of_package(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        NAMES
            .iter()
            .copied()
            .filter(|n| found.contains_key(n))
            .collect()
    }

    #[test]
    fn every_way_of_reaching_something_is_seen() {
        assert!(of("none", "import std.io\nfn f() { print(1) }\n").is_empty());
        assert_eq!(of("module", "import std.fs\n"), ["files"]);
        assert_eq!(of("alias", "import disk = std.fs\n"), ["files"]);
        assert_eq!(of("names", "import { fs, env } = std\n"), ["files", "env"]);
        assert_eq!(of("inside", "import { connect } = std.net.tcp\n"), ["net"]);
        assert_eq!(of("parent", "import std.net\n"), ["net"]);
        assert_eq!(of("os", "import std.os.linux\n"), ["syscall"]);
        assert_eq!(of("unsafe", "fn f() { unsafe { } }\n"), ["unsafe"]);
        assert_eq!(of("ext", "ext \"C\" fn abs(x: int32) -> int32\n"), ["c"]);
        assert_eq!(of("rt", "fn f() { rtOsClose(3) }\n"), ["files"]);
        assert_eq!(of("own", "fn rtMine() {}\nfn f() { rtMine() }\n"), [""; 0]);
    }

    #[test]
    fn the_table_covers_std() {
        // Imports a module uses for itself (types, timeouts, its own configuration files): its users get
        // nothing of the other's through them.
        const EXEMPT: &[(&str, &str)] = &[
            ("fs", "env"),
            ("fs", "time"),
            ("os", "fs"),
            ("os", "os.windows"),
            ("process", "env"),
            ("process", "fs"),
            ("signal", "fs"),
            ("calendar", "time"),
            ("zone", "time"),
            ("timefmt", "time"),
            ("x509", "env"),
            // On macOS only, to ask the system's `security` tool about a chain: a fixed program, not the user's.
            ("x509", "process"),
            ("x509", "time"),
            ("net.sys", "time"),
            ("net.dns", "fs"),
            ("net.dns", "time"),
            ("net.dns", "random"),
            ("net.tcp", "time"),
            ("net.udp", "time"),
            // Only the seeded generator, which asks the system for nothing.
            ("gen", "random"),
        ];
        let gives = |m: &str| -> Vec<&str> {
            MODULES
                .iter()
                .find(|(n, _)| *n == m)
                .map_or(Vec::new(), |(_, c)| c.to_vec())
        };
        let mut missing = Vec::new();
        for (module, src) in crate::package::STD_MODULES {
            let have = gives(module);
            let code: String = src
                .lines()
                .filter(|l| !l.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n");
            let reaches_os = ["rtOs", "rtSyscall", "ext \"C\""]
                .iter()
                .any(|w| code.contains(w));
            if reaches_os && have.is_empty() && *module != "io" {
                missing.push(format!(
                    "std.{module} reaches the system and is not in `MODULES`"
                ));
            }
            for l in code.lines() {
                let Some(other) = l.strip_prefix("import std.") else {
                    continue;
                };
                let other = other.trim();
                if EXEMPT.contains(&(*module, other)) {
                    continue;
                }
                for c in gives(other) {
                    if !have.contains(&c) {
                        missing.push(format!("std.{module} imports std.{other}: `{c}`?"));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "{}", missing.join("\n"));
    }
}
