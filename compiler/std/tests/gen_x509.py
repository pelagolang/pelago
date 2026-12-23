"""Writes `system/x509.pel`: certificate chains made with `cryptography`, and what `std.x509.verify` must say of each."""
import datetime as dt
import ipaddress
import pathlib

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey
from cryptography.x509.oid import ExtendedKeyUsageOID as EKU, NameOID

PEM = serialization.Encoding.PEM
START, END, NOW = dt.datetime(2020, 1, 1), dt.datetime(2060, 1, 1), 1_800_000_000
serial = [0]


def key(n):
    return Ed25519PrivateKey.from_private_bytes(bytes([n]) * 32)


def name(cn):
    return x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, cn)])


def cert(cn, k, issuer_cn, issuer_key, ca=False, path=None, names=(), eku=(), usage=True,
         permitted=None, excluded=None, start=START, end=END, extra=None):
    serial[0] += 1
    b = (x509.CertificateBuilder().subject_name(name(cn)).issuer_name(name(issuer_cn)).public_key(k.public_key())
         .serial_number(serial[0]).not_valid_before(start).not_valid_after(end)
         .add_extension(x509.BasicConstraints(ca, path), True))
    if ca and usage:
        b = b.add_extension(x509.KeyUsage(False, False, False, False, False, True, True, False, False), True)
    if names:
        sans = [x509.IPAddress(ipaddress.ip_address(n)) if n[0].isdigit() or ':' in n else x509.DNSName(n) for n in names]
        b = b.add_extension(x509.SubjectAlternativeName(sans), False)
    if eku:
        b = b.add_extension(x509.ExtendedKeyUsage(list(eku)), False)
    if permitted or excluded:
        conv = lambda xs: [x509.IPAddress(ipaddress.ip_network(n)) if '/' in n else x509.DNSName(n) for n in xs] if xs else None
        b = b.add_extension(x509.NameConstraints(conv(permitted), conv(excluded)), True)
    if extra:
        b = b.add_extension(extra, True)
    return b.sign(issuer_key, None).public_bytes(PEM).decode()


rk, ik, lk, sk = key(1), key(2), key(3), key(4)
root = cert("root", rk, "root", rk, ca=True)
inter = cert("inter", ik, "root", rk, ca=True, path=0)
leaf = cert("leaf", lk, "inter", ik, names=["example.com", "*.apps.example.com", "192.0.2.7", "2001:db8::1"],
            eku=[EKU.SERVER_AUTH])


def under(cn="leaf", **kw):
    kw.setdefault("names", ["example.com"])
    return cert(cn, lk, "inter", ik, **kw)


cases = []


def case(label, chain, want, host="example.com", roots=None, use="server", at=NOW):
    cases.append((label, "".join(chain), "".join(roots or [root]), host, use, at, want))


case("good", [leaf, inter], "ok")
case("extra and unordered", [leaf, root, cert("other", sk, "other", sk, ca=True), inter], "ok")
case("upper case and final dot", [leaf, inter], "ok", "EXAMPLE.com.")
case("wildcard", [leaf, inter], "ok", "a.apps.example.com")
case("wildcard one label only", [leaf, inter], "nameMismatch", "a.b.apps.example.com")
case("wildcard needs a label", [leaf, inter], "nameMismatch", "apps.example.com")
case("ipv4", [leaf, inter], "ok", "192.0.2.7")
case("ipv6", [leaf, inter], "ok", "2001:db8::1")
case("other ip", [leaf, inter], "nameMismatch", "192.0.2.8")
case("other name", [leaf, inter], "nameMismatch", "example.org")
case("common name is not a name", [leaf, inter], "nameMismatch", "leaf")
case("star as a host", [leaf, inter], "nameMismatch", "*.apps.example.com")
case("missing intermediate", [leaf], "unknownIssuer")
case("no roots match", [leaf, inter], "unknownIssuer", roots=[cert("elsewhere", sk, "elsewhere", sk, ca=True)])
case("wrong root key", [leaf, inter], "badSignature", roots=[cert("root", sk, "root", sk, ca=True)])
case("bad signature", [cert("leaf", lk, "inter", sk, names=["example.com"]), inter], "badSignature")
case("expired", [under(end=dt.datetime(2021, 1, 1)), inter], "expired")
case("not yet", [under(start=dt.datetime(2050, 1, 1)), inter], "notYetValid")
case("generalized time", [under(end=dt.datetime(2150, 1, 1)), inter], "ok")
case("expired intermediate", [leaf, cert("inter", ik, "root", rk, ca=True, end=dt.datetime(2021, 1, 1))], "expired")
case("issuer is not a CA", [leaf, cert("inter", ik, "root", rk)], "badUsage")
case("path too long", [leaf, inter], "badUsage", roots=[cert("root", rk, "root", rk, ca=True, path=0)])
case("client use of a server certificate", [leaf, inter], "badUsage", host="", use="client")
case("client", [under(eku=[EKU.CLIENT_AUTH]), inter], "ok", host="", use="client")
case("intermediate limited to clients", [leaf, cert("inter", ik, "root", rk, ca=True, eku=[EKU.CLIENT_AUTH])], "badUsage")
own = cert("self", lk, "self", lk, names=["example.com"])
case("self signed, trusted itself", [own], "ok", roots=[own])
case("self signed, not trusted", [own], "unknownIssuer")


def limited(**kw):
    return cert("inter", ik, "root", rk, ca=True, **kw)


