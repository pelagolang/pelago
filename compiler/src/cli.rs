//! The compile commands shared by the `pelago` driver and the `pelagoc` compiler binary.

use crate::package::Diagnostic;

/// The options of `ir`, `run` and `build`: a plain word is a switch, a word ending in `=` takes a value.
const CHECKED_FLAGS: [(&str, &[&str]); 3] = [
    (
        "ir",
        &[
            "--opt",
            "--no-opt",
            "--timings",
            "--allow-embed-outside",
            "--heap=",
            "--target=",
            "--arch=",
        ],
    ),
    (
        "build",
        &[
            "--opt",
            "--no-opt",
            "--timings",
            "--allow-embed-outside",
            "--leak-check",
            "--symbols",
            "--heap=",
            "--target=",
            "--arch=",
            "--cpu=",
            "--lib",
            "--lib=",
            "--lib-path=",
            "--concurrent",
            "--cache",
            "--profile-use=",
            "--jit",
        ],
    ),
    (
        "run",
        &[
            "--opt",
            "--no-opt",
            "--timings",
            "--allow-embed-outside",
            "--leak-check",
            "--symbols",
            "--heap=",
            "--target=",
            "--arch=",
            "--cpu=",
            "--lib-path=",
            "--interp",
            "--stats",
            "--native",
            "--spawn",
            "--cache",
            "--profile-out=",
            "--profile-use=",
            "--sandbox",
            "--sandbox-child",
            "--fuel=",
            "--tier=",
            "--outcome",
            "--timeout-ms=",
            "--cpu-secs=",
            "--memory-mb=",
            "--max-output=",
        ],
    ),
];

/// The first thing wrong with the options of `cmd` (`ir`, `run` or `build`): a name it does not have, or a value it
/// cannot use. A silently ignored typo such as `--no-opts` would build something else than was asked for.
pub fn check_flags(cmd: &str, flags: &[&str]) -> Result<(), String> {
    let Some((_, known)) = CHECKED_FLAGS.iter().find(|c| c.0 == cmd) else {
        return Ok(());
    };
    for flag in flags {
        let (name, value) = match flag.split_once('=') {
            Some((n, v)) => (format!("{n}="), Some(v)),
            None => (flag.to_string(), None),
        };
        if !known.contains(&name.as_str()) {
            let mut msg = format!("unknown option `{flag}`");
            if known.contains(&format!("{name}=").as_str()) {
                msg = format!("option `{name}` needs a value: `{name}=...`");
            } else if let Some(s) = crate::check::closest(&name, known.iter().copied()) {
                msg.push_str(&format!("; did you mean `{s}`?"));
            } else if CHECKED_FLAGS.iter().any(|c| c.1.contains(&name.as_str())) {
                msg = format!("option `{flag}` does not apply to `{cmd}`");
            }
            return Err(msg);
        }
        let Some(value) = value else {
            continue;
        };
        let expected: &[&str] = match name.as_str() {
            "--target=" => &["linux", "windows", "macos"],
            "--arch=" => &["x86_64", "x86-64", "aarch64", "arm64"],
            "--cpu=" => &["baseline", "x86-64-v2", "x86-64-v3", "armv8.2", "native"],
            "--tier=" => &["1", "auto"],
            "--heap=" => &["pelago", "asm"],
            "--lib=" => &["static", "shared"],
            // Checked where it is used: it has to be a directory.
            "--lib-path=" | "--profile-out=" | "--profile-use=" => continue,
            _ => {
                if value.parse::<u64>().is_err() {
                    return Err(format!("`{name}` takes a whole number, not `{value}`"));
                }
                continue;
            }
        };
        if !expected.contains(&value) {
            return Err(format!(
                "unknown value `{value}` for `{name}` (use {})",
                expected.join(", ")
            ));
        }
    }
    Ok(())
}

/// Whether `--deny-deprecated` turns what is left into a failure.
fn denied(diags: &[Diagnostic]) -> bool {
    diags
        .iter()
        .any(|d| d.code == Some(crate::codes::Code::Deprecated))
}

pub fn check_path(path: &str, embed_outside: bool, deny_deprecated: bool) {
    let mut program = crate::serve::program_with_core();
    program.embed_outside = embed_outside;
    if let Err(e) = program.add_package_from_path(std::path::Path::new(path)) {
        eprintln!("{e}");
        std::process::exit(2);
    }
    let resolved = crate::resolve::resolve(&program);
    let typed = crate::typecheck::check(&program, &resolved);
    let mut diags = typed.diagnostics.clone();
    diags.extend(crate::values::check(&program, &resolved, &typed));
    if !diags.iter().any(Diagnostic::is_error) {
        diags.extend(crate::promises::check(&program, &resolved, &typed));
    }
    diags.sort_by_key(|d| (d.module(), d.span().start));
    diags.dedup();
    crate::diag::emit(&program, &diags);
    let warnings = diags.iter().filter(|d| !d.is_error()).count();
    let refused = deny_deprecated && denied(&diags);
    let diags: Vec<_> = diags.into_iter().filter(|d| d.is_error()).collect();
    let modules = program.modules.len();
    println!(
        "{} module{}, {} definitions, {} error{}",
        modules,
        if modules == 1 { "" } else { "s" },
        resolved.defs.len(),
        diags.len(),
        if diags.len() == 1 { "" } else { "s" }
    );
    if warnings > 0 {
        println!("{warnings} warning{}", if warnings == 1 { "" } else { "s" });
    }
    if !diags.is_empty() || refused {
        std::process::exit(1);
    }
}

