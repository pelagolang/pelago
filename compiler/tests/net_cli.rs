//! `std.net` sockets through the real binary, over the loopback interface: the interpreter has no sockets, so the
//! programs are built and run.

use std::process::Command;

const PROGRAM: &str = r#"
import std.io
import std.net.dns
import std.net.ip
import std.net.tcp
import std.net.udp
import std.time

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
    const got = b.receiveFrom!(buf[..]!)?
    print(got.len, got.from == a.local()?)
    b.deadline!(time.deadline(time.millis(50))?)
    switch b.receiveFrom!(buf[..]!) {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.timedOut)
    }
}

fn refused() {
    switch tcp.connect(ip.endpoint { address: ip.localhost(), port: 1 }) {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.connectionRefused)
    }
}

/// A passed deadline, a taken port, options, and one IPv6 listener serving IPv4.
fn extras() -> void ! io_error {
    /// A machine without IPv6 runs the rest over IPv4.
    const six = tcp.listen(ip.endpoint { address: ip.any6(), port: 0 }).isOk()
    const every = six ? ip.any6() : ip.any()
    /// Whether IPv6 runs here: the test knows what the machine has.
    print("ipv6 #six")
    var server = tcp.listen(ip.endpoint { address: every, port: 0 })?
    const bound = server.local()?
    const port = bound.port
    server.deadline!(time.deadline(time.millis(30))?)
    switch server.accept!() {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.timedOut)
    }
    server.deadline!(none)
    switch tcp.listen(ip.endpoint { address: every, port: port }) {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.addressInUse)
    }
    var four = tcp.connect(ip.endpoint { address: ip.localhost(), port: port })?
    var peer = server.accept!()?
    const first = peer.peer()?
    print(first.address.unmapped() == ip.localhost())
    four.nodelay!(true)?
    four.keepAlive!(time.seconds(30))?
    if six {
        var c = tcp.connect(ip.endpoint { address: ip.localhost6(), port: port })?
        var other = server.accept!()?
        const second = other.peer()?
        print(second.address == ip.localhost6())
    } else {
        print(true)
    }
    four.deadline!(time.deadline(time.millis(30))?)
    var buf: [byte; 4] = [0; 4]
    switch four.read!(buf[..]!) {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.timedOut)
    }
}

/// A DNS server that knows one name: `box.test` is 10.1.2.3 and ::2; everything else does not exist.
fn nameServer(sink socket: udp.socket) -> void ! io_error {
    var s = socket
    for _ of 0..4 {
        var buf: [byte; 512] = [0; 512]
        const packet = s.receiveFrom!(buf[..]!)?
        const n = packet.len
        var out: [byte] = []
        for i of 0..n { out.push!(buf[i]) }
        const known = buf[13] == 98
        const kind = buf[n - 3]
        out[2] = 129
        out[3] = known ? 128 : 131
        if known {
            out[7] = 1
            for b of [192, 12, 0, 0, 0, 1, 0, 0, 0, 60, 0, 0] { out.push!(b.wrapToByte()) }
            out[n + 3] = kind
            if kind == 1 {
                out[n + 11] = 4
                for b of [10, 1, 2, 3] { out.push!(b.wrapToByte()) }
            } else {
                out[n + 11] = 16
                for i of 0..16 { out.push!((i == 15 ? 2 : 0).wrapToByte()) }
            }
        }
        /// Another id first, then a record that runs past the end: neither is taken for the answer.
        if known {
            var other: [byte] = []
            for b of out { other.push!(b) }
            other[0] = other[0] ^ 1
            s.sendTo!(other, packet.from)?
        }
        s.sendTo!(out, packet.from)?
    }
}

/// Replies that are no DNS at all, or cut off in the middle of a record.
fn badServer(sink socket: udp.socket) -> void ! io_error {
    var s = socket
    for _ of 0..2 {
        var buf: [byte; 512] = [0; 512]
        const packet = s.receiveFrom!(buf[..]!)?
        const n = packet.len
        var out: [byte] = []
        for i of 0..n { out.push!(buf[i]) }
        s.sendTo!(out[..3], packet.from)?
        out[2] = 129
        out[3] = 128
        out[7] = 9
        /// A name that points at itself, and then nothing.
        out.push!(192.wrapToByte())
        out.push!(n.wrapToByte())
        s.sendTo!(out, packet.from)?
    }
}

