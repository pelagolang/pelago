"""Writes p256.pel, p384.pel and rsa.pel (with their .out, then run `pelago fmt` on them) from the `cryptography` package and from Project
Wycheproof's vectors: python3 gen_tls_primitives.py <directory of the Wycheproof JSON files>."""

import hashlib
import json
import pathlib
import random
import sys

from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec, padding, rsa, utils

HERE = pathlib.Path(__file__).parent
VECTORS = pathlib.Path(sys.argv[1])
SHA = {256: hashes.SHA256(), 384: hashes.SHA384(), 512: hashes.SHA512()}
NAMES = {"SHA-256": "sha256", "SHA-384": "sha384", "SHA-512": "sha512"}
random.seed(7)


def text(b):
    return f'h("{b.hex()}")'


def digest(bits, message):
    return hashlib.new(f"sha{bits}", message).digest()


def point(key):
    return key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)


def raw(signature, size):
    r, s = utils.decode_dss_signature(signature)
    return r.to_bytes(size, "big") + s.to_bytes(size, "big")


def wycheproof(name, per_flag):
    """A few cases of each kind of flaw, and a few good ones."""
    seen = {}
    for group in json.loads((VECTORS / f"{name}.json").read_text())["testGroups"]:
        for t in group["tests"]:
            flag = (t["result"], tuple(t.get("flags", [])))
            seen[flag] = seen.get(flag, 0) + 1
            if seen[flag] <= per_flag:
                yield group, t


def public(group):
    return group.get("publicKey") or group["key"]


def write(name, header, checks, imports):
    body = [f"/// {header}", "/// Written by gen_tls_primitives.py.", *imports, "import std.hash", ""]
    body += ["fn h(s: str) -> [byte] {", '    if hash.fromHex("#s") is some(b) { return b }', '    panic("bad hex")', "}", ""]
    calls = []
    for i in range(0, len(checks), 12):
        calls.append(f"    part{i // 12}()")
        body += [f"fn part{i // 12}() {{", *[f"    {c}" for c in checks[i : i + 12]], "}", ""]
    body += ["fn main() {", *calls, f'    print("{name}: ok")', "}", ""]
    (HERE / f"{name}.pel").write_text("\n".join(body))
    (HERE / f"{name}.out").write_text(f"{name}: ok\n")


# P-256
checks = []
rfc = ec.derive_private_key(0xC9AFA9D845BA75166B5C215767B1D6934E50C3DB36E89B127B8A622B120F6721, ec.SECP256R1())
for key in [rfc] + [ec.derive_private_key(random.getrandbits(255) | 1, ec.SECP256R1()) for _ in range(2)]:
    secret = key.private_numbers().private_value.to_bytes(32, "big")
    checks.append(f"if p256.publicKey({text(secret)}) is some(k) {{ assert(k == {text(point(key))}) }} else {{ panic(\"key\") }}")
    for bits in (256, 384, 512):
        d = digest(bits, b"sample")
        sig = raw(key.sign(d, ec.ECDSA(utils.Prehashed(SHA[bits]), deterministic_signing=True)), 32)
        checks.append(f"if p256.sign({text(secret)}, {text(d)}) is some(s) {{ assert(s == {text(sig)}) }} else {{ panic(\"sign\") }}")
        checks.append(f"assert(p256.verify({text(point(key))}, {text(d)}, {text(sig)}))")
    peer = ec.derive_private_key(random.getrandbits(255) | 1, ec.SECP256R1())
    z = key.exchange(ec.ECDH(), peer.public_key())
    checks.append(f"if p256.shared({text(secret)}, {text(point(peer))}) is some(z) {{ assert(z == {text(z)}) }} else {{ panic(\"ecdh\") }}")
order = 0xFFFFFFFF00000000FFFFFFFFFFFFFFFFBCE6FAADA7179E84F3B9CAC2FC632551
for bad in (bytes(32), order.to_bytes(32, "big"), bytes([255]) * 32, bytes([1]) * 31):
    checks.append(f"assert(p256.publicKey({text(bad)}) is none)")
    checks.append(f"assert(p256.sign({text(bad)}, {text(digest(256, b'x'))}) is none)")
good = point(rfc)
off = good[:-1] + bytes([good[-1] ^ 1])
for bad in (off, good[:-1], b"\x02" + good[1:33], b"\x00"):
    checks.append(f"assert(p256.shared({text(bytes([1]) * 32)}, {text(bad)}) is none)")
for group, t in wycheproof("ecdsa_secp256r1_sha256_p1363_test", 1):
    d = digest(256, bytes.fromhex(t["msg"]))
    no = "" if t["result"] == "valid" else "!"
    checks.append(f"assert({no}p256.verify({text(bytes.fromhex(public(group)['uncompressed']))}, {text(d)}, {text(bytes.fromhex(t['sig']))}))")
