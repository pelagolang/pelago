//! `pelago test`: finds the `test "name" { ... }` blocks of a package, runs each one on its own and
//! reports which stopped.
//!
//! A test block is not lowered by the compiler. For a test run the source text of each file is
//! rewritten so that every block becomes a public function (`test "adds" {` becomes
//! `pub fn t__3() {`, on the same line), the program's own `main` is renamed, and one more module
//! gets a `main` that takes the number of the test to run. The package is then checked and lowered
//! as usual, and the interpreter runs the entry once per test: a test passes when it ends, and
//! fails when the program stops (`assert`, `panic`, a trap).

use crate::lexer::tokenize;
use crate::span::LineIndex;
use crate::token::{Punct, TokenKind};

/// One test block of the original sources.
pub struct TestCase {
    /// The module path the block is in (`util`, `geometry.shapes`).
    pub module: String,
    /// The text of the name, without quotes; empty for a block without a name.
    pub name: String,
    /// Line (from 1) of the `test` word in the original file.
    pub line: u32,
    /// The function the block became.
    pub func: String,
    /// True for a file in a `tests/` folder: the whole file is the test (its `main`).
    pub file: bool,
}

impl TestCase {
    /// The label shown in lists and used by `--filter`: `module: name`, `module:line`, or just the
    /// module for a file in a `tests/` folder.
    pub fn label(&self) -> String {
        if self.file {
            self.module.clone()
        } else if self.name.is_empty() {
            format!("{}:{}", self.module, self.line)
        } else {
            format!("{}: {}", self.module, self.name)
        }
    }
}

/// The module that holds the generated `main`.
const ENTRY: &str = "test__entry";

