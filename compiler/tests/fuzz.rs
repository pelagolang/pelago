//! Differential fuzzing: random programs must behave the same on every way of running them.
//!
//! The reference is the unoptimised interpreter. Each program is a loop over lists, arrays and
//! windows with indexes and arithmetic near their limits, so the passes that remove bounds and
//! overflow tests have something to get wrong. A difference in output, exit code or stop message is
//! a bug.
//!
//! `cargo test` runs a few seeds. For a longer run:
//! `PELAGO_FUZZ=5000 PELAGO_FUZZ_SEED=1 cargo test --release --test fuzz -- --nocapture`.
//! `PELAGO_FUZZ_ARM=1` adds the AArch64 build under `qemu-aarch64`.

use std::path::Path;
use std::process::Command;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len() as u64) as usize]
    }
}

/// An integer expression over the names in scope.
fn expr(r: &mut Rng, names: &[&str], depth: u32) -> String {
    if depth == 0 || r.below(3) == 0 {
        return match r.below(4) {
            0 => r
                .pick(&["0", "1", "2", "3", "7", "8", "10", "63", "64", "100", "255"])
                .to_string(),
            1 if r.below(4) == 0 => r
                .pick(&[
                    "2147483647",
                    "4294967296",
                    "3037000499",
                    "9223372036854775807",
                ])
                .to_string(),
            _ => r.pick(names).to_string(),
        };
    }
    let a = expr(r, names, depth - 1);
    let b = expr(r, names, depth - 1);
    match r.below(12) {
        0 | 1 => format!("({a} + {b})"),
        2 | 3 => format!("({a} - {b})"),
        4 => format!("({a} * {b})"),
        5 => format!("({a} / {})", r.pick(&["2", "3", "7", "8", "10", "641"])),
        6 => format!("({a} % {})", r.pick(&["2", "3", "7", "8", "10", "1000"])),
        7 => format!("(({a}) & {b})"),
        8 => format!("(({a}) ^ {b})"),
        9 => format!("(({a}) >> {})", r.below(64)),
        10 => format!("({a} < {b} ? {a} : {b})"),
        _ => format!("(({a}) % 8 + {b})"),
    }
}

/// An index, mostly inside the list and sometimes just past an end.
fn index(r: &mut Rng) -> String {
    let base = r.pick(&["i", "i", "i", "i", "j", "a", "b"]);
    match r.below(14) {
        0 => format!("{base} + 1"),
        1 => format!("{base} - 1"),
        2 => format!("{base} + {}", r.below(5)),
        3 => format!("xs.len() - 1 - {base}"),
        4 => format!("{base} * 2"),
        5 => format!("({base}) % 8"),
        6 => format!("({base}) & 15"),
        7 => format!("{base} / 2"),
        _ => base.to_string(),
    }
}

fn statement(r: &mut Rng) -> String {
    let names = ["i", "j", "a", "b", "acc", "n"];
    let e = expr(r, &names, 2);
    let ix = index(r);
    match r.below(22) {
        0 => format!("acc += xs[{ix}]"),
        1 => format!("ys[{ix}] = {e}"),
        2 => format!("ys[{ix}] += xs[{}]", index(r)),
        3 => format!("arr[{ix}] = acc"),
        4 => format!("acc += arr[{ix}]"),
        5 => format!("acc = {e}"),
        6 => format!("j += {}", r.pick(&["1", "2", "3", "i"])),
        7 => format!("if {e} > {} {{ acc += xs[{ix}] }}", expr(r, &names, 1)),
        8 => format!("if i % 3 == 0 {{ acc += ys[{ix}] }}"),
        9 => "ys.push!(acc % 100)".to_string(),
        10 => format!("if ys.len() > {} {{ acc += ys.pop!() ?? 0 }}", r.below(12)),
        11 => format!("w32 += ({e} % 100000).wrapToInt32()"),
        12 => format!("u8 += ({e} & 7).wrapToByte()"),
        13 => format!("ys[{}..].sort!()", r.below(6)),
        14 => format!("bump(ys[..{}]!, i)", r.below(14)),
        // A count that may be too large, behind the test that keeps the shift from running.
        15 => format!(
            "if j < 64 && j >= 0 {{ acc ^= {e} {} j }}",
            r.pick(&["<<", ">>"])
        ),
        16 => "acc += (j >= 64 || j < 0) ? 1 : ((i & 1023) << j) & 255".to_string(),
        // Small functions the optimiser inlines, with shifts and conditionals inside.
        17 => format!(
            "acc ^= ({e}) & top({} - {})",
            expr(r, &names, 1),
            r.below(70)
        ),
        18 => format!("acc += shl({e}, {}) & 1023", expr(r, &names, 1)),
        19 => format!(
            "acc += shr({e}, {}) & 1023",
            r.pick(&["j", "i - 1", "0 - 1", "64", "63"])
        ),
        20 => format!(
            "for k in {}..{} {{ acc += k + pick(xs, k) }}",
            r.pick(&["0 - 1", "0 - 3", "0", "i"]),
            r.pick(&["0", "3", "n"])
        ),
        _ => format!("print(i, acc, {e})"),
    }
}

