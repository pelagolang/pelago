#!/usr/bin/env python3
"""Writes tests/system/tls.pel and tls.out.

Usage: python3 -I gen_tls.py rfc8448.txt   (the text of RFC 8448; needs the `cryptography` package)

The first part checks the key schedule and record protection against the RFC's simple 1-RTT trace. The second runs a
client and a server engine against each other in memory, well formed and broken.
"""
import datetime as dt
import pathlib
import re
import sys

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ed25519
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID


def trace(path):
    lines = [l for l in open(path).read().splitlines()
             if not re.match(r"(Thomson .*\[Page \d+\]|RFC 8448 .*2019|\f)", l)]
    start = next(i for i, l in enumerate(lines) if l.startswith("3.  Simple 1-RTT"))
    end = next(i for i, l in enumerate(lines) if l.startswith("4.  Resumed 0-RTT"))
    out, head, field = {}, None, None
    for l in lines[start:end]:
        h = re.match(r"   \{(\w+)\}  (.*)", l)
        f = re.match(r"      (\S.*?) \((\d+) octets\):(.*)", l)
        if h:
            head, field = (h[1], h[2].rstrip(":")), None
            while head in out:
                head = (head[0], head[1] + "+")
            out[head] = {}
        elif f and head:
            field = f[1]
            out[head][field] = f[3].replace(" ", "")
        elif field and re.match(r"         ([0-9a-f]{2} ?)+$", l):
            out[head][field] += l.replace(" ", "")
        elif l.strip():
            field = None
            if head and not l.startswith("      "):
                head = None
    return out


# A test key, fixed so that the written file does not change from run to run.
RSA_KEY = """-----BEGIN PRIVATE KEY-----
MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQDm+X3qv8lWee4+
vPQOZZ7BPqknH/oGEa38nUatF1Ys3E66gWWvdI/7n8/asg3h3UqtIBptq7Pe0LPo
3cpgDbJduwv9JXVGDxDTROPO75hc3CJ7dkZc0dL1oqs09EIArdkiP9BH6S9nSun9
x/EeM+b4H6x6dJjgti+TFYyTlC+/gZ/CHXQ53UB5y//1DnzZfpSI4LyLpZZnY5gX
AqIXKEb5ouv5d+Hs8h9xplXQU9lJJCPDXxETby80+k2Xuz5FrSZoqhz3FHQg0Cxo
1QRgY5F4QBQinwLNY9w5EIXHud0+IHC2r+pffIQnQTDsfvEzhyUwDlDUPvdFCeTI
Qw91gptNAgMBAAECggEAAJv2fwRWCDU5fT2xWXgwsd9WweGdwZ76aHXxMbyA4qQL
B9hzzXAVImoXucK4j6cuRhug+pSfIlXplzUm63TCKABRKl6LPg3WZEvnW49Uf8eo
rxRpMbzYfb2lgpjWhQDB16KDACzUa1DUOXIvs2al6y1akvnAB3r60CUYoiVh9lBN
P7al3GGhVHTbgLOmwYpYQg5wBzinrt+yAu0vMUR8h+7IJbONHTmX54B1Xh+QFkZe
nY4EAC7SYc8KjEYN6lDkECDW+QBI6IAow/QiRB8+54Vg9h1sCI5utsCiKC4xE1uf
b00J8JnfSPKUtl8b61TFifmHQK36klVay4vmBkYtEQKBgQD+UsnqvflXYTR4XwYH
kzYFHMo47EZ46IfDMfexKBmFt5wTOQxbu7vcFWDMCkeo4J4SFobYXAIjfJdUjB1s
lM4Jz4U+N2T4V4BkwXEfs/sdvaEN+Osz90aWBVyNpaARDRvE9N7WU2zC8YQmBIwh
j1Z18vamTNkUbw4xxQQBCTGhSQKBgQDof0xb3kBKcLMN/owfOxgwljTzMqfBXZVA
0pPi3m9hp7+CNYYeHh+n2xhLLxhUusepctOhGQbVEaAsNb0tboQ2nvFKsFw21jQf
iPpr3hG1+eHTr5AuL9QsamMfhN/dJhaukArh0x80P9UbREzaKe6jf12bRuddfj71
dvGbICet5QKBgARcnyHriC87d47o8k2G9NI5oC5BvyOruUhbvwfGzElC0OZzgAbC
vYIUy8g0FO6Mi6l7wWxMh6zcIixNCuQl2TLJ4Fsk0BKCTa1ss+f7Sj9EVVLMBhyq
DQfdp6y2PnyMYQGLwZajb6YYRk/wnAanUrBLLnfDsaVsEi5AVsU9xyAhAoGAcWFj
A4onICZFq5VvD+vpqAgYWmFhndLdbndC12hSOPVtVzpy5U0bcuhNuJyG6QsNQ31T
50QlKNMnoWezkexLXbe1RA8taTCcyqQqO2BYkr4BexIq5ds9RUu8eyp5YYepmAd2
xxoGJZzbeCieseWxEtqR859oRRfD7EDNIjFUKGECgYEAysMVdQhyVdhrRF0GCqGn
mM/+u6VYyzdKFSZv703W+ZqwbrdpHJr8U2F8s+LzMK6dwyloms+3z4OGm9X64PBS
SOkrlvpFhoG5bbOdXFs1dhj84+kgszZWyKYFMmiyt6NpoXbWknDA3EUc37OiWrmo
n9SfLa9CWgc6DIWNC6gwKMs=
-----END PRIVATE KEY-----
"""


