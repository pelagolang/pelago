//! `@noalloc`, `@nowait` and `@pure`, through `pelago ir`.

use std::process::Command;

/// The names of the promised functions that `pelago ir` refuses.
fn refused(name: &str, src: &str) -> Vec<String> {
    let path =
        std::env::temp_dir().join(format!("pelago-noalloc-{}-{name}.pel", std::process::id()));
    std::fs::write(&path, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
        .arg("ir")
        .arg(&path)
        .output()
        .unwrap();
    let _ = std::fs::remove_file(&path);
    let text = String::from_utf8_lossy(&out.stderr).into_owned();
    let mut names: Vec<String> = text
        .lines()
        .filter_map(|l| {
            l.strip_prefix("error[E060")?
                .split_once("]: `")?
                .1
                .split_once("` is `@")
        })
        .map(|(n, _)| n.to_string())
        .collect();
    names.sort();
    assert_eq!(out.status.success(), names.is_empty(), "{text}");
    names
}

const CLEAN: &str = r#"
/// Every promised function here is clean.
@noalloc
fn apply(inout xs: [int], f: fn(int) -> int) {
    for i in 0..xs.len() { xs[i] = f(xs[i]) }
}

@noalloc
fn twice(inout xs: [int], f: fn(int) -> int) {
    apply(xs!, f)
    apply(xs!, x ~> f(x) + 1)
}

fn double(x: int) -> int = x * 2

@noalloc
fn run(inout xs: [int], k: int) {
    apply(xs!, x ~> x + k)
    apply(xs!, double)
    twice(xs!, x ~> x - k)
}

/// `apply` also serves a caller that allocates: that is its own business.
fn main() {
    var xs = [3, 1, 2]
    run(xs!, 5)
    apply(xs!, x ~> "n#x".len())
    print(xs[0])
}
"#;

const MIXED: &str = r#"
fn call(f: fn(int) -> int, x: int) -> int = f(x)
fn outer(f: fn(int) -> int, x: int) -> int = call(y ~> call(z ~> f(z), y), x)

@noalloc
fn good(x: int) -> int = outer(v ~> v + 1, x)

@noalloc
fn bad(x: int) -> int = outer(v ~> "n#v".len(), x)

fn again(f: fn(int) -> int, n: int) -> int {
    if n == 0 { 0 } else { f(n) + again(f, n - 1) }
}

@noalloc
fn goodLoop(n: int) -> int = again(v ~> v, n)

@noalloc
fn badLoop(n: int) -> int = again(v ~> "n#v".len(), n)

@noalloc
fn chosen(n: int) -> int {
    var f: fn(int) -> int = v ~> v
    if n > 0 { f = v ~> "n#v".len() }
    call(f, n)
}

@noalloc
fn message(n: int) -> int {
    if n < 0 { panic("bad #n") }
    n
}

@noalloc
fn listed(fs: [fn(int) -> int]) -> int = call(fs[0], 1)

fn main() {
    var fs: [fn(int) -> int] = []
    print(good(1) + bad(1) + goodLoop(2) + badLoop(2) + chosen(1) + message(1) + listed(fs))
}

"#;

#[test]
fn closures_that_do_not_allocate_pass() {
    assert!(refused("clean", CLEAN).is_empty());
}

#[test]
fn each_caller_is_judged_by_what_it_passes() {
    assert_eq!(
        refused("mixed", MIXED),
        ["bad", "badLoop", "chosen", "listed"]
    );
}

#[test]
fn the_in_place_sorts_allocate_nothing() {
    let src = "@noalloc\nfn a(inout xs: [int], inout ys: [string]) {\n    xs.sortUnstable!()\n    ys.sortUnstable!()\n    xs.sortUnstableBy!((a, b) ~> b - a)\n}\nfn main() { var xs = [2, 1]\n var ys = [\"b\", \"a\"]\n a(xs!, ys!) }\n";
    assert!(refused("sorts", src).is_empty());
}

const TABLES_AND_ARENAS: &str = r#"
interface source {
    @noalloc
    fn read(self) -> int
}
struct good { v: int }
impl source for good { fn read(self) -> int = self.v }

@assume(noalloc)
unsafe ext "C" fn abs(x: int32) -> int32

struct p { x: int }

@noalloc
fn frame(inout a: fixedarena, s: any source) -> int {
    a.reset!()
    const r = a.new!(p { x: s.read() })
    unsafe { a.get(r).x + (abs(-1) to int) }
}

fn main() {
    var a = fixedarena(64)
    const s: any source = good { v: 2 }
    print(frame(a!, s))
}
"#;

#[test]
fn promised_methods_fixed_arenas_and_assumed_c_allocate_nothing() {
    assert_eq!(refused("tables", TABLES_AND_ARENAS), Vec::<String>::new());
}

const STORED: &str = r#"
@noalloc
fn first(fs: [fn(int) -> int], x: int) -> int = fs[0](x)

fn main() {
    const hold: [fn(int) -> int] = [n ~> n + 1]
    const inner = hold[0]
    const again: [fn(int) -> int] = [n ~> inner(n)]
    print(first(again, 2))
}
"#;

#[test]
fn stored_function_values_are_any_with_that_signature() {
    assert_eq!(refused("stored", STORED), Vec::<String>::new());
    // One function of the same signature that allocates, anywhere, is enough.
    let worse = STORED.replace(
        "    print(",
        "    const bad: [fn(int) -> int] = [n ~> \"#n\".len()]\n    print(",
    );
    assert_eq!(refused("stored-bad", &worse), ["first"]);
}

const HONEST: &str = r##"
interface shape {
    fn area(self) -> float
}
struct sq { s: float }
impl shape for sq { fn area(self) -> float = self.s * self.s }
const limit = 3
open obj base {
    v: int = 1
    open fn get(self) -> int = self.v
}

@pure
@nowait
fn work(n: int, s: any shape, inout xs: [int]) -> string {
    var m: map<string, int> = {:}
    var i = 0
    while i < n {
        m.insert!("k#i", i)
        xs.push!(i)
        i += 1
    }
    xs.sort!()
    xs.sortUnstable!()
    const names = "#(xs.len())" + " #(s.area()) #(1.5.sqrt()) " + "a,b".split(",").join("-")
    const b = base { v: 1 }
    const f = x ~> x + limit
    var a = arena()
    const r = a.new!("x")
    a.reset!()
    names + "#(b.get()) #(f(1))"
}

fn main() {
    var xs: [int] = []
    const s: any shape = sq { s: 2.0 }
    print(work(3, s, xs!))
}
"##;

#[test]
fn ordinary_code_is_pure_and_never_waits() {
    assert_eq!(refused("honest", HONEST), Vec::<String>::new());
}