/// `pelago fix`: rewrites uses of deprecated names where that is safe. With `diff`, only shows the changes.
pub fn fix_path(path: &str, diff: bool) {
    use crate::package::Edit;
    use std::collections::{BTreeMap, BTreeSet};
    let mut changed = BTreeSet::new();
    // A rewrite can sit inside another (`old(old(x))`), so look again until nothing is left to do.
    for _ in 0..8 {
        let mut program = crate::serve::program_with_core();
        if let Err(e) = program.add_package_from_path(std::path::Path::new(path)) {
            eprintln!("{e}");
            std::process::exit(2);
        }
        let resolved = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &resolved);
        let mut edits: BTreeMap<u32, Vec<&Edit>> = BTreeMap::new();
        if typed.diagnostics.iter().any(Diagnostic::is_error) {
            crate::diag::emit(&program, &typed.diagnostics);
            eprintln!("`pelago fix` needs a program without errors");
            std::process::exit(1);
        }
        for fix in typed
            .diagnostics
            .iter()
            .filter(|d| d.code == Some(crate::codes::Code::Deprecated))
            .filter_map(|d| d.fix.as_ref())
        {
            for e in &fix.edits {
                edits.entry(e.module.0).or_default().push(e);
            }
        }
        let mut wrote = false;
        for (module, mut list) in edits {
            let m = &program.modules[module as usize];
            let Some(file) = &m.disk else {
                continue;
            };
            let Ok(old) = std::fs::read_to_string(file) else {
                continue;
            };
            list.sort_by_key(|e| (e.span.start, e.span.end, e.text.clone()));
            list.dedup();
            let mut new = String::new();
            let mut at = 0;
            for e in list {
                let (from, to) = (e.span.start as usize, e.span.end as usize);
                if from < at || to > old.len() {
                    continue;
                }
                new.push_str(&old[at..from]);
                new.push_str(&e.text);
                at = to;
            }
            new.push_str(&old[at..]);
            if new == old {
                continue;
            }
            if diff {
                println!("--- {}", file.display());
                for (n, (a, b)) in old.lines().zip(new.lines()).enumerate() {
                    if a != b {
                        println!("@@ line {}\n-{a}\n+{b}", n + 1);
                    }
                }
            } else if let Err(e) = std::fs::write(file, &new) {
                eprintln!("cannot write `{}`: {e}", file.display());
                std::process::exit(2);
            }
            changed.insert(file.clone());
            wrote = true;
        }
        if diff || !wrote {
            break;
        }
    }
    let n = changed.len();
    let verb = if diff { "would change" } else { "changed" };
    println!("{n} file{} {verb}", if n == 1 { "" } else { "s" });
}

/// `check` of several projects in one program: what they share is parsed and checked once. After the
/// diagnostics comes one `checked <path>: ok` or `checked <path>: failed` line per path, in order; a path
/// fails on an error in its own code or in anything it imports.
pub fn check_paths(paths: &[String], embed_outside: bool, deny_deprecated: bool) {
    use std::collections::{BTreeMap, BTreeSet};
    let mut program = crate::serve::program_with_core();
    program.embed_outside = embed_outside;
    let mut shared = BTreeMap::new();
    let mut roots = Vec::new();
    // Every project is added before any dependency, so one that another depends on is loaded once.
    for path in paths {
        let dir = std::path::Path::new(path);
        let added = std::fs::canonicalize(dir)
            .map_err(|e| format!("{path}: {e}"))
            .and_then(|abs| match shared.get(&abs) {
                Some(id) => Ok(*id),
                None => {
                    let id = program.add_package_alone(dir)?;
                    program.packages[id.0 as usize].project = true;
                    shared.insert(abs, id);
                    Ok(id)
                }
            });
        roots.push(added.map_err(|e| eprintln!("{e}")).ok());
    }
    for (path, root) in paths.iter().zip(&mut roots) {
        if let Some(id) = *root {
            let dir = std::path::Path::new(path);
            if let Err(e) = program.add_dependencies_shared(dir, id, &mut shared) {
                eprintln!("{e}");
                *root = None;
            }
        }
    }
    let resolved = crate::resolve::resolve(&program);
    let typed = crate::typecheck::check(&program, &resolved);
    let mut diags = typed.diagnostics.clone();
    diags.extend(crate::values::check(&program, &resolved, &typed));
    if !diags.iter().any(Diagnostic::is_error) {
        diags.extend(crate::promises::check(&program, &resolved, &typed));
    }
    diags.sort_by_key(|d| (d.module(), d.span().start));
    diags.dedup();
    let mut broken = BTreeSet::new();
    crate::diag::emit(&program, &diags);
    for d in diags.iter().filter(|d| d.is_error()) {
        broken.insert(program.module(d.module()).package.0);
    }
    let mut failed = deny_deprecated && denied(&diags);
    for (path, root) in paths.iter().zip(&roots) {
        let ok = root.is_some_and(|id| {
            let (mut seen, mut todo) = (BTreeSet::new(), vec![id]);
            while let Some(p) = todo.pop() {
                if seen.insert(p.0) {
                    let p = program.package(p);
                    todo.extend(p.imports.values().chain(p.majors.values()).copied());
                }
            }
            seen.is_disjoint(&broken)
        });
        failed |= !ok;
        println!("checked {path}: {}", if ok { "ok" } else { "failed" });
    }
    if failed {
        std::process::exit(1);
    }
}

