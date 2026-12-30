//! `pelbind`: reads C headers with Pelago's own preprocessor and parser and writes `ext "C"` bindings. No C
//! compiler is involved.

pub mod body;
mod cond;
pub mod consteval;
pub mod ctype;
pub mod emit;
pub mod hints;
pub mod layout;
pub mod lex;
pub mod merge;
pub mod parse;
pub mod paths;
pub mod pp;
pub mod target;
pub mod wrap;

use lex::Token;
use paths::Search;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::rc::Rc;
use target::{Arch, Os, Target};

const USAGE: &str = "usage: pelbind <header>... [-o <file.pel>]
    --link <lib>        the library for `@link`
    --allow <prefix>    also take names with this prefix from any header
    -I <dir>  -D <name[=value]>  -U <name>
    --target <linux|windows|macos>  (repeat for one file over several; --arch and --sysroot follow their own)
     --arch <x86_64|aarch64>  --sysroot <dir>
    --check             fail if the file given with -o is out of date; write nothing
    --preprocess-only   print the preprocessed tokens
    --layouts           print every struct's size and offsets
    --config <file>     hints (default: pelbind.yaml beside the output)
    --wrappers <file>   write safe wrappers for what `wrappers` in the hints names (needs -o)";

/// What to preprocess and for which machine.
#[derive(Debug)]
pub struct Options {
    pub headers: Vec<String>,
    pub target: Target,
    pub sysroot: String,
    pub include: Vec<String>,
    /// `#define` and `#undef` lines from the command line, in order.
    pub defines: String,
    pub link: Vec<String>,
    /// Name prefixes to take from any header.
    pub allow: Vec<String>,
    /// Signatures for function-like macros, from `pelbind.yaml`.
    pub types: Vec<(String, hints::Signature)>,
    pub wrappers: Vec<(String, hints::Wrapper)>,
    pub rename: Vec<(String, String)>,
}

impl Options {
    /// The target, with what the sysroot says about it: Windows headers come from MSVC's SDK or MinGW-w64.
    fn resolved(&self) -> Target {
        let gnu = self.target.os == Os::Windows && Target::is_mingw(&self.sysroot);
        Target { gnu, ..self.target }
    }
}

impl Default for Options {
    fn default() -> Options {
        Options {
            headers: Vec::new(),
            target: Target::host(),
            sysroot: String::new(),
            include: Vec::new(),
            defines: String::new(),
            link: Vec::new(),
            allow: Vec::new(),
            types: Vec::new(),
            wrappers: Vec::new(),
            rename: Vec::new(),
        }
    }
}

/// The preprocessor after the headers, and the files the headers named on the command line are.
fn run_preprocessor(o: &Options) -> Result<(pp::Preprocessor, Vec<Token>, HashSet<u32>), String> {
    let search = Search {
        user: o.include.clone(),
        system: o.resolved().system_dirs(&o.sysroot),
        system_first: o.resolved().os == Os::Windows && !o.resolved().gnu,
    };
    let mut p = pp::Preprocessor::new(search);
    p.run("<predefined>", &o.resolved().predefined())?;
    p.run("<command line>", &o.defines)?;
    // glibc expects the compiler to read this first.
    p.run(
        "<start>",
        "#if __has_include(<stdc-predef.h>)\n#include <stdc-predef.h>\n#endif\n",
    )?;
    let mut tokens = p.take_output();
    let mut named = HashSet::new();
    for h in &o.headers {
        let line = if std::path::Path::new(h).is_file() {
            let full = std::path::absolute(h).map_err(|e| format!("{h}: {e}"))?;
            format!("#include \"{}\"\n", full.display())
        } else {
            format!("#include <{h}>\n")
        };
        // The header is the next file read after the one that includes it.
        named.insert(p.files.len() as u32 + 1);
        p.run("<headers>", &line)?;
        tokens.extend(p.take_output());
    }
    Ok((p, tokens, named))
}

/// Preprocesses the headers as one translation unit.
pub fn preprocess(o: &Options) -> Result<(Vec<Token>, Vec<String>), String> {
    let (mut p, tokens, _) = run_preprocessor(o)?;
    Ok((tokens, std::mem::take(&mut p.warnings)))
}

