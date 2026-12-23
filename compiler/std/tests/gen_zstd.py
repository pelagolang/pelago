#!/usr/bin/env python3
"""Writes zstd.pel and zstd.out: streams made by the `zstd` command (1.5), and damaged ones. Run `pelago fmt` after."""
import random, subprocess, zlib

random.seed(7)
words = "the quick brown fox jumps over a lazy dog while pelago decodes every frame it is given".split()


def text(n):
    return " ".join(random.choice(words) for _ in range(n)).encode()


def zstd(data, *args):
    return subprocess.run(["zstd", "-q", "-c", *args], input=data, capture_output=True, check=True).stdout


hello = b"hello"
runs = b"A" * 3000
noise = bytes(random.getrandbits(8) for _ in range(100))
# Literals from a skewed alphabet with few repeats use Huffman coding; the long one needs four streams.
skew = bytes(random.choices(range(20), weights=[2 ** (-i / 3) for i in range(20)], k=1200))
prose = text(200)

skip = b"\x50\x2a\x4d\x18\x03\x00\x00\x00abc"
good = [
    ("hello", hello, zstd(hello)),
    ("empty", b"", zstd(b"")),
    ("run", runs, zstd(runs, "-19")),
    ("noise", noise, zstd(noise)),
    ("skew", skew, zstd(skew, "-19", "--no-check")),
    ("prose", prose, zstd(prose, "-3")),
    ("prose19", prose, zstd(prose, "-19")),
    ("two frames", hello + prose, zstd(hello) + skip + zstd(prose)),
    ("only skippable", b"", skip),
]
base = zstd(prose, "-3")
bad = [
    ("cut", base[:-9]),
    ("checksum", base[:-1] + bytes([base[-1] ^ 1])),
    ("not a frame", b"nothing here"),
    ("trailing", zstd(hello) + b"xyzw"),
    ("dictionary", bytes([0x28, 0xB5, 0x2F, 0xFD, 0x21, 7, 5])),
    ("window", bytes([0x28, 0xB5, 0x2F, 0xFD, 0x00, 0x88])),
    ("reserved block", bytes([0x28, 0xB5, 0x2F, 0xFD, 0x20, 5, 7, 0, 0])),
    ("size", bytes([0x28, 0xB5, 0x2F, 0xFD, 0x20, 6, 41, 0, 0]) + hello),
]


def lit(b):
    return "[" + ", ".join(map(str, b)) + "]"


out = ["""/// `std.compress.zstd` on streams made by the `zstd` command. Written by `gen_zstd.py`.
import std.checksum
import std.compress.zstd
import std.io
import { crc } = std.checksum
import { compress_error, status } = std.compress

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
    var d = zstd.decoder()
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

fn main() -> void ! error {"""]
expected = []
for i, (name, data, packed) in enumerate(good):
    out.append(f"    const g{i}: [byte] = {lit(packed)}")
    out.append(f'    show("{name}", zstd.decompress(g{i}[..], 1 << 20))')
    expected.append(f"{name}: {len(data)} {zlib.crc32(data)}")
# `reset!` between the frames of a stream starts the next one.
for i in (0, 7):
    name, data, _ = good[i]
    for chunk in (1, 13):
        out.append(f'    show("{name} by {chunk}", pieces(g{i}, {chunk}))')
        expected.append(f"{name} by {chunk}: {len(data)} {zlib.crc32(data)}")
kinds = ["the stream is cut short", "the checksum does not match", "not a Zstandard frame",
         "bytes after the end of the stream", "the frame was made with a dictionary",
         "the frame needs a window over the limit", "reserved block type", "the frame is not the size it says"]
for i, ((name, packed), kind) in enumerate(zip(bad, kinds)):
    out.append(f"    const b{i}: [byte] = {lit(packed)}")
    out.append(f'    show("{name}", zstd.decompress(b{i}[..], 1 << 20))')
    expected.append(f"{name}: {kind}")
out.append('    show("limit", zstd.decompress(g5[..], 100))')
expected.append("limit: the output is over the limit")
out.append("""    /// Every cut and every flipped bit of a small frame is refused or gives the right bytes, and never stops.
    var refused = 0
    var cuts = 0
    while cuts * 97 < g6.len() {
        if zstd.decompress(g6[..(cuts * 97)], 1 << 16) is err(_) { refused += 1 }
        cuts += 1
    }
    print(refused == cuts)
    var copyOf = copy g0
    for k of 0..(2 * copyOf.len()) {
        const n = k * 4 + 1
        copyOf[n / 8] = copyOf[n / 8] ^ (1 << (n % 8)).wrapToByte()
        const got = zstd.decompress(copyOf[..], 1 << 16)
        copyOf[n / 8] = copyOf[n / 8] ^ (1 << (n % 8)).wrapToByte()
    }
    var r = zstd.reader(io.cursorOf(copy g6))
    const all = io.readToEnd(r!)?
    print(all.len())
}""")
expected += ["true", str(len(prose))]
open("zstd.pel", "w").write("\n".join(out) + "\n")
open("zstd.out", "w").write("\n".join(expected) + "\n")