/// Checks the program, lowers it to the IR, verifies it and prints it.
pub fn ir_or_run(
    path: &str,
    cmd: &str,
    flags: &[&str],
    out_name: Option<String>,
    prog_args: Vec<String>,
) {
    // `run --sandbox` checks and runs the program in a child process, so that the time and output limits can
    // be enforced by killing it.
    if cmd == "run" && flags.contains(&"--sandbox") {
        sandbox_parent(path, flags, &prog_args);
    }
    let sandboxed = flags.contains(&"--sandbox-child");
    let sandbox_memory = flag_number(flags, "--memory-mb=")
        .unwrap_or(1024)
        .saturating_mul(1 << 20)
        .try_into()
        .unwrap_or(usize::MAX);
    if sandboxed {
        // `meta` code runs while compiling, so it is held to the same rules.
        crate::ir::restrict_compile_time(sandbox_memory);
        // The operating system holds the child to the same, should the interpreter fail to.
        confine(crate::native::confine::Stage::Compile);
    }
    let run = cmd == "run";
    let build = cmd == "build";
    if run {
        add_to_windows_path(&lib_path(flags));
    }
    // `run` is native where the backend can run the result here; `--interp` (and `--stats`, whose
    // step count only the interpreter has) ask for the interpreter.
    let profile_out = flags.iter().find_map(|f| f.strip_prefix("--profile-out="));
    // A profile is measured in the interpreter.
    let interp = sandboxed
        || profile_out.is_some()
        || flags.contains(&"--interp")
        || flags.contains(&"--stats");
    let can_native = native_host().is_some();
    // An outcome is that of a built program, so `--outcome` asks for native code on every host.
    let outcome = flags.contains(&"--outcome");
    // On macOS a plain `run` is interpreted; asking for a tier asks for the tiered runtime.
    let tier_flag = flags.contains(&"--tier=1") || flags.contains(&"--tier=auto");
    let mac_tier = cfg!(all(target_os = "macos", target_arch = "aarch64")) && tier_flag;
    let native = build
        || (!sandboxed && flags.contains(&"--native"))
        || (run && !interp && (can_native || outcome || mac_tier));
    let mut timer = PhaseTimer::new(flags.contains(&"--timings"));
    let mut program = crate::serve::program_with_core();
    set_build_target(&mut program, flags);
    if interp {
        // The interpreter has no CPU levels.
        program.target.cpu_level = 1;
    }
    program.embed_outside = flags.contains(&"--allow-embed-outside");
    timer.lap("load core (read, lex, parse)");
    if let Err(e) = program.add_package_from_path(std::path::Path::new(path)) {
        eprintln!("{e}");
        std::process::exit(2);
    }
    timer.lap("load program (read, lex, parse)");
    // `run --cache`: an unchanged program is run from the executable made for it before.
    let wants_cache =
        flags.contains(&"--cache") || std::env::var_os("PELAGO_CACHE").is_some_and(|v| v == "1");
    let cacheable = run
        && native
        && !flags.iter().any(|f| f.starts_with("--tier="))
        && !flags.contains(&"--stats")
        && std::env::var_os("PELAGO_MIR_DUMP").is_none();
    let cached = (wants_cache && cacheable)
        .then(|| crate::runcache::Entry::new(&program, flags))
        .flatten();
    if let Some(entry) = cached.as_ref().filter(|e| e.exists()) {
        timer.lap("cache hit");
        timer.report();
        eprint!("{}", entry.warnings());
        run_built(entry.path(), flags, &prog_args, false);
    }
    let resolved = crate::resolve::resolve(&program);
    timer.lap("resolve names");
    let mut typed = crate::typecheck::check(&program, &resolved);
    timer.lap("type check");
    let mut diags = typed.diagnostics.clone();
    diags.extend(crate::values::check(&program, &resolved, &typed));
    timer.lap("value checks");
    // Deprecated names are reported by every command that compiles, not by `check` alone.
    let shown = |d: &&Diagnostic| d.is_error() || crate::runcache::replayed(d);
    crate::diag::emit(&program, diags.iter().filter(shown));
    let mut failed = diags.iter().any(|d| d.is_error());
    if failed {
        std::process::exit(1);
    }
    let language_heap = language_heap(&program.target.os, native, flags);
    let concurrent = flags.contains(&"--concurrent");
    if concurrent {
        let refused = match () {
            _ if library_flag(flags).is_none() => Some("`--concurrent` needs `--lib`"),
            _ if flags.contains(&"--leak-check") => {
                Some("`--concurrent` cannot be used with `--leak-check`")
            }
            _ if flags.contains(&"--heap=asm") => {
                Some("`--concurrent` cannot be used with `--heap=asm`")
            }
            _ => None,
        };
        if let Some(message) = refused {
            eprintln!("{message}");
            std::process::exit(2);
        }
    }
    // Whatever ends as a file on disk copies large embedded files straight into it. What compiles into this process
    // (a tier, `--outcome`) reads them instead.
    typed.stream_embeds = native
        && !["--outcome", "--tier=1", "--tier=auto"]
            .iter()
            .any(|f| flags.contains(f));
    let lowered = crate::lower::lower_with(&program, &resolved, &typed, language_heap, concurrent);
    timer.lap("lower to IR");
    crate::diag::emit(&program, &lowered.diagnostics);
    failed |= lowered.diagnostics.iter().any(|d| d.is_error());
    for e in crate::ir::verify_module(&lowered.module) {
        eprintln!("ir error: {e}");
        failed = true;
    }
    timer.lap("verify IR");
    let mut module = lowered.module;
    let before = crate::ir::opt::stats_of(&module);
    // Native builds optimise unless `--no-opt`; the interpreter and `ir` only with `--opt`.
    let optimise = if native {
        !flags.contains(&"--no-opt")
            && !flags.contains(&"--tier=1")
            && !flags.contains(&"--tier=auto")
    } else {
        flags.contains(&"--opt")
    };
    // The effect promises are judged on the module as lowered, so that every build says the same.
    let allocating = crate::promises::effects(&program, &lowered.files, &module);
    failed |= !allocating.is_empty();
    crate::diag::emit(&program, &allocating);
    timer.lap("effects check");
    if language_heap && !optimise {
        crate::ir::opt::expand_heap(&mut module);
    }
    if let Some(file) = flags.iter().find_map(|f| f.strip_prefix("--profile-use=")) {
        let hot = std::fs::read_to_string(file)
            .map_err(|e| e.to_string())
            .and_then(|text| crate::profile::hot(&text));
        match hot {
            Ok(hot) => crate::ir::opt::set_profile(hot),
            Err(e) => {
                eprintln!("`--profile-use={file}`: {e}");
                std::process::exit(2);
            }
        }
    }
    if optimise {
        if timer.on {
            crate::ir::opt::time_passes();
        }
        // The module cache: functions that go into the passes as before come out as before.
        if wants_cache {
            if let Some((dir, stamp)) = crate::runcache::module_cache() {
                let root = std::path::absolute(path).unwrap_or_else(|_| path.into());
                let program = format!("{} {}", root.display(), program.target.arch);
                crate::mircache::begin(dir, stamp, &program);
            }
        }
        crate::ir::opt::optimize(&mut module, crate::ir::opt::Options::default());
        let (hits, misses) = crate::mircache::finish();
        if timer.on && hits + misses > 0 {
            eprintln!("module cache: {hits} functions reused, {misses} optimised");
        }
        if language_heap {
            crate::ir::opt::expand_heap(&mut module);
        }
        // `@inline_always`, `@leaf` and `@checkfree` are promises checked on the optimised code.
        let mut broken = crate::promises::calls_left(&program, &lowered.files, &module);
        crate::promises::prune(&mut module);
        broken.extend(crate::promises::checks_left(
            &program,
            &lowered.files,
            &module,
        ));
        failed |= !broken.is_empty();
        crate::diag::emit(&program, &broken);
        timer.lap("optimise IR");
        if timer.on {
            for (name, d, runs) in crate::ir::opt::pass_times().iter().take(8) {
                eprintln!(
                    "{:>9.3} ms    pass {name} ({runs} runs)",
                    d.as_secs_f64() * 1e3
                );
            }
        }
    }
    if flags.contains(&"--stats") {
        let after = crate::ir::opt::stats_of(&module);
        eprintln!("before: {before:?}");
        eprintln!("after:  {after:?}");
    }
    if native {
        if failed {
            std::process::exit(1);
        }
        // A hit prints only what was stored: the warnings about deprecated names. A program with other
        // warnings or notes is not cached.
        let quiet = diags.iter().all(crate::runcache::replayed) && lowered.diagnostics.is_empty();
        let cached = cached.map(|e| {
            e.with_warnings(crate::diag::stored(
                &program,
                diags.iter().filter(|d| crate::runcache::replayed(d)),
            ))
        });
        native_build(
            &module,
            path,
            build,
            flags,
            out_name,
            cached.filter(|_| quiet),
            &mut timer,
            &prog_args,
        );
        timer.report();
        return;
    }
    if run {
        if failed {
            std::process::exit(1);
        }
        let env = crate::ir::OsEnv {
            record_path: false,
            argv: std::iter::once(path.to_string())
                .chain(prog_args.iter().cloned())
                .collect(),
            env: if sandboxed {
                Vec::new()
            } else {
                std::env::vars().map(|(k, v)| format!("{k}={v}")).collect()
            },
            stdin: Vec::new(),
            live_stdin: !sandboxed,
            read_only_files: false,
            count_calls: profile_out.is_some(),
            sandbox: sandboxed.then(|| crate::ir::Sandbox {
                fuel: flag_number(flags, "--fuel="),
                memory: sandbox_memory,
                live_output: true,
            }),
        };
        if sandboxed {
            confine(crate::native::confine::Stage::Run);
            if let Ok(file) = std::env::var("PELAGO_SANDBOX_PROBE") {
                println!("{}", crate::native::confine::probe(&file));
                std::process::exit(0);
            }
        }
        let out = crate::ir::run_os(&module, "main", &[], env);
        if let Some(file) = profile_out {
            if let Err(e) = std::fs::write(file, crate::profile::write(out.calls.clone())) {
                eprintln!("cannot write the profile {file}: {e}");
                std::process::exit(2);
            }
        }
        // A sandboxed run has written its output already.
        if !sandboxed {
            print!("{}", out.output);
        }
        eprint!("{}", out.err);
        if flags.contains(&"--stats") {
            eprintln!("steps: {}", out.steps);
        }
        if let Err(e) = out.result {
            match &out.stop_at {
                Some((file, line)) => eprintln!("{file}:{line}: stopped: {e}"),
                None => eprintln!("stopped: {e}"),
            }
            std::process::exit(1);
        }
        if out.leaked > 0 {
            eprintln!("leaked {} allocation(s)", out.leaked);
        }
        if out.status != 0 {
            std::process::exit(out.status);
        }
        return;
    }
    print!("{}", crate::ir::print_module(&module));
    if failed {
        std::process::exit(1);
    }
}

