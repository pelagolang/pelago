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
    } else if x.method == "POST" && parts.len() == 1 && parts[0] == "echo" {
        const body = x.readAll!()?
        x.send!(201, "application/octet-stream", body)?
    } else if parts.len() == 1 && parts[0] == "fail" {
        const bad = url.parse("x")?
    } else if parts.len() == 1 && parts[0] == "count" {
        var buf: [byte; 3] = [0; 3]
        var total = 0
        var reads = 0
        while true {
            const n = x.read!(buf[..]!)?
            if n == 0 { break }
            total += n
            reads += 1
        }
        x.start!(200, "text/plain")?
        io.writeText(inout x, "#total ")?
        io.writeText(inout x, "#reads")?
        x.finish!()?
    } else if parts.len() == 1 && parts[0] == "moved" {
        x.response.set!("location", "/")?
        x.send!(302, "", [])?
    } else if parts.len() == 1 && parts[0] == "loop" {
        x.response.set!("location", "loop")?
        x.send!(307, "", [])?
    } else {
        x.text!(404, "not found")?
    }
}

fn run(sink srv: http.server) -> bool {
    var s = srv
    s.serve!((x!) ~> route(inout x), 11).isOk()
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
    const s1 = c.post("#at/count", "text/plain", "0123456789".bytes().toList())?
    print(s1.text()?, s1.headers.get("transfer-encoding"))
    const s2 = c.post("#at/moved", "text/plain", "x".bytes().toList())?
    print(s2.status, s2.text()?, s2.url.endsWith("/"))
    switch c.get("#at/loop") {
        case ok(r): print("unexpected")
        case err(e): print(e.kind == http.http_kind.tooManyRedirects)
    }
}


fn joinBytes(head: str, tail: str) -> [byte] {
    var out: [byte] = head.bytes().toList()
    out.push!(129 to byte)
    for b of tail.bytes() { out.push!(b) }
    out
}