/// Rewrites `files` (module path, source) for a test run: the tests found, and the new file list.
/// The entry module is added last. Nothing is changed in a file without tests besides the
/// renaming of its `main`.
pub fn rewrite(files: Vec<(String, String)>) -> (Vec<(String, String)>, Vec<TestCase>) {
    let mut cases: Vec<TestCase> = Vec::new();
    let mut out: Vec<(String, String)> = Vec::new();
    for (module, src) in files {
        let in_tests_folder = module.split('.').any(|seg| seg == "tests");
        let lex = tokenize(&src);
        let index = LineIndex::new(&src);
        let toks: Vec<_> = lex.tokens.iter().filter(|t| !t.kind.is_trivia()).collect();
        // Tests live in a `tests/` folder: its `test` blocks are the tests, or, in a file without
        // blocks, its `main`. Blocks in other files are not run.
        let has_blocks = in_tests_folder && {
            let mut d = 0i32;
            let mut found = false;
            for (i, t) in toks.iter().enumerate() {
                match t.kind {
                    TokenKind::Punct(Punct::LBrace | Punct::LParen | Punct::LBracket) => d += 1,
                    TokenKind::Punct(Punct::RBrace | Punct::RParen | Punct::RBracket) => d -= 1,
                    _ => {}
                }
                if d == 0
                    && t.kind == TokenKind::Ident
                    && &src[t.span.start as usize..t.span.end as usize] == "test"
                    && toks.get(i + 1).is_some_and(|n| {
                        n.kind == TokenKind::Str || n.kind == TokenKind::Punct(Punct::LBrace)
                    })
                {
                    found = true;
                    break;
                }
            }
            found
        };
        // (start, end, replacement) in source order.
        let mut edits: Vec<(usize, usize, String)> = Vec::new();
        let mut depth = 0i32;
        for (i, t) in toks.iter().enumerate() {
            match t.kind {
                TokenKind::Punct(Punct::LBrace | Punct::LParen | Punct::LBracket) => depth += 1,
                TokenKind::Punct(Punct::RBrace | Punct::RParen | Punct::RBracket) => depth -= 1,
                _ => {}
            }
            let text = &src[t.span.start as usize..t.span.end as usize];
            let at_item = depth == 0
                || (i > 0 && toks[i - 1].kind == TokenKind::Punct(Punct::LBrace) && depth == 1);
            // `test "name" {`, or `test {` (only at the top level).
            if in_tests_folder && t.kind == TokenKind::Ident && text == "test" && depth == 0 {
                let next = toks.get(i + 1);
                let named = next.is_some_and(|n| n.kind == TokenKind::Str);
                let braced = next.is_some_and(|n| n.kind == TokenKind::Punct(Punct::LBrace));
                if !(named || braced) {
                    continue;
                }
                let func = format!("t__{}", cases.len());
                let (end, name) = if named {
                    let n = toks[i + 1];
                    let raw = &src[n.span.start as usize..n.span.end as usize];
                    (n.span.end as usize, raw.trim_matches('"').to_string())
                } else {
                    (t.span.end as usize, String::new())
                };
                let (line, _) = index.line_col(&src, t.span.start);
                cases.push(TestCase {
                    module: module.clone(),
                    name,
                    line: line as u32,
                    func: func.clone(),
                    file: false,
                });
                // Same width when it fits, so columns on that line stay where they were.
                let mut rep = format!("pub fn {func}()");
                let width = end - t.span.start as usize;
                while rep.len() < width {
                    rep.push(' ');
                }
                edits.push((t.span.start as usize, end, rep));
            } else if in_tests_folder
                && !has_blocks
                && depth == 0
                && t.kind == TokenKind::Ident
                && text == "main"
                && i > 0
                && src[toks[i - 1].span.start as usize..toks[i - 1].span.end as usize] == *"fn"
            {
                // A file in `tests/`: its `main` is the test.
                let func = format!("t__{}", cases.len());
                let (line, _) = index.line_col(&src, t.span.start);
                cases.push(TestCase {
                    module: module.clone(),
                    name: String::new(),
                    line: line as u32,
                    func: func.clone(),
                    file: true,
                });
                let public = i > 1
                    && src[toks[i - 2].span.start as usize..toks[i - 2].span.end as usize]
                        == *"pub";
                let rep = if public {
                    func
                } else {
                    format!("pub fn {func}")
                };
                let start = if public {
                    t.span.start as usize
                } else {
                    toks[i - 1].span.start as usize
                };
                edits.push((start, t.span.end as usize, rep));
            } else if at_item
                && depth == 0
                && t.kind == TokenKind::Ident
                && text == "main"
                && i > 0
                && src[toks[i - 1].span.start as usize..toks[i - 1].span.end as usize] == *"fn"
            {
                edits.push((
                    t.span.start as usize,
                    t.span.end as usize,
                    "main__user".into(),
                ));
            }
        }
        let mut text = src.clone();
        for (s, e, rep) in edits.into_iter().rev() {
            text.replace_range(s..e, &rep);
        }
        out.push((module, text));
    }
    // The entry: `main(args)` runs the test whose number is the first argument.
    let mut entry = String::new();
    let mut modules: Vec<&str> = cases.iter().map(|c| c.module.as_str()).collect();
    modules.dedup();
    let mut seen: Vec<&str> = Vec::new();
    for c in &cases {
        if !seen.contains(&c.module.as_str()) {
            seen.push(&c.module);
        }
        entry.push_str(&format!("import {{ {} }} = .{}\n", c.func, c.module));
    }
    entry.push_str("fn main(args: [string]) {\n");
    for c in &cases {
        let k = &c.func[3..];
        entry.push_str(&format!("    if args[1] == \"{k}\" {{ {}() }}\n", c.func));
    }
    entry.push_str("}\n");
    out.push((ENTRY.to_string(), entry));
    (out, cases)
}

/// What one test did.
pub struct TestResult {
    pub passed: bool,
    pub message: String,
    pub output: String,
}