/// The file name a library is built under: that of `-o`, else `lib<source>.so`, `<source>.dll` or `lib<source>.dylib`.
fn library_name(out: Option<&str>, path: &str, os: crate::native::Os, fixed: bool) -> String {
    let name = |p: &str| {
        std::path::Path::new(p)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
    };
    out.and_then(name).unwrap_or_else(|| {
        let stem = std::path::Path::new(path)
            .file_stem()
            .map_or("a".to_string(), |s| s.to_string_lossy().into_owned());
        match os {
            crate::native::Os::Windows if fixed => format!("{stem}.lib"),
            _ if fixed => format!("lib{stem}.a"),
            crate::native::Os::Windows => format!("{stem}.dll"),
            crate::native::Os::MacOs => format!("lib{stem}.dylib"),
            _ => format!("lib{stem}.so"),
        }
    })
}

/// Whether a library is asked for, and if so whether a static one (`--lib=static`).
fn library_flag(flags: &[&str]) -> Option<bool> {
    flags.iter().rev().find_map(|f| match *f {
        "--lib" | "--lib=shared" => Some(false),
        "--lib=static" => Some(true),
        _ => None,
    })
}

/// The C header of a library's exported functions.
fn c_header(exports: &[crate::ir::Export], types: &[String], name: &str) -> String {
    let guard: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    let decls: Vec<&str> = exports.iter().map(|e| e.declaration.as_str()).collect();
    format!(
        "/* Generated by `pelago build --lib`. */\n#ifndef PELAGO_{guard}_H\n#define PELAGO_{guard}_H\n\n\
         #include <stdbool.h>\n#include <stdint.h>\n\n#ifdef __cplusplus\nextern \"C\" {{\n#endif\n\n\
         {}\n\n#ifdef __cplusplus\n}}\n#endif\n\n#endif\n",
        types
            .iter()
            .map(String::as_str)
            .chain(decls)
            .collect::<Vec<_>>()
            .join("\n")
    )
}

/// Applies the system's filter to a sandboxed child, and says when there is none to apply.
fn confine(stage: crate::native::confine::Stage) {
    if !crate::native::confine::apply(stage) {
        eprintln!("note: this system gives the sandbox no filter of its own");
    }
}

/// The directories of `--lib-path=<dir>`, made absolute. A directory that is not there stops the command.
fn lib_path(flags: &[&str]) -> Vec<String> {
    flags
        .iter()
        .filter_map(|f| f.strip_prefix("--lib-path="))
        .map(|dir| {
            let full = std::path::absolute(dir)
                .ok()
                .filter(|p| p.is_dir())
                .and_then(|p| p.into_os_string().into_string().ok());
            match full {
                // `:` separates the entries of a search path on Linux.
                Some(d) if cfg!(windows) || !d.contains(':') => d,
                _ => {
                    eprintln!("`--lib-path={dir}`: not a directory that can be searched");
                    std::process::exit(2);
                }
            }
        })
        .collect()
}

/// Windows has no search path in the program: a program that `run` starts finds its libraries through `PATH`,
/// which it takes over from this process.
fn add_to_windows_path(dirs: &[String]) {
    if !cfg!(windows) || dirs.is_empty() {
        return;
    }
    let old = std::env::var_os("PATH").unwrap_or_default();
    let all = dirs
        .iter()
        .map(std::path::PathBuf::from)
        .chain(std::env::split_paths(&old));
    if let Ok(path) = std::env::join_paths(all) {
        std::env::set_var("PATH", path);
    }
}

/// Which heap a program gets: the one written in Pelago (`core/heap.pel`) or the one written in assembly.
/// `--heap=pelago` and `--heap=asm` choose. Without either, native programs for Windows and macOS get the Pelago heap
/// and Linux ones the assembly heap (there `--heap=pelago` is experimental); so do the leak check and the tiered engine, which only the assembly heap serves.
pub(crate) fn language_heap(target_os: &str, native: bool, flags: &[&str]) -> bool {
    // The assembly heap keeps a cache for each thread the program starts, and a library's callers are not those.
    if flags.contains(&"--concurrent") {
        return true;
    }
    if let Some(name) = flags.iter().rev().find_map(|f| f.strip_prefix("--heap=")) {
        // `check_flags` has already refused any other name.
        return name == "pelago";
    }
    native
        && target_os != "linux"
        && !flags.contains(&"--leak-check")
        && !flags.iter().any(|f| f.starts_with("--tier"))
}