/// The bindings for the headers, and what to tell the user.
pub fn bind(o: &Options) -> Result<(emit::Output, Vec<String>), String> {
    let (mut p, tokens, files) = run_preprocessor(o)?;
    // The object-like macros the headers define, expanded as their users would see them.
    let mut wanted: Vec<Rc<str>> = Vec::new();
    let mut seen = HashSet::new();
    for d in &p.history {
        let chosen =
            files.contains(&d.file) || o.allow.iter().any(|a| d.name.starts_with(a.as_str()));
        if chosen
            && d.mac.as_ref().is_some_and(|m| m.params.is_none())
            && seen.insert(d.name.clone())
        {
            wanted.push(d.name.clone());
        }
    }
    let macros: Vec<(Rc<str>, Vec<Token>)> = wanted
        .into_iter()
        .filter_map(|n| p.expand_name(&n).ok().map(|t| (n, t)))
        .filter(|(_, t)| !t.is_empty())
        .collect();
    let macro_functions = function_macros(&mut p, &files, o)?;
    let mut parser = parse::Parser::new(&tokens, o.resolved());
    parser.run();
    let constants: Vec<emit::Constant> = macros
        .iter()
        .filter_map(|(name, tokens)| {
            Some(emit::Constant {
                name: name.to_string(),
                value: parser.literal(tokens)?,
            })
        })
        .collect();
    let mut inlines = inline_functions(&mut parser, &tokens);
    let mut translated_macros = Vec::new();
    for m in &macro_functions {
        // A function or variable of the same name is the better definition.
        if inlines.contains_key(&m.name) || parser.unit.decls.iter().any(|d| d.name == m.name) {
            continue;
        }
        inlines.insert(m.name.clone(), macro_inline(&mut parser, m));
        translated_macros.push(m.name.clone());
    }
    let unit = parser.unit;
    let select = emit::Selection {
        files,
        allow: o.allow.clone(),
        link: o.link.clone(),
        macros: translated_macros,
    };
    let banner = format!(
        "Written by pelbind from {}. Changes are lost when it is run again.",
        o.headers.join(", ")
    );
    let mut out = emit::emit(&unit, &constants, &select, o.resolved(), &banner, &inlines);
    out.source = crate::fmt::format(&out.source)
        .map_err(|e| format!("the bindings do not parse, which is a fault in pelbind: {e}"))?;
    let mut notes = std::mem::take(&mut p.warnings);
    notes.extend(unit.unknown.iter().map(|u| format!("not understood: {u}")));
    Ok((out, notes))
}

/// A function-like macro, expanded with its parameters standing for themselves.
struct FunctionMacro {
    name: String,
    params: Vec<String>,
    expansion: Vec<Token>,
    hint: Option<hints::Signature>,
}

fn function_macros(
    p: &mut pp::Preprocessor,
    files: &HashSet<u32>,
    o: &Options,
) -> Result<Vec<FunctionMacro>, String> {
    // The last definition of each name is the one that holds.
    let mut defined = BTreeMap::new();
    for d in &p.history {
        defined.insert(d.name.clone(), (d.mac.clone(), d.file));
    }
    for (name, _) in &o.types {
        if !matches!(defined.get(name.as_str()), Some((Some(m), _)) if m.params.is_some()) {
            return Err(format!(
                "`types` names `{name}`, which is not a function-like macro"
            ));
        }
    }
    let mut out = Vec::new();
    for (name, (mac, file)) in defined {
        let hint = o.types.iter().find(|t| *t.0 == *name).map(|t| t.1.clone());
        let chosen = hint.is_some()
            || files.contains(&file)
            || o.allow.iter().any(|a| name.starts_with(a.as_str()));
        let Some(mac) = mac.filter(|_| chosen && !name.starts_with("__")) else {
            continue;
        };
        let Some(params) = pp::Preprocessor::parameters(&mac) else {
            continue;
        };
        let params: Vec<String> = params.iter().map(|p| p.to_string()).collect();
        let call = format!("{name}({})", params.join(", "));
        let Ok(mut expansion) = p.expand_text(&call) else {
            continue;
        };
        // A macro that expands to nothing has nothing to call.
        if expansion.is_empty() {
            continue;
        }
        for t in &mut expansion {
            t.bol = false;
        }
        out.push(FunctionMacro {
            name: name.to_string(),
            params,
            expansion,
            hint,
        });
    }
    Ok(out)
}