fn json_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// A name for everything a test runs: the code of every function it can reach and the data they use,
/// along with what the program's `main` does before any test. Two builds with equal names run the same code,
/// so a test that passed need not run again. Test numbers are left out, so adding a test renames no other.
fn test_key(m: &crate::ir::Module, func: &str, salt: &str) -> Option<String> {
    use crate::ir::Op;
    let test = |name: &str| {
        name.strip_prefix("t__")
            .is_some_and(|r| r.bytes().all(|b| b.is_ascii_digit()))
    };
    let start = m.funcs.iter().position(|f| f.name == func)?;
    let main = m.funcs.iter().position(|f| f.name == "main")?;
    let mut seen = std::collections::BTreeSet::from([start, main]);
    let mut todo = vec![start, main];
    let mut parts = Vec::new();
    while let Some(i) = todo.pop() {
        let f = &m.funcs[i];
        let mut data = Vec::new();
        // The generated list of tests names every one of them: its text is no part of any.
        let mut lists_tests = false;
        for inst in &f.insts {
            match &inst.op {
                Op::Call(id, _) | Op::FuncAddr(id) => {
                    let n = id.0 as usize;
                    // Another test is reached only through that list: only this one is followed.
                    let another = n != start && test(&m.funcs[n].name);
                    lists_tests |= i != start && test(&m.funcs[n].name);
                    if !another && seen.insert(n) {
                        todo.push(n);
                    }
                }
                Op::DataAddr(d) => data.push(&m.data[*d as usize]),
                _ => {}
            }
        }
        if !lists_tests {
            let mut text = String::new();
            // Numbers that depend on what else is in the program are blanked.
            for line in crate::ir::print_func(f, Some(m)).lines() {
                let line = match line.find("data d") {
                    Some(at) => &line[..at + 4],
                    None => line,
                };
                let mut rest = line;
                while let Some(at) = rest.find("t__") {
                    text.push_str(&rest[..at + 3]);
                    rest = rest[at + 3..].trim_start_matches(|c: char| c.is_ascii_digit());
                }
                text.push_str(rest);
                text.push('\n');
            }
            for d in data {
                text.push_str(&format!("{d:?}\n"));
            }
            parts.push(text);
        }
    }
    parts.sort();
    let mut all = format!("{}\n{salt}\n", crate::version::version_verbose());
    all.push_str(&parts.concat());
    // Two 64-bit FNV-1a passes with different starts.
    let fnv = |mut h: u64| {
        for b in all.bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    };
    Some(format!(
        "{:016x}{:016x}",
        fnv(0xcbf2_9ce4_8422_2325),
        fnv(0x6c62_272e_07bb_0142)
    ))
}