/// What `target` means in a `meta if`: the system the program is built for (`--target=`, `--arch=`), the host's
/// when the flags say nothing.
fn set_build_target(program: &mut crate::package::Program, flags: &[&str]) {
    if let Some(os) = flags.iter().find_map(|f| f.strip_prefix("--target=")) {
        if matches!(os, "linux" | "windows" | "macos") {
            program.target.os = os.to_string();
        }
    }
    if let Some(arch) = flags.iter().find_map(|f| f.strip_prefix("--arch=")) {
        match arch {
            "x86_64" | "x86-64" => program.target.arch = "x86_64".to_string(),
            "aarch64" | "arm64" => program.target.arch = "aarch64".to_string(),
            _ => {}
        }
    }
    if let Some(cpu) = flags.iter().find_map(|f| f.strip_prefix("--cpu=")) {
        let level = match cpu {
            "x86-64-v2" => 2,
            "x86-64-v3" => 3,
            "armv8.2" => 2,
            "native" => native_cpu_level(),
            _ => 1,
        };
        let refuse = |why: &str| -> ! {
            eprintln!("cannot use `--cpu={cpu}`: {why}");
            std::process::exit(2);
        };
        if cpu.starts_with("x86-64-v") && program.target.arch != "x86_64" {
            refuse("it is an x86-64 level, and the target is ARM64");
        }
        if cpu == "armv8.2" && program.target.arch != "aarch64" {
            refuse("it is an ARM64 level, and the target is x86-64");
        }
        if level > 1
            && flags
                .iter()
                .any(|f| f.starts_with("--lib") && !f.starts_with("--lib-path"))
        {
            refuse("a library has no start at which to check the processor");
        }
        program.target.cpu_level = level;
    }
}

/// The level of the machine the compiler runs on.
fn native_cpu_level() -> i64 {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::is_x86_feature_detected as has;
        let v2 = has!("sse3")
            && has!("ssse3")
            && has!("sse4.1")
            && has!("sse4.2")
            && has!("popcnt")
            && has!("cmpxchg16b");
        let v3 = v2 && has!("avx") && has!("avx2") && has!("fma") && has!("f16c") && has!("movbe");
        return match (v2, v3) {
            (_, true) => 3,
            (true, _) => 2,
            _ => 1,
        };
    }
    #[allow(unreachable_code)]
    1
}

/// Tells the user that a run that asked for a tier is built ahead of time instead, and why.
fn jit_handed_back(why: &str) {
    eprintln!("note: the JIT cannot run this program ({why}); building it ahead of time instead");
}

/// `build --jit`: the runner with the program's IR behind it ([`crate::embed`]).
fn build_jit(
    module: &crate::ir::Module,
    path: &str,
    flags: &[&str],
    target: (crate::native::Os, crate::native::Arch),
    out_name: Option<String>,
) {
    let fail = |why: String| -> ! {
        eprintln!("cannot build with `--jit`: {why}");
        std::process::exit(1);
    };
    if !crate::embed::SUPPORTED {
        fail("there is no JIT runner for this system yet".to_string());
    }
    if (Some(target.0), Some(target.1)) != (crate::native::Os::host(), crate::native::Arch::host())
    {
        fail("it builds for this machine only for now".to_string());
    }
    if let Some(flag) = ["--lib", "--leak-check", "--cache", "--profile-use"]
        .iter()
        .find(|no| {
            flags
                .iter()
                .any(|f| f == *no || f.starts_with(&format!("{no}=")))
        })
    {
        fail(format!("it does not go with `{flag}`"));
    }
    let program = crate::ir::image::write(module).unwrap_or_else(|e| fail(e));
    if let Err(e) = crate::embed::check(module) {
        fail(e);
    }
    let out = out_name.unwrap_or_else(|| {
        let stem = std::path::Path::new(path)
            .file_stem()
            .map_or_else(|| "a.out".into(), |s| s.to_string_lossy().into_owned());
        if cfg!(windows) {
            format!("{stem}.exe")
        } else {
            stem
        }
    });
    let size = crate::embed::write_executable(&program, module, std::path::Path::new(&out))
        .unwrap_or_else(|e| fail(e));
    println!("wrote {out} ({size} bytes)");
}

/// The host's system and processor, when `pelago run` builds native code for them by default.
pub(crate) fn native_host() -> Option<(crate::native::Os, crate::native::Arch)> {
    let os = match crate::native::Os::host() {
        Some(os @ (crate::native::Os::Linux | crate::native::Os::Windows)) => os,
        _ => return None,
    };
    Some((os, crate::native::Arch::host()?))
}

/// The executable of a test run, for this machine: optimised unless `optimise` is off, with the
/// `@link` files found beside `path`. `language_heap` is what `module` was lowered with.
pub(crate) fn test_image(
    module: &mut crate::ir::Module,
    path: &str,
    optimise: bool,
    language_heap: bool,
) -> Result<Vec<u8>, String> {
    let os = crate::native::Os::host().ok_or("no native code for this system")?;
    let arch = crate::native::Arch::host().ok_or("no native code for this processor")?;
    if optimise {
        crate::ir::opt::optimize(module, crate::ir::opt::Options::default());
    }
    if language_heap {
        crate::ir::opt::expand_heap(module);
    }
    if optimise {
        let exported: Vec<String> = module.exports.iter().map(|e| e.func.clone()).collect();
        let mut roots: Vec<&str> = exported.iter().map(String::as_str).collect();
        roots.push("main");
        crate::ir::opt::prune(module, &roots);
    }
    let base = std::path::Path::new(path);
    let base = if base.is_dir() {
        base
    } else {
        base.parent().unwrap_or(base)
    };
    crate::link::locate(module, os, &[], base).map_err(|e| e.to_string())?;
    let opts = crate::native::gen::Options {
        leak_check: false,
        target: os,
        symbols: false,
        base: None,
        lib_path: Vec::new(),
        beside: false,
        lib: None,
        static_lib: false,
    };
    let compile = match arch {
        crate::native::Arch::X86_64 => crate::native::gen::compile,
        crate::native::Arch::Aarch64 => crate::native::gen_a64::compile,
    };
    compile(module, "main", &opts).map_err(|e| e.to_string())
}

