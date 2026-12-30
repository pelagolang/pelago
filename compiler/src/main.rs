//! Command-line entry point. Only inspection commands exist so far.

use pelago::keyword::{Keyword, Strength};
use pelago::lexer::tokenize;
use pelago::span::LineIndex;
use pelago::token::{Punct, TokenKind};

/// The compiler runs on a thread with a big stack: the parser and the checker recurse, and the
/// main thread has only 1 MiB on Windows and 8 MiB on Linux.
fn main() {
    let worker = std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(real_main);
    match worker {
        Ok(h) => {
            if h.join().is_err() {
                std::process::exit(101);
            }
        }
        Err(_) => real_main(),
    }
}

fn real_main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("serve") {
        match args.get(1).map(String::as_str) {
            None => std::process::exit(pelago::serve::serve()),
            // Started by the server: what follows is the command line of its job.
            Some("--worker") => match pelago::serve::worker_job() {
                Some(job) => args = job,
                None => return,
            },
            Some(_) => {
                eprintln!(
                    "usage: pelago serve  (requests on standard input, one JSON object per line)"
                );
                std::process::exit(2);
            }
        }
    }
    if matches!(
        args.first().map(String::as_str),
        Some("check" | "ir" | "run" | "build" | "test")
    ) {
        if let Err(message) = pelago::diag::take_options(&mut args) {
            eprintln!("pelago: {message}");
            std::process::exit(2);
        }
    }
    let mut args = args.into_iter();
    match args.next().as_deref() {
        Some("--version" | "-V" | "version") => {
            if args.next().as_deref() == Some("--verbose") {
                println!("{}", pelago::version::version_verbose());
            } else {
                println!("{}", pelago::version::version_line());
            }
        }
        Some("self") => {
            let rest: Vec<String> = args.collect();
            std::process::exit(pelago::selfupdate::run(&rest));
        }
        Some("keywords") => match args.next().as_deref() {
            Some("--json") => println!("{}", pelago::editors::keywords_json()),
            _ => print_keywords(),
        },
        Some("highlight") => {
            let rest: Vec<String> = args.collect();
            highlight_command(&rest);
        }
        Some("grammar") => print!("{}", pelago::editors::textmate_grammar()),
        Some("tokens") => print_punct(),
        Some("explain") => explain(args.next().as_deref()),
        Some("std") => match args.next().as_deref() {
            Some("--json") => println!("{}", pelago::package::std_tree_json()),
            _ => print!("{}", pelago::package::std_tree_text()),
        },
        Some("lex-bench") => match args.next() {
            Some(path) => lex_bench(&path),
            None => {
                eprintln!("usage: pelago lex-bench <file>");
                std::process::exit(2);
            }
        },
        Some("parse") => match args.next() {
            Some(flag) if flag == "--no-docs" => match args.next() {
                Some(path) => parse_file(&path, false),
                None => {
                    eprintln!("usage: pelago parse [--no-docs] <file>");
                    std::process::exit(2);
                }
            },
            Some(path) => parse_file(&path, true),
            None => {
                eprintln!("usage: pelago parse <file>");
                std::process::exit(2);
            }
        },
        Some("api") => {
            let mut rest: Vec<String> = args.collect();
            let deprecated = rest.iter().any(|a| a == "--deprecated");
            rest.retain(|a| a != "--deprecated");
            let Some(path) = rest.first() else {
                eprintln!("usage: pelago api [--deprecated] <package directory>");
                std::process::exit(2);
            };
            let path = std::path::Path::new(path);
            let lines = if deprecated {
                pelago::api::deprecations(path)
            } else {
                pelago::api::summary(path)
            };
            match lines {
                Ok(lines) => lines.iter().for_each(|l| println!("{l}")),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("capabilities") => {
            let rest: Vec<String> = args.collect();
            let (dir, json) = match rest.iter().map(String::as_str).collect::<Vec<_>>()[..] {
                [dir] => (dir, false),
                [dir, "--json"] | ["--json", dir] => (dir, true),
                _ => {
                    eprintln!("usage: pelago capabilities <package directory> [--json]");
                    std::process::exit(2);
                }
            };
            match pelago::capabilities::of_package(std::path::Path::new(dir)) {
                Ok(found) if json => println!("{}", pelago::capabilities::json(&found)),
                Ok(found) => print!("{}", pelago::capabilities::text(&found)),
                Err(e) => {
                    eprintln!("{e}");
                    std::process::exit(1);
                }
            }
        }
        Some("fix") => {
            let mut paths: Vec<String> = args.collect();
            let diff = paths.iter().any(|p| p == "--diff");
            paths.retain(|p| p != "--diff");
            match paths.as_slice() {
                [one] if !one.starts_with('-') => pelago::cli::fix_path(one, diff),
                _ => {
                    eprintln!("usage: pelago fix [--diff] <file or directory>");
                    std::process::exit(2);
                }
            }
        }
        Some("check") => {
            let mut paths: Vec<String> = args.collect();
            let outside = paths.iter().any(|p| p == "--allow-embed-outside");
            paths.retain(|p| p != "--allow-embed-outside");
            let deny = paths.iter().any(|p| p == "--deny-deprecated");
            paths.retain(|p| p != "--deny-deprecated");
            if let Some(bad) = paths.iter().find(|p| p.len() > 1 && p.starts_with('-')) {
                eprintln!("pelago: unknown option `{bad}`");
                std::process::exit(2);
            }
            match paths.as_slice() {
                [] => {
                    eprintln!("usage: pelago check <file or directory>...");
                    std::process::exit(2);
                }
                [one] => {
                    let mut handed = vec!["--check", one.as_str()];
                    if outside {
                        handed.push("--allow-embed-outside");
                    }
                    if deny {
                        handed.push("--deny-deprecated");
                    }
                    if let Some(code) = pelago::driver::hand_off(&handed) {
                        std::process::exit(code);
                    }
                    pelago::cli::check_path(one, outside, deny)
                }
                many => pelago::cli::check_paths(many, outside, deny),
            }
        }
        Some(cmd @ ("ir" | "run" | "build")) => {
            let mut rest: Vec<String> = args.collect();
            // What follows `--` belongs to the program that `run` starts.
            let prog_args: Vec<String> = match rest.iter().position(|a| a == "--") {
                Some(i) => {
                    let after = rest.split_off(i + 1);
                    rest.pop();
                    after
                }
                None => Vec::new(),
            };
            // `-o <file>` names the output of `build`.
            let mut out_name: Option<String> = None;
            if let Some(i) = rest.iter().position(|a| a == "-o") {
                if i + 1 < rest.len() {
                    out_name = Some(rest.remove(i + 1));
                }
                rest.remove(i);
            }
            // `-` alone is standard input; anything else that starts with a dash is an option.
            let is_flag = |a: &&String| a.len() > 1 && a.starts_with('-');
            let flags: Vec<&str> = rest.iter().filter(is_flag).map(|a| a.as_str()).collect();
            if let Err(message) = pelago::cli::check_flags(cmd, &flags) {
                eprintln!("pelago: {message}");
                std::process::exit(2);
            }
            let inputs: Vec<&String> = rest.iter().filter(|a| !is_flag(a)).collect();
            if inputs.len() > 1 {
                eprintln!(
                    "pelago: only one input is accepted, found `{}` and `{}`",
                    inputs[0], inputs[1]
                );
                std::process::exit(2);
            }
            match inputs.first() {
                Some(path) => {
                    // `run` executes the program, so it stays here.
                    if cmd != "run" {
                        let mut pass: Vec<&str> = Vec::new();
                        if cmd == "ir" {
                            pass.push("--emit=ir");
                        }
                        pass.extend(&flags);
                        if let Some(out) = &out_name {
                            pass.extend(["-o", out]);
                        }
                        pass.push(path);
                        if let Some(code) = pelago::driver::hand_off(&pass) {
                            std::process::exit(code);
                        }
                    }
                    pelago::cli::ir_or_run(path, cmd, &flags, out_name, prog_args)
                }
                None => {
                    eprintln!("usage: pelago {cmd} [--opt|--no-opt] [--stats] [--timings] <file or directory>");
                    eprintln!("       pelago run [--no-opt] <path>    build natively and run (the default where supported)");
                    eprintln!("       pelago run --cache <path>       keep the executable and run it again while nothing changed");
                    eprintln!("       pelago build --cache <path>     reuse the optimiser's work on functions that did not change");
                    eprintln!("       pelago run --sandbox <path>     run untrusted code: no files, limits, a JSON outcome");
                    eprintln!("       --lib-path=<dir>                also look for the libraries of `ext \"C\"` functions here");
                    eprintln!("       pelago run --interp <path>      run in the IR interpreter (`--opt`, `--stats`)");
                    eprintln!("       pelago build --lib <path>        a shared library of the `@export` functions (Linux, Windows, macOS)");
                    eprintln!("       pelago build --lib=static <path> a static library of them, for a C build to link");
                    eprintln!("       pelago build --lib --concurrent <path>  the same, for callers on several threads at once");
                    eprintln!("       pelago build [--no-opt] [--leak-check] [--heap=pelago|asm] [--symbols] [--target=linux|windows] [-o out] <path>");
                    eprintln!(
                        "       --heap=pelago is experimental on Linux, where the default is asm"
                    );
                    std::process::exit(2);
                }
            }
        }
        Some("dap") => std::process::exit(pelago::dap::run_stdio()),
        Some("test") => {
            let rest: Vec<String> = args.collect();
            std::process::exit(pelago::testing::command(&rest));
        }
        Some("lsp") => std::process::exit(pelago::lsp::run_stdio()),
        Some("parse-bench") => match args.next() {
            Some(path) => parse_bench(&path),
            None => {
                eprintln!("usage: pelago parse-bench <file>");
                std::process::exit(2);
            }
        },
        Some("fmt") => {
            let rest: Vec<String> = args.collect();
            fmt_command(&rest);
        }
        Some("lex") => match args.next() {
            Some(path) => lex_file(&path),
            None => {
                eprintln!("usage: pelago lex <file>");
                std::process::exit(2);
            }
        },
        Some(other) => {
            eprintln!("unknown command `{other}`");
            usage();
            std::process::exit(2);
        }
        None => usage(),
    }
}

/// `pelago explain E0201`: the page of one code. Without a code, the list of them.
fn explain(code: Option<&str>) {
    use pelago::codes::Code;
    let Some(code) = code else {
        for c in Code::ALL {
            println!("{c}  {}", c.title());
        }
        return;
    };
    match Code::parse(code) {
        Some(c) => print!("{}", c.page()),
        None => {
            eprintln!("there is no error code `{code}`; `pelago explain` lists them");
            std::process::exit(2);
        }
    }
}

fn usage() {
    eprintln!("usage: pelago <command>");
    eprintln!();
    eprintln!("commands:");
    eprintln!("  --version [--verbose]  print the version (commit and date on non-stable builds)");
    eprintln!(
        "  self update [--channel stable|beta|rc|nightly]  install the newest release of a channel"
    );
    eprintln!(
        "  explain [code]  what an error code means, with an example; without a code, every code"
    );
    eprintln!("  keywords   list every keyword, hard ones first");
    eprintln!("  tokens     list operators and punctuation");
    eprintln!("  std [--json]  list the standard library modules by group");
    eprintln!("  lex-bench <file>  time the lexer alone on a file");
    eprintln!("  parse [--no-docs] <file>  print the syntax tree and any errors (`-` reads standard input)");
    eprintln!("  ir <path>  check, lower to the IR, verify and print it");
    eprintln!("  run <path>  build machine code and run `main` (`--interp` uses the IR interpreter instead, `--stats` counts steps)");
    eprintln!("  build [-o out] <path>  build a native x86-64 Linux executable");
    eprintln!("  fmt [--check] <path>...  format `.pel` files in place (`-` formats standard input to standard output)");
    eprintln!("  test [--filter text] [--list] [--json] [--cache dir] [--interp|--native|--compare] [--no-opt] <path>  run the tests of a package");
    eprintln!("  serve      run requests from standard input without the start-up cost of each");
    eprintln!("  check <path>...  parse, resolve names and check types of files or directories");
    eprintln!("  fix [--diff] <path>  rewrite uses of deprecated names where that is safe");
    eprintln!("             (with `ir`, `run`, `build`, `test`: --error-format=full|short|json, --color=auto|always|never)");
    eprintln!("  parse-bench <file>  time lexing plus parsing on a file");
    eprintln!("  lex <file> print the tokens of a source file (`-` reads standard input)");
}

fn print_keywords() {
    for strength in [Strength::Hard, Strength::Soft] {
        let label = match strength {
            Strength::Hard => "hard (reserved everywhere)",
            Strength::Soft => "soft (special only in one position)",
        };
        let words: Vec<&str> = Keyword::ALL
            .iter()
            .filter(|k| k.strength() == strength)
            .map(|k| k.as_str())
            .collect();
        println!("{label}: {}", words.len());
        println!("  {}", words.join(" "));
        println!();
    }
}

/// `pelago highlight <file> [--ansi | --html | --html-page | --plain] [--theme dark|light]`
fn highlight_command(args: &[String]) {
    let mut mode = "ansi";
    let mut theme = pelago::highlight::Theme::Dark;
    let mut path: Option<&str> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--ansi" => mode = "ansi",
            "--html" => mode = "html",
            "--html-page" => mode = "html-page",
            "--plain" => mode = "plain",
            "--theme" => {
                i += 1;
                theme = match args.get(i).map(|s| s.as_str()) {
                    Some("light") => pelago::highlight::Theme::Light,
                    Some("dark") => pelago::highlight::Theme::Dark,
                    _ => {
                        eprintln!("usage: pelago highlight <file> [--ansi | --html | --html-page | --plain] [--theme dark|light]");
                        std::process::exit(2);
                    }
                };
            }
            other if other.starts_with("--") => {
                eprintln!("unknown option `{other}`");
                std::process::exit(2);
            }
            other => path = Some(other),
        }
        i += 1;
    }
    let Some(path) = path else {
        eprintln!("usage: pelago highlight <file> [--ansi | --html | --html-page | --plain] [--theme dark|light]");
        std::process::exit(2);
    };
    let src = read_source(path);
    let pieces = pelago::highlight::classify(&src);
    // NO_COLOR asks for no escape codes.
    if mode == "ansi" && std::env::var_os("NO_COLOR").is_some() {
        mode = "plain";
    }
    let text = match mode {
        "html" => pelago::highlight::render_html(&src, &pieces, false),
        "html-page" => pelago::highlight::render_html(&src, &pieces, true),
        "plain" => pelago::highlight::render_plain(&src, &pieces),
        _ => pelago::highlight::render_ansi(&src, &pieces, theme),
    };
    print!("{text}");
}