def certificates():
    start = dt.datetime(2025, 1, 1)
    end = dt.datetime(2035, 1, 1)

    def name(n):
        return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, n)])

    ca_key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes([1] * 32))
    key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes([2] * 32))

    def build(subject, public, ca, use=ExtendedKeyUsageOID.SERVER_AUTH, host="pelago.test", may_sign=True):
        b = (x509.CertificateBuilder().subject_name(name(subject)).issuer_name(name("test ca"))
             .public_key(public).serial_number(7 if ca else 8).not_valid_before(start).not_valid_after(end)
             .add_extension(x509.BasicConstraints(ca=ca, path_length=None), True))
        if not ca:
            b = (b.add_extension(x509.SubjectAlternativeName([x509.DNSName(host)]), False)
                 .add_extension(x509.ExtendedKeyUsage([use]), False))
        if not may_sign:
            b = b.add_extension(x509.KeyUsage(False, False, True, False, False, False, False, False, False), True)
        return b.sign(ca_key, None)

    pem = serialization.Encoding.PEM
    ca = build("test ca", ca_key.public_key(), True).public_bytes(pem).decode()
    leaf = build("pelago.test", key.public_key(), False).public_bytes(pem).decode()
    client = build("test client", key.public_key(), False, ExtendedKeyUsageOID.CLIENT_AUTH).public_bytes(pem).decode()
    second = build("other.test", key.public_key(), False, host="other.test").public_bytes(pem).decode()
    sealed = build("pelago.test", key.public_key(), False, may_sign=False).public_bytes(pem).decode()
    private = key.private_bytes(pem, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()).decode()
    rsa_key = serialization.load_pem_private_key(RSA_KEY.encode(), None)
    rsa_leaf = build("pelago.test", rsa_key.public_key(), False).public_bytes(pem).decode()
    return ca, leaf, private, client, second, sealed, rsa_leaf


def responses():
    """OCSP responses about the server's certificate, in hex."""
    from cryptography.x509 import ocsp
    now = dt.datetime.fromtimestamp(1800000000, dt.timezone.utc).replace(tzinfo=None)
    hour = dt.timedelta(hours=1)
    ca_key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes([1] * 32))
    other_key = ed25519.Ed25519PrivateKey.from_private_bytes(bytes([3] * 32))
    ca_pem, leaf_pem = certificates()[0:2]
    ca = x509.load_pem_x509_certificate(ca_pem.encode())
    leaf = x509.load_pem_x509_certificate(leaf_pem.encode())

    def responder(use):
        return (x509.CertificateBuilder().subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "responder")]))
                .issuer_name(ca.subject).public_key(other_key.public_key()).serial_number(9)
                .not_valid_before(dt.datetime(2025, 1, 1)).not_valid_after(dt.datetime(2035, 1, 1))
                .add_extension(x509.ExtendedKeyUsage([use]), False).sign(ca_key, None))

    def build(status=ocsp.OCSPCertStatus.GOOD, age=hour, by=ca, key=ca_key, send=None):
        revoked = status == ocsp.OCSPCertStatus.REVOKED
        b = (ocsp.OCSPResponseBuilder()
             .add_response(cert=leaf, issuer=ca, algorithm=hashes.SHA256(), cert_status=status,
                           this_update=now - age, next_update=now - age + 2 * hour,
                           revocation_time=now - 2 * hour if revoked else None, revocation_reason=None)
             .responder_id(ocsp.OCSPResponderEncoding.HASH, by))
        if send is not None:
            b = b.certificates([send])
        return b.sign(key, None).public_bytes(serialization.Encoding.DER).hex()

    delegate = responder(ExtendedKeyUsageOID.OCSP_SIGNING)
    plain = responder(ExtendedKeyUsageOID.SERVER_AUTH)
    return [
        ("good", build()),
        ("revoked", build(ocsp.OCSPCertStatus.REVOKED)),
        ("unknown", build(ocsp.OCSPCertStatus.UNKNOWN)),
        ("stale", build(age=5 * hour)),
        ("forged", build(by=responder(ExtendedKeyUsageOID.OCSP_SIGNING), key=other_key)),
        ("delegated", build(by=delegate, key=other_key, send=delegate)),
        ("not a responder", build(by=plain, key=other_key, send=plain)),
        ("junk", "3003020100"),
    ]


def lit(text):
    return '"' + text.replace("\n", "\\n") + '"'