/// Writes the executable, putting the embedded files that code generation left out where they belong.
pub(crate) fn write_image(
    target: &std::path::Path,
    image: &[u8],
    module: &crate::ir::Module,
) -> Result<(), String> {
    use std::io::Write;
    let hole = module.hole.load(std::sync::atomic::Ordering::Relaxed);
    if hole == 0 {
        return std::fs::write(target, image).map_err(|e| e.to_string());
    }
    let left_out = crate::native::used_files_on_disk(module);
    // Writing over a file the program embeds would empty it before it was copied.
    if module.on_disk.values().any(|f| f.reads(target)) {
        return Err("the program embeds this file".to_string());
    }
    let written = (|| {
        let io = |e: std::io::Error| e.to_string();
        // A new file, not the old one emptied: ext4 writes an emptied and refilled file to the disk before
        // closing it, which would cost more than the whole build.
        if std::fs::symlink_metadata(target).is_ok_and(|m| m.is_file()) {
            std::fs::remove_file(target).map_err(io)?;
        }
        let mut out = std::fs::File::create(target).map_err(io)?;
        out.write_all(&image[..hole]).map_err(io)?;
        for (i, len) in left_out {
            module.on_disk[&i].write_to(&mut out)?;
            out.write_all(&[0; 16][..(len.next_multiple_of(16) - len) as usize])
                .map_err(io)?;
        }
        out.write_all(&image[hole..]).map_err(io)?;
        // A Mach-O file carries a signature over all of itself, which could not be made without the files.
        if image.starts_with(&0xFEED_FACF_u32.to_le_bytes()) {
            drop(out);
            crate::native::macho::sign_file(target).map_err(io)?;
        }
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(target);
    }
    written
}

/// Builds a native executable (`build`) or builds it into a temporary file and runs it (`run --native`).
#[allow(clippy::too_many_arguments)]
fn native_build(
    module: &crate::ir::Module,
    path: &str,
    build: bool,
    flags: &[&str],
    out_name: Option<String>,
    cached: Option<crate::runcache::Entry>,
    timer: &mut PhaseTimer,
    prog_args: &[String],
) {
    let os = match flags.iter().find_map(|f| f.strip_prefix("--target=")) {
        Some("windows") => crate::native::Os::Windows,
        Some("linux") => crate::native::Os::Linux,
        Some("macos") => crate::native::Os::MacOs,
        Some(other) => {
            eprintln!(
                "unknown target `{other}` (use --target=linux, --target=windows or --target=macos)"
            );
            std::process::exit(2);
        }
        None => crate::native::Os::host().unwrap_or(crate::native::Os::Linux),
    };
    let arch = match flags.iter().find_map(|f| f.strip_prefix("--arch=")) {
        Some("x86_64") | Some("x86-64") => crate::native::Arch::X86_64,
        Some("aarch64") | Some("arm64") => crate::native::Arch::Aarch64,
        Some(other) => {
            eprintln!("unknown architecture `{other}` (use --arch=x86_64 or --arch=aarch64)");
            std::process::exit(2);
        }
        None => crate::native::Arch::host().unwrap_or(crate::native::Arch::X86_64),
    };
    if !build
        && (Some(os) != crate::native::Os::host() || Some(arch) != crate::native::Arch::host())
    {
        eprintln!("this program was built for another system; use `pelago build` and run it there");
        std::process::exit(2);
    }
    if build && flags.contains(&"--jit") {
        build_jit(module, path, flags, (os, arch), out_name);
        timer.lap("write executable");
        timer.report();
        return;
    }
    // `@link` names that are object files or static libraries are found now and linked in.
    let base = std::path::Path::new(path);
    let base = if base.is_dir() {
        base
    } else {
        base.parent().unwrap_or(base)
    };
    // Only a program that names libraries is changed, and a copy of the module holds all its static data.
    let mut with_static = std::borrow::Cow::Borrowed(module);
    let linking = module.foreign.iter().any(|f| f.lib.is_some())
        && crate::link::locate(with_static.to_mut(), os, &lib_path(flags), base).unwrap_or_else(
            |e| {
                eprintln!("{e}");
                std::process::exit(1);
            },
        );
    let module: &crate::ir::Module = &with_static;
    // The cache key does not cover the linked files, so such a build is not kept.
    let cached = cached.filter(|_| !linking);
    let mut opts = crate::native::gen::Options {
        leak_check: flags.contains(&"--leak-check"),
        target: os,
        symbols: flags.contains(&"--symbols"),
        base: None,
        lib_path: lib_path(flags),
        // A program run from a temporary file has nothing of its own beside it (and the temporary
        // directory is shared).
        beside: build,
        lib: library_flag(flags).map(|fixed| library_name(out_name.as_deref(), path, os, fixed)),
        static_lib: library_flag(flags) == Some(true),
    };
    let compile = match arch {
        crate::native::Arch::X86_64 => crate::native::gen::compile,
        crate::native::Arch::Aarch64 => crate::native::gen_a64::compile,
    };
    // `run` on Linux loads the program into this process: ask the kernel for a place first and build
    // the image for it, so nothing the compiler has mapped can be in the way.
    let tier_flag = flags.contains(&"--tier=1") || flags.contains(&"--tier=auto");
    // macOS has no in-process loader for a built image, only the tiered runtime (an outcome is a child
    // process there).
    let mac_engine = cfg!(all(target_os = "macos", target_arch = "aarch64"))
        && tier_flag
        && !flags.contains(&"--outcome");
    // A tier was asked for and the engine cannot take this program: say so before building it.
    if tier_flag && !build {
        if crate::native::uses_foreign(module) {
            jit_handed_back("it calls foreign functions");
        } else if crate::native::uses_process(module) {
            jit_handed_back("it uses files, the arguments or other parts of the process");
        }
    }
    let in_process = (cfg!(target_os = "linux") || (cfg!(windows) && tier_flag) || mac_engine)
        && !build
        && out_name.is_none()
        && cached.is_none()
        && !flags.contains(&"--spawn")
        // An image with files left out is not whole until it is written.
        && module.on_disk.is_empty()
        && !crate::native::uses_process(module)
        && !crate::native::uses_foreign(module);
    #[cfg(any(
        target_os = "linux",
        windows,
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    if in_process {
        opts.base = crate::native::load::reserve().ok();
    }
    // `--tier=1`: the baseline tier of the tiered runtime (no IR optimisation, every value in a frame slot),
    // compiled function by function into memory this process owns, then run from there.
    #[cfg(any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
        all(target_os = "macos", target_arch = "aarch64")
    ))]
    if in_process
        && tier_flag
        && opts.base.is_some()
        // On Windows an outcome is a child process running the built program (no fork there).
        && !(cfg!(windows) && flags.contains(&"--outcome"))
    {
        let base = opts.base.unwrap_or(0);
        let jopts = crate::native::jit::JitOptions {
            limit: usize::MAX,
            tiered: flags.contains(&"--tier=auto"),
            process: false,
        };
        // What the engine cannot compile, or a bug in it, must not stop a program that builds: it is
        // built and run the ordinary way instead.
        let started =
            std::panic::catch_unwind(|| crate::native::jit::Jit::start(module, base, jopts));
        match started {
            Ok(Ok(mut jit)) => {
                // For tests: all the optimised code at once, before anything runs (the thread gets there
                // only when a program runs long enough).
                if std::env::var_os("PELAGO_TIER_EAGER").is_some() {
                    if let Err(e) = jit.force_tier2() {
                        eprintln!("eager: {e}");
                        std::process::exit(99);
                    }
                }
                timer.lap("native code generation (tier 1)");
                timer.report();
                #[cfg(target_os = "linux")]
                if flags.contains(&"--outcome") {
                    let limits = outcome_limits(flags);
                    let entry = jit.entry;
                    match crate::native::outcome::run_entry_with(entry, &limits, move || {
                        jit.watch()
                    }) {
                        Ok(o) => {
                            println!("{}", o.to_json());
                            std::process::exit(0);
                        }
                        Err(e) => {
                            eprintln!("cannot run the program: {e}");
                            std::process::exit(2);
                        }
                    }
                }
                let entry = jit.entry;
                jit.watch();
                // SAFETY: the entry is the runtime's start in memory made executable by `Jit::start`; it never returns.
                #[cfg(not(target_os = "macos"))]
                unsafe {
                    let main: extern "C" fn() -> ! = std::mem::transmute(entry);
                    main()
                }
                // On macOS the start code is called as `dyld` calls it: the argument count and the argument
                // pointers (none, with no environment), and it writes the count in the word before them.
                // SAFETY: as above; the block lives as long as the program, which never returns here.
                #[cfg(target_os = "macos")]
                unsafe {
                    let mut block = [0u64; 3];
                    let main: extern "C" fn(u64, *mut u64) -> ! = std::mem::transmute(entry);
                    main(0, block.as_mut_ptr().add(1))
                }
            }
            Ok(Err(e)) => jit_handed_back(&e),
            Err(_) => jit_handed_back("it failed while compiling"),
        }
        crate::native::load::release(base);
        opts.base = None;
    }
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
    let mut image = match compile(module, "main", &opts) {
        Ok(i) => i,
        Err(e) => {
            eprintln!("native build failed: {e}");
            std::process::exit(1);
        }
    };
    timer.lap("native code generation");
    // On Linux `run` loads the image into this process (no file, no child); if that is not possible
    // (address taken, mapping refused) the temporary-file path below runs it.
    #[cfg(target_os = "linux")]
    // A program that uses the operating system layer wants the kernel's start block (arguments, standard
    // input), so it runs as a process of its own.
    #[cfg(target_os = "linux")]
    if in_process && flags.contains(&"--outcome") {
        // The program runs in a child process; what happened is printed as one JSON object.
        use crate::native::outcome::run_captured;
        let limits = outcome_limits(flags);
        timer.report();
        let Some(base) = opts.base else {
            eprintln!("--outcome needs address space the system would not give");
            std::process::exit(2);
        };
        match run_captured(&image, base, &limits) {
            Ok(o) => {
                println!("{}", o.to_json());
                std::process::exit(match o.status {
                    crate::native::outcome::Status::Exited(c) => c,
                    _ => 1,
                });
            }
            Err(e) => {
                eprintln!("cannot run the program: {e}");
                std::process::exit(2);
            }
        }
    }
    #[cfg(target_os = "linux")]
    if in_process {
        // `run` only returns on failure; report the phases first, the program ends the process.
        timer.report();
        let Err(e) = match opts.base {
            Some(base) => crate::native::load::run_at(&image, base),
            None => crate::native::load::run(&image),
        };
        if std::env::var_os("PELAGO_VERBOSE").is_some() {
            eprintln!("in-process run unavailable: {e}");
        }
        // The file path below runs the image at the usual address.
        if let Some(base) = opts.base.take() {
            crate::native::load::release(base);
            image = match compile(module, "main", &opts) {
                Ok(i) => i,
                Err(e) => {
                    eprintln!("native build failed: {e}");
                    std::process::exit(1);
                }
            };
        }
    }
    if let Some(entry) = &cached {
        match entry.store(|file| write_image(file, &image, module)) {
            Ok(()) => {
                timer.lap("write cache entry");
                timer.report();
                run_built(entry.path(), flags, prog_args, false);
            }
            // The temporary file below runs the program all the same.
            Err(e) => eprintln!("note: not using the run cache: {e}"),
        }
    }
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    let target = match (&out_name, build) {
        (Some(o), _) => std::path::PathBuf::from(o),
        (None, true) if opts.lib.is_some() => {
            std::path::PathBuf::from(library_name(None, path, os, opts.static_lib))
        }
        (None, true) => {
            let stem = std::path::Path::new(path)
                .file_stem()
                .map_or("a".to_string(), |s| s.to_string_lossy().into_owned());
            std::path::PathBuf::from(if os == crate::native::Os::Windows {
                format!("{stem}.exe")
            } else {
                stem
            })
        }
        (None, false) => std::env::temp_dir().join(format!(
            "pelago-run-{}{}",
            std::process::id(),
            if os == crate::native::Os::Windows {
                ".exe"
            } else {
                ""
            }
        )),
    };
    if let Err(e) = write_image(&target, &image, module) {
        eprintln!("cannot write `{}`: {e}", target.display());
        std::process::exit(2);
    }
    #[cfg(unix)]
    {
        let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755));
    }
    timer.lap("write executable");
    if let Some(name) = &opts.lib {
        let stem = name.split('.').next().unwrap_or(name);
        // `libfoo.so` is the library `foo`. A Windows name has no such prefix, and `lib.dll` is not nameless.
        let stem = stem
            .strip_prefix("lib")
            .filter(|rest| !rest.is_empty() && os != crate::native::Os::Windows)
            .unwrap_or(stem);
        let header = target.with_file_name(format!("{stem}.h"));
        if let Err(e) = std::fs::write(&header, c_header(&module.exports, &module.c_types, stem)) {
            eprintln!("cannot write `{}`: {e}", header.display());
            std::process::exit(2);
        }
        println!("wrote {} ({} bytes)", target.display(), image.len());
        println!("wrote {}", header.display());
        // Microsoft's linker takes a DLL through its import library. A static library is its own `.lib`.
        if os == crate::native::Os::Windows && !opts.static_lib {
            let file = target.with_file_name(format!("{stem}.lib"));
            let symbols: Vec<&str> = module.exports.iter().map(|e| e.symbol.as_str()).collect();
            let machine = match arch {
                crate::native::Arch::X86_64 => crate::native::implib::MACHINE_X86_64,
                crate::native::Arch::Aarch64 => crate::native::implib::MACHINE_ARM64,
            };
            let dll = target
                .file_name()
                .map_or(name.clone(), |n| n.to_string_lossy().into_owned());
            let bytes = crate::native::implib::import_library(&dll, &symbols, machine);
            if let Err(e) = std::fs::write(&file, bytes) {
                eprintln!("cannot write `{}`: {e}", file.display());
                std::process::exit(2);
            }
            println!("wrote {}", file.display());
        }
        return;
    }
    if build {
        let size = std::fs::metadata(&target).map_or(image.len() as u64, |m| m.len());
        println!("wrote {} ({size} bytes)", target.display());
        return;
    }
    run_built(&target, flags, prog_args, true);
}