fn hostile() -> void ! io_error {
    const socket = udp.bind(anyPort())?
    const at = socket.local()?
    const task = spawn([sink socket] () ~> badServer(socket!!).isOk())
    switch dns.lookupAt("box.test", at) {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.notFound)
    }
    print(task.join!!())
}

/// A connected pair, a datagram longer than the buffer, and the broadcast switch.
fn connected() -> void ! io_error {
    var a = udp.bind(anyPort())?
    var b = udp.bind(anyPort())?
    a.connect!(b.local()?)?
    b.connect!(a.local()?)?
    a.send!("hello".bytes().toList())?
    var small: [byte; 2] = [0; 2]
    const cut = b.receive!(small[..]!)?
    print(cut.len, cut.truncated, small[0])
    b.send!("ok".bytes().toList())?
    var buf: [byte; 16] = [0; 16]
    const got = a.receive!(buf[..]!)?
    print(got.len, got.truncated)
    a.broadcast!(true)?
    print(true)
}

fn names() -> void ! io_error {
    const socket = udp.bind(anyPort())?
    const at = socket.local()?
    const task = spawn([sink socket] () ~> nameServer(socket!!).isOk())
    print(dns.lookupAt("box.test", at)?)
    switch dns.lookupAt("nope.test", at) {
        case ok(_): print("unexpected")
        case err(e): print(e.kind == io_kind.notFound)
    }
    print(task.join!!())
    print(dns.lookup("127.0.0.1")?)
    const own = dns.lookup("localhost")?
    print(own.len() > 0)
}

/// Both halves of a connection in two tasks, gathered writes larger than the buffers, and waiting idle.
fn halves() -> void ! io_error {
    var server = tcp.listen(anyPort())?
    const at = server.local()?
    var client = tcp.connect(at)?
    var peer = server.accept!()?
    print(client.isIdle())
    peer.writeParts!(["ab".bytes().toList(), [], "cd".bytes().toList()])?
    client.readable!()?
    print(client.isIdle())
    var four: [byte; 4] = [0; 4]
    io.readExact(inout client, four[..]!)?
    print(four[0], four[3])
    const (from, into) = client.split!!()
    const task = spawn([sink into] () ~> big(into!!).isOk())
    var buf: [byte; 4096] = [0; 4096]
    var seen = 0
    var sum = 0
    while seen < 3000003 {
        const n = peer.read!(buf[..]!)?
        for i of 0..n { sum += buf[i] to int }
        seen += n
    }
    print(seen, sum, task.join!!())
    print(peer.read!(buf[..]!)?)
}

fn big(sink into: tcp.write_half) -> void ! io_error {
    var w = into
    var head: [byte] = []
    for _ of 0..3 { head.push!(2) }
    var body: [byte] = []
    for _ of 0..1000000 { body.push!(1) }
    var tail: [byte] = []
    for _ of 0..2000000 { tail.push!(1) }
    w.writeParts!([head, body, tail])?
}

fn all() -> void ! io_error {
    stream()?
    bulk()?
    datagrams()?
    refused()
    extras()?
    names()?
    halves()?
    hostile()?
    connected()?
}

fn main() {
    switch all() {
        case ok(_): print("done")
        case err(e): print(e)
    }
}
"#;

const OUTPUT: &str =
    "104 111 true\n104 111 true\n104 111 true\ntrue\n8388608 true\n4 true\ntrue\ntrue\nipv6 SIX\ntrue\ntrue\ntrue\ntrue\ntrue\n[10.1.2.3, ::2]\ntrue\ntrue\n[127.0.0.1]\ntrue\ntrue\nfalse\n97 100\n3000003 3000006 true\n0\ntrue\ntrue\n2 true 104\n2 false\ntrue\ndone\n";

/// 500 round trips while 200 other tasks wait for their sockets: each wait must not slow the others down.
const MANY_WAITERS: &str = r#"
import std.io
import std.net.tcp
import std.net.ip