fn loop_of(r: &mut Rng, depth: u32) -> String {
    let mut body = String::new();
    for _ in 0..1 + r.below(4) {
        body += &format!("        {}\n", statement(r));
    }
    if depth > 0 && r.below(3) == 0 {
        body += &format!(
            "        for k in 0..{} {{ acc += xs[k] + ys[k % (ys.len() + 1)] }}\n",
            r.pick(&["4", "n", "xs.len()", "i"])
        );
    }
    let bound = r.pick(&["n", "n", "xs.len()", "ys.len()", "b", "8", "20"]);
    let step = r.pick(&["1", "1", "1", "2", "3", "7"]);
    match r.below(6) {
        0 => format!("    for i in a..{bound} {{\n{body}    }}\n"),
        1 => format!("    for i in a..={bound} {{\n{body}    }}\n"),
        2 => format!("    var i = a\n    while i < {bound} {{\n{body}        i += {step}\n    }}\n"),
        3 => format!(
            "    var i = a\n    while i + 3 <= {bound} {{\n{body}        i += {step}\n    }}\n"
        ),
        4 => format!("    var i = {bound}\n    while i > a {{\n        i -= {step}\n{body}    }}\n"),
        _ => format!(
            "    var i = a\n    while i <= {bound} && i >= 0 {{\n{body}        i += {step}\n    }}\n"
        ),
    }
}

fn program(seed: u64) -> String {
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let r = &mut r;
    let mut src = String::from(
        "fn bump(w!: [int..], by: int) {\n    for inout x of w { x += by % 16 }\n}\n\n",
    );
    src += "fn top(n: int) -> int = n <= 0 ? 0 : (n >= 63 ? -1 : -1 << (63 - n))\n";
    src += "fn shl(x: int, s: int) -> int = s >= 0 && s < 64 ? x << s : 7\n";
    src += "fn shr(x: int, s: int) -> int {\n    if s < 0 || s > 63 { return 3 }\n    x >> s\n}\n";
    src += "fn pick(xs: [int], k: int) -> int = k < 0 ? k : (k < xs.len() ? xs[k] : -1)\n\n";
    src += "fn kernel(xs: [int], ys!: [int], a: int, b: int, n: int) -> int {\n";
    src += "    var arr: [int; 8] = [1; 8]\n    var acc = 0\n    var j = 0\n";
    src += "    var w32: int32 = 2147000000\n    var u8: byte = 200\n";
    src += &loop_of(r, 1);
    if r.below(2) == 0 {
        src += "    {\n";
        src += &loop_of(r, 0);
        src += "    }\n";
    }
    src += "    print(acc, j, w32, u8, arr)\n    acc\n}\n\n";
    src += "fn main() {\n    var xs: [int] = []\n    var ys: [int] = []\n";
    let len = r.pick(&["0", "1", "8", "16", "17", "40", "100"]);
    src += &format!(
        "    for i in 0..{len} {{ xs.push!(i * 7 % 31) }}\n    for i in 0..{len} {{ ys.push!(i) }}\n"
    );
    // Start and end of the loops: usually sensible, sometimes at the edge of the integers.
    let a = match r.below(12) {
        0 => "-1",
        1 => "9223372036854775800",
        2 => "3",
        _ => "0",
    };
    let b = match r.below(10) {
        0 => "9223372036854775807",
        1 => "41",
        _ => len,
    };
    let n = if r.below(8) == 0 { "17" } else { len };
    src += &format!("    print(kernel(xs, ys!, {a}, {b}, {n}))\n    print(ys)\n}}\n");
    src
}