/// `pelago test [--filter text] [--list] [--json] <path>`; the exit code.
pub fn command(args: &[String]) -> i32 {
    let mut filter: Option<String> = None;
    let (mut list, mut json) = (false, false);
    let (mut cache, mut salt) = (None, String::new());
    let mut path: Option<&str> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--filter" => filter = it.next().cloned(),
            "--list" => list = true,
            "--cache" => cache = it.next().map(std::path::PathBuf::from),
            "--cache-salt" => salt = it.next().cloned().unwrap_or_default(),
            "--json" => json = true,
            "--native" => {
                eprintln!(
                    "pelago test: --native is not available yet; tests run in the interpreter"
                );
                return 2;
            }
            s if s.starts_with("--") => {
                eprintln!("unknown option `{s}`");
                return 2;
            }
            _ => path = Some(a),
        }
    }
    let Some(path) = path else {
        eprintln!("usage: pelago test [--filter text] [--list] [--json] [--cache dir] <file or directory>");
        return 2;
    };
    let root = std::path::Path::new(path);
    let mut program = crate::package::Program::with_core();
    let mut cases: Vec<TestCase> = Vec::new();
    let loaded = program.add_package_from_path_mapped(root, |files| {
        let (files, found) = rewrite(files);
        cases = found;
        files
    });
    if let Err(e) = loaded {
        eprintln!("{e}");
        return 2;
    }
    let file_of = |module: &str| -> String {
        if root.is_dir() {
            root.join(format!("{}.pel", module.replace('.', "/")))
                .to_string_lossy()
                .into_owned()
        } else {
            path.to_string()
        }
    };
    let label = |c: &TestCase| c.label();
    let chosen: Vec<usize> = (0..cases.len())
        .filter(|&i| {
            filter
                .as_ref()
                .is_none_or(|f| label(&cases[i]).contains(f.as_str()))
        })
        .collect();
    if list {
        if json {
            let items: Vec<String> = chosen
                .iter()
                .map(|&i| {
                    let c = &cases[i];
                    format!(
                        "{{\"name\":{},\"module\":{},\"file\":{},\"line\":{}}}",
                        json_str(&c.name),
                        json_str(&c.module),
                        json_str(&file_of(&c.module)),
                        c.line
                    )
                })
                .collect();
            println!("[{}]", items.join(","));
        } else {
            for &i in &chosen {
                println!("{}", label(&cases[i]));
            }
        }
        return 0;
    }
    if cases.is_empty() {
        if json {
            println!("[]");
        } else {
            println!("no tests");
        }
        return 0;
    }
    // Check and lower the whole package once.
    let resolved = crate::resolve::resolve(&program);
    let typed = crate::typecheck::check(&program, &resolved);
    let mut diags = typed.diagnostics.clone();
    diags.extend(crate::values::check(&program, &resolved, &typed));
    let mut failed = false;
    for d in diags.iter().filter(|d| d.is_error()) {
        let module = program.module(d.module());
        let index = LineIndex::new(&module.src);
        let (line, col) = index.line_col(&module.src, d.span().start);
        eprintln!("{}:{line}:{col}: {}: {}", module.path, d.head(), d.message);
        failed = true;
    }
    if failed {
        return 1;
    }
    let lowered = crate::lower::lower(&program, &resolved, &typed);
    for d in lowered.diagnostics.iter().filter(|d| d.is_error()) {
        let module = program.module(d.module());
        let index = LineIndex::new(&module.src);
        let (line, col) = index.line_col(&module.src, d.span().start);
        eprintln!("{}:{line}:{col}: {}: {}", module.path, d.head(), d.message);
        failed = true;
    }
    if failed {
        return 1;
    }
    let module = lowered.module;
    let mut records: Vec<String> = Vec::new();
    let (mut passed, mut failures) = (0usize, 0usize);
    for &i in &chosen {
        let c = &cases[i];
        let known = cache
            .as_ref()
            .and_then(|dir| test_key(&module, &c.func, &salt).map(|key| dir.join(key)));
        if known.as_ref().is_some_and(|k| k.is_file()) {
            passed += 1;
            if json {
                records.push(format!(
                    "{{\"name\":{},\"module\":{},\"file\":{},\"line\":{},\"outcome\":\"passed\",\"message\":\"unchanged\",\"output\":\"\"}}",
                    json_str(&c.name),
                    json_str(&c.module),
                    json_str(&file_of(&c.module)),
                    c.line,
                ));
            } else {
                println!("ok    {} (unchanged)", label(c));
            }
            continue;
        }
        let env = crate::ir::OsEnv {
            argv: vec!["test".to_string(), c.func[3..].to_string()],
            ..Default::default()
        };
        let out = crate::ir::run_os(&module, "main", &[], env);
        let ok = out.result.is_ok();
        let mut message = String::new();
        let mut snippet = String::new();
        if let Err(e) = &out.result {
            message = e.clone();
            if let Some((m, line)) = &out.stop_at {
                let file = file_of(m);
                message.push_str(&format!(" at {file}:{line}"));
                if let Some(text) = std::fs::read_to_string(&file).ok().and_then(|t| {
                    t.lines()
                        .nth((*line as usize).saturating_sub(1))
                        .map(str::to_string)
                }) {
                    snippet = format!("{line:>5} | {}", text.trim_end());
                }
            }
        }
        if ok {
            passed += 1;
            // Keeping the pass is only a saving: a folder that cannot be written costs a later run.
            if let (Some(key), Some(dir)) = (&known, &cache) {
                let _ = std::fs::create_dir_all(dir).and_then(|_| std::fs::write(key, ""));
            }
        } else {
            failures += 1;
        }
        if json {
            records.push(format!(
                "{{\"name\":{},\"module\":{},\"file\":{},\"line\":{},\"outcome\":{},\"message\":{},\"output\":{}}}",
                json_str(&c.name),
                json_str(&c.module),
                json_str(&file_of(&c.module)),
                c.line,
                json_str(if ok { "passed" } else { "failed" }),
                json_str(&message),
                json_str(&out.output)
            ));
        } else if ok {
            println!("ok    {}", label(c));
        } else {
            println!("FAIL  {}", label(c));
            println!("      {message}");
            if !snippet.is_empty() {
                println!("      {snippet}");
            }
            for l in out.output.lines() {
                println!("      | {l}");
            }
        }
    }
    if json {
        println!("[{}]", records.join(","));
    } else {
        println!(
            "\n{} test{}: {passed} passed, {failures} failed",
            chosen.len(),
            if chosen.len() == 1 { "" } else { "s" }
        );
    }
    i32::from(failures > 0)
}
