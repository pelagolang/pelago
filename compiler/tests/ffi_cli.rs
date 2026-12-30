//! Foreign functions (`ext "C" fn`) through the real binary: build, run, and what the executable looks like.
//! The programs use only what every system's C library has (`abs`, `strlen`, `pow`, ...), and the same source
//! runs on every target; a test runs where the machine can run the program.

use std::process::Command;

static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Writes `src`, runs `pelago <args> file`, gives (stdout, stderr, status, directory).
fn pelago(args: &[&str], src: &str) -> (String, String, i32, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "pelago-ffi-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("prog.pel");
    std::fs::write(&file, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(args)
        .arg(&file)
        .current_dir(&dir)
        .output()
        .unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code().unwrap_or(-1),
        dir,
    )
}

const NUMBERS: &str = r#"
@link("m")
ext "C" fn cos(x: float64) -> float64
@link("m")
ext "C" fn pow(x: float64, y: float64) -> float64
ext "C" fn abs(x: int32) -> int32
ext "C" fn llabs(x: int64) -> int64
ext "C" fn toupper(c: int32) -> int32
ext "C" fn strlen(s: ptr) -> int

fn cstr(s: str) -> ptr {
    unsafe {
        const p = rtAlloc(s.len() + 1)
        var i = 0
        for b in s.bytes() {
            rtStoreByte(rtOffset(p, i), b)
            i += 1
        }
        p
    }
}

fn main() {
    print(unsafe { cos(0.0) })
    print(unsafe { pow(2.0, 10.0) })
    print(unsafe { abs(-7) })
    print(unsafe { abs(-2147483647) })
    print(unsafe { llabs(-123456789012) })
    print(unsafe { toupper(97) })
    print(unsafe { strlen(cstr("pelagos")) })
}
"#;

const NUMBERS_OUT: &str = "1\n1024\n7\n2147483647\n123456789012\n65\n7\n";

/// A variadic call with an integer, a double and an address, and the library's `exit` flushing its buffers.
const VARIADIC: &str = r#"
ext "C" fn snprintf(buf: ptr, n: uint64, fmt: ptr, ...) -> int32
ext "C" fn printf(fmt: ptr, ...) -> int32

fn cstr(s: str) -> ptr {
    unsafe {
        const p = rtAlloc(s.len() + 1)
        var i = 0
        for b in s.bytes() {
            rtStoreByte(rtOffset(p, i), b)
            i += 1
        }
        p
    }
}

fn main() {
    unsafe {
        const buf = rtAlloc(64)
        const n = unsafe { snprintf(buf, 64, cstr("v=%d %.2f %s"), 42, 2.5, cstr("ok")) }
        print(n)
        print(rtLoadByte(rtOffset(buf, 0)) to int)
        print(rtLoadByte(rtOffset(buf, 3)) to int)
        print(rtLoadByte(rtOffset(buf, 11)) to int)
        unsafe { printf(cstr("from C\n")) }
    }
}
"#;

/// `inout` parameters: C gets the address of a copy and the copy is written back after the call.
const OUTPARAMS: &str = r#"
@link("m")
ext "C" fn frexp(x: float64, e!: int32) -> float64
@link("m")
ext "C" fn modf(x: float64, ip!: float64) -> float64

fn main() {
    var e: int32 = 0
    const m = unsafe { frexp(8.0, e!) }
    print(m)
    print(e)
    var ip = 0.0
    const f = unsafe { modf(3.75, ip!) }
    print(f)
    print(ip)
}
"#;

const OUTPARAMS_OUT: &str = "0.5\n4\n0.75\n3\n";

/// `std.ffi`: the C type aliases, a C string, and the error number.
const STD_FFI: &str = r#"
import std.ffi

ext "C" fn strlen(s: ptr) -> ffi.csize
ext "C" fn abs(x: ffi.cint) -> ffi.cint
ext "C" fn memset(p: ptr, byte: ffi.cint, n: ffi.csize) -> ptr

fn pointers() {
    const b = ffi.buffer(8)
    unsafe { memset(b.ptr(), 1, 4) }
    print(b.len(), unsafe { ffi.read<uint64>(b.ptr(), 0) })
    var xs: list<int32> = [7, 8, 9]
    unsafe { memset(ffi.dataMut(xs!), 0, 8) }
    print(xs[0], xs[2], unsafe { ffi.read<int32>(ffi.offset(ffi.data(xs), 8), 0) })
    print(ffi.isNull(ffi.nullPtr()), ffi.isNull(b.ptr()))
}

fn main() {
    pointers()
    if ffi.cstr("pelago") is some(s) {
        print(unsafe { strlen(s.ptr()) })
    }
    print(unsafe { abs(-5) })
    print(ffi.cstr("a\0b") is none)
    print(ffi.errno())
}
"#;

const STD_FFI_OUT: &str = "8 16843009\n0 9 9\ntrue false\n6\n5\ntrue\n0\n";

/// C's variables are read and written only in `unsafe` code, and only as they are declared.
#[test]
fn c_global_variables_are_checked() {
    for (source, message) in [
        (
            "ext \"C\" var opterr: int32\nfn main() { print(opterr) }\n",
            "`opterr` is a C variable",
        ),
        (
            "ext \"C\" var opterr: int32\nfn main() { opterr = 0 }\n",
            "`opterr` is a C variable",
        ),
        (
            "ext \"C\" const opterr: int32\nfn main() {}\n",
            "declare a C variable with `var`",
        ),
        (
            "ext \"C\" var opterr: int32 = 1\nfn main() {}\n",
            "one name with its type and no value",
        ),
        (
            "ext \"C\" var opterr: string\nfn main() {}\n",
            "a C variable is a number",
        ),
    ] {
        let (out, err, code, _) = pelago(&["check"], source);
        assert_ne!(code, 0, "{source}");
        assert!(format!("{out}{err}").contains(message), "{out}{err}");
    }
}

/// The interpreter has no loaded C to reach.
#[test]
fn the_interpreter_refuses_a_c_variable() {
    let source = "ext \"C\" var opterr: int32\nfn main() { unsafe { print(opterr) } }\n";
    let (out, err, code, _) = pelago(&["run", "--interp"], source);
    assert_ne!(code, 0);
    assert!(
        format!("{out}{err}").contains("`opterr` is a foreign variable"),
        "{out}{err}"
    );
}

/// `workers(4)` in a program that calls C: every worker must be a thread the C library knows, or `malloc`,
/// `errno` and `printf` on it fail. The tasks allocate on both heaps while they run.
const WORKERS: &str = r#"
import std.ffi

ext "C" fn malloc(n: int) -> ptr
ext "C" fn free(p: ptr)
ext "C" fn printf(fmt: ptr, ...) -> int32
ext "C" fn close(fd: int32) -> int32

fn work(k: int) -> task<int> {
    var n = k
    return spawn([sink n] () ~> {
        var good = 0
        var i = 0
        while i < 200 {
            const p = unsafe { malloc(64 + n) }
            var xs: [int] = []
            xs.push!(i)
            const failed = unsafe { close(-1) }
            if failed != 0 && ffi.errno() != 0 && xs[0] == i { good += 1 }
            unsafe { free(p) }
            i += 1
        }
        if ffi.cstr("") is some(s) {
            unsafe { printf(s.ptr()) }
        }
        good
    })
}

fn main() {
    print(workers(4))
    var ts: [task<int>] = []
    var k = 0
    while k < 32 {
        ts.push!(work(k))
        k += 1
    }
    var total = 0
    while ts.len() > 0 {
        const t = ts.remove!(0)
        total += t.join!!()
    }
    print(total)
    if ffi.cstr("from C\n") is some(s) {
        unsafe { printf(s.ptr()) }
    }
}
"#;

const WORKERS_OUT: &str = "4\n6400\nfrom C\n";

/// Structs by value, in both directions, against a library the system's C compiler builds (`ffi/structs.c`).
const STRUCTS: &str = r##"
@c struct point {
    x: float64
    y: float64
}

@c struct mixed {
    a: int32
    b: float32
    n: int64
}

@c struct quad {
    x: float32
    y: float32
    z: float32
    w: float32
}

@c struct pair32 {
    x: int32
    y: int32
}

@c struct rgb {
    r: uint8
    g: uint8
    b: uint8
}

@c struct big {
    a: int64
    b: int64
    c: int64
}

@c struct arr3 {
    v: [int32; 3]
}

@c struct pair64 {
    a: int64
    b: int64
}

@c struct nest {
    p: pair32
    f: float32
}