fn main() -> void ! io_error {
    var server = tcp.listen(ip.endpoint { address: ip.v4(127, 0, 0, 1), port: 0 })?
    const at = server.local()?
    var idle: [task<int>] = []
    for _ of 0..200 {
        idle.push!(spawn([sink at] () ~> {
            var s = switch tcp.connect(at) {
                case ok(c): c
                case err(e): {
                    io.eprint("<no connect, code #(e.code)>")
                    switch tcp.connect(at) {
                        case ok(again): {
                            io.eprint("<retry connected>")
                            again
                        }
                        case err(f): {
                            io.eprint("<retry failed, code #(f.code)>")
                            panic("no connect")
                        }
                    }
                }
            }
            var buf: [byte] = [0, 0, 0, 0]
            switch s.read!(buf[..]!) {
                case ok(_): return 1
                case err(_): return 0
            }
        }))
    }
    var held: [tcp.stream] = []
    for _ of 0..200 { held.push!(server.accept!()?) }
    const echo = spawn([sink at] () ~> {
        var s = switch tcp.connect(at) {
            case ok(c): c
            case err(e): {
                io.eprint("<echo no connect, code #(e.code)>")
                panic("no connect")
            }
        }
        var buf: [byte] = [0, 0, 0, 0]
        var n = 0
        while true {
            switch s.read!(buf[..]!) {
                case ok(got): {
                    if got == 0 { return n }
                    switch s.write!(buf[..got]) {
                        case ok(_): n += 1
                        case err(_): return n
                    }
                }
                case err(_): return n
            }
        }
        unreachable()
    })
    var peer = server.accept!()?
    var buf: [byte] = [1, 2, 3, 4]
    for _ of 0..500 {
        peer.write!(buf)?
        const _ = peer.read!(buf[..]!)?
    }
    peer.finish!()?
    print(echo.join!!())
    while held.len() > 0 {
        var s = held.pop!() ?? break
        s.finish!()?
    }
    var total = 0
    while idle.len() > 0 { total += (idle.pop!() ?? break).join!!() }
    print(total)
}
"#;

/// Two tasks wait for a datagram that never comes, one leading the socket wait and one parked behind it, and a
/// third waits for a connection with a deadline far off. Cancelling ends each wait with `interrupted`.
const CANCELLED: &str = r##"
import std.io
import std.net.ip
import std.net.tcp
import std.net.udp
import std.time

fn deaf() -> void ! io_error {
    var socket = udp.bind(ip.endpoint { address: ip.localhost(), port: 0 })?
    var buf: [byte; 8] = [0; 8]
    switch socket.receiveFrom!(buf[..]!) {
        case ok(_): print("a datagram")
        case err(e): print("#(e)")
    }
}

fn nobody() -> void ! io_error {
    var server = tcp.listen(ip.endpoint { address: ip.localhost(), port: 0 })?
    server.deadline!(time.deadline(time.seconds(60))?)
    switch server.accept!() {
        case ok(_): print("a connection")
        case err(e): print("#(e)")
    }
}

fn main() {
    const first = spawn(() ~> deaf().isOk())
    time.sleep(time.millis(20))
    const second = spawn(() ~> deaf().isOk())
    const third = spawn(() ~> nobody().isOk())
    time.sleep(time.millis(20))
    second.cancel()
    print(second.join!!())
    third.cancel()
    print(third.join!!())
    first.cancel()
    print(first.join!!())
}
"##;

/// A read whose time passes leaves the connection usable, and `abort` in one half wakes a read in the other.
const GIVEN_UP: &str = r##"
import std.io
import std.net.ip
import std.net.tcp
import std.time

fn listen_(sink from: tcp.read_half) -> int {
    var r = from
    var buf: [byte; 8] = [0; 8]
    switch r.read!(buf[..]!) {
        case ok(n): return n
        case err(_): return -1
    }
}

fn run() -> void ! io_error {
    var server = tcp.listen(ip.endpoint { address: ip.localhost(), port: 0 })?
    const at = server.local()?
    var client = tcp.connect(at)?
    var peer = server.accept!()?
    var buf: [byte; 8] = [0; 8]
    client.deadline!(time.deadline(time.millis(20))?)
    switch client.read!(buf[..]!) {
        case ok(_): print("data")
        case err(e): print("#(e)".len() > 0)
    }
    client.deadline!(time.deadline(time.seconds(30))?)
    io.writeAll!(peer!, "late".bytes().toList())?
    var four: [byte; 4] = [0; 4]
    io.readExact(inout client, four[..]!)?
    print(four[0])
    var (from, into) = client.split!!()
    const task = spawn([sink from] () ~> listen_(from!!))
    time.sleep(time.millis(20))
    into.abort!()
    print(task.join!!())
}

