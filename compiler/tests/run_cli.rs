//! `pelago run` through the real binary: native by default (in-process on Linux), the interpreter
//! with `--interp`, and the temporary-file path with `--spawn`. All must agree.

use std::process::Command;

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn run(flags: &[&str], src: &str) -> (String, String, i32) {
    run_env(flags, &[], src)
}

fn run_env(flags: &[&str], env: &[(&str, &str)], src: &str) -> (String, String, i32) {
    let dir = std::env::temp_dir().join(format!(
        "pelago-run-cli-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.pel");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("run")
        .envs(env.iter().copied())
        .args(flags)
        .arg(&file)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

#[test]
fn modes_agree_on_output() {
    let src = "fn main() {\n    print(\"hello\")\n}\n";
    for flags in [&[][..], &["--interp"], &["--spawn"], &["--native"]] {
        let (out, _, code) = run(flags, src);
        assert_eq!(out.trim_end(), "hello", "{flags:?}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn a_quote_in_a_char_literal_is_that_quote() {
    let src = "fn main() {\n    print('\\'' to int)\n    print('\\\\' to int)\n    print('\"' to int)\n}\n";
    for flags in [&[][..], &["--interp"]] {
        let (out, _, code) = run(flags, src);
        assert_eq!(out, "39\n92\n34\n", "{flags:?}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn modes_agree_on_a_stop() {
    let src = "fn main() {\n    print(\"hi\")\n    var xs = [1, 2, 3]\n    print(xs[5])\n}\n";
    for flags in [&[][..], &["--interp"], &["--spawn"]] {
        let (out, err, code) = run(flags, src);
        assert_eq!(out.trim_end(), "hi", "{flags:?}");
        assert!(
            err.contains("stopped: index out of range"),
            "{flags:?}: {err}"
        );
        assert_eq!(code, 1, "{flags:?}");
    }
}

#[test]
fn abort_ends_the_program_as_a_crash() {
    let src = "import std.os\n\nfn main() {\n    defer print(\"deferred\")\n    print(\"hi\")\n    os.abort()\n}\n";
    for flags in [&[][..], &["--interp"], &["--spawn"], &["--native"]] {
        let (out, _, code) = run(flags, src);
        assert_eq!(out.trim_end(), "hi", "{flags:?}");
        if cfg!(windows) {
            assert_eq!(code, 3, "{flags:?}");
        } else {
            // Killed by the signal: `run` then reports a failure, and the interpreter the status a shell shows.
            // On macOS `run` interprets unless `--native` asks for a build.
            let interpreted = flags.contains(&"--interp")
                || (cfg!(target_os = "macos") && !flags.contains(&"--native"));
            let expected = if interpreted { 134 } else { 1 };
            assert_eq!(code, expected, "{flags:?}");
        }
    }
}

/// Like `run`, with program arguments (after `--`) and text on standard input.
fn run_with(
    flags: &[&str],
    src: &str,
    args: &[&str],
    stdin: impl AsRef<[u8]>,
) -> (String, String, i32) {
    use std::io::Write;
    let dir = std::env::temp_dir().join(format!(
        "pelago-run-cli-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.pel");
    std::fs::write(&file, src).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("run")
        .args(flags)
        .arg(&file)
        .arg("--")
        .args(args)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(stdin.as_ref())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
    )
}

/// The modes that run the descriptor calls (standard streams, files, exit): the interpreter everywhere,
/// native code on every target the compiler builds for.
fn os_modes() -> Vec<&'static [&'static str]> {
    let mut v: Vec<&'static [&'static str]> = vec![&["--interp"]];
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        v.push(&[]);
        v.push(&["--spawn"]);
    }
    if cfg!(any(target_os = "windows", target_os = "macos"))
        || cfg!(all(target_os = "linux", target_arch = "aarch64"))
    {
        v.push(&[]);
    }
    v
}

/// The modes whose operating system errors are the system's own numbers: the interpreter everywhere and native
/// code except on Windows, where the error table is not built yet.
fn errno_modes() -> Vec<&'static [&'static str]> {
    os_modes()
        .into_iter()
        .filter(|m| m.contains(&"--interp") || !cfg!(target_os = "windows"))
        .collect()
}

/// The modes that also run `main(args)`: the start block is built on x86-64 Linux only.
fn args_modes() -> Vec<&'static [&'static str]> {
    let mut v: Vec<&'static [&'static str]> = vec![&["--interp"]];
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        v.push(&[]);
        v.push(&["--spawn"]);
    }
    v
}

#[test]
fn main_gets_its_arguments() {
    let src = "fn main(args: [string]) {\n    print(args.len())\n    var i = 1\n    while i < args.len() { print(args[i])\n        i += 1 }\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &["x", "y z"], "");
        assert_eq!(out, "3\nx\ny z\n", "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn environment_variables_are_read_from_the_start_block() {
    // The child process inherits these (a name no other test uses).
    std::env::set_var("PELAGO_ENV_TEST_A", "x=y z");
    std::env::set_var("PELAGO_ENV_TEST_B", "");
    let src = "import std.env\nfn main() {\n    print(env.get(\"PELAGO_ENV_TEST_A\"), env.get(\"PELAGO_ENV_TEST_B\"), env.get(\"PELAGO_ENV_TEST_NONE\"))\n    print(env.has(\"PELAGO_ENV_TEST_A\"), env.has(\"PELAGO_ENV_TEST_NONE\"))\n    var found = 0\n    for p of env.vars() { if p.0 == \"PELAGO_ENV_TEST_A\" { found += 1 } }\n    print(found)\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(
            out, "some(\"x=y z\") some(\"\") none\ntrue false\n1\n",
            "{flags:?}: {err}"
        );
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn clocks_and_durations() {
    let src = "import std.time\n\nfn go() -> void ! io_error {\n    const a = time.now()?\n    const b = time.now()?\n    print(b.since(a) >= time.nanos(0))\n    print(time.seconds(90) + time.millis(500), time.millis(250), time.micros(42), time.nanos(7), -time.seconds(2))\n    print(time.seconds(3).asMillis(), time.millis(1500).asSeconds(), time.millis(1500).asSecondsFloat())\n    const w = time.sinceEpoch()?\n    print(w.asSeconds() > 1700000000)\n    print(a.plus(time.seconds(1)).since(a) == time.seconds(1), time.seconds(1) < time.seconds(2))\n    print((a.elapsed()?) >= time.nanos(0))\n}\n\nfn main() {\n    print(go().isOk())\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(
            out, "true\n90.5s 250ms 42us 7ns -2s\n3000 1 1.5\ntrue\ntrue true\ntrue\ntrue\n",
            "{flags:?}: {err}"
        );
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn main_may_return_a_result() {
    // Returning `ok` is a normal end (the interpreter used to free an address that was never allocated).
    let ok = "fn main() -> void ! string {\n    print(\"x\")\n}\n";
    // Returning `err` puts the text on standard error and ends with 1.
    let bad = "fn main() -> void ! string {\n    print(\"x\")\n    return err(\"bad\")\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, ok, &[], "");
        assert_eq!((out.as_str(), code), ("x\n", 0), "{flags:?}: {err}");
        let (out, err, code) = run_with(flags, bad, &[], "");
        assert_eq!(out, "x\n", "{flags:?}");
        assert_eq!(err, "error: bad\n", "{flags:?}");
        assert_eq!(code, 1, "{flags:?}");
    }
}

#[test]
fn main_may_take_arguments_and_return_a_result() {
    let src = "fn main(args: [string]) -> void ! string {\n    print(args.len())\n    if args.len() > 1 { return err(\"two\") }\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!((out.as_str(), code), ("1\n", 0), "{flags:?}: {err}");
        let (out, err, code) = run_with(flags, src, &["x"], "");
        assert_eq!(
            (out.as_str(), err.as_str(), code),
            ("2\n", "error: two\n", 1),
            "{flags:?}"
        );
    }
}

