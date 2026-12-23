#!/usr/bin/env python3
"""Writes lz4.pel and lz4.out: frames made by the `lz4` command (1.9), damaged ones, and round trips. Run `pelago fmt`
after, from this directory."""
import random, subprocess, zlib

random.seed(11)
words = "the quick brown fox jumps over a lazy dog while pelago decodes every frame it is given".split()


def lz4(data, *args):
    return subprocess.run(["lz4", "-q", "-c", *args], input=data, capture_output=True, check=True).stdout


hello = b"hello"
runs = b"A" * 3000
noise = bytes(random.getrandbits(8) for _ in range(100))
prose = " ".join(random.choice(words) for _ in range(200)).encode()
skip = b"\x50\x2a\x4d\x18\x03\x00\x00\x00abc"
good = [
    ("hello", hello, lz4(hello)),
    ("empty", b"", lz4(b"")),
    ("run", runs, lz4(runs, "-9")),
    ("noise", noise, lz4(noise)),
    ("prose", prose, lz4(prose)),
    ("linked, checked, sized", prose, lz4(prose, "-9", "-BD", "-BX", "--content-size", "-B4")),
    ("two frames", hello + prose, lz4(hello) + skip + lz4(prose)),
    ("only skippable", b"", skip),
]
base = lz4(prose)
legacy = b"\x02\x21\x4c\x18\x00\x00\x00\x00"
bad = [
    ("cut", base[:-3], "the stream is cut short"),
    ("checksum", base[:-1] + bytes([base[-1] ^ 1]), "the checksum does not match"),
    ("legacy", legacy, "not an LZ4 frame"),
    ("trailing", lz4(hello) + b"xyzw", "bytes after the end of the stream"),
    ("header", base[:6] + bytes([base[6] ^ 1]) + base[7:], "the header checksum does not match"),
]


def lit(b):
    return "[" + ", ".join(map(str, b)) + "]"


out = ["""/// `std.compress.lz4`: frames made by the `lz4` command, damaged ones, and round trips. Written by `gen_lz4.py`.
import std.checksum
import std.compress.lz4
import std.io
import { crc } = std.checksum
import { compress_error, level, status } = std.compress

fn show(name: str, got: [byte] ! compress_error) {
    switch got {
        case ok(bytes):
            var c = crc.crc32()
            c.update!(bytes)
            print("#(name): #(bytes.len()) #(c.value())")
        case err(e): print("#(name): #(e.message)")
    }
}

/// The same stream, given `chunk` bytes of input and of room at a time.
fn pieces(data: [byte], chunk: int) -> [byte] ! compress_error {
    var d = lz4.decoder()
    var out: [byte] = []
    var room: [byte] = []
    for i of 0..chunk { room.push!(0) }
    var at = 0
    while true {
        const end = min(at + chunk, data.len())
        const p = d.advance!(data[at..end], room[..]!)?
        at += p.consumed
        for i of 0..p.produced { out.push!(room[i]) }
        if p.status == status.done {
            if at == data.len() { break }
            d.reset!()
        } else if p.status == status.needInput && at == data.len() {
            d.end()?
        }
    }
    ok(out)
}

fn written(data: [byte], chunk: int) -> [byte] ! io_error {
    var w = lz4.writer(io.cursorNew(), level.fast)
    var at = 0
    while at < data.len() {
        const end = min(at + chunk, data.len())
        io.writeAll(w!, data[at..end])?
        w.flush!()?
        at = end
    }
    const done = w.finish!!()?
    ok(done.bytes())
}

fn main() -> void ! error {"""]
expected = []
for i, (name, data, packed) in enumerate(good):
    out.append(f"    const g{i}: [byte] = {lit(packed)}")
    out.append(f'    show("{name}", lz4.decompress(g{i}[..], 1 << 20))')
    expected.append(f"{name}: {len(data)} {zlib.crc32(data)}")
for i in (0, 6):
    name, data, _ = good[i]
    for chunk in (1, 13):
        out.append(f'    show("{name} by {chunk}", pieces(g{i}, {chunk}))')
        expected.append(f"{name} by {chunk}: {len(data)} {zlib.crc32(data)}")
for i, (name, packed, message) in enumerate(bad):
    out.append(f"    const b{i}: [byte] = {lit(packed)}")
    out.append(f'    show("{name}", lz4.decompress(b{i}[..], 1 << 20))')
    expected.append(f"{name}: {message}")
out.append('    show("limit", lz4.decompress(g4[..], 100))')
expected.append("limit: the output is over the limit")
out.append("""    var plain = lz4.decompress(g4[..], 1 << 20)?
    for l of [level.store, level.fast, level.best] {
        const packed = lz4.compress(plain[..], l)
        const back = lz4.decompress(packed[..], 1 << 20)?
        print("#(packed.len() <= plain.len() + 19) #(back == plain)")
        const block = lz4.compressBlock(plain[..], l)
        print(lz4.decompressBlock(block[..], plain.len())? == plain)
        show("over", lz4.decompressBlock(block[..], 100))
    }
    print(lz4.decompress(written(plain, 77)?[..], 1 << 20)? == plain)
    var r = lz4.reader(io.cursorOf(copy g4))
    const all = io.readToEnd(r!)?
    print(all == plain)
    /// A cut or a flipped bit is refused or gives bytes, and never stops the program.
    var refused = 0
    var cuts = 0
    while cuts * 37 < g5.len() {
        if lz4.decompress(g5[..(cuts * 37)], 1 << 16) is err(_) { refused += 1 }
        cuts += 1
    }
    print(refused == cuts)
    var damaged = copy g0
    for n of 0..(8 * damaged.len()) {
        damaged[n / 8] = damaged[n / 8] ^ (1 << (n % 8)).wrapToByte()
        const got = lz4.decompress(damaged[..], 1 << 16)
        damaged[n / 8] = damaged[n / 8] ^ (1 << (n % 8)).wrapToByte()
    }
}""")
for _ in range(3):
    expected += ["true true", "true", "over: the output is over the limit"]
expected += ["true", "true", "true"]
open("lz4.pel", "w").write("\n".join(out) + "\n")
open("lz4.out", "w").write("\n".join(expected) + "\n")