/// The type every use of `param` is cast to, when the macro's own text says it.
fn cast_type(parser: &mut parse::Parser<'_>, tokens: &[Token], param: &str) -> Option<ctype::Type> {
    let mut found: Option<ctype::Type> = None;
    for (at, _) in tokens.iter().enumerate().filter(|t| &*t.1.text == param) {
        // Back over the parentheses around the use, to the `)` that closes a cast.
        let mut close = at.checked_sub(1)?;
        while tokens[close].is("(") {
            close = close.checked_sub(1)?;
        }
        if !tokens[close].is(")") {
            return None;
        }
        let mut open = close.checked_sub(1)?;
        while !tokens[open].is("(") {
            open = open.checked_sub(1)?;
        }
        let ty = parser.cast_text(open + 1, close)?;
        if found.as_ref().is_some_and(|f| *f != ty) {
            return None;
        }
        found = Some(ty);
    }
    found
}

fn macro_inline<'a>(parser: &mut parse::Parser<'a>, m: &'a FunctionMacro) -> emit::Inline {
    let fail = |why: &str| emit::Inline {
        params: Vec::new(),
        result: ctype::Type::Void,
        body: Err(why.to_string()),
        is_macro: true,
        generic: false,
    };
    let params: Option<Vec<ctype::Type>> = match &m.hint {
        Some(h) if h.params.len() != m.params.len() => {
            return fail("its hint has another number of parameters")
        }
        Some(h) => Some(h.params.clone()),
        None => {
            let saved = parser.enter_tokens(&m.expansion);
            let types = m
                .params
                .iter()
                .map(|p| cast_type(parser, &m.expansion, p))
                .collect();
            parser.leave_tokens(saved);
            types
        }
    };
    let generic = params.is_none();
    let params = params.unwrap_or_else(|| vec![ctype::Type::Int(ctype::Int::Int); m.params.len()]);
    let params: Vec<(String, ctype::Type)> = m.params.iter().cloned().zip(params).collect();
    let statements = matches!(&*m.expansion[0].text, "{" | "do");
    let (result, body) = if statements {
        let body = parser.statements(&m.expansion, &params);
        (ctype::Type::Void, body)
    } else {
        match parser.whole_expression(&m.expansion, &params) {
            Ok(e) => {
                let ty = m
                    .hint
                    .as_ref()
                    .map_or_else(|| e.ty.clone(), |h| h.result.clone());
                let stmt = if ty == ctype::Type::Void {
                    body::Stmt::Expr(e)
                } else {
                    body::Stmt::Return(Some(e))
                };
                (ty, Ok(vec![stmt]))
            }
            Err(why) => (ctype::Type::Void, Err(why)),
        }
    };
    emit::Inline {
        params,
        result,
        body,
        is_macro: true,
        generic,
    }
}

/// The bodies of the functions written in the headers.
fn inline_functions<'a>(
    parser: &mut parse::Parser<'a>,
    tokens: &'a [Token],
) -> HashMap<String, emit::Inline> {
    let found: Vec<(String, (usize, usize), ctype::Signature)> = parser
        .unit
        .decls
        .iter()
        .filter_map(|d| match &d.kind {
            ctype::DeclKind::Function {
                ty,
                body: Some(range),
                ..
            } => match ty.resolved() {
                ctype::Type::Function(s) => Some((d.name.clone(), *range, (**s).clone())),
                _ => None,
            },
            _ => None,
        })
        .collect();
    found
        .into_iter()
        .map(|(name, (from, to), s)| {
            let params: Option<Vec<(String, ctype::Type)>> = s
                .params
                .iter()
                .map(|p| Some((p.name.clone()?, p.ty.clone())))
                .collect();
            let body = match &params {
                _ if s.variadic => Err("takes any arguments".to_string()),
                None => Err("a parameter without a name".to_string()),
                Some(params) => parser.body(&tokens[from..to], params),
            };
            let params = params.unwrap_or_default();
            let inline = emit::Inline {
                params,
                result: s.result,
                body,
                is_macro: false,
                generic: false,
            };
            (name, inline)
        })
        .collect()
}