def main():
    t = trace(sys.argv[1])

    def get(who, title, field):
        return t[(who, title)][field]

    ch = get("client", "construct a ClientHello handshake message", "ClientHello")
    sh = get("server", "construct a ServerHello handshake message", "ServerHello")
    shared = get("server", 'extract secret "handshake"', "IKM")
    early = get("server", 'extract secret "early"', "secret")
    handshake = get("server", 'extract secret "handshake"', "secret")
    chs = get("server", 'derive secret "tls13 c hs traffic"', "expanded")
    shs = get("server", 'derive secret "tls13 s hs traffic"', "expanded")
    master = get("server", 'extract secret "master"', "secret")
    keys = t[("server", "derive write traffic keys for handshake data")]
    flight = t[("server", "send handshake record+")]
    ca, leaf, private, client, second, sealed, rsa_leaf = certificates()

    staples = "".join(f'    stapled({lit(n)}, "{r}", {v})?\n' for n, r in responses() for v in (772, 771)).rstrip()
    out = f'''/// Written by `gen_tls.py`; do not edit.
import std.aes
import std.hash
import std.tls
import std.time
import std.x509

fn un(text: str) -> [byte] = hash.fromHex(text) ?? []

fn check(what: str, got: [byte], want: str) {{
    if got == un(want) {{ print("ok #what") }} else {{ print("WRONG #what: #(hash.hex(got))") }}
}}

fn schedule() {{
    var zero: [byte] = []
    for i of 0..32 {{ zero.push!(0) }}
    const early = tls.extract(32, zero, zero)
    check("early secret", early, "{early}")
    const empty = tls.digest(32, [])
    const handshake = tls.extract(32, tls.deriveSecret(32, early, "derived", empty), un("{shared}"))
    check("handshake secret", handshake, "{handshake}")
    var hellos = un("{ch}")
    for b of un("{sh}") {{ hellos.push!(b) }}
    const th = tls.digest(32, hellos)
    const client = tls.deriveSecret(32, handshake, "c hs traffic", th)
    check("client handshake traffic", client, "{chs}")
    const server = tls.deriveSecret(32, handshake, "s hs traffic", th)
    check("server handshake traffic", server, "{shs}")
    check("master secret", tls.extract(32, tls.deriveSecret(32, handshake, "derived", empty), zero), "{master}")
    const key = tls.expandLabel(32, server, "key", [], 16)
    check("record key", key, "{keys["key expanded"]}")
    const iv = tls.expandLabel(32, server, "iv", [], 12)
    check("record iv", iv, "{keys["iv expanded"]}")
    var header = un("{flight["complete record"][:10]}")
    if aes.open(key, iv, un("{flight["complete record"][10:]}"), header) is some(plain) {{
        var inner = un("{flight["payload"]}")
        inner.push!(22)
        print(plain == inner ? "ok server flight opens" : "WRONG server flight")
    }} else {{
        print("WRONG server flight does not open")
    }}
}}

const caPem = {lit(ca)}
const leafPem = {lit(leaf)}
const keyPem = {lit(private)}
const clientPem = {lit(client)}
const secondPem = {lit(second)}
const sealedPem = {lit(sealed)}
const rsaPem = {lit(rsa_leaf)}
const rsaKeyPem = {lit(RSA_KEY)}

fn entropy(n: int) -> [byte] {{
    var out: [byte] = []
    for i of 0..32 {{ out.push!(n.wrapToByte()) }}
    out
}}

enum fault_kind {{
    none_
    //~ One byte of the server's flight is changed.
    flipServer
    //~ One byte of the client's last flight is changed.
    flipClient
    //~ The bytes arrive one at a time.
    slow
}}

fn describe(e: tls.tls_error) -> string = "#(e.message) [#(e.alert)]"

fn give(inout to: tls.engine, bytes: [byte], slow: bool) -> void ! tls.tls_error {{
    if slow {{
        for b of bytes {{ to.received!([b])? }}
    }} else {{
        to.received!(bytes)?
    }}
}}

fn talk(label: str, name: str, trust: str, alpn: [string], at: int, broken: fault_kind, where: int, highest: int) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(trust)?
    var c = tls.engine.clientUpTo(
        highest,
        name,
        tls.client_config {{ roots: copy roots, alpn: copy alpn }},
        entropy(3),
        time.fromUnix(at),
    )?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.engine.server(
        tls.server_config {{ identity: id, alpn: ["h2", "http/1.1"] }},
        entropy(4),
        time.fromUnix(at),
    )?
    const slow = broken == fault_kind.slow
    const hello = c.takeOutgoing!()
    switch give(s!, hello, slow) {{
        case ok(_): {{}}
        case err(e): {{
            print("#label: server: #(describe(e))")
            return ok(0)
        }}
    }}
    var flight = s.takeOutgoing!()
    if broken == fault_kind.flipServer {{
        const i = where < 0 ? flight.len() + where : where
        flight[i] = flight[i] ^ 1
    }}
    switch give(c!, flight, slow) {{
        case ok(_): {{}}
        case err(e): {{
            print("#label: client: #(describe(e))")
            /// The server must understand the alert that comes back.
            const alert = c.takeOutgoing!()
            switch give(s!, alert, false) {{
                case ok(_): print("#label: server saw nothing wrong")
                case err(x): print("#label: server: #(describe(x))")
            }}
            return ok(0)
        }}
    }}
    var last = c.takeOutgoing!()
    if broken == fault_kind.flipClient {{
        const i = where < 0 ? last.len() + where : where
        last[i] = last[i] ^ 1
    }}
    switch give(s!, last, slow) {{
        case ok(_): {{}}
        case err(e): {{
            print("#label: server: #(describe(e))")
            return ok(0)
        }}
    }}
    /// TLS 1.2 takes one more flight.
    const tail = s.takeOutgoing!()
    if tail.len() > 0 {{
        switch give(c!, tail, slow) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: client: #(describe(e))")
                return ok(0)
            }}
        }}
    }}
    if !c.established() || !s.established() {{
        print("#label: not finished")
        return ok(0)
    }}
    var long: [byte] = []
    for i of 0..40000 {{ long.push!((i % 251).wrapToByte()) }}
    c.write!(long)?
    const sent = c.takeOutgoing!()
    give(s!, sent, false)?
    var got: [byte; 50000] = [0; 50000]
    const n = s.read!(got[..]!)
    var same = n == long.len()
    for i of 0..n {{ if got[i] != long[i] {{ same = false }} }}
    s.write!("pong".bytes().toList())?
    s.close!()
    const back = s.takeOutgoing!()
    give(c!, back, slow)?
    var answer: [byte; 16] = [0; 16]
    const m = c.read!(answer[..]!)
    print("#label: #n bytes #same, answer #m, closed #(c.peerFinished()), alpn '#(c.alpn())', name '#(s.requestedName())', version #(c.protocolVersion()) #(s.protocolVersion()), group #(c.keyGroup()) #(s.keyGroup())")
    ok(0)
}}

/// A client that speaks 1.3 is given what the server says to a 1.2 one.
fn downgraded() -> void ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var old = tls.engine.clientUpTo(771, "pelago.test", tls.client_config {{ roots: copy roots, alpn: [] }}, entropy(3), at)?
    var new_ = tls.engine.client("pelago.test", tls.client_config {{ roots: copy roots, alpn: [] }}, entropy(3), at)?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.engine.server(tls.server_config {{ identity: id, alpn: [] }}, entropy(4), at)?
    s.received!(old.takeOutgoing!())?
    switch new_.received!(s.takeOutgoing!()) {{
        case ok(_): print("WRONG downgrade accepted")
        case err(e): print("downgrade: #(describe(e))")
    }}
}}

fn garbage(label: str, bytes: str) -> void ! error {{
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.engine.server(tls.server_config {{ identity: id, alpn: [] }}, entropy(4), time.fromUnix(1800000000))?
    switch s.received!(un(bytes)) {{
        case ok(_): print("#label: accepted or waiting")
        case err(e): print("#label: #(describe(e))")
    }}
}}

/// A server that asks who the client is. The client shows the server's own certificate, which the server here
/// trusts for both uses, or nothing.
fn mutual(label: str, show: bool, trust: str, highest: int) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    var wanted = x509.roots.empty()
    wanted.addPem!(trust)?
    const at = time.fromUnix(1800000000)
    var config = tls.client_config {{ roots: copy roots, alpn: [] }}
    if show {{ config.identity = tls.identity.fromPem(clientPem, keyPem)? }}
    var c = tls.engine.clientUpTo(highest, "pelago.test", config!!, entropy(3), at)?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.engine.server(
        tls.server_config {{ identity: id, alpn: [], clientRoots: copy wanted }},
        entropy(4),
        at,
    )?
    for i of 0..4 {{
        switch s.received!(c.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: server: #(describe(e))")
                return ok(0)
            }}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: client: #(describe(e))")
                return ok(0)
            }}
        }}
    }}
    const who = s.peerCertificate()
    print("#label: #(s.established() && c.established()), client certificate #(who != none)")
    ok(0)
}}

/// One connection, offering `kept`; returns the session the server gave for the next one.
fn again(label: str, kept: tls.session?, key: [byte], at: int, highest: int, ask: bool, forge: bool) -> tls.session? ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    var wanted: x509.roots? = none
    if ask {{ wanted = copy roots }}
    const now = time.fromUnix(at)
    var config = tls.client_config {{ roots: copy roots, alpn: [] }}
    config.identity = tls.identity.fromPem(clientPem, keyPem)?
    config.session = copy kept
    var c = tls.engine.clientUpTo(highest, "pelago.test", config!!, entropy(3), now)?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.engine.server(
        tls.server_config {{ identity: id, alpn: [], clientRoots: copy wanted, ticketKey: copy key }},
        entropy(at % 251),
        now,
    )?
    for i of 0..4 {{
        var sent = c.takeOutgoing!()
        /// The proof for the ticket is the last thing in the client's hello.
        if forge && i == 0 {{
            const last = sent.len() - 1
            sent[last] = sent[last] ^ 1
        }}
        switch s.received!(sent) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: server: #(describe(e))")
                return ok(none)
            }}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: client: #(describe(e))")
                return ok(none)
            }}
        }}
    }}
    c.write!([1, 2, 3])?
    s.received!(c.takeOutgoing!())?
    var got = [0; 8].toList()
    const n = s.read!(got[..]!)
    print(
        "#label: #(s.established() && c.established()), resumed #(c.resumed()) #(s.resumed()), server seen #(c.peerCertificate() != none), #n bytes, ticket #(c.session() != none)",
    )
    ok(c.session())
}}

fn resumption() -> int ! error {{
    const key = entropy(9)
    const at = 1800000000
    const first = again("first", none, key, at, 772, false, false)?
    const second = again("resumed", copy first, key, at + 60, 772, false, false)?
    again("resumed again", copy second, key, at + 120, 772, false, false)?
    again("other ticket key", copy first, entropy(10), at + 60, 772, false, false)?
    again("a day later", copy first, key, at + 90000, 772, false, false)?
    again("renewed ticket, a day after the first", copy second, key, at + 86410, 772, false, false)?
    again("capped at 1.2", copy first, key, at + 60, 771, false, false)?
    again("no ticket key", copy first, [], at + 60, 772, false, false)?
    again("certificate wanted", copy first, key, at + 60, 772, true, false)?
    again("forged proof", copy first, key, at + 60, 772, false, true)?
    const old = again("1.2 first", none, key, at, 771, false, false)?
    const older = again("1.2 resumed", copy old, key, at + 60, 771, false, false)?
    again("1.2 resumed again", copy older, key, at + 120, 771, false, false)?
    again("1.2 ticket, newer client", copy old, key, at + 60, 772, false, false)?
    again("1.2 other ticket key", copy old, entropy(10), at + 60, 771, false, false)?
    again("1.2 a day later", copy old, key, at + 90000, 771, false, false)?
    again("1.2 certificate wanted", copy old, key, at + 60, 771, true, false)?
    ok(0)
}}

/// A server with certificates for two names, asked for one.
fn byName(asked: string, highest: int) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var c = tls.engine.clientUpTo(highest, asked, tls.client_config {{ roots: copy roots, alpn: [] }}, entropy(3), at)?
    const first = tls.identity.fromPem(leafPem, keyPem)?
    const other = tls.identity.fromPem(secondPem, keyPem)?
    var s = tls.engine.server(
        tls.server_config {{ identity: first, more: [other], alpn: [] }},
        entropy(4),
        at,
    )?
    var said = ""
    for i of 0..4 {{
        switch s.received!(c.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                if said == "" {{ said = "server: #(describe(e))" }}
            }}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                if said == "" {{ said = "client: #(describe(e))" }}
            }}
        }}
    }}
    print("asked #asked #highest: #(c.established()) #said")
    ok(0)
}}

/// A server that staples an OCSP response to its certificate.
fn stapled(label: str, response: str, highest: int) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var c = tls.engine.clientUpTo(highest, "pelago.test", tls.client_config {{ roots: copy roots, alpn: [] }}, entropy(3), at)?
    var id = tls.identity.fromPem(leafPem, keyPem)?
    id.staple!(hash.fromHex(response) ?? [])
    var s = tls.engine.server(tls.server_config {{ identity: id, alpn: [] }}, entropy(4), at)?
    var said = ""
    for i of 0..4 {{
        switch s.received!(c.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                if said == "" {{ said = "server: #(describe(e))" }}
            }}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                if said == "" {{ said = "client: #(describe(e))" }}
            }}
        }}
    }}
    print("stapled #label #highest: #(c.established()) #said")
    ok(0)
}}

/// A certificate whose key usage does not let it sign, as every handshake needs it to.
fn noSigning(highest: int) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var c = tls.engine.clientUpTo(highest, "pelago.test", tls.client_config {{ roots: copy roots, alpn: [] }}, entropy(3), at)?
    const id = tls.identity.fromPem(sealedPem, keyPem)?
    var s = tls.engine.server(tls.server_config {{ identity: id, alpn: [] }}, entropy(4), at)?
    var said = ""
    for i of 0..3 {{
        switch s.received!(c.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(_): {{}}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                if said == "" {{ said = describe(e) }}
            }}
        }}
    }}
    print("key may not sign #highest: #(c.established()) #said")
    ok(0)
}}

/// Both sides draw the same exported key and log the same secrets.
/// One connection with 0-RTT in play. `replay` is a first flight seen before, given to a new server.
fn zeroRtt(
    label: str,
    kept: tls.session?,
    memory: tls.early_data?,
    key: [byte],
    at: int,
    clientAt: int,
    inout flight: [byte],
    replay: bool,
) -> tls.session? ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    var config = tls.client_config {{ roots: copy roots, alpn: ["h2"], logKeys: true }}
    config.session = copy kept
    config.earlyData = [7, 8, 9, 10]
    var c = tls.engine.client("pelago.test", config!!, entropy(3), time.fromUnix(clientAt))?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var server = tls.server_config {{ identity: id, alpn: ["h2"], ticketKey: copy key, logKeys: true }}
    server.earlyData = copy memory
    var s = tls.engine.server(server!!, entropy(at % 251), time.fromUnix(at))?
    var taken = 0
    for i of 0..4 {{
        var sent = c.takeOutgoing!()
        if i == 0 {{
            if replay {{ sent = copy flight }} else {{ flight = copy sent }}
        }}
        switch s.received!(sent) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: server: #(describe(e))")
                return ok(none)
            }}
        }}
        taken += s.takeEarlyData!().len()
        /// A replayed flight has nobody who can answer the server.
        if replay {{
            print("#label: server took #taken early bytes")
            return ok(none)
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: client: #(describe(e))")
                return ok(none)
            }}
        }}
    }}
    c.write!([1, 2, 3])?
    s.received!(c.takeOutgoing!())?
    var got = [0; 8].toList()
    const n = s.read!(got[..]!)
    var shared = false
    for line of s.keyLog() {{ if line.startsWith("CLIENT_EARLY_TRAFFIC_SECRET") {{ shared = true }} }}
    print(
        "#label: #(s.established() && c.established()), resumed #(c.resumed()), taken #(c.earlyDataAccepted()) #taken bytes, logged #shared, #n bytes after",
    )
    ok(c.session())
}}

fn zeroRttAll() -> int ! error {{
    const key = entropy(9)
    const at = 1800000000
    const memory = tls.earlyData(1000, time.fromUnix(at))
    var flight: [byte] = []
    const first = zeroRtt("0-rtt first", none, copy memory, key, at, at, flight!, false)?
    zeroRtt("0-rtt resumed", copy first, copy memory, key, at + 60, at + 60, flight!, false)?
    zeroRtt("0-rtt replayed", copy first, copy memory, key, at + 61, at + 61, flight!, true)?
    zeroRtt("0-rtt clocks apart", copy first, copy memory, key, at + 90, at + 130, flight!, false)?
    zeroRtt("0-rtt not offered by the server", copy first, none, key, at + 60, at + 60, flight!, false)?
    zeroRtt("0-rtt other ticket key", copy first, copy memory, entropy(10), at + 60, at + 60, flight!, false)?
    const later = tls.earlyData(1000, time.fromUnix(at + 30))
    zeroRtt("0-rtt ticket older than the memory", copy first, copy later, key, at + 60, at + 60, flight!, false)?
    const small = tls.earlyData(2, time.fromUnix(at))
    const tiny = zeroRtt("0-rtt small limit", none, copy small, key, at, at, flight!, false)?
    zeroRtt("0-rtt more than the ticket allows", copy tiny, copy small, key, at + 60, at + 60, flight!, false)?
    ok(0)
}}

/// One connection with an encrypted client hello. `keys` are the server's, `tamper` changes a byte of the first
/// flight.
fn hidden(label: str, list: [byte], keys: [tls.ech_key], certName: str, tamper: int) -> [byte] ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var config = tls.client_config {{ roots: copy roots, alpn: ["h2"], ech: copy list }}
    var made: [tls.engine] = []
    switch tls.engine.client(certName, config!!, entropy(3), at) {{
        case ok(one): made.push!(copy one)
        case err(e): {{
            print("#label: client: #(describe(e))")
            return ok([])
        }}
    }}
    var c = copy made[0]
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var server = tls.server_config {{ identity: id, alpn: ["h2"] }}
    server.echKeys = copy keys
    var s = tls.engine.server(server!!, entropy(4), at)?
    var shown = false
    for i of 0..4 {{
        var sent = c.takeOutgoing!()
        if i == 0 {{
            /// Whether the name asked for is anywhere in what goes over the wire.
            const needle = certName.bytes().toList()
            for k of 0..sent.len() {{
                var same = k + needle.len() <= sent.len()
                for j of 0..needle.len() {{ same = same && sent[k + j] == needle[j] }}
                shown = shown || same
            }}
            if tamper > 0 {{ sent[tamper] = sent[tamper] ^ 1 }}
        }}
        switch s.received!(sent) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: server: #(describe(e))")
                return ok([])
            }}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: client: #(describe(e)), new configurations #(e.retryConfigs.len() > 0), name in clear #shown")
                return ok(copy e.retryConfigs)
            }}
        }}
    }}
    print("#label: #(s.established() && c.established()), taken #(c.echAccepted()) #(s.echAccepted()), name in clear #shown")
    ok([])
}}

/// A connection that offers both an encrypted hello and, when `kept` holds one, a ticket with early data. A server
/// that wants `p256` asks for a second hello.
fn hiddenAgain(
    label: str,
    list: [byte],
    keys: [tls.ech_key],
    kept: tls.session?,
    memory: tls.early_data,
    retry: bool,
) -> tls.session? ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var config = tls.client_config {{ roots: copy roots, alpn: ["h2"], ech: copy list, logKeys: true }}
    config.session = copy kept
    config.earlyData = [7, 8, 9, 10]
    var c = tls.engine.client("pelago.test", config!!, entropy(3), at)?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var server = tls.server_config {{ identity: id, alpn: ["h2"], ticketKey: entropy(9), logKeys: true }}
    server.echKeys = copy keys
    server.earlyData = copy memory
    if retry {{ server.groups = [.p256] }}
    var s = tls.engine.server(server!!, entropy(4), at)?
    var taken = 0
    var hellos = 0
    for i of 0..5 {{
        const sent = c.takeOutgoing!()
        if sent.len() > 5 && sent[0] == 22 && sent[5] == 1 {{ hellos += 1 }}
        if sent.len() > 11 && sent[0] == 20 && sent[6] == 22 && sent[11] == 1 {{ hellos += 1 }}
        switch s.received!(sent) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: server: #(describe(e))")
                return ok(none)
            }}
        }}
        taken += s.takeEarlyData!().len()
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: client: #(describe(e)), server resumed #(s.resumed()), early bytes #taken")
                return ok(none)
            }}
        }}
    }}
    var secrets = 0
    for line of s.keyLog() {{
        for other of c.keyLog() {{
            if line == other && line.startsWith("CLIENT_EARLY_TRAFFIC_SECRET") {{ secrets += 1 }}
        }}
    }}
    print(
        "#label: #(s.established() && c.established()), ech #(c.echAccepted()) #(s.echAccepted()), resumed #(c.resumed()) #(s.resumed()), early #(c.earlyDataAccepted()) #taken, shared secrets #secrets, hellos #hellos",
    )
    ok(c.session())
}}

fn hiddenResumption() -> int ! error {{
    const key = tls.echKey(7, "public.test", entropy(21))?
    const list = tls.echConfigList([copy key])
    const open = tls.echKey(7, "pelago.test", entropy(21))?
    const old = tls.echKey(7, "pelago.test", entropy(22))?
    const memory = tls.earlyData(1000, time.fromUnix(1800000000))
    const first = hiddenAgain("ech first", list, [copy key], none, copy memory, false)?
    hiddenAgain("ech resumed", list, [copy key], copy first, copy memory, false)?
    hiddenAgain("ech resumed after a retry", list, [copy key], copy first, copy memory, true)?
    hiddenAgain("ech refused with a ticket", tls.echConfigList([copy old]), [copy open], copy first, copy memory, false)?
    hiddenAgain("ech refused after a retry", tls.echConfigList([copy old]), [copy open], copy first, copy memory, true)?
    ok(0)
}}

fn encrypted() -> int ! error {{
    /// The leaf is for `pelago.test` alone. It is the hidden name where the offer is taken, and the public one
    /// where it is refused.
    const key = tls.echKey(7, "public.test", entropy(21))?
    const list = tls.echConfigList([copy key])
    const open = tls.echKey(7, "pelago.test", entropy(21))?
    const old = tls.echKey(7, "pelago.test", entropy(22))?
    hidden("ech taken", list, [copy key], "pelago.test", 0)?
    hidden("ech taken, wrong hidden name", list, [copy key], "secret.test", 0)?
    const given = hidden("ech old key", tls.echConfigList([copy old]), [copy open], "secret.test", 0)?
    hidden("ech with the new ones", given, [copy open], "secret.test", 0)?
    hidden("ech no keys at the server", tls.echConfigList([copy old]), [], "secret.test", 0)?
    hidden("ech changed on the way", list, [copy key], "secret.test", 60)?
    hidden("ech public name without a certificate", list, [], "secret.test", 0)?
    hidden("ech junk list", [0, 4, 9, 9, 0, 0], [copy key], "secret.test", 0)?
    ok(0)
}}

/// Each side limited to some key exchanges.
fn agree(label: str, mine: [tls.key_group], theirs: [tls.key_group], highest: int) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var config = tls.client_config {{ roots: copy roots, alpn: [], groups: copy mine }}
    var c = tls.engine.clientUpTo(highest, "pelago.test", config!!, entropy(3), at)?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.engine.server(tls.server_config {{ identity: id, alpn: [], groups: copy theirs }}, entropy(4), at)?
    for i of 0..5 {{
        switch s.received!(c.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label #highest: server: #(describe(e))")
                return ok(0)
            }}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label #highest: client: #(describe(e))")
                return ok(0)
            }}
        }}
    }}
    print("#label #highest: #(s.established() && c.established()), group #(c.keyGroup())")
    ok(0)
}}

/// TLS 1.2 without a curve in common, where only the older key exchanges, if allowed, are left.
fn older(label: str, clientDhe: bool, clientRsa: bool, serverDhe: bool, serverRsa: bool) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var config = tls.client_config {{
        roots: copy roots, alpn: [], groups: [.p256], finiteFieldExchange: clientDhe, rsaKeyExchange: clientRsa,
    }}
    var c = tls.engine.clientUpTo(771, "pelago.test", config!!, entropy(3), at)?
    const id = tls.identity.fromPem(rsaPem, rsaKeyPem)?
    var server = tls.server_config {{
        identity: id, alpn: [], groups: [.x25519], finiteFieldExchange: serverDhe, rsaKeyExchange: serverRsa,
    }}
    var s = tls.engine.server(server!!, entropy(4), at)?
    for i of 0..5 {{
        switch s.received!(c.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: server: #(describe(e))")
                return ok(0)
            }}
        }}
        switch c.received!(s.takeOutgoing!()) {{
            case ok(_): {{}}
            case err(e): {{
                print("#label: client: #(describe(e))")
                return ok(0)
            }}
        }}
    }}
    print("#label: #(s.established() && c.established()), suite #(c.cipherSuite())")
    ok(0)
}}

fn exchanges() -> int ! error {{
    const none_: [tls.key_group] = []
    for version of [772, 771] {{
        agree("x25519", [.x25519], none_, version)?
        agree("p256", [.p256], none_, version)?
        agree("p384", [.p384], none_, version)?
        agree("server wants p384", none_, [.p384], version)?
        agree("no p256", [.x25519, .p384], [.p256, .p384], version)?
        agree("nothing shared", [.p256], [.p384], version)?
    }}
    agree("hybrid only", [.x25519mlkem768], none_, 772)?
    older("dhe", true, false, true, false)?
    older("rsa key exchange", false, true, false, true)?
    older("dhe before rsa", true, true, true, true)?
    older("neither asked for", false, false, false, false)?
    older("only the client asks", true, true, false, false)?
    older("only the server allows", false, false, true, true)?
    ok(0)
}}

fn secrets(highest: int) -> int ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    const at = time.fromUnix(1800000000)
    var config = tls.client_config {{ roots: copy roots, alpn: [], logKeys: true }}
    var c = tls.engine.clientUpTo(highest, "pelago.test", config!!, entropy(3), at)?
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.engine.server(tls.server_config {{ identity: id, alpn: [], logKeys: true }}, entropy(4), at)?
    const early = c.exportKey("label", [], 32) != none
    for i of 0..4 {{
        s.received!(c.takeOutgoing!())?
        c.received!(s.takeOutgoing!())?
    }}
    const mine = c.exportKey("label", [1, 2], 40)
    const theirs = s.exportKey("label", [1, 2], 40)
    var same = c.keyLog().len() == s.keyLog().len()
    for line of c.keyLog() {{
        var found = false
        for other of s.keyLog() {{ if line == other {{ found = true }} }}
        same = same && found
    }}
    print(
        "secrets #highest: early #early, exporter #(mine != none && mine == theirs), context matters #(mine != c.exportKey("label", [], 40)), #(c.keyLog().len()) log lines, same #same",
    )
    ok(0)
}}

fn main() -> void ! error {{
    schedule()
    const now = 1800000000
    const none_ = fault_kind.none_
    talk("plain", "pelago.test", caPem, [], now, none_, 0, 772)?
    talk("alpn", "pelago.test", caPem, ["spdy", "http/1.1"], now, none_, 0, 772)?
    talk("byte by byte", "pelago.test", caPem, ["h2"], now, fault_kind.slow, 0, 772)?
    talk("no common protocol", "pelago.test", caPem, ["spdy"], now, none_, 0, 772)?
    talk("wrong name", "other.test", caPem, [], now, none_, 0, 772)?
    talk("expired", "pelago.test", caPem, [], 2100000000, none_, 0, 772)?
    talk("unknown issuer", "pelago.test", leafPem.len() > 0 ? otherPem : caPem, [], now, none_, 0, 772)?
    talk("changed server hello", "pelago.test", caPem, [], now, fault_kind.flipServer, 50, 772)?
    talk("changed server flight", "pelago.test", caPem, [], now, fault_kind.flipServer, -1, 772)?
    talk("changed client finished", "pelago.test", caPem, [], now, fault_kind.flipClient, -1, 772)?
    talk("1.2", "pelago.test", caPem, ["h2"], now, none_, 0, 771)?
    talk("1.2 byte by byte", "pelago.test", caPem, [], now, fault_kind.slow, 0, 771)?
    talk("1.2 wrong name", "other.test", caPem, [], now, none_, 0, 771)?
    talk("1.2 changed server signature", "pelago.test", caPem, [], now, fault_kind.flipServer, -12, 771)?
    talk("1.2 changed client finished", "pelago.test", caPem, [], now, fault_kind.flipClient, -1, 771)?
    mutual("client certificate", true, caPem, 772)?
    mutual("client certificate 1.2", true, caPem, 771)?
    mutual("no client certificate", false, caPem, 772)?
    mutual("no client certificate 1.2", false, caPem, 771)?
    mutual("untrusted client certificate", true, otherPem, 772)?
    resumption()?
    zeroRttAll()?
    encrypted()?
    hiddenResumption()?
    exchanges()?
    for version of [772, 771] {{
        byName("pelago.test", version)?
        byName("other.test", version)?
        byName("third.test", version)?
    }}
{staples}
    noSigning(772)?
    noSigning(771)?
    secrets(772)?
    secrets(771)?
    downgraded()?
    garbage("http", "474554202f20485454502f312e300d0a0d0a")?
    garbage("huge record", "160303ffff")?
    garbage("empty handshake", "1603030000")?
    garbage("short hello", "16030300050100000100")?
    garbage("huge message", "160303000401ffffff")?
    garbage("data first", "1703030001aa")?
    garbage("finished first", "1603030004140000 00".replace(" ", ""))?
}}
'''
    other = ed25519.Ed25519PrivateKey.from_private_bytes(bytes([9] * 32))
    o = (x509.CertificateBuilder()
         .subject_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "other ca")]))
         .issuer_name(x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, "other ca")]))
         .public_key(other.public_key()).serial_number(9)
         .not_valid_before(dt.datetime(2025, 1, 1)).not_valid_after(dt.datetime(2035, 1, 1))
         .add_extension(x509.BasicConstraints(ca=True, path_length=None), True).sign(other, None))
    out = out.replace("const keyPem", "const otherPem = " + lit(o.public_bytes(serialization.Encoding.PEM).decode())
                      + "\nconst keyPem").replace("leafPem.len() > 0 ? otherPem : caPem", "otherPem")
    here = pathlib.Path(__file__).parent / "system"
    (here / "tls.pel").write_text(out)
    sockets = f'''/// Written by `gen_tls.py`; do not edit.
import std.io
import std.net.ip
import std.net.tcp
import std.tls
import std.x509

const caPem = {lit(ca)}
const leafPem = {lit(leaf)}
const keyPem = {lit(private)}

/// Over a real socket: waiting, the idle check the connection pool needs, and the closing message.
fn answer(sink socket: tcp.stream) -> void ! error {{
    const id = tls.identity.fromPem(leafPem, keyPem)?
    var s = tls.serve(socket!!, tls.server_config {{ identity: id, alpn: [] }})?
    var word: [byte; 4] = [0; 4]
    io.readExact(s!, word[..]!)?
    io.writeText(s!, "pong")?
    s.finish!()?
}}

fn sockets() -> void ! error {{
    var listener = tcp.listen(ip.endpoint {{ address: ip.localhost(), port: 0 }})?
    const at = listener.local()?
    scope sc {{
        sc.spawn([at] () ~> {{
            switch call(at) {{
                case ok(_): {{}}
                case err(e): print("WRONG socket client: #e")
            }}
        }})
        switch listener.accept!() {{
            case ok(socket): {{
                switch answer(socket!!) {{
                    case ok(_): {{}}
                    case err(e): print("WRONG socket server: #e")
                }}
            }}
            case err(e): print("WRONG accept: #e")
        }}
    }}
}}

fn call(at: ip.endpoint) -> void ! error {{
    var roots = x509.roots.empty()
    roots.addPem!(caPem)?
    var socket = tcp.connect(at)?
    var c = tls.clientWith(socket!!, "pelago.test", tls.client_config {{ roots: copy roots, alpn: [] }})?
    print("idle after the handshake: #(c.isIdle!())")
    io.writeText(c!, "ping")?
    c.readable!()?
    print("idle with an answer waiting: #(c.isIdle!())")
    const got = io.readToEnd(c!)?
    print("answer: #(got.len()) bytes")
    print("idle after the close: #(c.isIdle!())")
}}

fn main() -> void ! error {{
    sockets()?
}}
'''
    (here / "tls_socket.pel").write_text(sockets)


