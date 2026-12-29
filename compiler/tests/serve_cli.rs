//! `pelago serve`: requests on standard input, answers on standard output.

use pelago::lsp::json::Json;
use std::io::Write;
use std::process::{Command, Stdio};

/// Sends the lines to one server and returns its answers.
fn serve(lines: &[String]) -> Vec<Json> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("serve")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = child.stdin.take().unwrap();
    for line in lines {
        writeln!(input, "{line}").unwrap();
    }
    drop(input);
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success());
    String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .map(|l| Json::parse(l).unwrap())
        .collect()
}

fn field<'a>(answer: &'a Json, key: &str) -> &'a str {
    answer
        .get(key)
        .and_then(Json::str)
        .unwrap_or_else(|| panic!("no `{key}` in {}", answer.dump()))
}

fn status(answer: &Json) -> Option<i64> {
    answer.get("status").and_then(Json::int)
}

/// A directory with the programs of one test.
fn project(name: &str, files: &[(&str, &str)]) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("pelago-serve-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for (file, text) in files {
        std::fs::write(dir.join(file), text).unwrap();
    }
    dir
}

fn request(id: u32, dir: &std::path::Path, args: &str, rest: &str) -> String {
    let dir = Json::Str(dir.display().to_string()).dump();
    format!(r#"{{"id":{id},"cwd":{dir},"args":{args}{rest}}}"#)
}

#[test]
fn requests_are_answered_in_order() {
    let dir = project(
        "order",
        &[
            ("hello.pel", "fn main() {\n    print(\"hello\")\n}\n"),
            ("wrong.pel", "fn main() {\n    const x: int = \"no\"\n}\n"),
        ],
    );
    let answers = serve(&[
        request(1, &dir, r#"["run","hello.pel"]"#, ""),
        request(2, &dir, r#"["check","wrong.pel"]"#, ""),
        request(3, &dir, r#"["run","--interp","hello.pel"]"#, ""),
        r#"{"id":4,"args":["serve"]}"#.to_string(),
        "not json".to_string(),
        request(6, &dir, r#"["run","hello.pel"]"#, ""),
    ]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(answers.len(), 6);
    assert_eq!(field(&answers[0], "stdout"), "hello\n");
    assert_eq!(status(&answers[0]), Some(0));
    assert_eq!(status(&answers[1]), Some(1));
    assert!(field(&answers[1], "stderr").contains("wrong.pel:2:"));
    assert_eq!(field(&answers[2], "stdout"), "hello\n");
    assert!(field(&answers[3], "error").contains("must start with"));
    assert_eq!(answers[4].get("id"), Some(&Json::Null));
    assert_eq!(answers[5].get("id").and_then(Json::int), Some(6));
    assert_eq!(field(&answers[5], "stdout"), "hello\n");
}

#[test]
fn a_program_gets_its_input_and_its_time_limit() {
    let echo =
        "import std.io\n\nfn main() -> void ! io_error {\n    print(\"got #(io.readAll()?)\")\n}\n";
    // It sleeps instead of spinning: where `run` interprets (macOS), a busy loop reaches the
    // interpreter's step limit and ends by itself, on a fast machine before the time limit.
    let wait = "import std.time\n\nfn main() {\n    while true {\n        time.sleep(time.seconds(1))\n    }\n}\n";
    let dir = project("input", &[("echo.pel", echo), ("wait.pel", wait)]);
    let answers = serve(&[
        request(1, &dir, r#"["run","echo.pel"]"#, r#","stdin":"a line\n""#),
        request(2, &dir, r#"["run","wait.pel"]"#, r#","timeout_ms":3000"#),
        request(3, &dir, r#"["run","echo.pel"]"#, r#","stdin":"again\n""#),
    ]);
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(field(&answers[0], "stdout"), "got a line\n\n");
    assert_eq!(answers[1].get("timed_out"), Some(&Json::Bool(true)));
    assert_eq!(answers[1].get("status"), Some(&Json::Null));
    assert_eq!(field(&answers[2], "stdout"), "got again\n\n");
}