@link("LIB")
ext "C" fn p_add(a: point, b: point) -> point
@link("LIB")
ext "C" fn mixed_sum(m: mixed) -> float64
@link("LIB")
ext "C" fn mixed_make(a: int32, b: float32, n: int64) -> mixed
@link("LIB")
ext "C" fn quad_sum(q: quad) -> float32
@link("LIB")
ext "C" fn quad_make(s: float32) -> quad
@link("LIB")
ext "C" fn pair_swap(p: pair32) -> pair32
@link("LIB")
ext "C" fn rgb_sum(c: rgb) -> int32
@link("LIB")
ext "C" fn rgb_make(x: uint8) -> rgb
@link("LIB")
ext "C" fn big_make(a: int64) -> big
@link("LIB")
ext "C" fn big_sum(b: big, k: int64) -> int64
@link("LIB")
ext "C" fn arr_make(s: int32) -> arr3
@link("LIB")
ext "C" fn arr_sum(a: arr3) -> int32
@link("LIB")
ext "C" fn nest_sum(n: nest) -> float64
@link("LIB")
ext "C" fn spill(a: int64, b: int64, c: int64, d: int64, e: int64, f: int64, g: int64, p: pair64, h: int64) -> int64
@link("LIB")
ext "C" fn fspill(a: float64, b: float64, c: float64, d: float64, e: float64, f: float64, g: float64, p: point, h: float64) -> float64
@link("LIB")
ext "C" fn qspill(a: float32, b: float32, c: float32, d: float32, e: float32, f: float32, g: float32, q: quad, h: float32) -> float32
@link("LIB")
ext "C" fn narrow(a: int64, b: int64, c: int64, d: int64, e: int64, f: int64, g: int64, h: int64, i: int8, j: uint8, k: int16, l: int32, m: int64) -> int64
@link("LIB")
ext "C" fn nine(a: float32, b: float32, c: float32, d: float32, e: float32, f: float32, g: float32, h: float32, i: float32, j: float32) -> float32
@link("LIB")
ext "C" fn bump(p!: pair32)

@c @packed struct packed_head {
    tag: uint8
    len: uint32
    stamp: uint64
}

@link("LIB")
ext "C" fn packed_step(h!: packed_head)

@c @union struct c_word {
    bits: uint64
    real: float64
}

@link("LIB")
ext "C" fn word_double(w!: c_word)

@link("LIB") ext "C" var g_count: int32
@link("LIB") ext "C" var g_table: [int32; 4]
@link("LIB") ext "C" var g_pair: pair64
@link("LIB") ext "C" var g_op: ext "C" fn(int32) -> int32
@link("LIB") ext "C" fn g_total() -> int64
@link("LIB") @symbol("pair_bump") ext "C" fn bump_pair(inout p: pair64)

fn main() {
    const s = unsafe { p_add(point { x: 1.0, y: 2.0 }, point { x: 10.0, y: 20.0 }) }
    print("#(s.x) #(s.y)")
    print(unsafe { mixed_sum(mixed { a: 1, b: 2.0, n: 3 }) })
    const m = unsafe { mixed_make(4, 5.0, 6) }
    print("#(m.a) #(m.b) #(m.n)")
    print(unsafe { quad_sum(quad { x: 1.0, y: 2.0, z: 3.0, w: 4.0 }) })
    const q = unsafe { quad_make(7.0) }
    print("#(q.x) #(q.y) #(q.z) #(q.w)")
    var p = pair32 { x: 3, y: 4 }
    const w = unsafe { pair_swap(p) }
    print("#(w.x) #(w.y) #(p.x)")
    unsafe { bump(p!) }
    print("#(p.x) #(p.y)")
    print(unsafe { rgb_sum(rgb { r: 1, g: 2, b: 3 }) })
    const c = unsafe { rgb_make(9) }
    print("#(c.r) #(c.g) #(c.b)")
    const b = unsafe { big_make(5) }
    print("#(b.a) #(b.b) #(b.c)")
    print(unsafe { big_sum(b, 7) })
    const a = unsafe { arr_make(2) }
    print(unsafe { arr_sum(a) })
    print(unsafe { nest_sum(nest { p: pair32 { x: 1, y: 2 }, f: 3.0 }) })
    print(unsafe { spill(1, 1, 1, 1, 1, 1, 1, pair64 { a: 2, b: 3 }, 4) })
    print(unsafe { fspill(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, point { x: 2.0, y: 3.0 }, 4.0) })
    print(unsafe { qspill(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, quad { x: 1.0, y: 2.0, z: 3.0, w: 4.0 }, 5.0) })
    print(unsafe { narrow(1, 1, 1, 1, 1, 1, 1, 1, -2, 200, -3, 4, 5) })
    print(unsafe { nine(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0) })
    var head = packed_head { tag: 1, len: 2, stamp: 3 }
    unsafe { packed_step(head!) }
    print(head.tag, head.len, head.stamp)
    var cw = c_word { real: 1.25 }
    unsafe { word_double(cw!) }
    print(cw.real, cw.bits)
    unsafe {
        g_count += 1
        g_table[2] = 31
        g_pair.b = 5
        bump_pair(g_pair!)
        const op = g_op
        print(g_count, g_table[2], g_pair.a, g_pair.b, op(14))
        print(g_total())
    }
}
"##;

const STRUCTS_OUT: &str = "11 42\n321\n5 6 7\n4321\n7 8 9 10\n4 3 3\n4 6\n3002001\n9 10 11\n5 10 15\n8605\n432\n321\n43228\n43228\n5307\n5039899988\n328\n2 12 300\n2.5 4612811918334230528\n8 31 4 6 42\n6039\n";

/// Bit fields, against the C compiler's own layout of the same declarations.
const FIELD_ALIGN: &str = r#"
import std.ffi

@c struct at_eight {
    x: uint8
    @align(8) y: uint32
}

@c struct at_four {
    a: uint8
    @align(4) b: uint8
    c: uint16
}

@c struct at_floats {
    f: float32
    @align(8) g: float32
}

@c @packed struct at_packed {
    a: uint8
    @align(4) b: uint32
    c: uint16
}

@c struct at_bits {
    a: uint8 : 3
    @align(4) b: uint8 : 4
    c: uint8
}

@c @union struct at_union {
    a: uint8
    @align(8) b: uint32
}

@c struct at_sixteen {
    a: uint8
    @align(16) b: uint64
}

@link("LIB")
ext "C" fn at_info(which: int32) -> int32

@link("LIB")
ext "C" fn at_offset(which: int32) -> int32

@link("LIB")
ext "C" fn at_address(p!: at_cell) -> int32

@c struct at_cell {
    v: uint64
}

open obj keeper {
    x: uint8 = 1
    @align(16) y: at_cell
}

obj heir: keeper {
    z: uint8 = 3
    @align(16) w: at_cell
}

@link("LIB")
ext "C" fn at_next(v: at_eight) -> at_eight

@link("LIB")
ext "C" fn at_stacked(a: int64, b: int64, c: int64, d: int64, e: int64, f: int64, g: int64, v: at_eight) -> int64

@link("LIB")
ext "C" fn at_small(v: at_four) -> int32

@link("LIB")
ext "C" fn at_two(v: at_floats) -> float32

@link("LIB")
ext "C" fn at_packed_step(p!: at_packed)

@link("LIB")
ext "C" fn at_bits_step(p!: at_bits)

@link("LIB")
ext "C" fn at_union_step(p!: at_union)

@link("LIB")
ext "C" fn at_sixteen_step(p!: at_sixteen)

fn info<T>() -> int = ffi.sizeOf<T>() * 100 + ffi.alignOf<T>()

fn main() {
    print(info<at_eight>() == (unsafe { at_info(0) } to int))
    print(info<at_four>() == (unsafe { at_info(1) } to int))
    print(info<at_floats>() == (unsafe { at_info(2) } to int))
    print(info<at_packed>() == (unsafe { at_info(3) } to int))
    print(info<at_bits>() == (unsafe { at_info(4) } to int))
    print(info<at_union>() == (unsafe { at_info(5) } to int))
    print(info<at_sixteen>() == (unsafe { at_info(6) } to int))
    const e = at_eight { x: 3, y: 9 }
    const n = unsafe { at_next(e) }
    print(n.x, n.y)
    print(unsafe { at_stacked(1, 2, 3, 4, 5, 6, 7, e) })
    print(unsafe { at_small(at_four { a: 1, b: 2, c: 3 }) })
    print(unsafe { at_two(at_floats { f: 0.5, g: 1.5 }) })
    var p = at_packed { a: 1, b: 2, c: 3 }
    unsafe { at_packed_step(p!) }
    print(p.a, p.b, p.c)
    var b = at_bits { a: 1, b: 2, c: 3 }
    unsafe { at_bits_step(b!) }
    print(b.a, b.b, b.c)
    var u = at_union { b: 41 }
    unsafe { at_union_step(u!) }
    print(u.b)
    var s = at_sixteen { a: 1, b: 2 }
    unsafe { at_sixteen_step(s!) }
    print(s.a, s.b)
    print(ffi.offsetOf<at_eight>("y") == (unsafe { at_offset(0) } to int))
    print(ffi.offsetOf<at_four>("c") == (unsafe { at_offset(1) } to int))
    print(ffi.offsetOf<at_packed>("c") == (unsafe { at_offset(2) } to int))
    print(ffi.offsetOf<at_sixteen>("b") == (unsafe { at_offset(3) } to int))
    print(ffi.offsetOf<at_union>("b") == (unsafe { at_offset(4) } to int))
    /// Fields of objects, the bases' included, sit where `@align` says.
    var keep: [heir] = []
    for i in 0..40 {
        keep.push!(heir { y: at_cell { v: 2 }, w: at_cell { v: 4 } })
    }
    var off = 0
    for h! in keep {
        off += unsafe { at_address(h.y!) + at_address(h.w!) } to int
    }
    print(off, keep[39].x, keep[39].y.v, keep[39].z, keep[39].w.v)
}
"#;