main()


def windows():
    """A P-256 chain for Windows' own checker, which does not know Ed25519."""
    from cryptography.hazmat.primitives.asymmetric import ec

    start, end = dt.datetime(2025, 1, 1), dt.datetime(2035, 1, 1)

    def name(n):
        return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, n)])

    ca_key = ec.derive_private_key(0x1111, ec.SECP256R1())
    key = ec.derive_private_key(0x2222, ec.SECP256R1())
    pem = serialization.Encoding.PEM

    def build(subject, public, ca):
        b = (x509.CertificateBuilder().subject_name(name(subject)).issuer_name(name("pelago windows test ca"))
             .public_key(public).serial_number(0x50e1 if ca else 0x50e2).not_valid_before(start).not_valid_after(end)
             .add_extension(x509.BasicConstraints(ca=ca, path_length=None), True))
        if not ca:
            b = (b.add_extension(x509.SubjectAlternativeName([x509.DNSName("pelago.test")]), False)
                 .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), False))
        return b.sign(ca_key, hashes.SHA256()).public_bytes(pem).decode()

    ca = build("pelago windows test ca", ca_key.public_key(), True)
    leaf = build("pelago.test", key.public_key(), False)
    here = pathlib.Path(__file__).parent / "system"
    (here / "x509_windows_ca.pem").write_text(ca)
    (here / "x509_windows.pel").write_text(f'''/// Written by `gen_tls.py`; do not edit.
import std.time
import std.x509

fn judge(label: str, chain: [x509.certificate], roots: x509.roots, name: str) {{
    switch x509.verify(chain, roots, name, time.fromUnix(1800000000), x509.usage.server) {{
        case ok(_): print("#label: ok")
        case err(e): print("#label: #(e.message)")
    }}
}}

fn main() -> void ! error {{
    const leaf = x509.parsePem({lit(leaf)})?
    var chain = copy leaf
    for c of x509.parsePem({lit(ca)})? {{ chain.push!(copy c) }}
    const system = x509.roots.system()?
    judge("system roots", chain, system, "pelago.test")
    judge("wrong name", chain, system, "other.test")
    var added = x509.roots.system()?
    added.addPem!({lit(ca)})?
    judge("added root", chain, added, "pelago.test")
}}
''')


windows()