fn print_punct() {
    let texts: Vec<&str> = Punct::ALL.iter().map(|p| p.as_str()).collect();
    println!("{} tokens", texts.len());
    println!("  {}", texts.join(" "));
}

/// `pelago fmt [--check] <file or directory>...`
/// The `[fmt]` settings that apply to `path`: the closest `pelago.yaml` above it. A broken
/// `pelago.yaml` is reported and stops the run.
fn fmt_config(path: &std::path::Path) -> pelago::config::FmtConfig {
    match pelago::config::Config::find(path) {
        Ok(c) => c.fmt,
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
}

fn fmt_command(args: &[String]) {
    let check = args.iter().any(|a| a == "--check");
    let paths: Vec<&String> = args.iter().filter(|a| *a != "--check").collect();
    if paths.is_empty() {
        eprintln!("usage: pelago fmt [--check] <file or directory>...  (`-` reads standard input)");
        std::process::exit(2);
    }
    if paths.len() == 1 && paths[0] == "-" {
        let mut src = String::new();
        if std::io::Read::read_to_string(&mut std::io::stdin(), &mut src).is_err() {
            eprintln!("cannot read standard input");
            std::process::exit(2);
        }
        let config = fmt_config(std::path::Path::new("."));
        match pelago::fmt::format_with(&src, &config) {
            Ok(out) => print!("{out}"),
            Err(e) => {
                eprintln!("<stdin>: {e}");
                std::process::exit(1);
            }
        }
        return;
    }
    fn gather(p: &std::path::Path, out: &mut Vec<std::path::PathBuf>) -> std::io::Result<()> {
        if p.is_dir() {
            let mut entries: Vec<_> = std::fs::read_dir(p)?
                .collect::<Result<Vec<_>, _>>()?
                .into_iter()
                .map(|e| e.path())
                .collect();
            entries.sort();
            for e in entries {
                gather(&e, out)?;
            }
        } else if p.is_file() && (p.extension().and_then(|e| e.to_str()) == Some("pel")) {
            out.push(p.to_path_buf());
        }
        Ok(())
    }
    let mut files = Vec::new();
    for p in &paths {
        let path = std::path::Path::new(p.as_str());
        // A file named on the command line is formatted whatever its extension.
        if path.is_file() {
            files.push(path.to_path_buf());
        } else if let Err(e) = gather(path, &mut files) {
            eprintln!("{p}: {e}");
            std::process::exit(2);
        }
    }
    let (mut changed, mut failed) = (0, 0);
    for f in &files {
        let src = match std::fs::read_to_string(f) {
            Ok(s) => s,
            Err(e) => {
                eprintln!("{}: {e}", f.display());
                failed += 1;
                continue;
            }
        };
        let config = fmt_config(f);
        match pelago::fmt::format_with(&src, &config) {
            Ok(out) if out == src => {}
            Ok(out) => {
                changed += 1;
                if check {
                    println!("{}", f.display());
                } else if let Err(e) = std::fs::write(f, out) {
                    eprintln!("{}: {e}", f.display());
                    failed += 1;
                }
            }
            Err(e) => {
                eprintln!("{}: {e}", f.display());
                failed += 1;
            }
        }
    }
    if !check {
        println!(
            "{} file(s), {} reformatted, {} skipped",
            files.len(),
            changed,
            failed
        );
    }
    if failed > 0 || (check && changed > 0) {
        std::process::exit(1);
    }
}

fn read_source(path: &str) -> String {
    let src = if path == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text).map(|_| text)
    } else {
        std::fs::read_to_string(path)
    };
    match src {
        Ok(text) => text,
        Err(err) => {
            eprintln!("cannot read `{path}`: {err}");
            std::process::exit(2);
        }
    }
}