const FIELD_ALIGN_OUT: &str =
    "true\ntrue\ntrue\ntrue\ntrue\ntrue\ntrue\n4 10\n903028\n30201\n15.5\n2 3 4\n2 3 4\n42\n2 3\ntrue\ntrue\ntrue\ntrue\ntrue\n0 1 3 3 5\n";

const BITS: &str = r##"
import std.ffi

@c struct version_length {
    version: uint32 : 4 = 4
    length: uint32 : 12
    id: uint32 : 16
}

@c struct mixed_bits {
    a: uint8 : 4
    b: uint32 : 4
    c: int32 : 12
    _: uint32 : 3
    d: bool : 1
    e: uint64 : 40
    f: uint16
    g: int : 7
    _: uint32 : 0
    h: uint32 : 9
}

@c @packed struct tight_bits {
    a: uint8 : 3
    b: uint32 : 30
    c: uint64 : 64
    d: int8 : 5
}

@link("LIB")
ext "C" fn bits_size(which: int32) -> int32

@link("LIB")
ext "C" fn version_step(p!: version_length)

@link("LIB")
ext "C" fn mixed_step(p!: mixed_bits)

@link("LIB")
ext "C" fn tight_step(p!: tight_bits)

fn main() {
    print(ffi.sizeOf<version_length>() == (unsafe { bits_size(0) } to int))
    print(ffi.sizeOf<mixed_bits>() == (unsafe { bits_size(1) } to int))
    print(ffi.sizeOf<tight_bits>() == (unsafe { bits_size(2) } to int))
    var v = version_length { length: 1500, id: 77 }
    unsafe { version_step(v!) }
    print(v.version, v.length, v.id)
    var m = mixed_bits { a: 9, b: 5, c: -1000, d: true, e: 0x12_3456_789a, f: 7, g: -3, h: 300 }
    unsafe { mixed_step(m!) }
    print(m.a, m.b, m.c, m.d, m.e, m.f, m.g, m.h)
    m.a += 2
    m.g = 63
    print(m.a, m.b, m.g, m.h)
    var t = tight_bits { a: 5, b: 0x2aaa_aaaa, c: 0xfedc_ba98_7654_3210, d: -15 }
    unsafe { tight_step(t!) }
    print(t.a, t.b, t.c, t.d)
    const other = version_length { ...v, id: 3 }
    switch other {
        case version_length { id, length, .. }: print(id, length)
    }
}
"##;

const BITS_OUT: &str = "true\ntrue\ntrue\n5 1600 76\n10 7 -2000 false 78187493531 8 -4 301\n12 7 63 301\n2 715827883 18364758544493064721 15\n3 1600\n";

/// Pelago functions handed to C: the C library's `qsort` and the test library's callers.
const CALLBACKS: &str = r##"
import std.ffi

ext "C" fn qsort(base: ptr, n: uint64, size: uint64, cmp: fn(ptr, ptr) -> int32)
@link("LIB")
ext "C" fn apply(f: fn(int32, int32) -> int32, a: int32, b: int32) -> int32
@link("LIB")
ext "C" fn churn(f: fn(float64, float64) -> float64, n: int32) -> float64
@link("LIB")
ext "C" fn mixed_args(f: fn(int8, float64, uint8, float32) -> int32) -> int32
@link("LIB")
ext "C" fn count_if(pred: fn(int32) -> bool, n: int32) -> int32
@link("LIB")
ext "C" fn each(f: fn(ptr, int32), ud: ptr, n: int32)
@link("LIB")
ext "C" fn threads_start(work: fn(int32), times: int32)
@link("LIB")
ext "C" fn threads_join()
@link("LIB")
ext "C" fn threads_churn(work: fn(int32), count: int32)
@link("LIB")
ext "C" fn many(f: fn(int, float64, int, float64, int, int, int, int, int, float64, float64, float64, float64, float64, float64, float64, float64, float64) -> float64) -> float64

fn weigh(a: int, b: float64, c: int, d: float64, e: int, f: int, g: int, h: int, i: int, j: float64, k: float64, l: float64, m: float64, n: float64, o: float64, p: float64, q: float64, r: float64) -> float64 {
    const ints = a + 10 * c + 100 * e + 1000 * f + 10000 * g + 100000 * h + 1000000 * i
    const floats = b + d + j + 2.0 * k + 3.0 * l + 4.0 * m + 5.0 * n + 6.0 * o + 7.0 * p + 8.0 * q + 9.0 * r
    (ints to float64) + floats
}

fn ascending(a: ptr, b: ptr) -> int32 {
    const x = unsafe { ffi.read<int32>(a, 0) }
    const y = unsafe { ffi.read<int32>(b, 0) }
    x - y
}

fn sub(a: int32, b: int32) -> int32 = a - b

fn busy(a: float64, b: float64) -> float64 {
    const c = a * 2.0
    const d = b * 3.0
    const e = c + d
    const f = e * a
    const g = f - c
    (a + b) + (c + d + e + f + g) * 0.0
}

fn blend(a: int8, b: float64, c: uint8, d: float32) -> int32 = ((a to int32) * 1000) + (if b == 2.5 { 500 } else { 0 }) + (c to int32) + (if d == 0.5 { 1 } else { 0 })

fn even(i: int32) -> bool = i % 2 == 0

fn total(ud: ptr, i: int32) {
    unsafe { ffi.write<int64>(ud, 0, ffi.read<int64>(ud, 0) + (i to int64)) }
}

/// Allocates and frees enough that threads sharing the heap without care would corrupt it.
fn fill(k: int32) {
    var xs: [string] = []
    for i in 0..40 {
        xs.push!("item #k #i")
    }
    if xs[39] != "item #k 39" {
        print("bad", xs[39])
    }
}

fn main() {
    unsafe {
        const xs = rtAlloc(20)
        var i = 0
        for v in [30, 10, 50, 20, 40] {
            unsafe { ffi.write<int32>(xs, i * 4, v to int32) }
            i += 1
        }
        unsafe { qsort(xs, 5, 4, ascending) }
        for k in 0..5 {
            print(unsafe { ffi.read<int32>(xs, k * 4) })
        }
        print(unsafe { apply(sub, 9, 4) })
        print(unsafe { churn(busy, 100) })
        print(unsafe { mixed_args(blend) })
        print(unsafe { count_if(even, 11) })
        const sum = rtAlloc(8)
        unsafe { ffi.write<int64>(sum, 0, 0) }
        unsafe { each(total, sum, 100) }
        print(unsafe { ffi.read<int64>(sum, 0) })
        print(unsafe { many(weigh) })
        unsafe { threads_start(fill, 500) }
        for n in 0..2000 {
            fill((100 + n % 3).wrapToInt32())
        }
        unsafe { threads_join() }
        unsafe { threads_churn(fill, 200) }
        print("threads done")
    }
}
"##;

const CALLBACKS_OUT: &str =
    "10\n20\n30\n40\n50\n50\n30330\n-2299\n6\n5050\n7654606.75\nthreads done\n";

/// C function pointers: struct fields, results, `to ptr` and back, and callbacks with more parameters than
/// the registers hold.
const C_POINTERS: &str = r##"
import std.ffi

@c
struct pair {
    a: int
    b: float64
}

@c
struct big {
    a: int
    b: int
    c: int
}

fn grow(p: pair, n: int8) -> pair = pair { a: p.a + (n to int), b: p.b * 2.0 }
fn spread(x: big, y: pair) -> big = big { a: x.c + y.a, b: x.a, c: x.b }

@c
struct ops {
    add: ext "C" fn(int32, int32) -> int32
    log: ext "C" fn(int32)
}