fn bytes(at: ip.endpoint, request: [byte]) -> void ! error {
    var c = tcp.connect(at)?
    io.writeAll(inout c, request[..])?
    var all = io.readToEnd(inout c)?
    var line = ""
    for b of all {
        if (b to int) == 13 { break }
        line.pushByte!(b)
    }
    print(line)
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
    raw(at, "POST /echo HTTP/1.1\r\nhost: a\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n2\r\nhi\r\n0\r\n\r\n")?
    /// Bytes that are not UTF-8 in a header and in a trailer are refused; the server goes on.
    bytes(at, joinBytes("GET / HTTP/1.1\r\nhost: a\r\nx: ", "\r\n\r\n"))?
    bytes(
        at,
        joinBytes(
            "POST /echo HTTP/1.1\r\nhost: a\r\ntransfer-encoding: chunked\r\n\r\n0\r\nx: ",
            "\r\n\r\n",
        ),
    )?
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

/// A server with no connection count ends when stopped, though a client still holds a connection.
fn stopped() -> void ! error {
    var srv = http.listen(ip.endpoint { address: ip.localhost(), port: 0 })?
    const at = "http://#(srv.local()?)/"
    const stop = srv.stopper()
    const task = spawn([sink srv] () ~> run3(srv!!))
    const c = http.newClient()
    const r = c.get(at)?
    print(r.status)
    stop.stop()
    print(task.join!!())
}

fn run3(sink srv: http.server) -> bool {
    var s = srv
    s.serve!(route, 0).isOk()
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
    stopped()?
    print("done")
}
"##;

const WANT: &str = "200 hello
201 body here some(\"application/octet-stream\")
404
404 500
true
10 4 some(\"chunked\")
200 hello true
true
HTTP/1.1 400 Bad Request
HTTP/1.1 400 Bad Request
HTTP/1.1 400 Bad Request
HTTP/1.1 400 Bad Request
HTTP/1.1 413 Content Too Large
HTTP/1.1 201 Created
HTTP/1.1 400 Bad Request
HTTP/1.1 500 Internal Server Error
true
20
true
200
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

/// A test authority and a certificate for localhost signed by it, both valid for a hundred years.
const AUTHORITY: &str = r#"-----BEGIN CERTIFICATE-----
MIIBpzCCAU2gAwIBAgIUTTm+lP2O6sdCuoAcpDCM7WqeATowCgYIKoZIzj0EAwIw
IDEeMBwGA1UEAwwVcGVsYWdvIHRlc3QgYXV0aG9yaXR5MCAXDTI2MTIyOTAwNTky
MVoYDzIxMjYxMjA1MDA1OTIxWjAgMR4wHAYDVQQDDBVwZWxhZ28gdGVzdCBhdXRo
b3JpdHkwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAARAQGZbmy7cDp1QcakmsOPM
fYdiqVujP2WtbvMuzBS9fXpB/GahRFXUkh698usiYzeL5pvoflm1T4ipv1El2fLE
o2MwYTAdBgNVHQ4EFgQUON/ntN8/E6g6wskiwskMFlmciNswHwYDVR0jBBgwFoAU
ON/ntN8/E6g6wskiwskMFlmciNswDwYDVR0TAQH/BAUwAwEB/zAOBgNVHQ8BAf8E
BAMCAgQwCgYIKoZIzj0EAwIDSAAwRQIgbb17C/QsAbMi3a44jZWS+wyuCCSMJgb5
rpoF1oCyCJoCIQDrlXG8R6PXTn7wkG8LYqZybbfZQb2CC4RYvvBzKUW3tQ==
-----END CERTIFICATE-----
"#;

const HTTPS: &str = r##"
import std.http
import std.io
import std.net.ip
import std.x509

const CHAIN = "-----BEGIN CERTIFICATE-----\nMIIBxTCCAWugAwIBAgIUa/0vY8pY9plIAt/mui7U9D5nvg0wCgYIKoZIzj0EAwIw\nIDEeMBwGA1UEAwwVcGVsYWdvIHRlc3QgYXV0aG9yaXR5MCAXDTI2MTIyOTAwNTky\nMVoYDzIxMjYxMjA1MDA1OTIxWjAUMRIwEAYDVQQDDAlsb2NhbGhvc3QwWTATBgcq\nhkjOPQIBBggqhkjOPQMBBwNCAATcSSJJhNJS5CMF3cCLE2Na0on/VWaCycgCbMr+\nEsbJDJn8f7MFLbtCEPYoibKcdG+2TgKuHzPFEATntVU9O2dpo4GMMIGJMBoGA1Ud\nEQQTMBGCCWxvY2FsaG9zdIcEfwAAATAJBgNVHRMEAjAAMBMGA1UdJQQMMAoGCCsG\nAQUFBwMBMAsGA1UdDwQEAwIHgDAdBgNVHQ4EFgQUHoaT0wp18mgLXljAV0AlKTL7\nrKMwHwYDVR0jBBgwFoAUON/ntN8/E6g6wskiwskMFlmciNswCgYIKoZIzj0EAwID\nSAAwRQIhAIk368DQWRR7KR9j6VQidS7Y2SyIMg5kZixiBUVqVlJTAiA6YljFnX2j\nHXcoLbvhcGXXszhQNpwjPzGFuRyVHvxlyg==\n-----END CERTIFICATE-----\n"
const KEY = "-----BEGIN PRIVATE KEY-----\nMIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgylr71G05cY3TslVS\nIwYzNp3t43HE+0nkreiayHqEsTyhRANCAATcSSJJhNJS5CMF3cCLE2Na0on/VWaC\nycgCbMr+EsbJDJn8f7MFLbtCEPYoibKcdG+2TgKuHzPFEATntVU9O2dp\n-----END PRIVATE KEY-----\n"

fn route(inout x: http.exchange) -> void ! error {
    x.text!(200, "secret #(x.path)")?
}

fn get(c: http.client, address: str) -> string {
    switch c.get(address) {
        case ok(r):
            switch r.text() {
                case ok(t): "#(r.status) #t"
                case err(_): "not text"
            }
        case err(e): "failed #(e.kind == http.http_kind.badCertificate)"
    }
}

fn run() -> void ! http.http_error {
    var server = http.listenTls(ip.endpoint { address: ip.localhost(), port: 0 }, CHAIN, KEY)?
    const at = server.local()?
    const port = at.port
    const stop = server.stopper()
    scope s {
        s.spawn([sink port, sink stop] () ~> {
            const c = http.newClient()
            /// The same connection twice, then a name the certificate is not for.
            print(get(c, "https://localhost:#port/a"))
            print(get(c, "https://localhost:#port/b"))
            print(get(c, "http://localhost:#port/c"))
            /// A client that trusts nobody refuses the certificate.
            const wary = http.clientTrusting(http.clientDefaults(), x509.roots.empty())
            print(get(wary, "https://localhost:#port/d"))
            stop.stop()
        })
        server.serve!(route, 0)?
    }
}

fn main() {
    switch run() {
        case ok(_): print("done")
        case err(e): print(e)
    }
}
"##;

#[test]
fn https_between_our_client_and_server() {
    let dir = std::env::temp_dir().join(format!("pelago-https-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("p.pel"), HTTPS).unwrap();
    std::fs::write(dir.join("ca.pem"), AUTHORITY).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "--native", "p.pel"])
        .current_dir(&dir)
        .env("SSL_CERT_FILE", dir.join("ca.pem"))
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        text.lines().collect::<Vec<_>>(),
        [
            "200 secret /a",
            "200 secret /b",
            "failed false",
            "failed true",
            "done"
        ],
        "{errors}"
    );
}