fn parse_file(path: &str, keep_docs: bool) {
    let src = read_source(path);
    let (out, lex_errors) =
        pelago::parser::parse_and_check_with(&src, pelago::parser::ParseOptions { keep_docs });
    println!("{}", pelago::ast_print::print_file(&out.file, &src));
    let index = LineIndex::new(&src);
    for error in &lex_errors {
        let (line, col) = index.line_col(&src, error.span.start);
        eprintln!(
            "{path}:{line}:{col}: error[{}]: {}",
            error.kind.code(),
            error.kind.message()
        );
    }
    for error in &out.errors {
        let (line, col) = index.line_col(&src, error.span.start);
        eprintln!(
            "{path}:{line}:{col}: error[{}]: {}",
            error.code, error.message
        );
    }
    if !lex_errors.is_empty() || !out.errors.is_empty() {
        std::process::exit(1);
    }
}

/// Times lexing, parsing, checking and freeing the tree separately, so compile speed is measured
/// from the first compiler.
fn parse_bench(path: &str) {
    use std::time::{Duration, Instant};
    let src = read_source(path);
    let runs = 10;
    let (mut lex, mut parse, mut check, mut free) =
        (Duration::MAX, Duration::MAX, Duration::MAX, Duration::MAX);
    let mut tokens = 0;
    for _ in 0..runs {
        let t0 = Instant::now();
        let lexed = tokenize(&src);
        let t1 = Instant::now();
        let out = pelago::parser::parse(&src, &lexed.tokens);
        let t2 = Instant::now();
        let errors = pelago::check::check_file(&out.file, &src);
        let t3 = Instant::now();
        std::hint::black_box(&errors);
        drop(out);
        let t4 = Instant::now();
        lex = lex.min(t1 - t0);
        parse = parse.min(t2 - t1);
        check = check.min(t3 - t2);
        free = free.min(t4 - t3);
        tokens = lexed.tokens.len();
    }
    let mb = src.len() as f64 / 1e6;
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let rate = |d: Duration| mb / d.as_secs_f64();
    println!("{mb:.1} MB, {tokens} tokens, best of {runs}:");
    println!("  lex    {:7.1} ms  {:5.0} MB/s", ms(lex), rate(lex));
    println!("  parse  {:7.1} ms  {:5.0} MB/s", ms(parse), rate(parse));
    println!("  check  {:7.1} ms  {:5.0} MB/s", ms(check), rate(check));
    println!("  free   {:7.1} ms", ms(free));
    let all = lex + parse + check;
    println!(
        "  total  {:7.1} ms  {:5.0} MB/s (without freeing)",
        ms(all),
        rate(all)
    );
}

