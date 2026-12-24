#!/usr/bin/env python3
"""Writes brotli.pel and brotli.out: streams made by the `brotli` command (1.1), damaged ones and pieces of every
size. Run `pelago fmt` after, from this directory."""
import random, subprocess, zlib

random.seed(5)
words = "the quick brown fox jumps over a lazy dog while pelago decodes every stream it is given".split()


def brotli(data, *args):
    return subprocess.run(["brotli", "-c", *args], input=data, capture_output=True, check=True).stdout


def lit(b):
    return "[" + ", ".join(map(str, b)) + "]"


prose = " ".join(random.choice(words) for _ in range(150)).encode()
page = b'<!DOCTYPE html><html><head><title>The Time of the World</title></head><body><a href="http://www.example.com/">Home</a></body></html>'
noise = bytes(random.getrandbits(8) for _ in range(60))
mixed = (prose[:200] + noise + prose[:200] + b"A" * 2000) * 2
good = [
    ("empty", b"", brotli(b"")),
    ("hello", b"hello", brotli(b"hello")),
    ("run", b"A" * 3000, brotli(b"A" * 3000)),
    ("noise", noise, brotli(noise, "-q", "0")),
    ("prose", prose, brotli(prose, "-q", "1")),
    ("page", page, brotli(page, "-q", "11")),
    ("mixed", mixed, brotli(mixed, "-q", "9", "--lgwin=10")),
]
# Much more comes out than goes in: a reader has used up its input while the decoder still holds output.
zeros = bytes(70000)
packed_zeros = brotli(zeros, "-q", "11")
base = good[5][2]
bad = [
    ("cut", base[:-3], "the stream is cut short"),
    ("trailing", good[1][2] + b"xyz", "bytes after the end of the stream"),
    ("window", bytes([0x11]), "not a window size"),
]
out = ["""/// `std.compress.brotli`: streams made by the `brotli` command, damaged ones, and pieces of every size. Written by
/// `gen_brotli.py`.
import std.checksum
import std.compress.brotli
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
    var d = brotli.decoder()
    var out: [byte] = []
    var room: [byte] = []
    for i of 0..chunk { room.push!(0) }
    var at = 0
    while true {
        const end = min(at + chunk, data.len())
        const p = d.advance!(data[at..end], room[..]!)?
        at += p.consumed
        for i of 0..p.produced { out.push!(room[i]) }
        if p.status == status.done { break }
        if p.status == status.needInput && at == data.len() { d.end()? }
    }
    ok(out)
}

fn main() -> void ! error {"""]
out[0] = out[0].replace("fn main()", "fn zeros() -> [byte] = " + lit(packed_zeros) + "\n\nfn main()")
expected = []
for i, (name, data, packed) in enumerate(good):
    out.append(f"    const g{i}: [byte] = {lit(packed)}")
    out.append(f'    show("{name}", brotli.decompress(g{i}[..], 1 << 20))')
    expected.append(f"{name}: {len(data)} {zlib.crc32(data)}")
for i in (4, 6):
    name, data, _ = good[i]
    for chunk in (1, 7):
        out.append(f'    show("{name} by {chunk}", pieces(g{i}, {chunk}))')
        expected.append(f"{name} by {chunk}: {len(data)} {zlib.crc32(data)}")
for i, (name, packed, message) in enumerate(bad):
    out.append(f"    const b{i}: [byte] = {lit(packed)}")
    out.append(f'    show("{name}", brotli.decompress(b{i}[..], 1 << 20))')
    expected.append(f"{name}: {message}")
out.append('    show("limit", brotli.decompress(g4[..], 100))')
expected.append("limit: the output is over the limit")
out.append("""    var small = brotli.decoder()
    small.windowLimit!(1 << 12)
    var room = [0 to byte; 16]
    if small.advance!(g4[..], room[..]!) is err(e) { print(e.message) }
    var r = brotli.reader(io.cursorOf(copy g4))
    const all = io.readToEnd(r!)?
    show("reader", ok(all))
    var z = brotli.reader(io.cursorOf(zeros()))
    var part = [0 to byte; 4096]
    var total = 0
    while true {
        const k = z.read!(part[..]!)?
        if k == 0 { break }
        total += k
    }
    print("small input, large output: #(total)")
    /// A cut or a flipped bit is refused or gives bytes, and never stops the program.
    var refused = 0
    var cuts = 0
    while cuts * 7 < g4.len() {
        if brotli.decompress(g4[..(cuts * 7)], 1 << 16) is err(_) { refused += 1 }
        cuts += 1
    }
    print(refused == cuts)
    var damaged = copy g1
    for n of 0..(8 * damaged.len()) {
        damaged[n / 8] = damaged[n / 8] ^ (1 << (n % 8)).wrapToByte()
        const got = brotli.decompress(damaged[..], 1 << 16)
        damaged[n / 8] = damaged[n / 8] ^ (1 << (n % 8)).wrapToByte()
    }
    print("done")
}""")
expected += ["the window is over the limit", f"reader: {len(prose)} {zlib.crc32(prose)}", f"small input, large output: {len(zeros)}", "true", "done"]
open("brotli.pel", "w").write("\n".join(out) + "\n")
open("brotli.out", "w").write("\n".join(expected) + "\n")