/// Parses the headers. Declarations that could not be read are listed in the result, not fatal.
pub fn read(o: &Options) -> Result<(ctype::Unit, Vec<String>), String> {
    let (tokens, warnings) = preprocess(o)?;
    let mut parser = parse::Parser::new(&tokens, o.resolved());
    parser.run();
    Ok((parser.unit, warnings))
}

/// Every named struct and union with its layout, one fact per line, for checking against a C compiler:
/// `S name size align`, `F name field byte`, `B name field bit width`.
pub fn layouts(unit: &ctype::Unit, t: Target) -> String {
    let mut out = String::new();
    for r in unit.records.iter().filter(|r| r.complete) {
        let kind = if r.union { "union" } else { "struct" };
        let name = match (&r.tag, &r.alias) {
            (Some(tag), _) => format!("{kind} {tag}"),
            (None, Some(a)) => a.clone(),
            (None, None) => continue,
        };
        let Ok(l) = layout::record(unit, r, t) else {
            continue;
        };
        let align = match &r.tag {
            Some(_) => l.layout.align,
            None => r
                .alias_align
                .map_or(l.layout.align, |a| a.max(l.layout.align)),
        };
        out.push_str(&format!("S\t{name}\t{}\t{align}\n", l.layout.size));
        fields(unit, t, &name, r, 0, &mut out, 0);
    }
    out
}