/// What a run showed: output, exit code and the last line of standard error.
#[derive(PartialEq, Debug)]
struct Seen {
    out: String,
    code: Option<i32>,
    stop: String,
}

fn see(cmd: &mut Command) -> Seen {
    let o = cmd.output().expect("the program starts");
    let err = String::from_utf8_lossy(&o.stderr);
    Seen {
        out: String::from_utf8_lossy(&o.stdout).into_owned(),
        code: o.status.code(),
        // A note (the JIT handing a program back to the ordinary build) is not how the program ended.
        stop: err
            .lines()
            .rfind(|l| !l.starts_with("note: "))
            .unwrap_or("")
            .to_string(),
    }
}

fn pelago() -> Command {
    Command::new(env!("CARGO_BIN_EXE_pelago"))
}

fn check(seed: u64, dir: &Path, arm: bool) -> Option<String> {
    compare(&format!("seed {seed}"), &program(seed), dir, arm)
}

/// Runs `src` every way and says how the first one that disagrees with the reference did.
fn compare(name: &str, src: &str, dir: &Path, arm: bool) -> Option<String> {
    let path = dir.join("fuzz.pel");
    std::fs::write(&path, src).unwrap();
    // The sandbox is the interpreter with a fuel limit: programs that run away are skipped.
    let bounded = see(pelago()
        .args(["run", "--sandbox", "--fuel=300000"])
        .arg(&path));
    if !bounded.out.contains("\"status\":\"exited\"") || bounded.out.contains("out of fuel") {
        return None;
    }
    let reference = see(pelago().args(["run", "--interp"]).arg(&path));
    assert!(
        reference.code == Some(0) || reference.stop.contains("stopped"),
        "{name} does not run: {reference:?}\n{src}"
    );
    let mut ways: Vec<&[&str]> = vec![&["run", "--interp", "--opt"]];
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        ways.push(&["run", "--native"]);
        ways.push(&["run", "--native", "--no-opt"]);
        ways.push(&["run", "--tier=1"]);
        ways.push(&["run", "--tier=auto"]);
    }
    for way in ways {
        let got = see(pelago().args(way).arg(&path));
        if got != reference {
            return Some(format!(
                "{name}: `{}` differs\nwant {reference:?}\ngot  {got:?}\n{src}",
                way.join(" ")
            ));
        }
    }
    if arm {
        let exe = dir.join("fuzz.a64");
        let built = see(pelago()
            .args(["build", "--arch=aarch64", "-o"])
            .arg(&exe)
            .arg(&path));
        assert_eq!(built.code, Some(0), "{name}: {built:?}");
        let got = see(Command::new("qemu-aarch64").arg(&exe));
        if got != reference {
            return Some(format!(
                "{name}: AArch64 differs\nwant {reference:?}\ngot  {got:?}\n{src}"
            ));
        }
    }
    None
}