fn lex_file(path: &str) {
    let src = read_source(path);
    let out = tokenize(&src);
    let index = LineIndex::new(&src);
    for token in &out.tokens {
        if token.kind == TokenKind::Newline {
            continue;
        }
        let (line, col) = index.line_col(&src, token.span.start);
        println!("{line}:{col}\t{:?}\t{:?}", token.kind, token.text(&src));
    }
    for error in &out.errors {
        let (line, col) = index.line_col(&src, error.span.start);
        eprintln!(
            "{path}:{line}:{col}: error[{}]: {}",
            error.kind.code(),
            error.kind.message()
        );
    }
    if !out.errors.is_empty() {
        std::process::exit(1);
    }
}

/// Times lexing alone (no printing), so compile speed is measured from the first compiler.
fn lex_bench(path: &str) {
    let src = std::fs::read_to_string(path).unwrap_or_else(|err| {
        eprintln!("cannot read `{path}`: {err}");
        std::process::exit(2);
    });
    let runs = 10;
    let mut best = std::time::Duration::MAX;
    let mut tokens = 0;
    for _ in 0..runs {
        let start = std::time::Instant::now();
        let out = tokenize(&src);
        best = best.min(start.elapsed());
        tokens = out.tokens.len();
        std::hint::black_box(&out);
    }
    let mb = src.len() as f64 / 1e6;
    println!(
        "{mb:.1} MB, {tokens} tokens, best of {runs}: {:.1} ms ({:.0} MB/s, {:.0} M tokens/s)",
        best.as_secs_f64() * 1e3,
        mb / best.as_secs_f64(),
        tokens as f64 / best.as_secs_f64() / 1e6
    );
}