ext "C" fn qsort(base: ptr, n: int, size: int, compare: ext "C" fn(ptr, ptr) -> int32)
ext "C" fn abs(x: int32) -> int32

fn add(a: int32, b: int32) -> int32 = a + b
fn show(x: int32) { print("show", x) }

fn six(a: int32, b: int8, c: int, d: float64, e: bool, f: int32) -> int {
    print(a, b, c, d, e, f)
    c + 1
}

fn nine(a: int, b: float64, c: int, d: float64, e: int, f: int, g: int, h: int, i: int) -> int {
    print(a, b, c, d, e, f, g, h, i)
    a + i
}

fn up(a: ptr, b: ptr) -> int32 {
    unsafe { ffi.read<int32>(a, 0) - ffi.read<int32>(b, 0) }
}

fn pick() -> ext "C" fn(int32, int32) -> int32 = add

fn main() {
    const t = ops { add: add, log: show }
    unsafe {
        print((t.add)(2, 3), t.add(4, 5))
        t.log(7)
    }
    const g = pick()
    print(unsafe { g(10, 20) })
    const s: ext "C" fn(int32, int8, int, float64, bool, int32) -> int = six
    print(unsafe { s(1, -2, 3000000000, 4.5, true, 6) })
    const n: ext "C" fn(int, float64, int, float64, int, int, int, int, int) -> int = nine
    print(unsafe { n(1, 2.5, 3, 4.5, 5, 6, 7, 8, 9) })
    var xs: list<int32> = [3, 1, 2]
    unsafe { qsort(ffi.dataMut(xs!), 3, 4, up) }
    print(xs[0], xs[1], xs[2])
    const p = g to ptr
    const back = unsafe { p to ext "C" fn(int32, int32) -> int32 }
    print(unsafe { back(1, 1) })
    const gr: ext "C" fn(pair, int8) -> pair = grow
    const q = unsafe { gr(pair { a: 40, b: 1.5 }, 2) }
    print(q.a, q.b)
    const sp: ext "C" fn(big, pair) -> big = spread
    const w = unsafe { sp(big { a: 1, b: 2, c: 3 }, q) }
    print(w.a, w.b, w.c)
}
"##;

const C_POINTERS_OUT: &str = "5 9\nshow 7\n30\n1 -2 3000000000 4.5 true 6\n3000000001\n1 2.5 3 4.5 5 6 7 8 9\n10\n1 2 3\n2\n42 3\n45 1 2\n";

/// `__int128`, vectors, a complex number and a `va_list` passed on.
const RARE: &str = r#"
@vector struct f4 { v: [float32; 4] }
@vector struct f2 { x: float32, y: float32 }
@c struct complex { re: float64, im: float64 }

@link("LIB")
ext "C" fn neg128(x: int128) -> int128
@link("LIB")
ext "C" fn spill128(a: int64, b: int64, c: int64, d: int64, e: int64, x: int128, t: int64) -> int64
@link("LIB")
ext "C" fn odd128(a: int32, x: int128, t: int64) -> int64
@link("LIB")
ext "C" fn late128(a: int64, b: int64, c: int64, d: int64, e: int64, f: int64, g: int64, h: int64, s: int64, x: int128) -> int128
@link("LIB")
ext "C" fn neg128_address() -> ext "C" fn(int128) -> int128
@link("LIB")
ext "C" fn apply128(f: fn(int128) -> int128, x: int128) -> int128
@link("LIB")
ext "C" fn add4(a: f4, b: f4) -> f4
@link("LIB")
ext "C" fn add2(a: f2, b: f2) -> f2
@link("LIB")
ext "C" fn ninth(a: f4, b: f4, c: f4, d: f4, e: f4, f: f4, g: f4, h: f4, n: int32, i: f4) -> float32
@link("LIB")
ext "C" fn apply4(f: fn(f4, f4) -> f4, x: f4) -> f4
@link("LIB")
ext "C" fn turned(z: complex) -> complex
@link("LIB")
ext "C" fn sum_list(ignored: ptr, args: ptr) -> int32
@link("LIB")
ext "C" fn pass_list(f: fn(ptr, ptr) -> int32) -> int32

fn twice(x: int128) -> int128 { x + x }
fn plus(a: f4, b: f4) -> f4 { f4 { v: [a.v[0] + b.v[0], a.v[1], a.v[2], a.v[3] + b.v[3]] } }
fn hand_on(data: ptr, args: ptr) -> int32 { unsafe { sum_list(data, args) } }

fn main() {
    const big: int128 = 170141183460469231731687303715884105000
    const x: int128 = 36893488147419103239
    print(unsafe { neg128(big) })
    print(unsafe { spill128(1, 2, 3, 4, 5, x, 6) })
    print(unsafe { odd128(3, x, 4) })
    print(unsafe { late128(1, 2, 3, 4, 5, 6, 7, 8, 9, x) })
    const negate = unsafe { neg128_address() }
    print(unsafe { negate(x) })
    print(unsafe { apply128(twice, x) })
    const a = f4 { v: [1.0, 2.0, 3.0, 4.0] }
    const b = f4 { v: [10.0, 20.0, 30.0, 40.0] }
    const s = unsafe { add4(a, b) }
    print(s.v[0] + s.v[3] * 1000.0)
    const t = unsafe { add2(f2 { x: 1.5, y: 2.5 }, f2 { x: 1.0, y: 1.0 }) }
    print(t.x + t.y * 100.0)
    print(unsafe { ninth(a, a, a, a, a, a, a, b, 7, b) })
    const u = unsafe { apply4(plus, a) }
    print(u.v[0] + u.v[3] * 100.0)
    const z = unsafe { turned(complex { re: 1.0, im: 2.0 }) }
    print(z.re * 10.0 + z.im)
    print(unsafe { pass_list(hand_on) })
}
"#;

const RARE_OUT: &str = "-170141183460469231731687303715884105000\n67254321\n4723\n36893488147419103257\n-36893488147419103239\n73786976294838206478\n44011\n352.5\n11021\n802\n21\n42\n";

/// `long double`, whatever it is on the target.
const LONG: &str = r#"
import std.ffi

@link("LIB")
ext "C" fn third(x: ffi.clongdouble) -> ffi.clongdouble
@link("LIB")
ext "C" fn sum_long(a: int32, x: ffi.clongdouble, y: ffi.clongdouble) -> ffi.clongdouble
@link("LIB")
ext "C" fn apply_long(f: fn(ffi.clongdouble) -> ffi.clongdouble, x: ffi.clongdouble) -> ffi.clongdouble

fn doubled(x: ffi.clongdouble) -> ffi.clongdouble = ffi.toLongDouble(ffi.fromLongDouble(x) * 2.0)

fn show(x: ffi.clongdouble) {
    print(ffi.fromLongDouble(x).toFloat())
}

fn main() {
    const x = ffi.toLongDouble(7.5)
    show(unsafe { third(x) })
    show(unsafe { sum_long(1, x, ffi.toLongDouble(-0.25)) })
    show(unsafe { apply_long(doubled, x) })
    show(unsafe { third(ffi.toLongDouble(0.0)) })
}
"#;

const LONG_OUT: &str = "2.5\n8.25\n16\n0\n";

/// `LONG` against a MinGW library, whose `long double` is x87's even on Windows.
#[cfg(all(windows, target_arch = "x86_64"))]
fn mingw_long() -> String {
    LONG.replace("ffi.clongdouble", "ffi.mingwlongdouble")
        .replace("ffi.toLongDouble", "ffi.toMingwLongDouble")
        .replace("ffi.fromLongDouble", "ffi.fromMingwLongDouble")
}

/// `float128` as C's `__float128`, which only Linux has.
const QUAD: &str = r#"
@link("LIB")
ext "C" fn twice128(x: float128) -> float128

fn main() {
    print(unsafe { twice128(1.25) })
}
"#;

/// A `@threadLocal` variable is this thread's copy: C sees what Pelago writes and the other way round.
const THREAD_LOCAL: &str = r#"
@link("LIB")
@symbol("tls_count")
@threadLocal
ext "C" var count: int32

@link("LIB")
ext "C" fn tls_bump()

fn main() {
    print(unsafe { count })
    unsafe { count = 9 }
    print(unsafe { count })
    unsafe { tls_bump() }
    print(unsafe { count })
}
"#;

/// Builds the C library in a fresh directory and gives the directory, or `None` when this machine has no C
/// compiler for the target (never on CI).
fn c_library(cc: &[&str], file: &str) -> Option<std::path::PathBuf> {
    c_library_of("structs.c", cc, file)
}