/// Runs a built program as a child process and exits with its status; `remove` deletes the file after.
fn run_built(target: &std::path::Path, flags: &[&str], prog_args: &[String], remove: bool) -> ! {
    let cleanup = || {
        if remove {
            let _ = std::fs::remove_file(target);
        }
    };
    if flags.contains(&"--outcome") {
        // A built program as a child process: what happened is printed as one JSON object (the way
        // every host without the in-process loader reports an outcome).
        let result = crate::native::outcome::run_exe(target, prog_args, &outcome_limits(flags));
        cleanup();
        match result {
            Ok(o) => {
                println!("{}", o.to_json());
                std::process::exit(match o.status {
                    crate::native::outcome::Status::Exited(c) => c,
                    _ => 1,
                });
            }
            Err(e) => {
                eprintln!("cannot run the program: {e}");
                std::process::exit(2);
            }
        }
    }
    let status = std::process::Command::new(target).args(prog_args).status();
    cleanup();
    match status {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("cannot run the native program: {e} (native code runs on x86-64 Linux only for now)");
            std::process::exit(1);
        }
    }
}

fn flag_number(flags: &[&str], name: &str) -> Option<u64> {
    flags
        .iter()
        .find_map(|f| f.strip_prefix(name))
        .and_then(|v| v.parse().ok())
}

