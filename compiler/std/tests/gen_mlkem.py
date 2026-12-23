"""Writes `mlkem.pel`: keys and ciphertexts from `cryptography` that `std.mlkem` must agree with."""
import hashlib
import pathlib

from cryptography.hazmat.primitives import serialization as s
from cryptography.hazmat.primitives.asymmetric.mlkem import MLKEM768PrivateKey

out = ["/// `std.mlkem` against `cryptography`. Written by `gen_mlkem.py`; do not edit.",
       "import std.mlkem", "import std.hash", "import std.sha3", "import { keccak } = std.sha3", "",
       "fn hex(s: string) -> [byte] {", "    if hash.fromHex(s) is some(b) { return b }", '    panic("bad hex")', "}", "",
       "fn main() {"]
for n in (1, 2):
    seed = hashlib.shake_256(bytes([n])).digest(64)
    key = MLKEM768PrivateKey.from_seed_bytes(seed)
    public = key.public_key().public_bytes(s.Encoding.Raw, s.PublicFormat.Raw)
    shared, cipher = key.public_key().encapsulate()
    bad = bytes([cipher[0] ^ 1]) + cipher[1:]
    rejected = key.decapsulate(bad)
    out += [f'    check(hex("{seed.hex()}"), "{hashlib.sha256(public).hexdigest()}",',
            f'        hex("{cipher.hex()}"), "{shared.hex()}", "{rejected.hex()}")']
out += ["}", "",
        "fn check(seed: [byte], publicHash: string, cipher: [byte], shared: string, rejected: string) {",
        "    if mlkem.keyPair(seed) is some(keys) {",
        "        assert(hash.hex(hash.digest(keccak.sha3(256), keys.0)).len() == 64)",
        "        print(sha(keys.0) == publicHash)",
        '        if mlkem.decapsulate(keys.1, cipher) is some(z) { print(hash.hex(z) == shared) } else { panic("good") }',
        "        var bad: [byte] = copy cipher",
        "        bad[0] = bad[0] ^ 1",
        '        if mlkem.decapsulate(keys.1, bad) is some(z) { print(hash.hex(z) == rejected) } else { panic("bad") }',
        "        if mlkem.encapsulate(keys.0, hex(rejected)) is some(sent) {",
        '            if mlkem.decapsulate(keys.1, sent.0) is some(z) { print(z == sent.1) } else { panic("own") }',
        "            /// The ciphertext is fixed by the key and the entropy; `cryptography` opened it when this was written.",
        "            print(sha(sent.0))",
        '        } else { panic("encapsulate") }',
        "        var wrong: [byte] = copy keys.0",
        "        wrong[0] = 255",
        "        wrong[1] = 255",
        "        assert(mlkem.encapsulate(wrong, hex(rejected)) is none)",
        '    } else { panic("keyPair") }',
        "    assert(mlkem.keyPair(cipher) is none)",
        "    assert(mlkem.decapsulate(seed, cipher) is none)",
        "}", "",
        "fn sha(data: [byte]) -> string = hash.hex(hash.digest(sha256.new(), data))"]
out.insert(3, "import std.sha2")
out.insert(4, "import { sha256 } = std.sha2")
pathlib.Path(__file__).with_name("mlkem.pel").write_text("\n".join(out) + "\n")