case("permitted", [under(), limited(permitted=["example.com"])], "ok")
case("not permitted", [under(), limited(permitted=["example.org"])], "nameMismatch")
case("permitted suffix is by label", [under(names=["badexample.com"]), limited(permitted=["example.com"])], "nameMismatch", "badexample.com")
case("excluded", [under(), limited(excluded=["example.com"])], "nameMismatch")
case("wildcard over an excluded name", [under(names=["*.example.com"]), limited(excluded=["a.example.com"])], "nameMismatch", "b.example.com")
case("permitted range", [under(names=["192.0.2.7"]), limited(permitted=["192.0.2.0/24"])], "ok", "192.0.2.7")
case("outside the range", [under(names=["198.51.100.1"]), limited(permitted=["192.0.2.0/24"])], "nameMismatch", "198.51.100.1")
case("unknown critical extension", [under(extra=x509.UnrecognizedExtension(x509.ObjectIdentifier("1.2.3.4"), b"\x05\x00")), inter], "badCertificate")


# The other signature algorithms, each as root -> intermediate -> leaf.
def signed(cn, k, issuer_cn, issuer_key, digest, pss=False, ca=False, names=()):
    serial[0] += 1
    b = (x509.CertificateBuilder().subject_name(name(cn)).issuer_name(name(issuer_cn)).public_key(k.public_key())
         .serial_number(serial[0]).not_valid_before(START).not_valid_after(END)
         .add_extension(x509.BasicConstraints(ca, None), True))
    if names:
        b = b.add_extension(x509.SubjectAlternativeName([x509.DNSName(n) for n in names]), False)
    extra = {"rsa_padding": padding.PSS(padding.MGF1(digest), digest.digest_size)} if pss else {}
    return b.sign(issuer_key, digest, **extra).public_bytes(PEM).decode()


def flipped(pem):
    """The certificate with the last byte of its signature changed."""
    der = bytearray(x509.load_pem_x509_certificate(pem.encode()).public_bytes(serialization.Encoding.DER))
    der[-1] ^= 1
    return x509.load_der_x509_certificate(bytes(der)).public_bytes(PEM).decode()


rsa1, rsa2 = (rsa.generate_private_key(65537, 2048) for _ in range(2))
p256a, p256b = (ec.derive_private_key(n, ec.SECP256R1()) for n in (11, 12))
p384a, p384b = (ec.derive_private_key(n, ec.SECP384R1()) for n in (13, 14))
for label, a, b, digest, pss in [("rsa sha256", rsa1, rsa2, hashes.SHA256(), False),
                                 ("rsa sha384", rsa1, rsa2, hashes.SHA384(), False),
                                 ("rsa sha512", rsa1, rsa2, hashes.SHA512(), False),
                                 ("rsa pss", rsa1, rsa2, hashes.SHA256(), True),
                                 ("p256", p256a, p256b, hashes.SHA256(), False),
                                 ("p256 with sha384", p256a, p256b, hashes.SHA384(), False),
                                 ("p384", p384a, p384b, hashes.SHA384(), False),
                                 ("p384 with sha256", p384a, p384b, hashes.SHA256(), False)]:
    top = signed("top", a, "top", a, digest, pss, ca=True)
    mid = signed("mid", b, "top", a, digest, pss, ca=True)
    end = signed("end", lk, "mid", b, digest, pss, names=["example.com"])
    case(label, [end, mid], "ok", roots=[top])
    case(label + " tampered", [flipped(end), mid], "badSignature", roots=[top])


def text(s):
    return '"' + s.replace("\n", "\\n") + '"'


pems = []


def ref(p):
    if p not in pems:
        pems.append(p)
    return f"p{pems.index(p)}()"


body = []
for label, chain, roots, host, use, at, want in cases:
    parts = lambda s: " + ".join(ref(x + "-----END CERTIFICATE-----\n") for x in s.split("-----END CERTIFICATE-----\n")[:-1])
    body.append(f'    check("{label}", {parts(chain)}, {parts(roots)}, "{host}", x509.usage.{use}, "{want}")')
out = ["/// `std.x509` on chains made with `cryptography`. Written by `gen_x509.py`; do not edit.",
       "import std.x509", "import std.time", ""]
for i, p in enumerate(pems):
    out += [f"fn p{i}() -> string = {text(p)}", ""]
out += ['''fn kindName(k: x509.x509_kind) -> string {
    switch k {
        case .malformed: "malformed"
        case .unknownIssuer: "unknownIssuer"
        case .expired: "expired"
        case .notYetValid: "notYetValid"
        case .nameMismatch: "nameMismatch"
        case .badUsage: "badUsage"
        case .badSignature: "badSignature"
        case .unsupported: "unsupported"
        case .badCertificate: "badCertificate"
    }
}

fn run(chain: str, trusted: str, host: str, what: x509.usage) -> void ! x509.x509_error {
    var store = x509.roots.empty()
    store.addPem!(trusted)?
    x509.verify(x509.parsePem(chain)?, store, host, time.fromUnix(''' + str(NOW) + '''), what)?
}

fn check(label: str, chain: str, trusted: str, host: str, what: x509.usage, want: str) {
    var got = "ok"
    if run(chain, trusted, host, what) is err(e) { got = kindName(e.kind) }
    print("#label: #got")
    assert(got == want)
}

/// Every truncation and every changed byte of a certificate must give an answer, never stop the program.
fn damage(pem: str) {
    if x509.parsePem(pem) is ok(list) {
        const raw = copy list[0].raw
        var short: [byte] = []
        for i of 0..raw.len() {
            assert(x509.parse(copy short) is err(_))
            short.push!(raw[i])
        }
        var parsed = 0
        for i of 0..raw.len() {
            var changed: [byte] = copy raw
            changed[i] = changed[i] ^ 0x81
            if x509.parse(changed) is ok(_) { parsed += 1 }
        }
        print(parsed < raw.len())
    }
}

fn main() {''']
out += body + [f"    damage({ref(pems[2])})", "}"]
(pathlib.Path(__file__).with_name("system") / "x509.pel").write_text("\n".join(out) + "\n")