fn number(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[test]
fn random_programs_agree_everywhere() {
    let count = number("PELAGO_FUZZ", 20);
    let first = number("PELAGO_FUZZ_SEED", 1);
    let arm = number("PELAGO_FUZZ_ARM", 0) == 1;
    let jobs = std::thread::available_parallelism().map_or(1, |n| n.get()) as u64;
    let failures: Vec<String> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..jobs)
            .map(|job| {
                s.spawn(move || {
                    let dir = std::env::temp_dir()
                        .join(format!("pelago-fuzz-{}-{job}", std::process::id()));
                    std::fs::create_dir_all(&dir).unwrap();
                    let found: Vec<String> = (first + job..first + count)
                        .step_by(jobs as usize)
                        .filter_map(|seed| check(seed, &dir, arm))
                        .take(3)
                        .collect();
                    let _ = std::fs::remove_dir_all(&dir);
                    found
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    });
    assert!(
        failures.is_empty(),
        "{} differences:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Programs the fuzzer once found a difference with.
#[test]
fn what_the_fuzzer_found_stays_fixed() {
    let dir = std::env::temp_dir().join(format!("pelago-fuzz-{}-found", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let found = [
        // The unoptimised native build ran out of scratch registers for a parallel copy.
        "fn kernel(xs: [int], ys: [int], b: int) {\n    var acc = 0\n    for i in 0..ys.len() {\n        \
         if b > ((3037000499) >> 34) { acc += xs[i] }\n    }\n    print(acc)\n}\n\n\
         fn main() {\n    var xs: [int] = []\n    for i in 0..17 { xs.push!(i) }\n    kernel(xs, xs, 17)\n}\n",
        // An overflow of a narrow integer did not say where it was in native builds.
        "fn add(n: int) {\n    var w: int32 = 2147000000\n    w += n.wrapToInt32()\n    print(w)\n}\n\n\
         fn main() {\n    add(2000000)\n}\n",
        // The optimiser ran a shift by 64 or more ahead of the test that guarded it.
        "fn top(n: int) -> uint64 {\n    const all: uint64 = 18446744073709551615\n    \
         n <= 0 ? 0 : (n >= 64 ? all : all << (64 - n))\n}\n\n\
         fn f(a: int, s: int, n: int) {\n    var acc = 0\n    for i in 0..n { if s < 64 { acc += a << s } }\n    \
         print(acc)\n}\n\nfn main(args: [string]) {\n    const p = 32 + args.len() - args.len()\n    \
         print(top(p), top(p - 64))\n    f(1, p + 40, 5)\n}\n",
        // A folded `-1` was read as the largest number, and a whole loop and its stop disappeared.
        "fn f(xs: [int], a: int, b: int, n: int) {\n    var j = 0\n    for i in a..=n { j += 0 }\n    \
         var q = 0\n    for i in a..b {\n        q += 2\n        j += xs[a - 1]\n    }\n    print(j, q)\n}\n\n\
         fn main() {\n    var xs: [int] = [1, 2, 3]\n    f(xs, -1, 41, 100)\n}\n",
        // A lookup `m[k]` moved `k` out of its variable and freed it.
        "fn f() {\n    var m: map<string, int> = {:}\n    var names: [string] = []\n    \
         for i in 0..8 {\n        const name = \"x-header-#i\"\n        const old = m.insert!(copy name, i)\n        \
         names.push!(sink name)\n    }\n    var total = 0\n    for n of names { total += m[n] }\n    \
         const k = \"x-header-\" + \"3\"\n    print(total, m[k], m[k], k)\n}\n\nfn main() { f() }\n",
        // A name taken from a destructured struct was still owned by the struct.
        "struct box1 {\n    a: [int]\n    b: int\n    fn out(sink self) -> [int] {\n        \
         const box1 { a, b } = self\n        a\n    }\n}\n\nstruct pair {\n    x: [int]\n    y: [int]\n}\n\n\
         fn main() {\n    var keep: [[int]] = []\n    for i in 0..3 {\n        \
         const pair { x, y } = pair { x: [i], y: [i] }\n        keep.push!(sink y)\n        \
         const (p, (q, r)) = ([i], ([i], [i]))\n        keep.push!(sink q)\n        \
         print(box1 { a: [i], b: 0 }.out!!())\n    }\n    print(keep)\n}\n",
    ];
    for (i, src) in found.iter().enumerate() {
        let failure = compare(&format!("program {i}"), src, &dir, false);
        assert!(failure.is_none(), "{}", failure.unwrap());
    }
    let _ = std::fs::remove_dir_all(&dir);
}
