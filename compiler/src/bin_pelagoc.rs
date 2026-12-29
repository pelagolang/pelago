//! `pelagoc`, the compiler. It takes a file or a directory and checks it, prints its IR or writes a
//! native executable. It does not run programs, format, serve editors or update itself: those
//! belong to the `pelago` driver.

const USAGE: &str = "usage: pelagoc [options] <file or directory>

options:
  --check            parse, resolve names and check types; write nothing
  --emit=ir          check, lower, verify and print the IR
  --emit=exe         write a native executable (the default)
  -o <file>          name of the executable
  --no-opt           skip the optimiser
  --target=linux|windows, --arch=x86_64|aarch64
  --error-format=full|short|json, --color=auto|always|never
  --lib[=static]     build a library of the `@export` functions, shared or static
  --concurrent       with --lib: callers on several threads run at once
  --lib-path=<dir>   also look for the program's libraries here (Linux, macOS)
  --leak-check, --symbols, --timings
  --version [--verbose]
  --help";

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
    // Keeps the mark in the binary, where `pelago` looks for it before handing a build over.
    std::hint::black_box(pelago::driver::MARK);
    let mut rest: Vec<String> = std::env::args().skip(1).collect();
    if rest.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return;
    }
    if matches!(rest.first().map(String::as_str), Some("--version" | "-V")) {
        let text = if rest.get(1).map(String::as_str) == Some("--verbose") {
            pelago::version::version_verbose()
        } else {
            pelago::version::version_line()
        };
        println!("{}", text.replacen("pelago", "pelagoc", 1));
        return;
    }
    if let Err(message) = pelago::diag::take_options(&mut rest) {
        eprintln!("pelagoc: {message}");
        std::process::exit(2);
    }
    let mut out_name: Option<String> = None;
    if let Some(i) = rest.iter().position(|a| a == "-o") {
        if i + 1 < rest.len() {
            out_name = Some(rest.remove(i + 1));
        }
        rest.remove(i);
    }
    let mut mode = "build";
    let mut flags: Vec<&str> = Vec::new();
    let mut path: Option<&String> = None;
    for a in &rest {
        match a.as_str() {
            "--check" => mode = "check",
            "--emit=ir" => mode = "ir",
            "--emit=exe" => mode = "build",
            f if f.len() > 1 && f.starts_with('-') => flags.push(f),
            _ if path.is_none() => path = Some(a),
            _ => {
                eprintln!("pelagoc: only one input is accepted\n{USAGE}");
                std::process::exit(2);
            }
        }
    }
    let checked = if mode == "check" {
        let unknown = flags
            .iter()
            .find(|f| **f != "--allow-embed-outside" && **f != "--deny-deprecated");
        unknown.map_or(Ok(()), |f| {
            Err(format!("unknown option `{f}` with `--check`"))
        })
    } else {
        pelago::cli::check_flags(mode, &flags)
    };
    if let Err(message) = checked {
        eprintln!("pelagoc: {message}");
        std::process::exit(2);
    }
    let Some(path) = path else {
        eprintln!("{USAGE}");
        std::process::exit(2);
    };
    if mode == "check" {
        pelago::cli::check_path(
            path,
            flags.contains(&"--allow-embed-outside"),
            flags.contains(&"--deny-deprecated"),
        );
    } else {
        pelago::cli::ir_or_run(path, mode, &flags, out_name, Vec::new());
    }
}
