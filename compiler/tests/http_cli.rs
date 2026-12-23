//! `std.http` through the real binary, over the loopback interface: the interpreter has no sockets.

use std::process::Command;

const PROGRAM: &str = r##"
import std.http
import std.url
import std.io
import std.net.ip
import std.net.tcp
import std.time

fn route(inout x: http.exchange) -> void ! error {
    const parts = x.pathSegments()
    if x.method == "GET" && parts.len() == 0 {
        x.text!(200, "hello")?
    } else if x.method == "POST" {
        const body = x.readAll!()?
        x.send!(201, "application/octet-stream", body)?
    } else if parts.len() == 1 && parts[0] == "fail" {
        const bad = url.parse("x")?
    } else {
        x.text!(404, "not found")?
    }
}

fn run(sink srv: http.server) -> bool {
    var s = srv
    s.serve!(route, 7).isOk()
}

fn calls(at: string) -> void ! error {
    const c = http.newClient()
    var a = c.get("#at/")?
    print(a.status, a.text()?)
    var b = c.post("#at/echo", "text/plain", "body here".bytes().toList())?
    print(b.status, b.text()?, b.headers.get("content-type"))
    const h = c.head("#at/")?
    print(h.status)
    const n = c.get("#at/nope")?
    const f = c.get("#at/fail")?
    print(n.status, f.status)
    print(c.get("https://x/").isErr())
}


/// Raw requests, to see what the server answers to ones a client never sends.
fn raw(at: ip.endpoint, request: str) -> void ! error {
    var c = tcp.connect(at)?
    io.writeAll(inout c, request.bytes().toList())?
    var all = io.readToEnd(inout c)?
    var line = ""
    for b of all {
        if (b to int) == 13 { break }
        line.pushByte!(b)
    }
    print(line)
}

fn hostile(at: ip.endpoint) -> void ! error {
    raw(at, "GET / HTTP/1.1\r\nhost: a\r\ncontent-length: 3\r\ntransfer-encoding: chunked\r\n\r\n")?
    raw(at, "GET / HTTP/1.1\nhost: a\n\n")?
    raw(at, "GET / HTTP/1.1\r\n\r\n")?
    raw(at, "GET / HTTP/1.1\r\nhost : a\r\n\r\n")?
    raw(at, "POST / HTTP/1.1\r\nhost: a\r\ncontent-length: 2000000\r\n\r\n")?
    raw(at, "POST /x HTTP/1.1\r\nhost: a\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n")?
}


/// Twenty tasks over one client capped at two connections: the server takes only two, so a third would hang.
fn capped() -> void ! error {
    var srv = http.listen(ip.endpoint { address: ip.localhost(), port: 0 })?
    const at = "http://#(srv.local()?)/"
    const task = spawn([sink srv] () ~> run2(srv!!))
    {
        var options = http.clientDefaults()
        options.maxPerHost = 2
        const c = http.clientWith(options)
        const good = atomic(0)
        scope s {
            for _ of 0..20 {
                s.spawn(() ~> {
                    switch c.get(at) {
                        case ok(r): if r.status == 200 { good.add(1) }
                        case err(e): print(e)
                    }
                })
            }
        }
        print(good.load())
    }
    print(task.join!!())
}

fn run2(sink srv: http.server) -> bool {
    var s = srv
    s.serve!(route, 2).isOk()
}

fn main() -> void ! error {
    var srv = http.listen(ip.endpoint { address: ip.localhost(), port: 0 })?
    const where = srv.local()?
    const at = "http://#where"
    const task = spawn([sink srv] () ~> run(srv!!))
    calls(at)?
    hostile(where)?
    print(task.join!!())
    capped()?
    print("done")
}
"##;

const WANT: &str = "200 hello
201 body here some(\"application/octet-stream\")
404
404 500
true
HTTP/1.1 400 Bad Request
HTTP/1.1 400 Bad Request
HTTP/1.1 400 Bad Request
HTTP/1.1 400 Bad Request
HTTP/1.1 413 Content Too Large
HTTP/1.1 201 Created
true
20
true
done
";

#[test]
fn client_and_server_over_loopback() {
    let dir = std::env::temp_dir().join(format!("pelago-http-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("http.pel");
    std::fs::write(&file, PROGRAM).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "--native"])
        .arg(&file)
        .output()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        WANT,
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