fn c_library_of(source: &str, cc: &[&str], file: &str) -> Option<std::path::PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "pelago-ffi-c-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/ffi")
        .join(source);
    for compiler in cc {
        let built = Command::new(compiler)
            .args(["-shared", "-O1", "-o"])
            .arg(dir.join(file))
            .arg(&source)
            .args(if cfg!(windows) {
                &[][..]
            } else {
                &["-fPIC"][..]
            })
            .output();
        match built {
            Ok(o) if o.status.success() => return Some(dir),
            Ok(o) => eprintln!("{compiler}: {}", String::from_utf8_lossy(&o.stderr)),
            Err(e) => eprintln!("{compiler}: {e}"),
        }
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "no C compiler built the test library"
    );
    None
}

/// Builds `STRUCTS` against the library in `dir` and runs it, through `runner` when the machine needs one.
fn run_structs(dir: &std::path::Path, link: &str, flags: &[&str], runner: &[&str]) {
    run_against(dir, link, flags, runner, STRUCTS, STRUCTS_OUT);
    run_against(dir, link, flags, runner, CALLBACKS, CALLBACKS_OUT);
    run_against(dir, link, flags, runner, BITS, BITS_OUT);
    run_against(dir, link, flags, runner, FIELD_ALIGN, FIELD_ALIGN_OUT);
    run_against(dir, link, flags, runner, RARE, RARE_OUT);
    run_against(dir, link, flags, runner, LONG, LONG_OUT);
    if cfg!(unix) {
        run_against(dir, link, flags, runner, THREAD_LOCAL, "5\n9\n10\n");
    }
    if cfg!(target_os = "linux") {
        run_against(dir, link, flags, runner, QUAD, "2.5\n");
    }
}

fn run_against(
    dir: &std::path::Path,
    link: &str,
    flags: &[&str],
    runner: &[&str],
    program: &str,
    want: &str,
) {
    let file = dir.join("prog.pel");
    std::fs::write(&file, program.replace("LIB", link)).unwrap();
    let exe = dir.join(if cfg!(windows) { "prog.exe" } else { "prog" });
    let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("build")
        .args(flags)
        .arg("-o")
        .arg(&exe)
        .arg(&file)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut cmd = match runner.split_first() {
        Some((first, rest)) => {
            let mut c = Command::new(first);
            c.args(rest).arg(&exe);
            c
        }
        None => Command::new(&exe),
    };
    let out = cmd.current_dir(dir).output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        want,
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0));
}

/// `std.os.linux`'s raw calls agree with the portable ones and give errors as negated numbers.
const RAW_LINUX: &str = r#"
import std.os
import std.os.linux

fn main() {
    print(unsafe { linux.syscall0(linux.sysGetpid) } == os.pid())
    print(unsafe { linux.syscall1(linux.sysClose, -1) })
}
"#;

/// A program that names a library which is not the system's (`@link("pelt")`).
const OWN_LIBRARY: &str = r#"
@link("pelt")
ext "C" fn nine(a: float32, b: float32, c: float32, d: float32, e: float32, f: float32, g: float32, h: float32, i: float32, j: float32) -> float32

fn main() {
    print(unsafe { nine(1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0) })
}
"#;

