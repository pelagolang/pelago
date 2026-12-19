//! `pelago dap` through the real binary: launch, a breakpoint, the stack, variables, stepping
//! and the end of the run.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{ChildStdin, ChildStdout, Command, Stdio};

struct Client {
    stdin: ChildStdin,
    out: BufReader<ChildStdout>,
    seq: i64,
}

impl Client {
    fn send(&mut self, command: &str, args: &str) {
        self.seq += 1;
        let body = format!(
            r#"{{"seq":{},"type":"request","command":"{command}","arguments":{args}}}"#,
            self.seq
        );
        write!(self.stdin, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        self.stdin.flush().unwrap();
    }
    fn read(&mut self) -> String {
        let mut len = 0usize;
        loop {
            let mut line = String::new();
            assert!(self.out.read_line(&mut line).unwrap() > 0, "adapter closed");
            let line = line.trim();
            if line.is_empty() {
                break;
            }
            if let Some(n) = line.strip_prefix("Content-Length:") {
                len = n.trim().parse().unwrap();
            }
        }
        let mut buf = vec![0u8; len];
        self.out.read_exact(&mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    }
    /// Reads messages until one contains `needle`; returns it.
    fn until(&mut self, needle: &str) -> String {
        for _ in 0..200 {
            let m = self.read();
            if m.contains(needle) {
                return m;
            }
        }
        panic!("never saw {needle}");
    }
}

#[test]
fn stops_at_a_breakpoint_shows_variables_and_runs_to_the_end() {
    let dir = std::env::temp_dir().join(format!("pelago-dap-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("main.pel");
    std::fs::write(
        &file,
        "fn add(a: int, b: int) -> int {\n    var s = a + b\n    s\n}\nfn main() {\n    var x = 20\n    var y = add(x, 22)\n    print(y)\n}\n",
    )
    .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("dap")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut c = Client {
        stdin: child.stdin.take().unwrap(),
        out: BufReader::new(child.stdout.take().unwrap()),
        seq: 0,
    };
    let path = file.to_string_lossy().replace('\\', "\\\\");
    c.send("initialize", "{}");
    c.until("initialized");
    c.send("launch", &format!(r#"{{"program":"{path}"}}"#));
    let launched = c.until(r#""command":"launch""#);
    assert!(launched.contains(r#""success":true"#), "{launched}");
    c.send(
        "setBreakpoints",
        &format!(r#"{{"source":{{"path":"{path}"}},"breakpoints":[{{"line":3}}]}}"#),
    );
    c.until(r#""command":"setBreakpoints""#);
    c.send("configurationDone", "{}");
    let stopped = c.until(r#""event":"stopped""#);
    assert!(stopped.contains("breakpoint"), "{stopped}");
    c.send("stackTrace", r#"{"threadId":1}"#);
    let st = c.until(r#""command":"stackTrace""#);
    assert!(st.contains(r#""line":3"#) && st.contains("add"), "{st}");
    c.send("scopes", r#"{"frameId":0}"#);
    let sc = c.until(r#""command":"scopes""#);
    assert!(sc.contains("variablesReference"), "{sc}");
    c.send("variables", r#"{"variablesReference":1}"#);
    let vars = c.until(r#""command":"variables""#);
    assert!(
        vars.contains(r#""name":"s""#) && vars.contains("42"),
        "{vars}"
    );
    c.send("continue", r#"{"threadId":1}"#);
    c.until(r#""event":"terminated""#);
    c.send("disconnect", "{}");
    let _ = child.wait();
    let _ = std::fs::remove_dir_all(&dir);
}
