//! `std.net` sockets through the real binary, over the loopback interface: the interpreter has no sockets, so the
//! programs are built and run.

use std::process::Command;

const PROGRAM: &str = r#"
import std.io
import std.net.ip
import std.net.tcp
import std.net.udp

fn anyPort() -> ip.endpoint = ip.endpoint { address: ip.localhost(), port: 0 }

fn serve(sink server: tcp.listener, clients: int) -> void ! io_error {
    var s = server
    for _ of 0..clients {
        var peer = s.accept!()?
        var got: [byte; 5] = [0; 5]
        io.readExact(inout peer, got[..]!)?
        io.writeAll(inout peer, got[..])?
    }
}

fn stream() -> void ! io_error {
    const server = tcp.listen(anyPort())?
    const at = server.local()?
    const task = spawn([sink server] () ~> serve(server!!, 3).isOk())
    for _ of 0..3 {
        var c = tcp.connect(at)?
        io.writeAll(inout c, "hello".bytes().toList())?
        var back: [byte; 5] = [0; 5]
        io.readExact(inout c, back[..]!)?
        print(back[0], back[4], c.peer()? == at)
    }
    print(task.join!!())
}

/// Far more than the system buffers, so both sides have to wait for each other.
fn bulk() -> void ! io_error {
    const total = 8388608
    var server = tcp.listen(anyPort())?
    const at = server.local()?
    const task = spawn([sink at] () ~> send(at, total).isOk())
    var peer = server.accept!()?
    var buf: [byte; 4096] = [0; 4096]
    var seen = 0
    while true {
        const n = peer.read!(buf[..]!)?
        if n == 0 { break }
        seen += n
    }
    print(seen, task.join!!())
}

fn send(at: ip.endpoint, total: int) -> void ! io_error {
    var c = tcp.connect(at)?
    var block: [byte] = []
    for _ of 0..65536 { block.push!(7) }
    for _ of 0..total / 65536 { io.writeAll(inout c, block)? }
    c.finish!()?
}

fn datagrams() -> void ! io_error {
    var a = udp.bind(anyPort())?
    var b = udp.bind(anyPort())?
    a.sendTo!("ping".bytes().toList(), b.local()?)?
    var buf: [byte; 64] = [0; 64]
    const (n, from) = b.receiveFrom!(buf[..]!)?
    print(n, from == a.local()?)
    b.timeout!(50)
    switch b.receiveFrom!(buf[..]!) {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.timedOut)
    }
}

fn refused() {
    switch tcp.connect(ip.endpoint { address: ip.localhost(), port: 1 }) {
        case ok(_): print("unexpected")
        case err(_): print("refused")
    }
}

fn all() -> void ! io_error {
    stream()?
    bulk()?
    datagrams()?
    refused()
}

fn main() {
    switch all() {
        case ok(_): print("done")
        case err(e): print(e)
    }
}
"#;

const OUTPUT: &str =
    "104 111 true\n104 111 true\n104 111 true\ntrue\n8388608 true\n4 true\ntrue\nrefused\ndone\n";

#[test]
fn sockets_over_loopback() {
    let dir = std::env::temp_dir().join(format!("pelago-net-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("prog.pel"), PROGRAM).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "prog.pel"])
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    assert_eq!(text, OUTPUT, "{}", String::from_utf8_lossy(&out.stderr));
}