#[test]
fn an_expression_body_keeps_the_error_of_a_void_result() {
    // `g` hands back what `f` gave; it used to end with success whatever `f` said.
    let src = "fn f(n: int) -> void ! string {\n    if n < 0 { return err(\"neg\") }\n}\nfn g(n: int) -> void ! string = f(n)\nfn main() {\n    print(f(-1).isOk(), f(1).isOk(), g(-1).isOk(), g(1).isOk())\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(out, "false true false true\n", "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// A fresh empty folder for a test to work in.
fn scratch_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-fs-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn files_are_made_moved_looked_at_and_removed() {
    let src = r##"import std.fs

fn main(args: [string]) -> void ! io_error {
    const d = copy args[1]
    fs.createDirs("#d/a/b")?
    print(fs.exists("#d/a"), fs.exists("#d/zz"))
    fs.createDirs("#d/a/b")?
    fs.writeText("#d/a/x.txt", "hello")?
    const m = fs.metadata("#d/a/x.txt")?
    print(m.size, m.kind == fs.file_kind.file)
    const dm = fs.metadata("#d/a")?
    print(dm.kind == fs.file_kind.dir)
    fs.rename("#d/a/x.txt", "#d/a/y.txt")?
    print(fs.exists("#d/a/x.txt"), fs.readText("#d/a/y.txt")?)
    fs.removeFile("#d/a/y.txt")?
    fs.removeDir("#d/a/b")?
    fs.removeDir("#d/a")?
    print(fs.exists("#d/a"))
    print(fs.removeFile("#d/gone").isOk(), fs.createDir("#d/q/r").isOk(), fs.metadata("#d/gone").isOk())
    switch fs.removeFile("#d/gone") {
        case err(e): print(e.kind == io_kind.notFound)
        case ok(_): print("??")
    }
}
"##;
    for (i, flags) in args_modes().into_iter().enumerate() {
        let dir = scratch_dir(&format!("ops{i}"));
        let (out, err, code) = run_with(flags, src, &[dir.to_str().unwrap()], "");
        assert_eq!(
            out, "true false\n5 true\ntrue\nfalse hello\nfalse\nfalse false false\ntrue\n",
            "{flags:?}: {err}"
        );
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[cfg(unix)]
#[test]
fn a_directory_is_read_by_name() {
    let src = r##"import std.fs

fn main(args: [string]) -> void ! io_error {
    const d = copy args[1]
    print(fs.readDir(d)?)
    fs.writeText("#d/b.txt", "1")?
    fs.writeText("#d/a.txt", "2")?
    fs.createDir("#d/c")?
    print(fs.readDir(d)?)
    print(fs.readDir("#d/none").isOk(), fs.readDir("#d/a.txt").isOk())
}
"##;
    for (i, flags) in args_modes().into_iter().enumerate() {
        let dir = scratch_dir(&format!("dir{i}"));
        let (out, err, code) = run_with(flags, src, &[dir.to_str().unwrap()], "");
        assert_eq!(
            out, "[]\n[\"a.txt\", \"b.txt\", \"c\"]\nfalse false\n",
            "{flags:?}: {err}"
        );
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn sleep_and_select_timeouts_use_the_clock() {
    let src = "import std.time\n\nfn main() -> void ! io_error {\n    const t0 = time.now()?\n    time.sleep(time.millis(30))\n    const waited = (t0.elapsed()?).asMillis()\n    print(waited >= 30)\n    const (tx, rx) = chan<int>()\n    select {\n        case v = rx.recv() { print(\"got\") }\n        case timeout(time.millis(20)) { print(\"timed out\") }\n    }\n    scope s {\n        const t = copy tx\n        s.spawn(() ~> { time.sleep(time.millis(10)); t.send(7) })\n        select {\n            case v = rx.recv() { print(\"got #(v ?? 0)\") }\n            case timeout(time.millis(500)) { print(\"timed out\") }\n        }\n    }\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(out, "true\ntimed out\ngot 7\n", "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn time_arithmetic_stops_on_overflow_and_checked_forms_do_not() {
    let src = "import std.time\n\nfn main() {\n    print(time.longest().checkedAdd(time.nanos(1)) == none)\n    print(time.longest() + time.nanos(1))\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(out, "true\n", "{flags:?}: {err}");
        assert!(err.contains("stopped: "), "{flags:?}: {err}");
        assert_eq!(code, 1, "{flags:?}");
    }
}

#[test]
fn zone_database_matches_python_where_the_system_has_one() {
    // `zone_db.pel` is checked against Python's `zoneinfo`; it needs the system's tz files, so it is skipped
    // where there are none (Windows).
    if !std::path::Path::new("/usr/share/zoneinfo/Europe/Paris").exists() {
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/tests/system");
    let src = std::fs::read_to_string(dir.join("zone_db.pel")).unwrap();
    let expected = std::fs::read_to_string(dir.join("zone_db.out")).unwrap();
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, &src, &[], "");
        assert_eq!(out, expected, "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn x509_chains_are_judged_as_expected() {
    // Dozens of signature checks are far beyond the interpreter's step limit, so this runs as machine code
    // (`--native`: plain `run` interprets on macOS).
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/tests/system");
    let src = std::fs::read_to_string(dir.join("x509.pel")).unwrap();
    let expected = std::fs::read_to_string(dir.join("x509.out")).unwrap();
    let (out, err, code) = run_with(&["--native", "--leak-check"], &src, &[], "");
    assert_eq!(out, expected, "{err}");
    assert!(!err.contains("leaked"), "{err}");
    assert_eq!(code, 0);
}

#[test]
fn x509_refuses_what_x509_limbo_says_to() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/tests/system");
    let src = std::fs::read_to_string(dir.join("x509_limbo.pel")).unwrap();
    let expected = std::fs::read_to_string(dir.join("x509_limbo.out")).unwrap();
    let (out, err, code) = run_with(&["--native", "--leak-check"], &src, &[], "");
    assert_eq!(out, expected, "{err}");
    assert!(!err.contains("leaked"), "{err}");
    assert_eq!(code, 0);
}

#[test]
fn tls_matches_the_published_trace_and_refuses_broken_handshakes() {
    // Public-key work is beyond the interpreter's step limit, so this runs as machine code.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/tests/system");
    let src = std::fs::read_to_string(dir.join("tls.pel")).unwrap();
    let expected = std::fs::read_to_string(dir.join("tls.out")).unwrap();
    let (out, err, code) = run_with(&["--native", "--leak-check"], &src, &[], "");
    assert_eq!(out, expected, "{err}");
    assert!(!err.contains("leaked"), "{err}");
    assert_eq!(code, 0);
}

#[test]
fn tls_streams_work_over_a_socket() {
    // No leak check: a plain `tcp` exchange between two tasks already reports allocations left over.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/tests/system");
    let src = std::fs::read_to_string(dir.join("tls_socket.pel")).unwrap();
    let expected = std::fs::read_to_string(dir.join("tls_socket.out")).unwrap();
    // Not optimised: the trace test above already builds `std.tls` optimised, and optimising it again
    // costs far more than this exchange takes.
    let (out, err, code) = run_with(&["--native", "--no-opt"], &src, &[], "");
    assert_eq!(out, expected, "{err}");
    assert_eq!(code, 0);
}

/// Runs a command that could wait for an answer nobody will give, and fails instead of waiting.
#[cfg(target_os = "macos")]
fn within_a_minute(command: &mut std::process::Command) -> std::process::Output {
    use std::process::Stdio;
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let limit = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("no answer after a minute: {command:?}");
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    child.wait_with_output().unwrap()
}

/// A root the macOS keychain was told to trust is honoured, and one it was told to deny is not. This changes the
/// machine's trust settings, so it runs only on CI, where the runner is thrown away, and never on a person's Mac.
#[cfg(target_os = "macos")]
#[test]
fn x509_macos_keychain_judges_added_roots() {
    if std::env::var("GITHUB_ACTIONS").as_deref() != Ok("true") {
        return;
    }
    let dir = std::env::temp_dir().join(format!("pelago-keychain-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str| dir.join(name).to_str().unwrap().to_owned();
    let run = |program: &str, args: &[&str]| {
        eprintln!("keychain test: {program} {args:?}");
        let out = within_a_minute(std::process::Command::new(program).args(args));
        assert!(
            out.status.success(),
            "{program} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let (ca, ca_key) = (file("ca.pem"), file("ca.key"));
    let (leaf, key, request) = (file("leaf.pem"), file("leaf.key"), file("leaf.csr"));
    let extensions = file("leaf.ext");
    std::fs::write(
        &extensions,
        "subjectAltName=DNS:pelago.test\nextendedKeyUsage=serverAuth\n",
    )
    .unwrap();
    #[rustfmt::skip]
    run("openssl", &["req", "-x509", "-newkey", "rsa:2048", "-sha256", "-nodes", "-days", "30", "-subj", "/CN=pelago keychain test", "-keyout", &ca_key, "-out", &ca]);
    #[rustfmt::skip]
    run("openssl", &["req", "-newkey", "rsa:2048", "-nodes", "-subj", "/CN=pelago.test", "-keyout", &key, "-out", &request]);
    #[rustfmt::skip]
    run("openssl", &["x509", "-req", "-sha256", "-days", "20", "-in", &request, "-CA", &ca, "-CAkey", &ca_key, "-set_serial", "7", "-extfile", &extensions, "-out", &leaf]);
    let chain = file("chain.pem");
    let both = std::fs::read_to_string(&leaf).unwrap() + &std::fs::read_to_string(&ca).unwrap();
    std::fs::write(&chain, both).unwrap();

    let src = format!(
        r#"import std.fs
import std.time
import std.x509

fn main() -> void ! error {{
    const roots = x509.roots.system()?
    const chain = x509.parsePem(fs.readText("{chain}")?)?
    switch x509.verify(chain, roots, "pelago.test", time.wallNow()?, x509.usage.server) {{
        case ok(_): print("accepted")
        case err(e): print("refused: #e")
    }}
}}
"#
    );
    let program = file("judge.pel");
    std::fs::write(&program, &src).unwrap();
    let judge = |want: &str| {
        eprintln!("keychain test: asking, expecting {want}");
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_pelago"));
        let done = within_a_minute(command.args(["run", "--native", &program]));
        let out = String::from_utf8_lossy(&done.stdout);
        let err = String::from_utf8_lossy(&done.stderr);
        assert!(done.status.success(), "{out}{err}");
        assert!(out.starts_with(want), "expected {want}: {out}{err}");
    };
    /// Takes the test root out again however the test ends.
    struct Added<'a>(&'a str);
    impl Drop for Added<'_> {
        fn drop(&mut self) {
            for args in [
                &["security", "remove-trusted-cert", "-d", self.0][..],
                &[
                    "security",
                    "delete-certificate",
                    "-c",
                    "pelago keychain test",
                    "/Library/Keychains/System.keychain",
                ],
            ] {
                let mut command = std::process::Command::new("sudo");
                let command = command.arg("-n").args(args);
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    within_a_minute(command)
                }));
            }
        }
    }
    let trust = |result: &str| {
        #[rustfmt::skip]
        run("sudo", &["-n", "security", "add-trusted-cert", "-d", "-r", result, "-k", "/Library/Keychains/System.keychain", &ca]);
    };
    judge("refused");
    // Without this, changing trust settings waits for someone to type a password into a window, even as root.
    // Some runners (Blacksmith's) refuse it, and there only the refusal above can be checked.
    #[rustfmt::skip]
    let allowed = within_a_minute(std::process::Command::new("sudo")
        .args(["-n", "security", "authorizationdb", "write", "com.apple.trust-settings.admin", "allow"]));
    if !allowed.status.success() {
        // A skip in a passing test is not seen in the log, so on GitHub's own Mac, where the change is expected
        // to work, a refusal fails instead: a green run there means the trusted and denied roots were checked.
        assert_ne!(
            std::env::var("RUNNER_ENVIRONMENT").as_deref(),
            Ok("github-hosted"),
            "GitHub's Mac refused to change trust settings: {}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        eprintln!(
            "keychain test: SKIPPED the trusted and denied roots, this machine does not let trust settings change: {}",
            String::from_utf8_lossy(&allowed.stderr)
        );
        let _ = std::fs::remove_dir_all(&dir);
        return;
    }
    let added = Added(&ca);
    trust("trustRoot");
    judge("accepted");
    trust("deny");
    judge("refused");
    drop(added);
    judge("refused");

    // A bundled root marked "never trust" is left out of the system's set.
    let bundle = std::fs::read_to_string("/etc/ssl/cert.pem").unwrap();
    let end = "-----END CERTIFICATE-----";
    let start = bundle.find("-----BEGIN CERTIFICATE-----").unwrap();
    let first = &bundle[start..bundle.find(end).unwrap() + end.len()];
    let bundled = file("bundled.pem");
    std::fs::write(&bundled, format!("{first}\n")).unwrap();
    let count = "import std.x509\n\nfn main() -> void ! error {\n    print((x509.roots.system()?).len())\n}\n";
    let roots = || {
        let (out, err, code) = run_with(&["--native"], count, &[], "");
        assert_eq!(code, 0, "{out}{err}");
        out.trim().parse::<u32>().unwrap()
    };
    let before = roots();
    #[rustfmt::skip]
    run("sudo", &["security", "add-trusted-cert", "-d", "-r", "deny", "-k", "/Library/Keychains/System.keychain", &bundled]);
    let after = roots();
    let _ = std::process::Command::new("sudo")
        .args(["security", "remove-trusted-cert", "-d", &bundled])
        .status();
    assert_eq!(after, before - 1);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The chain goes to Windows' own checker. The test root is put in the machine's store only on CI, where the
/// runner is thrown away afterwards; elsewhere only the refusal is checked.
#[cfg(windows)]
#[test]
fn x509_windows_checker_judges_chains() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/tests/system");
    let src = std::fs::read_to_string(dir.join("x509_windows.pel")).unwrap();
    let certutil = |args: &[&str]| {
        std::process::Command::new("certutil")
            .args(args)
            .output()
            .is_ok_and(|o| o.status.success())
    };
    let judge = |want: &[&str]| {
        let (out, err, code) = run_with(&["--native"], &src, &[], "");
        assert_eq!(code, 0, "{out}{err}");
        for (line, start) in out.lines().zip(want) {
            assert!(line.starts_with(start), "{out}{err}");
        }
        assert_eq!(out.lines().count(), want.len(), "{out}{err}");
    };
    let untrusted = "system roots: pelago.test: issued by an authority that is not trusted";
    judge(&[
        untrusted,
        "wrong name: other.test: the certificate is for another name",
        "added root: ok",
    ]);
    if std::env::var_os("GITHUB_ACTIONS").is_none() {
        return;
    }
    let ca = dir.join("x509_windows_ca.pem");
    assert!(certutil(&["-f", "-addstore", "Root", ca.to_str().unwrap()]));
    let result = std::panic::catch_unwind(|| {
        judge(&[
            "system roots: ok",
            "wrong name: other.test: the certificate is for another name",
            "added root: ok",
        ]);
    });
    certutil(&["-delstore", "Root", "pelago windows test ca"]);
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}

#[test]
fn the_system_root_certificates_load() {
    let src = "import std.x509\nfn main() -> void ! io_error {\n    const r = x509.roots.system()?\n    print(r.len() > 20)\n}\n";
    let (out, err, code) = run_with(&["--leak-check"], src, &[], "");
    assert_eq!(out.trim_end(), "true", "{err}");
    assert_eq!(code, 0);
}

#[test]
fn time_timers_sleep_and_tick() {
    // A ticker is a detached task that is still running when `main` ends, so the interpreter's leak check
    // (which the library suites apply) cannot hold for it; the program runs here on every backend instead.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("std/tests/system");
    let src = std::fs::read_to_string(dir.join("time_timers.pel")).unwrap();
    let expected = std::fs::read_to_string(dir.join("time_timers.out")).unwrap();
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, &src, &[], "");
        assert_eq!(out, expected, "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn sleeping_without_spawning_leaks_nothing() {
    // `sleep` sets the task queue up without any task starting; the end of `main` must free it again.
    let src = "import std.time\nfn main() {\n    time.sleep(time.millis(1))\n    const d = time.deadline(time.millis(1))\n    print(\"done\")\n}\n";
    for flags in [&["--leak-check"][..], &["--interp", "--leak-check"]] {
        let (out, err, code) = run(flags, src);
        assert_eq!(out.trim_end(), "done", "{flags:?}: {err}");
        assert!(!err.contains("leaked"), "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn atomics_give_the_old_value_and_share_through_a_copy() {
    let src = "fn main() {\n    const a = atomic(5)\n    print(a.add(3))\n    print(a.load())\n    print(a.swap(10))\n    print(a.compareSwap(10, 11))\n    print(a.compareSwap(10, 12))\n    print(a.load())\n    a.store(1)\n    const b = copy a\n    b.add(4)\n    print(a.load())\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(out, "5\n8\n8\ntrue\nfalse\n11\n5\n", "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

#[test]
fn exit_ends_the_program_with_its_status() {
    let src = "import std.os\nfn main() {\n    print(\"before\")\n    os.exit(7)\n}\n";
    for flags in os_modes() {
        let (out, _, code) = run_with(flags, src, &[], "");
        assert_eq!(out, "before\n", "{flags:?}");
        assert_eq!(code, 7, "{flags:?}");
    }
}

#[test]
fn standard_input_and_standard_error() {
    let src = "import std.io\nfn main() -> void ! io_error {\n    print(\"a\")\n    io.eprintln(\"warn\")\n    const first = io.readLine()?\n    print(first)\n    const rest = io.readAll()?\n    print(rest.len())\n    print(io.readLine()?)\n}\n";
    for flags in os_modes() {
        let (out, err, code) = run_with(flags, src, &[], "one\r\ntwo\nthree");
        assert_eq!(out, "a\nsome(\"one\")\n9\nnone\n", "{flags:?}");
        assert_eq!(err, "warn\n", "{flags:?}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// The heap written in the language (`--heap=pelago`) gives the same output as the built-in one, natively, with
/// the optimiser off, and in the interpreter.
#[test]
fn the_language_heap_agrees_with_the_built_in_one() {
    let src = "fn main() {\n    var xs: [int] = []\n    for i of 0..5000 { xs.push!(i * 3) }\n    var t = 0\n    for x of xs { t += x }\n    var s = \"a\"\n    for i of 0..300 { s.pushStr!(\"bc\") }\n    print(t, s.len())\n}\n";
    let (want, _, code) = run(&[], src);
    assert_eq!(code, 0);
    assert_eq!(want.trim_end(), "37492500 601");
    for flags in [
        &["--heap=pelago"][..],
        &["--heap=pelago", "--no-opt"],
        &["--heap=pelago", "--interp"],
    ] {
        let (out, err, code) = run(flags, src);
        assert_eq!(out, want, "{flags:?} {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// The thread tests of the library run natively too: where the target has threads they run for real (Linux, Windows),
/// elsewhere the program's own fallback runs, and the output is the same.
#[test]
fn threads_give_the_same_output_natively() {
    for name in ["os_threads", "os_threads_heap", "os_threads_cache"] {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/core/tests/");
        let src = std::fs::read_to_string(format!("{dir}{name}.pel")).unwrap();
        let want = std::fs::read_to_string(format!("{dir}{name}.out")).unwrap();
        for flags in [&[][..], &["--no-opt"], &["--heap=pelago"]] {
            let (out, err, code) = run(flags, &src);
            assert_eq!(out, want, "{name} {flags:?} {err}");
            assert_eq!(code, 0, "{name} {flags:?} {err}");
        }
    }
}

/// Tasks on several workers (`workers(4)`) answer as they do on one: producers and a consumer, a lock, a barrier,
/// `select` with a deadline. Run natively (where threads exist the tasks really run at once), with the language heap
/// and in the interpreter (one worker).
#[test]
fn tasks_on_several_workers_give_the_same_output() {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/core/tests/");
    let src = std::fs::read_to_string(format!("{dir}tasks_workers.pel")).unwrap();
    let want = std::fs::read_to_string(format!("{dir}tasks_workers.out")).unwrap();
    for flags in [&[][..], &["--no-opt"], &["--heap=pelago"], &["--interp"]] {
        for _ in 0..3 {
            let (out, err, code) = run(flags, &src);
            assert_eq!(out, want, "{flags:?} {err}");
            assert_eq!(code, 0, "{flags:?} {err}");
        }
    }
}

/// Where the target has threads, `workers(4)` really gets four of them.
#[test]
fn workers_start_real_threads() {
    let src = "fn main() {\n    print(workers(4))\n}\n";
    let (out, err, code) = run(&["--native"], src);
    assert_eq!((out.as_str(), code), ("4\n", 0), "{err}");
}

/// Threads allocate and free at the same time on the heap written in the language: one lock around its routines (the
/// compiler turns it on in front of every thread start), so nothing is lost or handed out twice.
#[test]
fn the_language_heap_is_safe_with_threads() {
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/core/tests/os_threads_cache.pel"
    ))
    .unwrap();
    for flags in [
        &["--heap=pelago"][..],
        &["--heap=pelago", "--no-opt"],
        &["--heap=pelago", "--interp"],
    ] {
        let (out, err, code) = run(flags, &src);
        assert_eq!(out, "0\n0\n", "{flags:?} {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// The language heap serves blocks far above its largest lane, stops with a message when the system has no memory, and
/// refuses a heap it does not know.
#[test]
fn the_language_heap_serves_huge_blocks() {
    let src = "fn main() {\n    var xs: [int] = []\n    for i of 0..20_000_000 { xs.push!(i) }\n    var s = \"\"\n    for i of 0..100_000 { s.pushStr!(\"ab\") }\n    print(xs.len(), xs[19_999_999], s.len())\n}\n";
    // `--native`: on macOS a plain `run` is the interpreter, which would not finish this loop.
    for flags in [
        &["--native", "--heap=pelago"][..],
        &["--native", "--heap=pelago", "--no-opt"],
    ] {
        let (out, err, code) = run(flags, src);
        assert_eq!(out, "20000000 19999999 200000\n", "{flags:?} {err}");
        assert_eq!(code, 0, "{flags:?} {err}");
    }
    let (_, err, code) = run(&["--heap=nope"], src);
    assert_eq!(code, 2);
    assert!(err.contains("unknown value"), "{err}");
}

/// A box is freed straight into the lane of its size: blocks of different sizes are reused and stay apart.
#[test]
fn boxes_of_several_sizes_are_freed_and_reused() {
    let src = "struct big {\n    a: [int; 40]\n}\nfn main() {\n    var t = 0\n    for i of 0..2000 {\n        const s = box(i)\n        const m = box((i, i, i))\n        const l = box(big { a: [i; 40] })\n        t += s.get() + m.get().2 + l.get().a[39]\n    }\n    print(t)\n}\n";
    for flags in [
        &["--native", "--heap=pelago"][..],
        &["--native", "--heap=pelago", "--no-opt"],
        &["--heap=pelago", "--interp"],
    ] {
        let (out, err, code) = run(flags, src);
        assert_eq!(out, "5997000\n", "{flags:?} {err}");
        assert_eq!(code, 0, "{flags:?} {err}");
    }
}

/// The runtime's state is all zeros and takes no room in the file: no long run of them is left in an executable.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[test]
fn zeroed_runtime_state_takes_no_room_in_the_file() {
    let dir = std::env::temp_dir().join(format!("pelago-no-zeros-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, exe) = (dir.join("hi.pel"), dir.join("hi"));
    std::fs::write(&src, "fn main() { print(\"hi\") }\n").unwrap();
    let built = std::process::Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "-o"])
        .args([&exe, &src])
        .status()
        .unwrap();
    assert!(built.success());
    let bytes = std::fs::read(&exe).unwrap();
    assert!(!bytes.windows(64).any(|w| w.iter().all(|&b| b == 0)));
    // Nor are the strings of functions that were pruned.
    assert!(!bytes.windows(12).any(|w| w == b"out of range"));
    let ran = std::process::Command::new(&exe).output().unwrap();
    assert_eq!(ran.stdout, b"hi\n");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A program that starts no thread keeps none of the language heap's locked code.
#[cfg(target_os = "linux")]
#[test]
fn a_program_without_threads_keeps_no_locked_heap_code() {
    let dir = std::env::temp_dir().join(format!("pelago-heap-unlocked-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, exe) = (dir.join("boxes.pel"), dir.join("boxes"));
    std::fs::write(&src, "fn main() {\n    const b = box(1)\n    var xs: [box<int>] = []\n    for i of 0..3 { xs.push!(box(i)) }\n    print(b.get(), xs.len())\n}\n").unwrap();
    let built = std::process::Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "--heap=pelago", "--symbols", "-o"])
        .args([&exe, &src])
        .status()
        .unwrap();
    assert!(built.success());
    let bytes = std::fs::read(&exe).unwrap();
    let has = |name: &str| bytes.windows(name.len()).any(|w| w == name.as_bytes());
    assert!(has("heap_get"));
    assert!(!has("heap_shared_get") && !has("heap_lock_slow"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A program that builds and drops many small lists, trims, and says whether the resident size fell by most of what the
/// lists held (it reads `VmRSS`, so Linux only).
#[cfg(target_os = "linux")]
const TRIM_SRC: &str = r#"import std.os
import std.fs

fn rss() -> int ! io_error {
    const text = fs.readText("/proc/self/status")?
    var out = 0
    for line in text.lines() {
        if line.startsWith("VmRSS:") {
            var d = 0
            for ch in line.chars() {
                if ch >= '0' && ch <= '9' { d = d * 10 + ((ch to int) - 48) }
            }
            out = d
        }
    }
    ok(out)
}

fn main() -> void ! io_error {
    var keep: [[int]] = []
    var i = 0
    while i < 100000 {
        var v: [int] = []
        v.push!(i)
        keep.push!(v!!)
        i += 1
    }
    const peak = rss()?
    keep = []
    const n = os.trimMemory()
    const after = rss()?
    var again = 0
    var j = 0
    while j < 100000 {
        var v: [int] = []
        v.push!(j)
        again += v[0]
        j += 1
    }
    print(again)
    print(n >= 0)
    print(if n > 0 && peak - after > 3000 { "gave back" } else { "kept" })
}
"#;

/// `std.os.trimMemory` gives the pages of freed blocks back: the resident size of the process falls by most of what the
/// freed list held (Linux on x86-64, where the allocator is the built-in one). Elsewhere it gives 0 and nothing breaks.
#[cfg(target_os = "linux")] // reads /proc/self/status
#[test]
fn trimming_gives_resident_memory_back() {
    let src = TRIM_SRC;
    let linux_x86 = cfg!(all(target_os = "linux", target_arch = "x86_64"));
    let modes: Vec<&[&str]> = if linux_x86 {
        vec![&[][..], &["--interp"], &["--heap=pelago"]]
    } else {
        vec![&["--interp"][..]]
    };
    for flags in modes {
        let (out, err, code) = run(flags, src);
        assert_eq!(code, 0, "{flags:?} {err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(&lines[..2], ["4999950000", "true"], "{flags:?}");
        let want = if linux_x86 && !flags.contains(&"--interp") {
            "gave back"
        } else {
            // The interpreter keeps its memory: nothing is given back, nothing breaks.
            "kept"
        };
        assert_eq!(lines[2], want, "{flags:?}");
    }
}

/// The same on AArch64 Linux: built with `--arch=aarch64` and run natively on an ARM machine or under `qemu-aarch64`;
/// skipped where neither is there.
#[cfg(target_os = "linux")]
#[test]
fn trimming_gives_resident_memory_back_on_aarch64() {
    let runner: Option<&str> = if cfg!(target_arch = "aarch64") {
        Some("")
    } else if Command::new("qemu-aarch64")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        Some("qemu-aarch64")
    } else {
        None
    };
    let Some(runner) = runner else {
        eprintln!("skipped: no AArch64 machine or qemu-aarch64");
        return;
    };
    let dir = std::env::temp_dir().join(format!(
        "pelago-trim-a64-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, exe) = (dir.join("prog.pel"), dir.join("prog"));
    std::fs::write(&src, TRIM_SRC).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "--arch=aarch64", "-o"])
        .arg(&exe)
        .arg(&src)
        .output()
        .unwrap();
    assert!(built.status.success(), "{built:?}");
    let ran = if runner.is_empty() {
        Command::new(&exe).output().unwrap()
    } else {
        Command::new(runner).arg(&exe).output().unwrap()
    };
    let _ = std::fs::remove_dir_all(&dir);
    let out = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert!(ran.status.success(), "{out} {ran:?}");
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        ["4999950000", "true", "gave back"]
    );
}

/// On Windows and macOS the allocator hands out 1 MiB chunks, and `trimMemory` gives back the ones whose blocks are all
/// free. A program that fills many chunks, drops the lists, trims and builds again must see a positive count and correct,
/// zeroed memory afterwards (there is no portable way to read the resident size here, so the count is the check).
#[cfg(not(target_os = "linux"))]
#[test]
fn trimming_releases_chunks_off_linux() {
    let src = r#"import std.os

fn main() -> void {
    var keep: [[int]] = []
    var i = 0
    while i < 200000 {
        var v: [int] = []
        v.push!(i)
        keep.push!(v!!)
        i += 1
    }
    keep = []
    const n = os.trimMemory()
    var sum = 0
    var j = 0
    while j < 200000 {
        var v: [int] = []
        v.push!(j)
        v.push!(1)
        sum += v[0] + v[1] + v.len()
        j += 1
    }
    print(sum)
    print(n > 0)
}
"#;
    // `run` is the interpreter on macOS by default; `--native` builds and runs the executable.
    let (out, err, code) = run(&["--native"], src);
    assert_eq!(code, 0, "{err}");
    let want = (0..200000i64).map(|j| j + 3).sum::<i64>();
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        [want.to_string(), String::from("true")]
    );
}

/// `std.os.trimStack` gives back the stack a deep call left behind, on every target. The stack stays usable afterwards,
/// and the guard at its end still catches a recursion that never returns (trimming must not remove it).
#[test]
fn trimming_the_stack_keeps_it_usable_and_guarded() {
    let src = r#"import std.os

fn deep(n: int) -> int {
    var a = [0; 64]
    a[n % 64] = n
    if n == 0 { return 0 }
    deep(n - 1) + a[n % 64] - n + 1
}

fn main() {
    print(deep(20000))
    print(os.trimStack() > 0)
    print(deep(20000))
    print(os.trimStack() > 0)
    print(deep(100000000))
}
"#;
    let (out, err, code) = run(&["--native"], src);
    assert_eq!(
        out.lines().collect::<Vec<_>>(),
        ["20000", "true", "20000", "true"],
        "{err}"
    );
    assert_ne!(code, 0);
    assert!(err.contains("stack overflow"), "{err}");
}

/// Running off a task's stack stops with the same words as running off `main`'s, on whichever thread it runs.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_task_that_runs_out_of_stack_says_so() {
    for start in ["", "const _ = workers(4)"] {
        let src = format!(
            "fn deep(n: int) -> int {{ deep(n + 1) * n }}
fn main() {{
    {start}
    const t = spawn(() ~> deep(1))
    /// `main` stays busy, so that with several workers another thread runs the task.
    const until = unsafe {{ rtNow() }} + 500000000
    while unsafe {{ rtNow() }} < until {{}}
    print(t.join!!())
}}
"
        );
        let (_, err, code) = run(&["--native"], &src);
        assert_ne!(code, 0);
        assert!(err.contains("stack overflow"), "{start}: {err}");
    }
}

/// Files: write, append, read whole and in pieces, and every failure as a value (the same in all modes).
#[test]
fn files_are_written_and_read_back() {
    let src = r#"import std.fs
import std.io

fn describe(r: string ! io_error) -> string {
    switch r {
        case ok(text): "ok #(text.len())"
        case err(e): "error #(e.message)"
    }
}

fn run(dir: str) -> void ! io_error {
    var path = ""
    path.pushStr!(dir)
    path.pushStr!("/a.txt")
    fs.writeText(path, "one\r\ntwo\n\nlast")?
    fs.appendText(path, " line")?
    const all = fs.readText(path)?
    print(all.len())
    const bytes = fs.readBytes(path)?
    print(bytes.len(), bytes[0], bytes[bytes.len() - 1])
    var f = fs.open(path)?
    var n = 0
    loop {
        switch f.readLine!()? {
            case some(line):
                n += 1
                print(n, line.len(), line)
            case none: break
        }
    }
    fs.writeText(path, "")?
    const empty = fs.readText(path)?
    print(empty.len())
    var g = fs.create(path)?
    g.writeText!("x")?
    g.writeText!("yz")?
    var h = fs.open(path)?
    print(h.readAll!()?)
    print(h.readLine!()?)
}

fn main() -> void ! io_error {
    const dir = io.readLine()? ?? ""
    print(run(dir))
    var missing = ""
    missing.pushStr!(dir)
    missing.pushStr!("/nope/b.txt")
    print(describe(fs.readText(missing)))
    switch fs.open("a\0b") {
        case ok(_): print("opened")
        case err(e): print(e.kind == io_kind.invalid)
    }
}
"#;
    for flags in os_modes() {
        let dir = std::env::temp_dir().join(format!(
            "pelago-files-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let d = dir.to_str().unwrap().replace('\\', "/");
        let (out, err, code) = run_with(flags, src, &[], format!("{d}\n"));
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(code, 0, "{flags:?}: {err}");
        let want = format!(
            "19\n19 111 101\n1 3 one\n2 3 two\n3 0 \n4 9 last line\n0\nxyz\nnone\nok(())\nerror opening {d}/nope/b.txt: no such file or directory\ntrue\n"
        );
        assert_eq!(out, want, "{flags:?}");
    }
}

/// Standard input that is not UTF-8: `readLine` and `readAll` give an `io_error` of kind `invalidUtf8` (and keep
/// reading afterwards), `readBytes` hands the raw bytes over.
#[test]
fn standard_input_checks_utf8() {
    let src = "import std.io\nfn main() -> void ! io_error {\n    print(io.readLine()?)\n    switch io.readLine() {\n        case err(e): print(e.kind == io_kind.invalidUtf8, e.message)\n        case ok(l): print(\"ok\", l)\n    }\n    switch io.readAll() {\n        case err(e): print(e.kind == io_kind.invalidUtf8)\n        case ok(t): print(\"ok\", t)\n    }\n    print((io.readBytes()?).len())\n}\n";
    let mut input: Vec<u8> = b"h\xc3\xa9llo\n".to_vec();
    input.extend_from_slice(b"bad \xff\xfe line\n");
    input.extend_from_slice(b"\xed\xa0\x80\xc0\xaf\xf4\x90\x80\x80 tail");
    for flags in os_modes() {
        let (out, err, code) = run_with(flags, src, &[], &input);
        assert_eq!(code, 0, "{flags:?}: {err}");
        assert_eq!(
            out,
            "some(\"h\u{e9}llo\")\ntrue reading standard input: the data is not valid UTF-8\ntrue\n0\n",
            "{flags:?}"
        );
    }
}

/// Failed path and file calls give the system's error number and the matching kind.
#[test]
fn file_errors_carry_the_system_error_number() {
    let src = "import std.fs\nimport std.io\nfn show(what: str, r: void ! io_error) {\n    switch r {\n        case ok(_): print(what, \"ok\")\n        case err(e): print(what, e.code, e.kind == io_kind.alreadyExists, e.kind == io_kind.notDirectory, e.kind == io_kind.notFound)\n    }\n}\nfn main() -> void ! io_error {\n    const d = io.readLine()? ?? \"\"\n    fs.writeText(\"#d/f\", \"x\")?\n    show(\"exists\", fs.createDir(d))\n    show(\"missing\", fs.removeDir(\"#d/nope\"))\n    show(\"notdir\", fs.createDir(\"#d/f/x\"))\n    switch fs.readText(d) {\n        case ok(_): print(\"dir ok\")\n        case err(e): print(\"dir\", e.code, e.kind == io_kind.isDirectory)\n    }\n}\n";
    let dir = std::env::temp_dir().join(format!("pelago-errno-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let input = format!("{}\n", dir.display());
    for flags in errno_modes() {
        let (out, err, code) = run_with(flags, src, &[], &input);
        assert_eq!(code, 0, "{flags:?}: {err}");
        // Windows reports a path under a file as "not found" and a directory read as "denied", so those two
        // lines are only checked where the system gives the Linux and macOS numbers.
        let want = if cfg!(windows) {
            "exists 17 true false false\nmissing 2 false false true\n"
        } else {
            "exists 17 true false false\nmissing 2 false false true\nnotdir 20 false true false\ndir 21 true\n"
        };
        assert!(
            out.starts_with(want.lines().take(2).collect::<Vec<_>>().join("\n").as_str()),
            "{flags:?}: {out}"
        );
        if !cfg!(windows) {
            assert_eq!(out, want, "{flags:?}");
        }
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// `fs.readText` refuses a file that is not UTF-8; `fs.readBytes` reads it.
#[test]
fn read_text_checks_utf8() {
    let src = "import std.fs\nimport std.io\nfn main() -> void ! io_error {\n    const path = io.readLine()? ?? \"\"\n    switch fs.readText(path) {\n        case err(e): print(e.kind == io_kind.invalidUtf8)\n        case ok(t): print(\"ok\", t.len())\n    }\n    print((fs.readBytes(path)?).len())\n}\n";
    let dir = std::env::temp_dir().join(format!("pelago-utf8-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("bad.txt");
    std::fs::write(&file, b"ok \xe2\x82 broken").unwrap();
    let input = format!("{}\n", file.display());
    for flags in os_modes() {
        let (out, err, code) = run_with(flags, src, &[], &input);
        assert_eq!(code, 0, "{flags:?}: {err}");
        assert_eq!(out, "true\n12\n", "{flags:?}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Standard input read through the buffer: lines that straddle the 4096-byte chunks, a last line without an
/// ending, `\r\n`, and the rest of the input in one piece.
#[test]
fn standard_input_crosses_buffer_chunks() {
    let src = "import std.io\nfn count() -> int ! io_error {\n    var n = 0\n    var total = 0\n    loop {\n        switch io.readLine()? {\n            case some(line):\n                n += 1\n                total += line.len()\n            case none: break\n        }\n    }\n    print(n, total)\n    ok(n)\n}\nfn main() -> void ! io_error {\n    const first = io.readLine()?\n    print(first)\n    print(count())\n    print((io.readAll()?).len(), (io.readBytes()?).len())\n}\n";
    let mut input = String::from("head\r\n");
    let mut total = 0;
    for i in 0..3000 {
        let line = format!("line {i}");
        total += line.len();
        input.push_str(&line);
        input.push('\n');
    }
    input.push_str("tail");
    total += 4;
    for flags in os_modes() {
        let (out, err, code) = run_with(flags, src, &[], &input);
        assert_eq!(code, 0, "{flags:?}: {err}");
        assert_eq!(
            out,
            format!("some(\"head\")\n3001 {total}\nok(3001)\n0 0\n"),
            "{flags:?}"
        );
    }
}

/// A hot function and a hot loop inside one call: what the tiered runtime promotes and replaces.
const HOT: &str = "fn fib(n: int) -> int {
    if n < 2 { n } else { fib(n - 1) + fib(n - 2) }
}
fn main() {
    var sum = 0
    var i = 0
    while i < 300000 {
        sum = sum + i % 7
        i = i + 1
    }
    print(fib(22))
    print(sum)
}
";

/// The tiered runtime (the baseline tier, and promotion to optimised code with on-stack replacement
/// forced at the lowest thresholds) prints what a plain run prints, on every host that has it.
#[test]
#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn the_tiered_runtime_agrees_with_a_plain_run() {
    let (want, _, code) = run(&[], HOT);
    assert_eq!(code, 0);
    assert!(want.contains("17711"), "{want}");
    let low = [("PELAGO_TIER2_AFTER", "2"), ("PELAGO_OSR_AFTER", "100")];
    for flags in [&["--tier=1"][..], &["--tier=auto"]] {
        let (out, err, code) = run_env(flags, &low, HOT);
        assert_eq!((out.as_str(), code), (want.as_str(), 0), "{flags:?}: {err}");
    }
}

/// The system itself refuses a sandboxed child files, processes and the network, whatever the
/// interpreter would let through. Threads, which tasks use, still start.
#[test]
fn the_system_holds_a_sandboxed_run_too() {
    let file = std::env::temp_dir().join(format!("pelago-probe-{}", std::process::id()));
    std::fs::write(&file, "secret").unwrap();
    let probe = [("PELAGO_SANDBOX_PROBE", file.to_str().unwrap())];
    let (out, err, code) = run_env(&["--sandbox"], &probe, "fn main() {}\n");
    let _ = std::fs::remove_file(&file);
    assert_eq!(code, 0, "{out}{err}");
    let want: &str = if cfg!(windows) {
        // Windows keeps reading and the network open to a low integrity process.
        "read=allowed write=refused spawn=refused network=allowed thread=allowed"
    } else if cfg!(any(target_os = "linux", target_os = "macos")) {
        "read=refused write=refused spawn=refused network=refused thread=allowed"
    } else {
        return;
    };
    assert!(out.contains(want), "{out}{err}");
}

/// A loop that has moved to optimised code stops where, and as, a plain run does, with what it printed
/// before: many locals live in it, and the stop is in its inner loop.
#[test]
#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn a_stop_in_a_loop_moved_to_optimised_code_is_the_same_stop() {
    let src = "fn main() {\n    var a = 1\n    var b = 2\n    var c = 3\n    var d = 4\n    var e = 5\n    var f = 6\n    var g = 7\n    const list: [int] = [1, 2, 3]\n    for i in 0..100 {\n        for j in 0..100000 {\n            a += 1\n            b += a & 1\n            c += b & 1\n            d += c & 1\n            e += d & 1\n            f += e & 1\n            g += f & 1\n            if i == 60 && j == 70000 { print(list[a]) }\n        }\n        if i == 30 { print(a, b, c, d, e, f, g) }\n    }\n}\n";
    let want = run(&[], src);
    assert_ne!(want.2, 0, "{}", want.1);
    for tier in ["--tier=1", "--tier=auto"] {
        let got = run(&[tier], src);
        assert_eq!((&got.0, got.2), (&want.0, want.2), "{tier}: {}", got.1);
        assert!(got.1.contains("prog:19:"), "{tier}: {}", got.1);
    }
}

/// A program the engine cannot take is built ahead of time, and the user is told.
#[test]
#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
    all(target_os = "macos", target_arch = "aarch64")
))]
fn a_program_the_jit_cannot_run_is_built_instead_and_says_so() {
    let src = "import std.env\nfn main() {\n    print(env.has(\"PELAGO_NOT_SET\"))\n}\n";
    let (out, err, code) = run(&["--tier=auto"], src);
    assert_eq!((out.as_str(), code), ("false\n", 0), "{err}");
    assert!(err.contains("building it ahead of time instead"), "{err}");
}

/// `--outcome` reports a run as one JSON object, with the program's output in it, on every host.
#[test]
fn an_outcome_is_reported_as_json() {
    let src = "fn main() {\n    print(\"hi\")\n}\n";
    for flags in [&["--outcome"][..], &["--outcome", "--spawn"]] {
        let (out, err, code) = run(flags, src);
        assert_eq!(code, 0, "{flags:?}: {err}");
        assert!(out.contains("\"status\":\"exited\""), "{out}");
        assert!(out.contains("\"stdout\":\"hi"), "{out}");
    }
}

#[test]
fn the_run_cache_runs_an_unchanged_program_again() {
    if !cfg!(any(windows, target_os = "linux")) {
        return;
    }
    let dir = std::env::temp_dir().join(format!("pelago-cache-test-{}", std::process::id()));
    let cache = dir.join("cache");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("prog.pel");
    let run = |text: &str, extra: &[&str]| {
        std::fs::write(&src, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--cache", "--timings"])
            .args(extra)
            .arg(&src)
            .env("PELAGO_CACHE_DIR", &cache)
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code(),
        )
    };
    // Executables only: the `.pmir` files of the module cache are in a folder of their own.
    let entries = || {
        let read = std::fs::read_dir(&cache).unwrap();
        read.filter(|e| e.as_ref().unwrap().path().is_file())
            .count()
    };
    let first = "fn main() {\n  print(\"one\")\n}\n";
    let (out, err, code) = run(first, &[]);
    assert_eq!((out.as_str(), code), ("one\n", Some(0)), "{err}");
    assert!(!err.contains("cache hit"), "{err}");
    let (out, err, code) = run(first, &[]);
    assert_eq!((out.as_str(), code), ("one\n", Some(0)), "{err}");
    assert!(err.contains("cache hit"), "{err}");
    assert_eq!(entries(), 1);
    // Another source, or a flag that changes the code, is another entry.
    let (out, err, _) = run("fn main() {\n  print(\"two\")\n}\n", &[]);
    assert_eq!(out, "two\n");
    assert!(!err.contains("cache hit"), "{err}");
    let (_, err, _) = run(first, &["--no-opt"]);
    assert!(!err.contains("cache hit"), "{err}");
    assert_eq!(entries(), 3);
    // An outcome is reported for a cached program too.
    let (out, err, _) = run(first, &["--outcome"]);
    assert!(err.contains("cache hit"), "{err}");
    assert!(out.starts_with('{') && out.contains("one"), "{out}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_sandboxed_run_is_limited_and_reports_an_outcome() {
    let dir = std::env::temp_dir().join(format!("pelago-sandbox-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("prog.pel");
    let run = |text: &str, extra: &[&str]| {
        std::fs::write(&src, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--sandbox"])
            .args(extra)
            .arg(&src)
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let out = run("fn main() {\n  print(\"hello\")\n}\n", &[]);
    assert!(out.contains("\"status\":\"exited\",\"code\":0"), "{out}");
    assert!(out.contains("hello"), "{out}");
    let spin = "fn main() {\n  print(\"start\")\n  var n = 0\n  while true {\n    n = (n + 1) % 1000\n  }\n}\n";
    let out = run(spin, &["--fuel=100000"]);
    assert!(
        out.contains("out of fuel") && out.contains("start"),
        "{out}"
    );
    let out = run(spin, &["--timeout-ms=2000"]);
    assert!(out.contains("timed_out") && out.contains("start"), "{out}");
    // Large blocks reach the cap in a few steps; a slow build must not hit the time limit first.
    let big = "fn main() {\n  while true {\n    const p = unsafe { rtAlloc(1000000) }\n  }\n}\n";
    let out = run(big, &["--memory-mb=32"]);
    assert!(out.contains("out of memory"), "{out}");
    let files = "import std.fs\n\nfn main() {\n  print(fs.exists(\"prog.pel\"))\n}\n";
    let out = run(files, &[]);
    assert!(out.contains("the sandbox does not allow"), "{out}");
    let out = run("fn main() {\n  print(missing)\n}\n", &[]);
    assert!(out.contains("\"code\":1") && out.contains("error"), "{out}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_sandboxed_run_cannot_be_escaped_at_compile_time_or_flooded() {
    let dir = std::env::temp_dir().join(format!("pelago-escape-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("prog.pel");
    let target = dir.join("written");
    let run = |text: &str, extra: &[&str]| {
        std::fs::write(&src, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--sandbox"])
            .args(extra)
            .arg(&src)
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    // `meta` code runs while compiling: it may not touch files either.
    let path = target.display().to_string().replace('\\', "/");
    let meta = format!(
        "import std.fs\n\nmeta fn steal() -> int {{\n  switch fs.writeText(\"{path}\", \"x\") {{\n    case ok(_): 1\n    case err(_): 2\n  }}\n}}\nconst X = meta steal()\nfn main() {{\n  print(X)\n}}\n"
    );
    let (out, _) = run(&meta, &[]);
    assert!(out.contains("the sandbox does not allow"), "{out}");
    assert!(!target.exists());
    // Standard error counts as output and does not pile up in the child.
    let flood =
        "fn main() {\n  unsafe {\n    const p = rtAlloc(100000)\n    while true { rtOsWrite(2, p, 100000) }\n  }\n}\n";
    let (out, _) = run(flood, &["--max-output=1000"]);
    assert!(out.contains("output_limit"), "{out}");
    // A misspelled limit is refused, not ignored.
    let (out, err) = run("fn main() {}\n", &["--fule=5"]);
    assert!(
        out.is_empty() && err.contains("unknown option"),
        "{out}{err}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn compile_time_code_may_read_files_and_not_change_them() {
    let dir = std::env::temp_dir().join(format!("pelago-meta-files-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let at = dir.display().to_string().replace('\\', "/");
    std::fs::write(dir.join("data.txt"), "hello").unwrap();
    let src = dir.join("prog.pel");
    let run = |body: &str| {
        let text = format!(
            "import std.fs\n\nmeta fn act() -> int {{\n  {body}\n}}\nconst X = meta act()\nfn main() {{\n  print(X)\n}}\n"
        );
        std::fs::write(&src, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--interp"])
            .arg(&src)
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (out, err) = run(&format!(
        "switch fs.readText(\"{at}/data.txt\") {{\n    case ok(s): s.len()\n    case err(_): -1\n  }}"
    ));
    assert_eq!(out, "5\n", "{err}");
    for change in [
        format!("switch fs.writeText(\"{at}/new.txt\", \"x\") {{\n    case ok(_): 1\n    case err(_): 2\n  }}"),
        format!("switch fs.removeFile(\"{at}/data.txt\") {{\n    case ok(_): 1\n    case err(_): 2\n  }}"),
        format!("switch fs.createDirs(\"{at}/sub\") {{\n    case ok(_): 1\n    case err(_): 2\n  }}"),
        format!("switch fs.rename(\"{at}/data.txt\", \"{at}/moved.txt\") {{\n    case ok(_): 1\n    case err(_): 2\n  }}"),
    ] {
        let (_, err) = run(&change);
        assert!(err.contains("may not change files"), "{change}: {err}");
    }
    let mut left: Vec<String> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    left.sort();
    assert_eq!(left, ["data.txt", "prog.pel"]);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The library's test programs print under the tiered runtime what they are expected to print. On the
/// hosts other than Linux, whose engine the compiler's own tests check program by program.
#[test]
#[cfg(any(windows, all(target_os = "macos", target_arch = "aarch64")))]
fn the_library_tests_agree_under_the_tiered_runtime() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut failed = Vec::new();
    for dir in ["core/tests", "std/tests"] {
        for entry in std::fs::read_dir(root.join(dir)).unwrap() {
            let file = entry.unwrap().path();
            if file.extension().is_none_or(|e| e != "pel") {
                continue;
            }
            let want = std::fs::read_to_string(file.with_extension("out")).unwrap_or_default();
            let stops = file.with_extension("stops").exists();
            for tier in ["--tier=1", "--tier=auto"] {
                let o = Command::new(env!("CARGO_BIN_EXE_pelago"))
                    .args(["run", tier])
                    .arg(&file)
                    .env("PELAGO_TIER2_AFTER", "2")
                    .env("PELAGO_OSR_AFTER", "100")
                    // Another test of this process sets it, and `env_set.pel` starts without it.
                    .env_remove("PELAGO_ENV_TEST_A")
                    .output()
                    .unwrap();
                let out = String::from_utf8_lossy(&o.stdout);
                if out != want || o.status.success() == stops {
                    failed.push(format!(
                        "{} {tier}: {:?}\n{out}{}",
                        file.display(),
                        o.status,
                        String::from_utf8_lossy(&o.stderr)
                    ));
                }
            }
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// A measured run guides a build, which does what the plain one does.
#[test]
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn a_profile_guides_a_build() {
    let dir = std::env::temp_dir().join(format!("pelago-pgo-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("p.pel"),
        "fn mix(a: int, b: int) -> int = (a * 31 + b) % 1000003\n\nfn main() {\n    var h = 1\n    \
         for i in 0..5000 { h = mix(h, i) }\n    print(h)\n}\n",
    )
    .unwrap();
    let pelago = |args: &[&str]| {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        (
            String::from_utf8_lossy(&o.stdout).into_owned(),
            String::from_utf8_lossy(&o.stderr).into_owned(),
            o.status.code(),
        )
    };
    let (measured, err, code) = pelago(&["run", "--profile-out=p.prof", "p.pel"]);
    assert_eq!(code, Some(0), "{err}");
    let profile = std::fs::read_to_string(dir.join("p.prof")).unwrap();
    assert!(profile.contains("\tmain\tmix\n"), "{profile}");
    let (_, err, code) = pelago(&["build", "--profile-use=p.prof", "-o", "p", "p.pel"]);
    assert_eq!(code, Some(0), "{err}");
    let built = std::process::Command::new(dir.join("p")).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&built.stdout), measured);
    std::fs::write(dir.join("bad.prof"), "nonsense\n").unwrap();
    let (_, err, code) = pelago(&["build", "--profile-use=bad.prof", "-o", "p", "p.pel"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("not a profile"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every thread and every use of a module `const` lock or atomic sees the same one.
#[test]
fn a_module_const_lock_is_one_value() {
    let src = "struct stats { hits: atomic; log: lock<list<int>> }\nconst all = stats { hits: atomic(0), log: lock<list<int>>([]) }\nconst names = lock<list<string>>([])\nfn add() {\n    all.hits.add(2)\n    all.log.with(x ~> { x.push!(1) })\n    names.with(x ~> { x.push!(\"a\" + \"b\") })\n}\nfn main() {\n    workers(4)\n    scope s {\n        for k in 0..8 {\n            s.spawn(() ~> { for i in 0..500 { add() } })\n        }\n    }\n    print(all.hits.load(), all.log.with(x ~> x.len()), names.with(x ~> x.len()))\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(out, "8000 4000 4000\n", "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// Threads changing the environment and reading standard input at once do not tear either.
#[test]
fn the_environment_and_stdin_hold_up_to_threads() {
    let src = "import std.env\nimport std.io\n\nfn churn(k: int) {\n    for i in 0..600 {\n        const r = env.set(\"V#(k)_#(i % 40)\", \"value #(i)\")\n        const x = env.get(\"V#(k)_1\") ?? \"\"\n        if i % 500 == 0 { const n = env.vars().len() }\n    }\n}\n\nfn main() {\n    workers(4)\n    scope s {\n        for k in 0..4 {\n            s.spawn(() ~> churn(k))\n        }\n        for k in 0..3 {\n            s.spawn(() ~> {\n                while io.readLine() is ok(some(line)) {\n                    if line.len() != 20 { print(\"torn\", line.len()) }\n                }\n            })\n        }\n    }\n    print(env.get(\"V0_1\") ?? \"?\")\n}\n";
    let input = "abcdefghij0123456789\n".repeat(5000);
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], &input);
        assert_eq!(out, "value 561\n", "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// Threads that reach a module value first all see it finished.
#[test]
fn a_module_value_is_made_before_any_thread_reads_it() {
    let src = "fn make() -> string {\n    var s = \"\"\n    for i in 0..20000 { s = \"x#(i)\" }\n    \"ready \" + s\n}\n\nconst name = lock(make())\n\nfn main() {\n    workers(4)\n    scope s {\n        for k in 0..8 {\n            s.spawn(() ~> {\n                name.with(n ~> { if n.len() != 12 { print(\"saw\", n.len()) } })\n            })\n        }\n    }\n    name.with(n ~> print(n))\n}\n";
    for flags in args_modes() {
        let (out, err, code) = run_with(flags, src, &[], "");
        assert_eq!(out, "ready x19999\n", "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// `build --jit`: the executable compiles its program when it starts and behaves as a built one does.
#[cfg(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    all(windows, any(target_arch = "x86_64", target_arch = "aarch64")),
))]
#[test]
fn a_jit_executable_behaves_as_a_built_one() {
    let dir = std::env::temp_dir().join(format!("pelago-jit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("p.pel"),
        "import std.env\nimport std.os\n\nfn work(n: int) -> int {\n    var s = 0\n    for i in 0..n { s += i % 7 }\n    s\n}\n\nfn main(args: [string]) {\n    print(\"#(args[1])\")\n    print(\"#(env.get(\"GREETING\"))\")\n    var t = 0\n    for i in 0..3000 { t += work(i) }\n    print(t)\n    os.exit(3)\n}\n",
    )
    .unwrap();
    let exe = |name: &str| dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let build = |args: &[&str]| {
        let o = std::process::Command::new(env!("CARGO_BIN_EXE_pelago"))
            .arg("build")
            .args(args)
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    };
    build(&["-o", exe("aot").to_str().unwrap(), "p.pel"]);
    build(&["--jit", "-o", exe("jit").to_str().unwrap(), "p.pel"]);
    let ran = |name: &str, noisy: bool| {
        let mut c = std::process::Command::new(exe(name));
        c.arg("two words").env("GREETING", "hey");
        // The compiler's debugging variables are not the program's to obey.
        if noisy {
            c.env("PELAGO_MIR_DUMP", "1").env("PELAGO_REG_LIMIT", "1");
        }
        let o = c.output().unwrap();
        (
            String::from_utf8_lossy(&o.stdout).into_owned(),
            o.status.code(),
        )
    };
    let built = ran("aot", false);
    assert_eq!(built.1, Some(3));
    assert_eq!(ran("jit", false), built);
    assert_eq!(ran("jit", true), built);
    let _ = std::fs::remove_dir_all(&dir);
}

/// macOS: the engine runs a program that does not use arguments or files.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn a_jit_executable_runs_on_macos() {
    let dir = std::env::temp_dir().join(format!("pelago-jit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("p.pel"),
        "fn work(n: int) -> int {\n    var s = 0\n    for i in 0..n { s += i % 7 }\n    s\n}\n\nfn main() {\n    var t = 0\n    for i in 0..3000 { t += work(i) }\n    print(t)\n}\n",
    )
    .unwrap();
    let built = std::process::Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "--jit", "-o", "p", "p.pel"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let o = std::process::Command::new(dir.join("p")).output().unwrap();
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&o.stdout), "13483502\n");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn unsigned_integers_convert_to_floats_with_their_value() {
    let src = r#"fn f8(a: uint8) -> float64 = a to float64
fn f16(a: uint16) -> float64 = a to float64
fn f32(a: uint32) -> float64 = a to float64
fn f64u(a: uint64) -> float64 = a to float64
fn g64(a: uint64) -> float32 = a to float32
fn i8_(a: int8) -> float64 = a to float64
fn main() {
    print(f8(203), f16(60000), f32(4000000000), f64u(18000000000000000000), i8_(-5))
    print(f64u(9223372036854775808), f64u(9223372036854776833), f64u(18446744073709551615), g64(9223372586610589697), f64u(7))
}
"#;
    let want = "203 60000 4000000000 18000000000000000000 -5\n9223372036854776000 9223372036854778000 18446744073709552000 9223373000000000000 7\n";
    for flags in [["--interp"], ["--native"]] {
        let (out, err, code) = run_with(&flags, src, &[], "");
        assert_eq!(out, want, "{flags:?}: {err}");
        assert_eq!(code, 0, "{err}");
    }
}

#[test]
fn temporary_texts_inside_an_else_are_dropped_each_time() {
    let src = r#"fn text() -> string {
    var s = ""
    s.pushByte!(65 to byte)
    s
}

fn size(s: str) -> int = s.len()

fn main() {
    var n = 0
    if n > 0 { print(n) } else if n == 0 {
        while n < 10 {
            const k = size(text())
            n += k
        }
        var m = 0
        while m < 10 {
            m += 1
            n += size(text())
        }
        for _ of 0..10 { n += size(text()) }
    }
    print(n)
}
"#;
    let dir = std::env::temp_dir().join(format!("pelago-else-temps-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("t.pel");
    std::fs::write(&file, src).unwrap();
    for how in ["--interp", "--native"] {
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", how, "--leak-check"])
            .arg(&file)
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout), "30\n", "{how}");
        assert!(
            out.status.success(),
            "{how}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_void_body_that_is_one_expression_still_reports_success() {
    let src = r#"fn fails(n: int) -> void ! string {
    if n > 0 { return err("bad number #n, long enough to be on the heap") }
}

fn pick(n: int) -> void ! string = n > 0 ? fails(n) : fails(0)
fn branch(n: int) -> void ! string = if n > 0 { fails(n) } else { fails(0) }
fn arms(n: int) -> void ! string = switch n {
    case 0: fails(0)
    case _: fails(n)
}
fn direct(n: int) -> void ! string = fails(n)

fn show(r: void ! string) {
    switch r { case ok(_): print("ok") case err(e): print(e) }
}

fn main() {
    for n of [2, 0, 3, 0] {
        show(pick(n))
        show(branch(n))
        show(arms(n))
        show(direct(n))
    }
}
"#;
    let want: String = [2, 0, 3, 0]
        .iter()
        .map(|&n| match n {
            0 => "ok\n".repeat(4),
            _ => format!("bad number {n}, long enough to be on the heap\n").repeat(4),
        })
        .collect();
    for flags in [["--interp", "--leak-check"], ["--native", "--leak-check"]] {
        let (out, err, code) = run_with(&flags, src, &[], "");
        assert_eq!(out, want, "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}: {err}");
        assert!(!err.contains("leaked"), "{flags:?}: {err}");
    }
}

/// Leaving with `?` half-way through building a value drops the parts already made.
#[test]
fn a_value_left_unfinished_drops_its_parts() {
    let src = "struct p {\n    a: string\n    b: string\n}\nfn make(ok_: bool) -> string ! string {\n    if ok_ { return ok(\"aaaaaaaaaaaaaaaaaaaaaaaa\" + \"!\") }\n    err(\"no\")\n}\nfn two(sink a: string, sink b: string) {}\nfn tup() -> int ! string { const t = (make(true)?, make(false)?)\n    ok(1) }\nfn args() -> int ! string { two(sink make(true)?, sink make(false)?)\n    ok(1) }\nfn list() -> int ! string { const t = [make(true)?, make(false)?]\n    ok(1) }\nfn strukt() -> int ! string { const t = p { a: make(true)?, b: make(false)? }\n    ok(1) }\nfn interp() -> int ! string { const t = \"#(make(true)?) #(make(false)?)\"\n    ok(1) }\nfn cat() -> int ! string { const t = (make(true)? + \"x\") + make(false)?\n    ok(1) }\nfn both(a: string, b: string) {}\nfn lent() -> int ! string { both(make(true)?, make(false)?)\n    ok(1) }\nfn variant() -> int ! string { const t: (string, string)? = (make(true)?, make(false)?)\n    ok(1) }\nobj o {\n    n: string\n    m: string\n}\nfn objlit() -> int ! string {\n    const t = o { n: make(true)?, m: make(false)? }\n    ok(1)\n}\nfn mapl() -> int ! string {\n    const t = map { make(true)?: make(true)?, make(true)? + \"2\": make(false)?}\n    ok(1)\n}\nfn spread() -> int ! string {\n    const a = [make(true)?]\n    const t = [make(true)?, ...a, make(false)?]\n    ok(1)\n}\nfn nested() -> int ! string {\n    const t = [(make(true)?, [make(true)?, make(true)?]), (make(true)?, [make(false)?])]\n    ok(1)\n}\nfn loops() -> int ! string {\n    for i in 0..50 {\n        const t = [make(true)?, i == 40 ? make(false)? : make(true)?]\n    }\n    ok(1)\n}\nfn main() {\n    switch tup() { case ok(_): {} case err(e): print(e) }\n    switch args() { case ok(_): {} case err(e): print(e) }\n    switch list() { case ok(_): {} case err(e): print(e) }\n    switch strukt() { case ok(_): {} case err(e): print(e) }\n    switch interp() { case ok(_): {} case err(e): print(e) }\n    switch variant() { case ok(_): {} case err(e): print(e) }\n    switch objlit() { case ok(_): {} case err(e): print(e) }\n    switch mapl() { case ok(_): {} case err(e): print(e) }\n    switch spread() { case ok(_): {} case err(e): print(e) }\n    switch nested() { case ok(_): {} case err(e): print(e) }\n    switch loops() { case ok(_): {} case err(e): print(e) }\n    print(\"done\")\n}\n";
    for flags in args_modes() {
        let mut flags = flags.to_vec();
        flags.push("--leak-check");
        let (out, err, code) = run_with(&flags, src, &[], "");
        assert_eq!(
            out, "no\nno\nno\nno\nno\nno\nno\nno\nno\nno\nno\ndone\n",
            "{flags:?}: {err}"
        );
        assert!(!err.contains("leaked"), "{flags:?}: {err}");
        assert_eq!(code, 0, "{flags:?}");
    }
}

/// Output is written, or the program can tell that it was not: a full device fails `flush` and the exit status,
/// and a descriptor that would block is waited for.
#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn output_that_cannot_be_written_is_not_lost_silently() {
    use std::io::Read;
    use std::os::unix::net::UnixStream;
    use std::process::Stdio;
    let dir = std::env::temp_dir().join(format!("pelago-run-cli-out-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let build = |name: &str, src: &str| {
        let file = dir.join(format!("{name}.pel"));
        std::fs::write(&file, src).unwrap();
        let exe = dir.join(name);
        let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .arg("build")
            .arg("-o")
            .arg(&exe)
            .arg(&file)
            .output()
            .unwrap();
        assert!(built.status.success(), "{built:?}");
        exe
    };
    let full = || {
        Stdio::from(
            std::fs::OpenOptions::new()
                .write(true)
                .open("/dev/full")
                .unwrap(),
        )
    };

    let many = build(
        "many",
        "fn main() {\n    for i of 0..200000 { print(\"line #i\") }\n}\n",
    );
    let status = Command::new(&many).stdout(full()).status().unwrap();
    assert_eq!(status.code(), Some(1));

    let flush = build(
        "flush",
        "use std.io\nuse std.os\n\nfn main() {\n    print(\"hello\")\n    var out = io.stdout()\n    \
         switch out.flush!() {\n        case ok(_): os.exit(0)\n        case err(_): os.exit(7)\n    }\n}\n",
    );
    let status = Command::new(&flush).stdout(full()).status().unwrap();
    assert_eq!(status.code(), Some(7));

    // A socket that is non-blocking and not read at first answers "would block".
    let (mut reader, writer) = UnixStream::pair().unwrap();
    writer.set_nonblocking(true).unwrap();
    let mut command = Command::new(&many);
    command.stdout(Stdio::from(std::os::fd::OwnedFd::from(writer)));
    let mut child = command.spawn().unwrap();
    drop(command); // the parent's copy of the writing end, so that the reader sees the end
    std::thread::sleep(std::time::Duration::from_millis(300));
    let mut out = String::new();
    reader.read_to_string(&mut out).unwrap();
    assert_eq!(out.lines().count(), 200000);
    assert!(child.wait().unwrap().success());
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[test]
fn an_outcome_is_reported_when_child_signals_are_ignored() {
    use std::os::unix::process::CommandExt;
    extern "C" {
        fn signal(sig: i32, handler: usize) -> usize;
    }
    let dir = std::env::temp_dir().join(format!("pelago-run-cli-chld-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.pel");
    std::fs::write(&file, "fn main() {\n    print(\"hello\")\n}\n").unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_pelago"));
    command
        .args(["run", "--outcome"])
        .arg(&file)
        .stdout(std::process::Stdio::piped());
    // SAFETY: `signal` is safe to call between fork and exec. 17 is SIGCHLD, 1 is SIG_IGN.
    unsafe {
        command.pre_exec(|| {
            signal(17, 1);
            Ok(())
        });
    }
    let mut child = command.spawn().unwrap();
    let started = std::time::Instant::now();
    while child.try_wait().unwrap().is_none() {
        if started.elapsed().as_secs() > 60 {
            let _ = child.kill();
            panic!("the run never returned");
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let out = child.wait_with_output().unwrap();
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("hello"),
        "{out:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// What `security trust-settings-export` writes, read for the certificates never to be trusted.
#[test]
fn x509_reads_denied_roots_from_trust_settings() {
    let src = r#"import std.x509

fn main() {
    const plist = "<key>trustList</key>\n<dict>\n<key>0123456789ABCDEF0123456789ABCDEF01234567</key>\n<dict>\n<key>kSecTrustSettingsResult</key>\n<integer>3</integer>\n</dict>\n<key>1111111111111111111111111111111111111111</key>\n<dict>\n<key>kSecTrustSettingsResult</key>\n<integer>1</integer>\n</dict>\n</dict>\n"
    print(x509.deniedInTrustSettings(plist))
}
"#;
    let (out, err, code) = run_with(&["--native"], src, &[], "");
    assert_eq!(code, 0, "{out}{err}");
    assert_eq!(out, "[\"0123456789abcdef0123456789abcdef01234567\"]\n");
}