write("p256", "`std.p256` against `cryptography` (RFC 6979 nonces) and Wycheproof.", checks, ["import std.p256"])

# P-384
checks = []
for _ in range(2):
    key = ec.derive_private_key(random.getrandbits(383) | 1, ec.SECP384R1())
    d = digest(384, b"sample")
    sig = raw(key.sign(d, ec.ECDSA(utils.Prehashed(SHA[384]))), 48) if False else raw(
        key.sign(d, ec.ECDSA(utils.Prehashed(SHA[384]), deterministic_signing=True)), 48)
    checks.append(f"assert(p384.verify({text(point(key))}, {text(d)}, {text(sig)}))")
    checks.append(f"assert(!p384.verify({text(point(key))}, {text(digest(384, b'other'))}, {text(sig)}))")
for group, t in wycheproof("ecdsa_secp384r1_sha384_p1363_test", 1):
    d = digest(384, bytes.fromhex(t["msg"]))
    no = "" if t["result"] == "valid" else "!"
    checks.append(f"assert({no}p384.verify({text(bytes.fromhex(public(group)['uncompressed']))}, {text(d)}, {text(bytes.fromhex(t['sig']))}))")
write("p384", "`std.p384` against `cryptography` and Wycheproof.", checks, ["import std.p384"])


# RSA
def number(n):
    return n.to_bytes((n.bit_length() + 7) // 8, "big")


checks = []
for size in (2048, 3072):
    key = rsa.generate_private_key(65537, size)
    p = key.private_numbers()
    n, e = number(p.public_numbers.n), number(p.public_numbers.e)
    fields = ", ".join(
        f"{f}: {text(v)}"
        for f, v in [("n", n), ("e", e), ("p", number(p.p)), ("q", number(p.q)), ("dp", number(p.dmp1)),
                     ("dq", number(p.dmq1)), ("qinv", number(p.iqmp))]
    )
    for bits in (256, 384) if size == 2048 else (512,):
        d = digest(bits, b"sample")
        v15 = key.sign(d, padding.PKCS1v15(), utils.Prehashed(SHA[bits]))
        pss = key.sign(d, padding.PSS(padding.MGF1(SHA[bits]), bits // 8), utils.Prehashed(SHA[bits]))
        checks.append(f"assert(rsa.verifyPkcs1({text(n)}, {text(e)}, {text(d)}, {text(v15)}))")
        checks.append(f"assert(rsa.verifyPss({text(n)}, {text(e)}, {text(d)}, {text(pss)}))")
        checks.append(f"assert(!rsa.verifyPss({text(n)}, {text(e)}, {text(d)}, {text(v15)}))")
        checks.append(f"assert(!rsa.verifyPkcs1({text(n)}, {text(e)}, {text(d)}, {text(pss)}))")
        entropy = bytes(range(32))
        checks.append(
            f"if rsa.signPss(rsa.privateKey {{ {fields} }}, {text(d)}, {text(entropy)}) is some(s) {{ "
            f"assert(rsa.verifyPss({text(n)}, {text(e)}, {text(d)}, s)) }} else {{ panic(\"sign\") }}"
        )
    d = digest(256, b"sample")
    wrong = fields.replace(f"dp: {text(number(p.dmp1))}", f"dp: {text(number(p.dmp1 ^ 2))}")
    checks.append(f"assert(rsa.signPss(rsa.privateKey {{ {wrong} }}, {text(d)}, {text(bytes(32))}) is none)")
    checks.append(f"assert(rsa.signPss(rsa.privateKey {{ {fields} }}, {text(d)}, {text(bytes(31))}) is none)")
for name, bits, call in [("rsa_signature_2048_sha256_test", 256, "verifyPkcs1"), ("rsa_pss_2048_sha256_mgf1_32_test", 256, "verifyPss")]:
    for group, t in wycheproof(name, 1):
        k = public(group)
        d = digest(bits, bytes.fromhex(t["msg"]))
        no = "" if t["result"] == "valid" else "!"
        checks.append(f"assert({no}rsa.{call}({text(bytes.fromhex(k['modulus']))}, {text(bytes.fromhex(k['publicExponent']))}, {text(d)}, {text(bytes.fromhex(t['sig']))}))")
small = rsa.generate_private_key(65537, 1024).private_numbers().public_numbers
checks.append(f"assert(!rsa.verifyPkcs1({text(number(small.n))}, {text(number(small.e))}, {text(digest(256, b'x'))}, {text(bytes(128))}))")
write("rsa", "`std.rsa` against `cryptography` and Wycheproof.", checks, ["import std.rsa"])