fn main() {
    switch run() {
        case ok(_): print("done")
        case err(e): print(e)
    }
}
"##;

#[test]
fn a_wait_given_up() {
    for workers in ["", "    print(workers(4))\n"] {
        let program = GIVEN_UP.replace("fn main() {\n", &format!("fn main() {{\n{workers}"));
        let (text, errors) = run("net-given-up", &program);
        assert!(text.ends_with("true\n108\n0\ndone\n"), "{text}{errors}");
    }
}

/// Two waits are cancelled together, round after round. The one told to lead may be giving up at that moment, and
/// the next round's waits must still be watched.
const CANCELLED_TOGETHER: &str = r#"
import std.io
import std.net.ip
import std.net.tcp

fn taker(sink server: tcp.listener) -> bool {
    var l = server
    return l.accept!().isOk()
}

fn reader(sink from: tcp.stream) -> bool {
    var r = from
    var buf: [byte; 4] = [0; 4]
    return r.read!(buf[..]!).isOk()
}

fn round(i: int) -> void ! io_error {
    var server = tcp.listen(ip.endpoint { address: ip.localhost(), port: 0 })?
    const at = server.local()?
    var a = tcp.connect(at)?
    var b = server.accept!()?
    var c = tcp.connect(at)?
    var d = server.accept!()?
    scope s {
        const one = s.spawn([sink server] () ~> taker(server!!))
        const two = s.spawn([sink b] () ~> reader(b!!))
        for _ of 0..(i % 7) { yield_now() }
        one.cancel()
        two.cancel()
        const _ = one.join!!()
        const _ = two.join!!()
    }
}

fn main() {
    print(workers(4))
    for i of 0..50 {
        switch round(i) {
            case ok(_): {}
            case err(e): print(e)
        }
    }
    print("done")
}
"#;