/// The fields of `r`, which starts `base` bits into `name`; anonymous members are looked into.
fn fields(
    unit: &ctype::Unit,
    t: Target,
    name: &str,
    r: &ctype::Record,
    base: u64,
    out: &mut String,
    depth: u32,
) {
    let Ok(l) = layout::record(unit, r, t) else {
        return;
    };
    for (f, place) in r.fields.iter().zip(&l.places) {
        let bit = base + place.bit;
        match (&f.name, f.bits) {
            (Some(n), Some(w)) => out.push_str(&format!("B\t{name}\t{n}\t{bit}\t{w}\n")),
            (Some(n), None) => out.push_str(&format!("F\t{name}\t{n}\t{}\n", bit / 8)),
            (None, None) => {
                if let ctype::Type::Record(id) = f.ty.resolved() {
                    if depth < 32 {
                        fields(unit, t, name, &unit.records[*id], bit, out, depth + 1);
                    }
                }
            }
            (None, Some(_)) => {}
        }
    }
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

/// Adds what a `pelbind.yaml` says to what the command line says, which wins.
fn configure(o: &mut Options, path: &str) -> Result<(), String> {
    let source = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let hints = hints::parse(&source)?;
    if o.headers.is_empty() {
        o.headers = hints.headers;
    }
    o.link.extend(hints.link);
    o.allow.extend(hints.allow);
    let mut defines = String::new();
    for d in &hints.defines {
        let (name, body) = d.split_once('=').unwrap_or((d, "1"));
        defines.push_str(&format!("#define {name} {body}\n"));
    }
    o.defines.insert_str(0, &defines);
    o.types = hints.types;
    o.wrappers = hints.wrappers;
    o.rename = hints.rename;
    Ok(())
}

/// The bindings for each target, merged when there are several. What else is known of them is the first's.
fn bind_each(
    o: &mut Options,
    targets: &[(Target, String)],
) -> Result<(emit::Output, Vec<String>), String> {
    let mut first: Option<emit::Output> = None;
    let mut sources = Vec::new();
    let mut resolved = Vec::new();
    let mut notes = Vec::new();
    for (target, sysroot) in targets {
        (o.target, o.sysroot) = (*target, sysroot.clone());
        let (out, more) = bind(o)?;
        resolved.push(o.resolved());
        notes.extend(more);
        sources.push(out.source.clone());
        first.get_or_insert(out);
    }
    let mut out = first.ok_or("no target")?;
    if sources.len() > 1 {
        let merged = merge::merge(&sources, &resolved);
        out.source = crate::fmt::format(&merged).map_err(|e| {
            format!("the merged bindings do not parse, which is a fault in pelbind: {e}")
        })?;
    }
    Ok((out, notes))
}

/// The command line. Returns the exit status.
pub fn run_cli(args: &[String]) -> i32 {
    let mut o = Options::default();
    let mut output = None;
    let mut preprocess_only = false;
    let mut dump = false;
    let mut check = false;
    let mut config = None;
    let mut wrappers: Option<String> = None;
    // Each `--target` starts another; `--arch` and `--sysroot` belong to the one before them.
    let mut others: Vec<(Target, String)> = Vec::new();
    let mut targeted = false;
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
                "--link" => o.link.push(value()?),
                "--allow" => o.allow.push(value()?),
                "--check" => check = true,
                "--config" => config = Some(value()?),
                "--wrappers" => wrappers = Some(value()?),
                "--layouts" => dump = true,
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
                    if targeted {
                        others.push((o.target, std::mem::take(&mut o.sysroot)));
                        o.target.arch = Target::host().arch;
                    }
                    targeted = true;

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
    let beside = output.as_ref().and_then(|out| {
        let path = std::path::Path::new(out).with_file_name("pelbind.yaml");
        path.is_file().then(|| path.to_string_lossy().into_owned())
    });
    if let Some(path) = config.or(beside) {
        if let Err(e) = configure(&mut o, &path) {
            eprintln!("pelbind: {path}: {e}");
            return 1;
        }
    }
    if o.headers.is_empty() {
        return wrong("no header given".into());
    }
    // Headers of the running system must not stand in for another target's.
    others.push((o.target, std::mem::take(&mut o.sysroot)));
    let host = Target::host();
    if others
        .iter()
        .any(|(t, root)| (t.os, t.arch) != (host.os, host.arch) && root.is_empty())
    {
        return wrong("another target needs its headers: pass --sysroot".into());
    }
    if others.len() > 1 && (dump || preprocess_only) {
        return wrong("`--layouts` and `--preprocess-only` take one target".into());
    }
    (o.target, o.sysroot) = others[0].clone();
    if wrappers.is_some() && output.is_none() {
        return wrong("`--wrappers` needs `-o`: they import that module".into());
    }
    let mut wrapped = None;
    let done = if dump {
        read(&o).map(|(unit, warnings)| {
            for u in &unit.unknown {
                eprintln!("pelbind: not understood: {u}");
            }
            (layouts(&unit, o.resolved()), warnings)
        })
    } else if preprocess_only {
        preprocess(&o).map(|(tokens, warnings)| (render(&tokens), warnings))
    } else {
        bind_each(&mut o, &others).and_then(|(out, mut notes)| {
            if let (Some(_), Some(raw)) = (&wrappers, &output) {
                let raw = std::path::Path::new(raw)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let banner =
                    "Written by pelbind from the hints. Changes are lost when it is run again.";
                let text = wrap::write(
                    &raw,
                    &out.bound,
                    &out.constants,
                    &o.wrappers,
                    &o.rename,
                    banner,
                )?;
                wrapped = Some(crate::fmt::format(&text).map_err(|e| {
                    format!("the wrappers do not parse, which is a fault in pelbind: {e}\n{text}")
                })?);
            }
            if !out.skipped.is_empty() {
                notes.push(format!(
                    "{} declarations left out; the output lists them",
                    out.skipped.len()
                ));
            }
            Ok((out.source, notes))
        })
    };
    let (text, warnings) = match done {
        Ok(r) => r,
        Err(e) => {
            eprintln!("pelbind: {e}");
            return 1;
        }
    };
    for w in warnings {
        eprintln!("pelbind: {w}");
    }
    if check {
        let Some(path) = output else {
            return wrong("`--check` needs `-o`".into());
        };
        let same =
            |path: &str, text: &str| std::fs::read_to_string(path).is_ok_and(|old| old == text);
        let both = match (&wrappers, &wrapped) {
            (Some(path), Some(text)) => same(path, text),
            _ => true,
        };
        if same(&path, &text) && both {
            return 0;
        }
        eprintln!("pelbind: {path} is out of date");
        return 1;
    }
    match output {
        Some(path) => {
            if let Err(e) = std::fs::write(&path, text) {
                eprintln!("pelbind: cannot write {path}: {e}");
                return 1;
            }
        }
        None => print!("{text}"),
    }
    if let (Some(path), Some(text)) = (wrappers, wrapped) {
        if let Err(e) = std::fs::write(&path, text) {
            eprintln!("pelbind: cannot write {path}: {e}");
            return 1;
        }
    }
    0
}
