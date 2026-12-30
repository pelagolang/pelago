//! `pelbind`: reads C headers with Pelago's own preprocessor and writes `ext "C"` bindings. No C compiler is
//! involved. This is stage B1: preprocessing only.

pub mod cond;
pub mod lex;
pub mod paths;
pub mod pp;
pub mod target;

use lex::Token;
use paths::Search;
use target::{Arch, Os, Target};

const USAGE: &str = "usage: pelbind <header>... --preprocess-only [-o <file>]
    -I <dir>  -D <name[=value]>  -U <name>
    --target <linux|windows|macos>  --arch <x86_64|aarch64>  --sysroot <dir>

This build reads and preprocesses headers. Writing bindings is not built yet.";

/// What to preprocess and for which machine.
#[derive(Debug)]
pub struct Options {
    pub headers: Vec<String>,
    pub target: Target,
    pub sysroot: String,
    pub include: Vec<String>,
    /// `#define` and `#undef` lines from the command line, in order.
    pub defines: String,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            headers: Vec::new(),
            target: Target::host(),
            sysroot: String::new(),
            include: Vec::new(),
            defines: String::new(),
        }
    }
}

/// Preprocesses the headers as one translation unit.
pub fn preprocess(o: &Options) -> Result<(Vec<Token>, Vec<String>), String> {
    let search = Search {
        user: o.include.clone(),
        system: o.target.system_dirs(&o.sysroot),
    };
    let mut p = pp::Preprocessor::new(search);
    p.run("<predefined>", &o.target.predefined())?;
    p.run("<command line>", &o.defines)?;
    // glibc expects the compiler to read this first.
    p.run(
        "<start>",
        "#if __has_include(<stdc-predef.h>)\n#include <stdc-predef.h>\n#endif\n",
    )?;
    let mut main = String::new();
    for h in &o.headers {
        if std::path::Path::new(h).is_file() {
            let full = std::path::absolute(h).map_err(|e| format!("{h}: {e}"))?;
            main.push_str(&format!("#include \"{}\"\n", full.display()));
        } else {
            main.push_str(&format!("#include <{h}>\n"));
        }
    }
    p.run("<headers>", &main)?;
    Ok((p.take_output(), std::mem::take(&mut p.warnings)))
}

/// The tokens as C text: a new line where the source had one.
pub fn render(tokens: &[Token]) -> String {
    let mut out = String::new();
    for t in tokens {
        if !out.is_empty() {
            if t.bol {
                out.push('\n');
            } else {
                out.push(' ');
            }
        }
        out.push_str(&t.text);
    }
    out.push('\n');
    out
}

/// The command line. Returns the exit status.
pub fn run_cli(args: &[String]) -> i32 {
    let mut o = Options::default();
    let mut output = None;
    let mut preprocess_only = false;
    let mut it = args.iter();
    let wrong = |message: String| {
        eprintln!("pelbind: {message}\n{USAGE}");
        2
    };
    while let Some(a) = it.next() {
        // `-Idir` and `-I dir` alike.
        let (flag, joined) = match a.get(..2) {
            Some("-I" | "-D" | "-U") if a.len() > 2 => (&a[..2], Some(a[2..].to_string())),
            _ => (a.as_str(), None),
        };
        let mut value = || {
            joined
                .clone()
                .or_else(|| it.next().cloned())
                .ok_or(format!("`{flag}` needs a value"))
        };
        let step: Result<(), String> = (|| {
            match flag {
                "-h" | "--help" => {
                    println!("{USAGE}");
                    std::process::exit(0);
                }
                "--preprocess-only" => preprocess_only = true,
                "-o" => output = Some(value()?),
                "-I" => o.include.push(value()?),
                "-D" => {
                    let v = value()?;
                    let (name, body) = v.split_once('=').unwrap_or((&v, "1"));
                    o.defines.push_str(&format!("#define {name} {body}\n"));
                }
                "-U" => o.defines.push_str(&format!("#undef {}\n", value()?)),
                "--sysroot" => o.sysroot = value()?,
                "--target" => {
                    o.target.os = match value()?.as_str() {
                        "linux" => Os::Linux,
                        "windows" => Os::Windows,
                        "macos" => Os::MacOs,
                        other => return Err(format!("unknown target `{other}`")),
                    }
                }
                "--arch" => {
                    o.target.arch = match value()?.as_str() {
                        "x86_64" => Arch::X86_64,
                        "aarch64" => Arch::Aarch64,
                        other => return Err(format!("unknown architecture `{other}`")),
                    }
                }
                other if other.starts_with('-') => return Err(format!("unknown option `{other}`")),
                header => o.headers.push(header.to_string()),
            }
            Ok(())
        })();
        if let Err(e) = step {
            return wrong(e);
        }
    }
    if o.headers.is_empty() {
        return wrong("no header given".into());
    }
    if !preprocess_only {
        return wrong("writing bindings is not built yet; pass --preprocess-only".into());
    }
    // Headers of the running system must not stand in for another target's.
    let host = Target::host();
    if o.target != host && o.sysroot.is_empty() {
        return wrong("another target needs its headers: pass --sysroot".into());
    }
    let (tokens, warnings) = match preprocess(&o) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("pelbind: {e}");
            return 1;
        }
    };
    for w in warnings {
        eprintln!("pelbind: {w}");
    }
    let text = render(&tokens);
    match output {
        Some(path) => {
            if let Err(e) = std::fs::write(&path, text) {
                eprintln!("pelbind: cannot write {path}: {e}");
                return 1;
            }
        }
        None => print!("{text}"),
    }
    0
}