#[test]
fn a_lead_handed_to_a_cancelled_wait_goes_on() {
    let dir = std::env::temp_dir().join(format!("pelago-net-lead-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("prog.pel"), CANCELLED_TOGETHER).unwrap();
    let exe = dir.join(format!("prog{}", std::env::consts::EXE_SUFFIX));
    let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "-o"])
        .arg(&exe)
        .arg("prog.pel")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // It hung about once in twenty runs.
    for run in 0..900 {
        let mut child = Command::new(&exe)
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        while child.try_wait().unwrap().is_none() {
            if start.elapsed().as_secs() >= 30 {
                child.kill().unwrap();
                panic!("run {run} hung");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

/// Connections one after another, each with a wait on both ends.
const MANY_CONNECTIONS: &str = r#"
import std.io
import std.net.ip
import std.net.tcp

fn take(sink server: tcp.listener, n: int) -> void ! io_error {
    for _ of 0..n {
        var c = server.accept!()?
        var buf: [byte; 1] = [0; 1]
        const got = c.read!(buf[..]!)?
        io.writeAll!(c!, buf[0..got])?
    }
}

fn dial(at: ip.endpoint, n: int) -> void ! io_error {
    for _ of 0..n {
        var c = tcp.connect(at)?
        var buf: [byte; 1] = [7; 1]
        io.writeAll!(c!, buf[0..1])?
        const _ = c.read!(buf[..]!)?
    }
}

fn serve(n: int) -> void ! io_error {
    var server = tcp.listen(ip.endpoint { address: ip.localhost(), port: 0 })?
    const at = server.local()?
    scope s {
        s.spawn([sink server] () ~> take(server!!, n).isOk())
        s.spawn(() ~> dial(at, n).isOk())
    }
}

fn main() {
    print(serve(COUNT).isOk())
}
"#;

/// What waiting for sockets keeps until the program ends does not grow with the connections.
#[test]
fn connections_leave_nothing_behind() {
    let leaks = |count: &str| {
        let program = MANY_CONNECTIONS.replace("COUNT", count);
        let (text, errors) = run_with("net-leaks", &program, &["--leak-check"]);
        assert_eq!(text, "true\n", "{errors}");
        errors
    };
    // Module values stay until the end, and how many there are differs between the systems.
    assert_eq!(leaks("500"), leaks("1"));
}

fn run(name: &str, program: &str) -> (String, String) {
    run_with(name, program, &[])
}

fn run_with(name: &str, program: &str, flags: &[&str]) -> (String, String) {
    let dir = std::env::temp_dir().join(format!("pelago-{name}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("prog.pel"), program).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["run", "--native"])
        .args(flags)
        .arg("prog.pel")
        .current_dir(&dir)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n");
    (text, String::from_utf8_lossy(&out.stderr).into_owned())
}

#[test]
fn many_waiting_sockets() {
    for workers in ["", "    print(workers(4))\n"] {
        let program = MANY_WAITERS.replace(
            "fn main() -> void ! io_error {\n",
            &format!("fn main() -> void ! io_error {{\n{workers}"),
        );
        let (text, errors) = run("net-waiters", &program);
        assert!(text.ends_with("500\n200\n"), "{text}{errors}");
    }
}

/// The workers are still waiting for work when the program ends, and ending must be clean every time.
#[test]
fn ending_with_workers_is_clean() {
    // Each run costs a process start; Windows is where the exit is in question.
    if !cfg!(windows) {
        return;
    }
    let mut program = MANY_WAITERS.replace(
        "fn main() -> void ! io_error {\n",
        "fn main() -> void ! io_error {\n    print(workers(4))\n",
    );
    // What was reached goes to standard error, which is not buffered, so that a run that hangs says where.
    for (before, reached) in [
        ("    var held: [tcp.stream] = []\n", "clients started"),
        ("    const echo = spawn", "clients accepted"),
        ("    for _ of 0..500 {\n", "echo connected"),
        ("    peer.finish!()?\n", "echoed"),
        ("    var total = 0\n", "waiters closed"),
        ("    print(total)\n", "waiters joined"),
    ] {
        assert!(program.contains(before), "{before}");
        let marked = format!("    io.eprint(\"{reached}\")\n{before}");
        program = program.replacen(before, &marked, 1);
    }
    // And a mark for each connection accepted.
    let at = "{ held.push!(server.accept!()?) }\n";
    assert!(program.contains(at), "{at}");
    program = program.replacen(
        at,
        "{\n        held.push!(server.accept!()?)\n        io.eprint(\"a\")\n    }\n",
        1,
    );
    let dir = std::env::temp_dir().join(format!("pelago-net-exit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("prog.pel"), program).unwrap();
    let exe = dir.join(format!("prog{}", std::env::consts::EXE_SUFFIX));
    let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "-o"])
        .arg(&exe)
        .arg("prog.pel")
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    for run in 0..3000 {
        let mut child = Command::new(&exe)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let status = loop {
            if let Some(status) = child.try_wait().unwrap() {
                break Some(status);
            }
            if start.elapsed().as_secs() >= 30 {
                child.kill().unwrap();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        let mut reached = String::new();
        std::io::Read::read_to_string(&mut child.stderr.take().unwrap(), &mut reached).unwrap();
        let ended = status.map_or("hung".to_string(), |s| s.to_string());
        assert!(
            status.is_some_and(|s| s.success()) && !reached.contains("no connect"),
            "run {run}: {ended}\n{reached}"
        );
    }
}

#[test]
fn cancel_wakes_a_socket_wait() {
    for workers in ["", "    print(workers(4))\n"] {
        let program = CANCELLED.replace("fn main() {\n", &format!("fn main() {{\n{workers}"));
        let (text, errors) = run("net-cancel", &program);
        let lines: Vec<&str> = text.lines().filter(|l| l.contains("interrupted")).collect();
        assert_eq!(lines.len(), 3, "{text}{errors}");
    }
}

#[test]
fn sockets_over_loopback() {
    let (text, errors) = run("net", PROGRAM);
    // A machine with IPv6 must have run the IPv6 part, not skipped it.
    let six = std::net::TcpListener::bind("[::1]:0").is_ok();
    assert_eq!(text, OUTPUT.replace("SIX", &six.to_string()), "{errors}");
}