/// The library `file` in `dir` is found with `--lib-path`, and beside a built program without it.
fn find_own_library(dir: &std::path::Path, file: &str, flags: &[&str], runner: &[&str]) {
    let source = dir.join("own.pel");
    std::fs::write(&source, OWN_LIBRARY).unwrap();
    let lib_path = format!("--lib-path={}", dir.display());
    let apart = dir.join("apart");
    std::fs::create_dir_all(&apart).unwrap();
    let exe_name = if cfg!(windows) { "own.exe" } else { "own" };
    let check = |mut cmd: Command| {
        let out = cmd.output().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "328\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let build = |extra: &[&str], exe: &std::path::Path| {
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .arg("build")
            .args(flags)
            .args(extra)
            .arg("-o")
            .arg(exe)
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    let start = |exe: &std::path::Path| match runner.split_first() {
        Some((first, rest)) => {
            let mut c = Command::new(first);
            c.args(rest).arg(exe);
            c
        }
        None => Command::new(exe),
    };
    // Windows keeps no search path in a program.
    if !cfg!(windows) {
        let exe = apart.join(exe_name);
        build(&[&lib_path], &exe);
        check(start(&exe));
    }
    if runner.is_empty() {
        let mut run = Command::new(env!("CARGO_BIN_EXE_pelago"));
        run.arg("run");
        // Plain `run` interprets on macOS, and the interpreter makes no foreign calls.
        if cfg!(target_os = "macos") {
            run.arg("--native");
        }
        run.args(flags).arg(&lib_path).arg(&source);
        check(run);
    }
    let beside = dir.join("beside");
    std::fs::create_dir_all(&beside).unwrap();
    std::fs::copy(dir.join(file), beside.join(file)).unwrap();
    let exe = beside.join(exe_name);
    build(&[], &exe);
    check(start(&exe));
}

#[test]
fn a_library_path_that_is_not_there_is_refused() {
    let (_, err, code, _) = pelago(
        &["build", "--lib-path=no-such-directory", "-o", "p"],
        NUMBERS,
    );
    assert!(err.contains("--lib-path"), "{err}");
    assert_eq!(code, 2);
}

/// `build --lib`: a C program includes the header, links the library and calls it, also from several
/// threads at once. `runner` is the emulator of a cross build.
fn run_exporting(cc: &str, flags: &[&str], runner: &[&str]) {
    let library = if cfg!(target_os = "macos") {
        "libcalc.dylib"
    } else if cfg!(windows) {
        "calc.dll"
    } else {
        "libcalc.so"
    };
    // One directory per build: the tests run side by side.
    let dir = std::env::temp_dir().join(format!(
        "pelago-export-{}-{}",
        std::process::id(),
        flags.join("")
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("calc.pel"), include_str!("ffi/exports.pel")).unwrap();
    std::fs::write(dir.join("main.c"), include_str!("ffi/exports.c")).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "--lib"])
        .args(flags)
        .args(["-o", library, "calc.pel"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    // A library that never prints leaves the output buffer out of its runtime.
    std::fs::write(dir.join("quiet.pel"), "@export\nfn q(a: int) -> int = a\n").unwrap();
    let quiet = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .args(["build", "--lib"])
        .args(flags)
        .args(["-o", "libquiet", "quiet.pel"])
        .current_dir(&dir)
        .output()
        .unwrap();
    assert!(
        quiet.status.success(),
        "{}",
        String::from_utf8_lossy(&quiet.stderr)
    );
    let mut link = Command::new(cc);
    link.current_dir(&dir).arg("main.c");
    if cfg!(windows) {
        // Through the import library, as Microsoft's linker would (MinGW takes either).
        link.arg("calc.lib");
    } else {
        link.args(["-L.", "-lcalc"])
            .arg(format!("-Wl,-rpath,{}", dir.display()));
    }
    let linked = link.args(["-lpthread", "-o", "main"]).output().unwrap();
    assert!(
        linked.status.success(),
        "{}",
        String::from_utf8_lossy(&linked.stderr)
    );
    let program = dir.join(if cfg!(windows) { "main.exe" } else { "main" });
    let run = |args: &[&str]| {
        let mut c = match runner.split_first() {
            Some((first, rest)) => {
                let mut c = Command::new(first);
                c.args(rest)
                    .arg("-E")
                    .arg(format!("LD_LIBRARY_PATH={}", dir.display()))
                    .arg(&program);
                c
            }
            None => Command::new(&program),
        };
        c.args(args).env("LD_LIBRARY_PATH", &dir).output().unwrap()
    };
    let out = run(&[]);
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).replace('\r', ""),
        "1275\n10936\n11 22\n2 4 19 5 12\n8 5\n[hello, bob] 4 0\nfirst second \n6 0 2 4 6 14\n\
         4999950000\n4999950000\n4999950000\n4999950000\n7 42\n2 4 2 1\n-4 -7 11 2 30 40\ndone\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0));
    // A stop ends the host with the message and status 1.
    let out = run(&["trap"]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("stopped: arithmetic overflow"), "{err}");
    assert_eq!(out.status.code(), Some(1));
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod linux_x86_64 {
    use super::*;

    #[test]
    fn a_c_program_calls_a_pelago_library() {
        let Some(cc) = ["cc", "gcc", "clang"]
            .into_iter()
            .find(|c| Command::new(c).arg("--version").output().is_ok())
        else {
            assert!(std::env::var_os("CI").is_none(), "no C compiler");
            return;
        };
        run_exporting(cc, &[], &[]);
    }

    #[test]
    fn raw_system_calls() {
        let (out, err, code, _) = pelago(&["run"], RAW_LINUX);
        assert_eq!(out, "true\n-9\n", "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn a_library_of_the_programs_own_is_found() {
        if let Some(dir) = c_library(&["cc", "gcc", "clang"], "libpelt.so") {
            find_own_library(&dir, "libpelt.so", &[], &[]);
        }
    }

    #[test]
    fn a_library_is_loaded_while_running() {
        if let Some(dir) = c_library(&["cc", "gcc", "clang"], "libpelt.so") {
            run_loaded(&dir, "libpelt.so", &[], &[]);
        }
    }

    #[test]
    fn calls_run_through_the_loader() {
        for flags in [&["run"][..], &["run", "--spawn"]] {
            let (out, err, code, _) = pelago(flags, NUMBERS);
            assert_eq!(out, NUMBERS_OUT, "{flags:?}: {err}");
            assert_eq!(code, 0);
        }
    }

    #[test]
    fn a_variadic_call_and_the_c_library_exit() {
        let (out, err, code, _) = pelago(&["run"], VARIADIC);
        assert_eq!(code, 0, "{err}");
        // The C library's own buffer is written when the program ends, so it comes last.
        assert_eq!(out, "12\n118\n50\n107\nfrom C\n", "{err}");
    }

    #[test]
    fn inout_parameters_are_copied_in_and_out() {
        let (out, err, code, _) = pelago(&["run"], OUTPARAMS);
        assert_eq!(out, OUTPARAMS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn workers_are_threads_of_the_c_library() {
        for flag in [&["run"][..], &["run", "--no-opt"][..]] {
            let (out, err, code, _) = pelago(flag, WORKERS);
            assert_eq!(out, WORKERS_OUT, "{err}");
            assert_eq!(code, 0);
        }
    }

    #[test]
    fn c_function_pointers_work() {
        let (out, err, code, _) = pelago(&["run"], C_POINTERS);
        assert_eq!(out, C_POINTERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn std_ffi_works() {
        let (out, err, code, _) = pelago(&["run"], STD_FFI);
        assert_eq!(out, STD_FFI_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn structs_and_callbacks_cross() {
        if let Some(dir) = c_library(&["cc", "gcc", "clang"], "libt.so") {
            let link = dir.join("libt.so");
            run_structs(&dir, link.to_str().unwrap(), &[], &[]);
        }
    }

    #[test]
    fn only_programs_with_foreign_calls_are_dynamic() {
        let (_, err, code, dir) = pelago(&["build", "-o", "dyn"], NUMBERS);
        assert_eq!(code, 0, "{err}");
        let bytes = std::fs::read(dir.join("dyn")).unwrap();
        assert!(
            has_interp(&bytes),
            "a program with foreign calls needs the loader"
        );
        let (_, err, code, dir) = pelago(
            &["build", "-o", "stat"],
            "fn main() {\n    print(1 + 1)\n}\n",
        );
        assert_eq!(code, 0, "{err}");
        let bytes = std::fs::read(dir.join("stat")).unwrap();
        assert!(!has_interp(&bytes), "a static program must stay static");
    }

    /// Whether the ELF file has a `PT_INTERP` program header.
    fn has_interp(b: &[u8]) -> bool {
        let phoff = u64::from_le_bytes(b[32..40].try_into().unwrap()) as usize;
        let phnum = u16::from_le_bytes(b[56..58].try_into().unwrap()) as usize;
        (0..phnum).any(|i| {
            u32::from_le_bytes(b[phoff + 56 * i..phoff + 56 * i + 4].try_into().unwrap()) == 3
        })
    }
}

/// Linux AArch64 programs: directly on an ARM Linux machine, else under `qemu-aarch64` with the cross C
/// library (`apt install qemu-user libc6-arm64-cross`); skipped where neither is there.
#[cfg(target_os = "linux")]
mod linux_aarch64 {
    use super::*;

    fn runner() -> Option<Vec<&'static str>> {
        if cfg!(target_arch = "aarch64") {
            return Some(vec![]);
        }
        let qemu = Command::new("qemu-aarch64")
            .arg("--version")
            .output()
            .ok()?;
        (qemu.status.success() && std::path::Path::new("/usr/aarch64-linux-gnu").exists())
            .then(|| vec!["qemu-aarch64", "-L", "/usr/aarch64-linux-gnu"])
    }

    fn run_built(src: &str) -> Option<(String, String, i32)> {
        let runner = runner()?;
        let (_, err, code, dir) = pelago(&["build", "--arch=aarch64", "-o", "prog"], src);
        assert_eq!(code, 0, "{err}");
        let exe = dir.join("prog");
        let mut cmd = match runner.split_first() {
            Some((first, rest)) => {
                let mut c = Command::new(first);
                c.args(rest).arg(&exe);
                c
            }
            None => Command::new(&exe),
        };
        let out = cmd.output().unwrap();
        Some((
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap_or(-1),
        ))
    }

    #[test]
    fn raw_system_calls() {
        let Some((out, err, code)) = run_built(RAW_LINUX) else {
            return;
        };
        assert_eq!(out, "true\n-9\n", "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn calls_run_through_the_loader() {
        let Some((out, err, code)) = run_built(NUMBERS) else {
            return;
        };
        assert_eq!(out, NUMBERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn structs_and_callbacks_cross() {
        let Some(runner) = runner() else { return };
        let cc: &[&str] = if cfg!(target_arch = "aarch64") {
            &["cc", "gcc", "clang"]
        } else {
            &["aarch64-linux-gnu-gcc"]
        };
        // The cross compiler is not part of every CI image that has qemu.
        if !cfg!(target_arch = "aarch64")
            && Command::new("aarch64-linux-gnu-gcc")
                .arg("--version")
                .output()
                .is_err()
        {
            return;
        }
        if let Some(dir) = c_library(cc, "libt.so") {
            let link = dir.join("libt.so");
            run_structs(&dir, link.to_str().unwrap(), &["--arch=aarch64"], &runner);
        }
    }

    #[test]
    fn a_library_of_the_programs_own_is_found() {
        let Some(runner) = runner() else { return };
        let cc: &[&str] = if cfg!(target_arch = "aarch64") {
            &["cc", "gcc", "clang"]
        } else if Command::new("aarch64-linux-gnu-gcc")
            .arg("--version")
            .output()
            .is_ok()
        {
            &["aarch64-linux-gnu-gcc"]
        } else {
            return;
        };
        if let Some(dir) = c_library(cc, "libpelt.so") {
            find_own_library(&dir, "libpelt.so", &["--arch=aarch64"], &runner);
        }
    }

    #[test]
    fn a_c_program_calls_a_pelago_library() {
        let Some(runner) = runner() else { return };
        let cc = if cfg!(target_arch = "aarch64") {
            "cc"
        } else {
            "aarch64-linux-gnu-gcc"
        };
        if Command::new(cc).arg("--version").output().is_err() {
            return;
        }
        run_exporting(cc, &["--arch=aarch64"], &runner);
    }

    #[test]
    fn a_library_is_loaded_while_running() {
        let Some(runner) = runner() else { return };
        let cc: &[&str] = if cfg!(target_arch = "aarch64") {
            &["cc", "gcc", "clang"]
        } else if Command::new("aarch64-linux-gnu-gcc")
            .arg("--version")
            .output()
            .is_ok()
        {
            &["aarch64-linux-gnu-gcc"]
        } else {
            return;
        };
        if let Some(dir) = c_library(cc, "libpelt.so") {
            run_loaded(&dir, "libpelt.so", &["--arch=aarch64"], &runner);
        }
    }

    #[test]
    fn inout_parameters_are_copied_in_and_out() {
        let Some((out, err, code)) = run_built(OUTPARAMS) else {
            return;
        };
        assert_eq!(out, OUTPARAMS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn workers_are_threads_of_the_c_library() {
        let Some((out, err, code)) = run_built(WORKERS) else {
            return;
        };
        assert_eq!(out, WORKERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn c_function_pointers_work() {
        let Some((out, err, code)) = run_built(C_POINTERS) else {
            return;
        };
        assert_eq!(out, C_POINTERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn std_ffi_works() {
        let Some((out, err, code)) = run_built(STD_FFI) else {
            return;
        };
        assert_eq!(out, STD_FFI_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn a_variadic_call_and_the_c_library_exit() {
        let Some((out, err, code)) = run_built(VARIADIC) else {
            return;
        };
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "12\n118\n50\n107\nfrom C\n", "{err}");
    }
}

/// Windows programs (x64 and ARM64 alike): the same numbers through the loader's import table, and a variadic
/// call, whose floats the Windows rules put in integer registers too. `ucrtbase.dll` exports `_snprintf`;
/// `printf` is only a header function there, so this program leaves it out.
#[cfg(windows)]
mod windows {
    use super::*;

    #[test]
    fn the_raw_windows_module() {
        let src = "import std.os\nimport std.os.windows\nfn main() {\n    print(unsafe { windows.processId() } to int == os.pid())\n}\n";
        let (out, err, code, _) = pelago(&["run"], src);
        assert_eq!(out, "true\n", "{err}");
        assert_eq!(code, 0);
    }

    /// The runner's `gcc` is MinGW's; Clang here follows MSVC, whose `long double` is a `double`.
    #[cfg(target_arch = "x86_64")]
    #[test]
    fn a_mingw_long_double_crosses() {
        if let Some(dir) = c_library(&["gcc"], "mg.dll") {
            let lib = format!("--lib-path={}", dir.display());
            run_against(&dir, "mg", &[&lib], &[], &mingw_long(), LONG_OUT);
        }
    }

    #[test]
    fn a_library_of_the_programs_own_is_found() {
        if let Some(dir) = c_library(&["clang", "gcc"], "pelt.dll") {
            find_own_library(&dir, "pelt.dll", &[], &[]);
        }
    }

    #[test]
    fn a_c_program_calls_a_pelago_library() {
        // MinGW's `gcc` links against a DLL itself. It must build for this machine: the Windows ARM runner's
        // `gcc` builds x86-64 programs, which cannot load an ARM64 library (the test below still calls one).
        let native = Command::new("gcc")
            .arg("-dumpmachine")
            .output()
            .is_ok_and(|o| o.stdout.starts_with(std::env::consts::ARCH.as_bytes()));
        if native {
            run_exporting("gcc", &[], &[]);
        }
    }

    /// `build --lib`: a Pelago program loads the DLL and calls it. (`run_exporting` is the C side.)
    #[test]
    fn a_dll_of_pelago_functions_is_called() {
        let dir = std::env::temp_dir().join(format!("pelago-ffi-dll-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("calc.pel"), EXPORTING).unwrap();
        let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["build", "--lib", "-o", "calc.dll", "calc.pel"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let path = dir
            .join("calc.dll")
            .display()
            .to_string()
            .replace('\\', "/");
        let user = CALLING_A_DLL.replace("OPEN", &format!("\"{path}\""));
        std::fs::write(dir.join("user.pel"), user).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--native", "user.pel"])
            .current_dir(&dir)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout).replace('\r', ""),
            "hello from pelago 3\n42\n10\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    const CALLING_A_DLL: &str = r#"
import std.ffi.library

@indirect
ext "C" fn add(at: ptr, a: int, b: int) -> int
@indirect
ext "C" fn scale(at: ptr, x: float64, n: int32) -> float64
@indirect
ext "C" fn hello(at: ptr, n: int)

fn main() {
    switch library.open(OPEN) {
        case ok(m): {
            switch m.symbol("pel_hello") {
                case some(at): unsafe { hello(at, 3) }
                case none: print("no hello")
            }
            switch m.symbol("pel_add") {
                case some(at): print(unsafe { add(at, 40, 2) })
                case none: print("no add")
            }
            switch m.symbol("pel_scale") {
                case some(at): print(unsafe { scale(at, 2.5, 4) })
                case none: print("no scale")
            }
        }
        case err(why): print(why)
    }
}
"#;

    const EXPORTING: &str = r#"
@export
fn pel_add(a: int, b: int) -> int = a + b

@export
fn pel_scale(x: float64, n: int32) -> float64 = x * (n to float64)

@export
fn pel_hello(times: int) {
    print("hello from pelago", times)
}
"#;

    #[test]
    fn a_library_is_loaded_while_running() {
        if let Some(dir) = c_library(&["clang", "gcc"], "pelt.dll") {
            run_loaded(&dir, "pelt.dll", &[], &[]);
        }
    }

    #[test]
    fn inout_parameters_are_copied_in_and_out() {
        let (out, err, code, _) = pelago(&["run"], OUTPARAMS);
        assert_eq!(out, OUTPARAMS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn c_function_pointers_work() {
        let (out, err, code, _) = pelago(&["run"], C_POINTERS);
        assert_eq!(out, C_POINTERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn std_ffi_works() {
        let (out, err, code, _) = pelago(&["run"], STD_FFI);
        assert_eq!(out, STD_FFI_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn structs_and_callbacks_cross() {
        if let Some(dir) = c_library(&["clang", "gcc"], "t.dll") {
            run_structs(&dir, "t", &[], &[]);
        }
    }

    #[test]
    fn calls_run_through_the_import_table() {
        for flags in [&["run"][..], &["run", "--native"][..]] {
            let (out, err, code, _) = pelago(flags, NUMBERS);
            assert_eq!(out, NUMBERS_OUT, "{flags:?}: {err}");
            assert_eq!(code, 0);
        }
    }

    /// `ucrtbase.dll` exports no `printf` family function that takes `...` and returns text (they are header
    /// functions there), so the call with six arguments, two on the stack, goes to the library's own
    /// `va_list` entry; a variadic call (`_open`, which fails on a missing file) checks the plain variadic path; no
    /// exported variadic of the library takes a float, so that path is only read, not run.
    #[test]
    fn six_arguments_and_a_variadic_float() {
        let src = r#"
ext "C" fn __stdio_common_vsprintf(opts: uint64, buf: ptr, n: uint64, fmt: ptr, loc: ptr, args: ptr) -> int32
ext "C" fn _open(path: ptr, flags: int32, ...) -> int32

fn cstr(s: str) -> ptr {
    unsafe {
        const p = rtAlloc(s.len() + 1)
        var i = 0
        for b in s.bytes() {
            rtStoreByte(rtOffset(p, i), b)
            i += 1
        }
        p
    }
}

fn main() {
    unsafe {
        const buf = rtAlloc(64)
        const va = rtAlloc(24)
        rtStoreInt(va, 42)
        rtStoreFloat(rtOffset(va, 8), 2.5)
        rtStorePtr(rtOffset(va, 16), cstr("ok"))
        const n = unsafe { __stdio_common_vsprintf(0, buf, 64, cstr("v=%d %.2f %s"), rtNull(), va) }
        print(n)
        print(rtLoadByte(rtOffset(buf, 0)) to int)
        print(rtLoadByte(rtOffset(buf, 3)) to int)
        print(rtLoadByte(rtOffset(buf, 11)) to int)
        print(unsafe { _open(cstr("no-such-dir\\no-such-file"), 0, 0) })
    }
}
"#;
        let (out, err, code, _) = pelago(&["run"], src);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "12\n118\n50\n107\n-1\n", "{err}");
    }
}

/// macOS programs (Apple Silicon): built to a file and run, as the loader (dyld) sets up the library words.
/// The variadic call passes its arguments on the stack, as Apple's convention has it.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod macos {
    use super::*;

    fn run_built(src: &str) -> (String, String, i32) {
        let (_, err, code, dir) = pelago(&["build", "-o", "prog"], src);
        assert_eq!(code, 0, "{err}");
        let out = Command::new(dir.join("prog")).output().unwrap();
        (
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
            out.status.code().unwrap_or(-1),
        )
    }

    #[test]
    fn raw_system_calls() {
        let src = "import std.os\nimport std.os.macos\nfn main() {\n    print(unsafe { macos.syscall0(macos.sysGetpid) } == os.pid())\n    print(unsafe { macos.syscall1(macos.sysClose, -1) })\n}\n";
        let (out, err, code) = run_built(src);
        assert_eq!(out, "true\n-9\n", "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn a_library_of_the_programs_own_is_found() {
        if let Some(dir) = c_library(&["cc", "clang"], "libpelt.dylib") {
            find_own_library(&dir, "libpelt.dylib", &[], &[]);
        }
    }

    #[test]
    fn a_c_program_calls_a_pelago_library() {
        run_exporting("cc", &[], &[]);
    }

    #[test]
    fn a_library_is_loaded_while_running() {
        if let Some(dir) = c_library(&["cc", "clang"], "libpelt.dylib") {
            run_loaded(&dir, "libpelt.dylib", &[], &[]);
        }
    }

    #[test]
    fn structs_and_callbacks_cross() {
        if let Some(dir) = c_library(&["cc", "clang"], "libt.dylib") {
            let link = dir.join("libt.dylib");
            run_structs(&dir, link.to_str().unwrap(), &[], &[]);
        }
    }

    #[test]
    fn calls_run_through_the_loader() {
        let (out, err, code) = run_built(NUMBERS);
        assert_eq!(out, NUMBERS_OUT, "{err}");
        assert_eq!(code, 0);
    }

    #[test]
    fn a_variadic_call_and_the_c_library_exit() {
        let (out, err, code) = run_built(VARIADIC);
        assert_eq!(code, 0, "{err}");
        assert_eq!(out, "12\n118\n50\n107\nfrom C\n", "{err}");
    }

    #[test]
    fn workers_are_threads_of_the_c_library() {
        let (out, err, code) = run_built(WORKERS);
        assert_eq!(out, WORKERS_OUT, "{err}");
        assert_eq!(code, 0);
    }
}

#[test]
fn the_interpreter_says_why_it_cannot_call_foreign_code() {
    let (out, err, code, _) = pelago(&["run", "--interp"], NUMBERS);
    assert_eq!(out, "");
    assert!(err.contains("foreign function"), "{err}");
    assert_ne!(code, 0);
}

/// `std.ffi.library`: a library opened while the program runs, its symbols called through `@indirect`
/// declaration with enough operands to need the stack.
const LOADED: &str = r#"
import std.ffi.library

@indirect
ext "C" fn nine(at: ptr, a: float32, b: float32, c: float32, d: float32, e: float32, f: float32, g: float32, h: float32, i: float32, j: float32) -> float32

fn main() {
    switch library.open(OPEN) {
        case ok(m): {
            switch m.symbol("nine") {
                case some(at): print(unsafe { nine(at, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 2.0, 3.0) })
                case none: print("no symbol")
            }
            print(m.symbol("nothing_of_this_name") == none)
        }
        case err(why): print(why)
    }
    switch library.open("no-such-library") {
        case ok(_): print("opened")
        case err(_): print("refused")
    }
}
"#;

/// Builds `LOADED` against the library `file` in `dir` and runs it.
fn run_loaded(dir: &std::path::Path, file: &str, flags: &[&str], runner: &[&str]) {
    let path = dir.join(file).display().to_string().replace('\\', "/");
    let source = dir.join("loaded.pel");
    std::fs::write(&source, LOADED.replace("OPEN", &format!("\"{path}\""))).unwrap();
    let exe = dir.join(if cfg!(windows) {
        "loaded.exe"
    } else {
        "loaded"
    });
    let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("build")
        .args(flags)
        .arg("-o")
        .arg(&exe)
        .arg(&source)
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let mut cmd = match runner.split_first() {
        Some((first, rest)) => {
            let mut c = Command::new(first);
            c.args(rest).arg(&exe);
            c
        }
        None => Command::new(&exe),
    };
    let out = cmd.output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "328\ntrue\nrefused\n",
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(out.status.code(), Some(0));
}

#[test]
fn an_indirect_declaration_needs_an_address_first() {
    let (_, err, code, _) = pelago(
        &["check"],
        "@indirect\next \"C\" fn f(x: int)\nfn main() {}\n",
    );
    assert!(err.contains("`@indirect`"), "{err}");
    assert_ne!(code, 0);
}

#[test]
fn bit_fields_are_checked() {
    for (body, want) in [
        (
            "struct s { a: uint32 : 4 }",
            "bit fields go in a `@c struct`",
        ),
        (
            "@c struct s { a: uint8 : 9 }",
            "the width of a `uint8` bit field is a number from 1 to 8",
        ),
        (
            "@c struct s { a: float32 : 4 }",
            "a bit field is a sized integer or a `bool`",
        ),
        (
            "@c struct s { a: uint32 : 0 }",
            "only an unnamed bit field, `_`, can have width 0",
        ),
        (
            "@c struct s {\n    a: uint32 : 4\n}\nfn f(x!: uint32) {}\nfn g() {\n    var v = s { a: 1 }\n    f(v.a!)\n}",
            "a bit field has no address",
        ),
    ] {
        let (out, err, code, _) = pelago(&["check"], &format!("{body}\nfn main() {{}}\n"));
        assert!(code != 0 && format!("{out}{err}").contains(want), "{body}: {out}{err}");
    }
}

/// A library that cannot export what it was asked to must not be written without the symbol.
#[test]
fn an_export_that_cannot_be_built_is_an_error() {
    for (body, want) in [
        (
            "@c struct s {\n    a: uint32 : 4\n}\n@export\nfn f(x: s) -> int = x.a to int",
            "is not exported by value",
        ),
        (
            "@export\nfn f(x!: int32) {}",
            "an exported `inout` parameter that is not a slice is not supported",
        ),
    ] {
        let (out, err, code, dir) = pelago(&["build", "--lib", "-o", "liblost.so"], body);
        assert!(
            code != 0 && format!("{out}{err}").contains(want),
            "{body}: {out}{err}"
        );
        assert!(!dir.join("liblost.so").exists() && !std::path::Path::new("liblost.so").exists());
    }
}

/// Packed, over-aligned, union and bit-field structs by value, against what the C compiler does with them.
const ODD: &str = r##"
use std.ffi

@c @packed struct packed_small {
    tag: uint8
    n: uint32
}

@c @packed struct packed_large {
    tag: uint8
    n: uint64
    m: uint16
}

@c @align(16) struct wide {
    a: float32
}

@c struct paired {
    @align(16) a: int64
}

@c @union struct word {
    n: uint32
    f: float32
}

@c @union struct floats {
    f: [float32; 2]
    g: float32
}

@c @union struct either {
    n: [int64; 2]
    d: float
}

@c struct flags {
    a: uint32 : 3
    b: uint32 : 13
    c: uint16
}

@link("odd")
ext "C" fn odd_small(v: packed_small, k: int32) -> packed_small
ext "C" fn odd_large(k: int32, v: packed_large) -> packed_large
ext "C" fn odd_wide(v: wide, k: float32) -> wide
ext "C" fn odd_paired(k: int32, v: paired, j: int32) -> int64
ext "C" fn odd_word(v: word) -> word
ext "C" fn odd_floats(v: floats, k: float32) -> floats
ext "C" fn odd_either(v: either) -> either
ext "C" fn odd_flags(v: flags) -> flags
ext "C" fn odd_many(a: uint64, b: uint64, c: uint64, d: uint64, e: uint64, p: paired, s: packed_small, w: word, f: flags, last: int32) -> uint64
ext "C" fn odd_callback(take: fn(packed_small, word, flags) -> uint32) -> uint32

fn take(s: packed_small, w: word, f: flags) -> uint32 = s.n + w.n + (f.b to uint32)

fn main() {
    unsafe {
        const s = odd_small(packed_small { tag: 1, n: 100 }, 5)
        print(s.tag, s.n)
        const l = odd_large(7, packed_large { tag: 2, n: 1000, m: 3 })
        print(l.tag, l.n, l.m)
        print(odd_wide(wide { a: 1.5 }, 2.0).a)
        print(odd_paired(3, paired { a: 4 }, 5))
        print(odd_word(word { n: 41 }).n)
        const f = odd_floats(floats { f: [1.0, 2.0] }, 0.5)
        print(f.f[0], f.f[1])
        const e = odd_either(either { n: [10, 20] })
        print(e.n[0], e.n[1])
        const g = odd_flags(flags { a: 1, b: 2, c: 3 })
        print(g.a, g.b, g.c)
        print(odd_many(1, 1, 1, 1, 1, paired { a: 6 }, packed_small { tag: 1, n: 7 }, word { n: 8 }, flags { a: 1, b: 9, c: 1 }, 10))
        print(odd_callback(take))
    }
}
"##;

const ODD_OUT: &str = "2 105\n3 1007 5\n3.5\n435\n42\n1.5 3\n11 22\n2 4 6\n5006007008009010\n820\n";

#[test]
fn odd_structs_cross_by_value() {
    let file = if cfg!(windows) {
        "odd.dll"
    } else if cfg!(target_os = "macos") {
        "libodd.dylib"
    } else {
        "libodd.so"
    };
    let cc: &[&str] = if cfg!(windows) {
        &["clang", "gcc"]
    } else {
        &["cc", "clang", "gcc"]
    };
    let Some(dir) = c_library_of("odd.c", cc, file) else {
        assert!(std::env::var_os("CI").is_none(), "CI has a C compiler");
        return;
    };
    let source = dir.join("odd.pel");
    std::fs::write(&source, ODD).unwrap();
    let exe = dir.join(if cfg!(windows) { "odd.exe" } else { "odd" });
    for opt in [None, Some("--no-opt")] {
        let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .arg("build")
            .args(opt)
            .arg(format!("--lib-path={}", dir.display()))
            .arg("-o")
            .arg(&exe)
            .arg(&source)
            .output()
            .unwrap();
        assert!(
            built.status.success(),
            "{}",
            String::from_utf8_lossy(&built.stderr)
        );
        let ran = Command::new(&exe)
            .env("LD_LIBRARY_PATH", &dir)
            .env("DYLD_LIBRARY_PATH", &dir)
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&ran.stdout),
            ODD_OUT,
            "{opt:?}: {}",
            String::from_utf8_lossy(&ran.stderr)
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}