/// Runs this same compiler again on the program, as a sandboxed child, and prints what happened as one JSON
/// object. A number that cannot be read is refused rather than dropped, since it was meant as a limit.
fn sandbox_parent(path: &str, flags: &[&str], prog_args: &[String]) -> ! {
    let mut args = vec!["run".to_string(), "--sandbox-child".to_string()];
    for f in flags {
        // A flag that is not understood may be a limit spelled wrong, so it is refused.
        match f.split_once('=') {
            Some((
                "--fuel" | "--memory-mb" | "--timeout-ms" | "--cpu-secs" | "--max-output",
                value,
            )) => {
                if value.parse::<u64>().is_err() {
                    eprintln!("`{f}` is not a number");
                    std::process::exit(2);
                }
            }
            None if matches!(*f, "--sandbox" | "--interp" | "--opt" | "--timings") => {}
            _ => {
                eprintln!("`{f}` is not a flag of `run --sandbox`");
                std::process::exit(2);
            }
        }
        if f.starts_with("--fuel=") || f.starts_with("--memory-mb=") || *f == "--opt" {
            args.push(f.to_string());
        }
    }
    args.push(path.to_string());
    args.push("--".to_string());
    args.extend(prog_args.iter().cloned());
    let mut limits = outcome_limits(flags);
    // Memory is capped inside the child: its address space is mostly the interpreter's own stack.
    limits.address_space = None;
    let result = std::env::current_exe()
        .map_err(|e| e.to_string())
        .and_then(|exe| crate::native::outcome::run_exe(&exe, &args, &limits));
    match result {
        Ok(o) => {
            println!("{}", o.to_json());
            std::process::exit(match o.status {
                crate::native::outcome::Status::Exited(c) => c,
                _ => 1,
            });
        }
        Err(e) => {
            eprintln!("cannot run the sandbox: {e}");
            std::process::exit(2);
        }
    }
}

/// The limits `--timeout-ms=`, `--cpu-secs=`, `--memory-mb=` and `--max-output=` ask for.
fn outcome_limits(flags: &[&str]) -> crate::native::outcome::Limits {
    let num = |name: &str| flag_number(flags, name);
    let d = crate::native::outcome::Limits::default();
    crate::native::outcome::Limits {
        wall_ms: num("--timeout-ms=").or(d.wall_ms),
        cpu_secs: num("--cpu-secs="),
        address_space: num("--memory-mb=").map(|m| m << 20),
        max_output: num("--max-output=").map_or(d.max_output, |n| n as usize),
    }
}

/// Prints how long each compiler phase took when `--timings` is given (to standard error, in milliseconds).
struct PhaseTimer {
    on: bool,
    start: std::time::Instant,
    last: std::time::Instant,
    laps: Vec<(&'static str, std::time::Duration)>,
}

impl PhaseTimer {
    fn new(on: bool) -> PhaseTimer {
        let now = std::time::Instant::now();
        PhaseTimer {
            on,
            start: now,
            last: now,
            laps: Vec::new(),
        }
    }

    /// Ends the current phase under `name`.
    fn lap(&mut self, name: &'static str) {
        if self.on {
            let now = std::time::Instant::now();
            self.laps.push((name, now - self.last));
            self.last = now;
        }
    }

    fn report(&self) {
        if !self.on {
            return;
        }
        for (name, d) in &self.laps {
            eprintln!("{:>9.3} ms  {name}", d.as_secs_f64() * 1e3);
        }
        eprintln!(
            "{:>9.3} ms  total (inside main)",
            self.start.elapsed().as_secs_f64() * 1e3
        );
    }
}

#[cfg(test)]
mod flag_tests {
    use super::check_flags;

    #[test]
    fn a_typo_is_reported_with_the_option_meant() {
        assert_eq!(
            check_flags("build", &["--no-opts"]).unwrap_err(),
            "unknown option `--no-opts`; did you mean `--no-opt`?"
        );
        assert!(check_flags("build", &["--interp"])
            .unwrap_err()
            .contains("does not apply"));
        assert!(check_flags("run", &["--tier=2"])
            .unwrap_err()
            .contains("unknown value"));
        assert!(check_flags("run", &["--cpu-secs=x"])
            .unwrap_err()
            .contains("whole number"));
        assert!(check_flags("run", &["--target"])
            .unwrap_err()
            .contains("needs a value"));
        assert!(check_flags("run", &["--interp", "--stats", "--opt", "--cache"]).is_ok());
        assert!(check_flags("ir", &["--arch=arm64"]).is_ok());
    }
}
