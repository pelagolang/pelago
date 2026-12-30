//! Tests for stage 5: moves, exclusive access, `const` depth.

use crate::package::Program;
use crate::resolve::resolve;
use crate::typecheck::check as typecheck;

fn errors(src: &str) -> Vec<String> {
    let mut program = Program::with_core();
    program.add_package("app", &[("main", src)]);
    let res = resolve(&program);
    let typed = typecheck(&program, &res);
    let mut out: Vec<String> = typed
        .diagnostics
        .iter()
        .map(|d| d.message.clone())
        .collect();
    out.extend(
        super::check(&program, &res, &typed)
            .into_iter()
            .map(|d| d.message),
    );
    out
}

fn clean(src: &str) {
    let e = errors(src);
    assert!(e.is_empty(), "unexpected errors in {src:?}: {e:?}");
}

fn flagged(src: &str, needle: &str) {
    let e = errors(src);
    assert!(
        e.iter().any(|m| m.contains(needle)),
        "expected {needle:?} in {src:?}, got {e:?}"
    );
}

#[test]
fn const_depth() {
    flagged("fn t() { const xs = [1]\n xs[0] = 2 }", "`xs` is a `const`");
    flagged(
        "fn t() { const xs: [int] = []\n xs.push!(1) }",
        "`xs` is a `const`",
    );
    flagged(
        "struct p { x: int }\nfn t() { const a = p { x: 1 }\n a.x = 2 }",
        "`a` is a `const`",
    );
    clean("struct p { x: int }\nfn t() { var a = p { x: 1 }\n a.x = 2 }");
    flagged(
        "fn t(xs: [int]) { xs.push!(1) }",
        "`xs` is a read-only parameter; write `inout xs`",
    );
    clean("fn t(inout xs: [int]) { xs.push!(1) }");
    flagged(
        "struct c { n: int\n fn bump(self) { self.n += 1 } }",
        "takes `self` read-only; write `inout self`",
    );
    clean("struct c { n: int\n fn bump(inout self) { self.n += 1 } }");
    flagged(
        "fn t(inout xs: [int]) { }\nfn u() { const a: [int] = []\n t(inout a) }",
        "`a` is a `const`",
    );
    flagged(
        "fn t(xs: [int]) { for x of xs { x = 1 } }",
        "only views part of another value",
    );
    clean("fn t(inout xs: [int]) { for inout x of xs { x += 1 } }");
    clean("struct c { n: int\n init(n: int) { self.n = n } }");
}

#[test]
fn closures_change_only_what_they_capture_with_inout() {
    flagged(
        "fn t() { var total = 0\n const f = (x: int) ~> total += x }",
        "capture it with `[inout total]`",
    );
    clean("fn t() { var total = 0\n const f = [inout total] (x: int) ~> total += x }");
    clean("fn t() { var total = 0\n const f = (x: int) ~> x + total }");
}

#[test]
fn moves_of_owning_values() {
    flagged(
        "fn t() { const a = \"x\"\n const b = a\n print(a) }",
        "`a` was moved on line 2",
    );
    clean("fn t() { const a = \"x\"\n const b = copy a\n print(a) }");
    // Plain values copy.
    clean("fn t() { const a = 1\n const b = a\n print(a + b) }");
    flagged(
        "fn t() { var xs = [1]\n const ys = xs\n xs.push!(2) }",
        "was moved",
    );
    // A new value revives the variable.
    clean("fn t() { var s = \"a\"\n const t = s\n s = \"b\"\n print(s) }");
    flagged(
        "fn take(sink s: string) { }\nfn t() { const a = \"x\"\n take(sink a)\n take(sink a) }",
        "was moved",
    );
    clean("fn take(sink s: string) { }\nfn t() { const a = \"x\"\n take(sink a) }");
    flagged(
        "fn t() -> [string] { const a = \"x\"\n const l = [a]\n print(a)\n l }",
        "was moved",
    );
    flagged("struct b { name: string }\nfn t() { const n = \"x\"\n const v = b { name: n }\n print(n) }", "was moved");
    flagged(
        "fn t() { const n = \"x\"\n const r: string ! error = ok(n)\n print(n) }",
        "was moved",
    );
}

#[test]
fn a_value_with_a_deinit_has_one_owner() {
    // All fields are plain data, but a second bitwise copy would run `deinit` again.
    let r = "struct res { n: int\n deinit { } }\n";
    flagged(
        &format!("{r}fn t(xs: list<res>) {{ const y = xs[0] }}"),
        "cannot be taken out",
    );
    flagged(
        &format!("{r}fn t() {{ const a = res {{ n: 1 }}\n const b = a\n const c = a }}"),
        "a",
    );
    clean(&format!(
        "{r}fn t(xs: list<res>) {{ const y = copy xs[0] }}"
    ));
    clean(&format!("{r}fn t(xs: list<res>) -> int = xs[0].n"));
}

#[test]
fn moves_through_branches_and_loops() {
    flagged(
        "fn t(c: bool) { const a = \"x\"\n if c { const b = a }\n print(a) }",
        "was moved",
    );
    clean("fn t(c: bool) { const a = \"x\"\n if c { const b = a } else { const d = a }\n }");
    clean("fn t(c: bool) { const a = \"x\"\n if c { const b = a\n return }\n print(a) }");
    flagged(
        "fn take(sink s: string) { }\nfn t() { const a = \"x\"\n for i of 0..3 { take(sink a) } }",
        "was moved",
    );
    clean(
        "fn take(sink s: string) { }\nfn t() { for i of 0..3 { const a = \"x\"\n take(sink a) } }",
    );
    clean("fn take(sink s: string) { }\nfn t() { var a = \"x\"\n for i of 0..3 { take(sink a)\n a = \"y\" } }");
    flagged("fn t(s: string) -> string = s", "read-only here");
    clean("fn t(s: string) -> string = copy s");
    clean("fn t(sink s: string) -> string = s");
    flagged(
        "struct b { name: string\n fn get(self) -> string = self.name }",
        "cannot be taken out of `self`",
    );
    clean("struct b { name: string\n fn get(self) -> string = copy self.name }");
}

#[test]
fn objects_and_methods_that_consume() {
    clean(
        "obj f { x: int\n fn close(sink self) { } }\nfn t() { const a = f { x: 1 }\n a.close!!() }",
    );
    flagged("obj f { x: int\n fn close(sink self) { } }\nfn t() { const a = f { x: 1 }\n a.close!!()\n a.close!!() }", "was moved");
    flagged(
        "obj f { x: int }\nfn t() { const a = f { x: 1 }\n const b = a\n print(a.x) }",
        "was moved",
    );
}

#[test]
fn exclusive_access() {
    flagged("fn swap2(inout a: int, inout b: int) { }\nfn t() { var xs = [1, 2]\n swap2(inout xs[0], inout xs[1]) }", "used by another argument");
    clean("fn swap2(inout a: int, inout b: int) { }\nfn t() { var x = 1\n var y = 2\n swap2(inout x, inout y) }");
    flagged(
        "fn both(inout a: [int], b: [int]) { }\nfn t() { var xs = [1]\n both(inout xs, xs) }",
        "used by another argument",
    );
    clean(
        "fn both(inout a: [int], b: int) { }\nfn t() { var xs = [1]\n both(inout xs, xs.len()) }",
    );
    flagged(
        "fn t() { var xs = [1]\n xs.extend!(xs) }",
        "used by another argument",
    );
    clean("fn t() { var xs = [1]\n xs.push!(xs.len()) }");
    // Different fields do not overlap.
    clean("struct p { a: [int], b: [int] }\nfn both(inout a: [int], b: [int]) { }\nfn t() { var v = p { a: [], b: [] }\n both(inout v.a, v.b) }");
}

#[test]
fn control_flow_does_not_confuse_moves() {
    clean("fn t(c: bool) -> string { const a = \"x\"\n if c { return a }\n a }");
    clean("fn t() { const a = \"x\"\n const b = loop { break a } }");
    clean("fn t(items: [string]) { var best: string? = none\n for w of items { best = copy w } }");
}

#[test]
fn checking_never_panics_on_damaged_input() {
    let tour =
        std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/tour.pel"))
            .unwrap();
    let chars: Vec<char> = tour.chars().collect();
    let mut state = 0x1357_9BDF_2468_ACE0u64;
    let mut next = |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    for _ in 0..100 {
        let mut c = chars.clone();
        for _ in 0..1 + next(6) {
            let i = next(c.len());
            match next(3) {
                0 => {
                    c.remove(i);
                }
                1 => c.insert(
                    i,
                    ['{', '}', '(', ')', ':', '.', 'x', '\n', '<', '>'][next(10)],
                ),
                _ => {
                    let j = next(c.len());
                    c.swap(i, j);
                }
            }
        }
        let src: String = c.into_iter().collect();
        let mut program = Program::with_core();
        program.add_package("app", &[("main", src.as_str())]);
        let res = resolve(&program);
        let typed = typecheck(&program, &res);
        let _ = super::check(&program, &res, &typed);
    }
}

#[test]
fn the_tour_runs_through_without_panicking() {
    let src = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../examples/tour.pel"))
        .unwrap();
    let e = errors(&src);
    assert!(!e.is_empty());
}

#[test]
fn defer_moves_happen_at_the_end() {
    clean("obj f { x: int\n fn close(sink self) { } }\nfn t() { const a = f { x: 1 }\n defer a.close!!()\n print(a.x) }");
}

#[test]
fn become_cannot_lend_locals() {
    let sum = "fn sum_to(n: int, acc: int) -> int { if n == 0 { return acc }\n become sum_to(n - 1, acc + n) }\n";
    clean(sum);
    flagged(
        "fn use2(xs: [int]) -> int = 1\nfn t() -> int { const xs = [1]\n become use2(xs) }",
        "would be gone when `become`",
    );
    clean("fn use2(xs: [int]) -> int = 1\nfn t(xs: [int]) -> int { become use2(xs) }");
    clean("fn use2(sink xs: [int]) -> int = 1\nfn t() -> int { const xs = [1]\n become use2(sink xs) }");
    flagged(
        "fn use2(xs: [int]) -> int = 1\nfn t() -> int { defer print(1)\n become use2([1]) }",
        "cannot follow a `defer`",
    );
}

#[test]
fn a_strand_is_not_used_after_its_braid_moves() {
    const B: &str =
        "var b: (string, int; 4) = (\"a\", 1, \"b\", 2)\n var s = b.firstStrandMut!()\n";
    flagged(
        &format!("fn t() {{ {B} const whole = b\n s.set(0, \"z\")\n print(whole) }}"),
        "`s` points into `b`",
    );
    // Writing the braid in place is what the strand reads, and a second strand does not spoil the first.
    clean(&format!(
        "fn t() {{ {B} b[0] = \"c\"\n var other = b.secondStrandMut!()\n other.set(0, 3)\n s.set(0, \"z\")\n print(b) }}"
    ));
}

#[test]
fn a_strand_does_not_outlive_its_braid() {
    flagged(
        "fn t() -> strand<int> { const b: (int, int; 4) = (1, 2, 3, 4)\n b.firstStrand() }",
        "points into `b`",
    );
    clean("fn t() -> int { const b: (int, int; 4) = (1, 2, 3, 4)\n b.firstStrand().len() }");
    flagged(
        "fn t() -> strand_mut<int> { var b: (int, int; 4) = (1, 2, 3, 4)\n b.firstStrandMut!() }",
        "points into `b`",
    );
}

#[test]
fn views_do_not_outlive_their_source() {
    flagged(
        "fn t() -> str { const s = \"a\" + \"b\"\n s.trim() }",
        "points into `s`",
    );
    clean("fn t(s: str) -> str = s.trim()");
    clean("fn t(s: string) -> str = s.trim()");
    clean("fn t() -> str = \"literal\"");
    flagged("struct b { name: str }", "cannot hold a view");
    flagged("enum e { a(str) }", "cannot hold a view");
    flagged(
        "fn make() -> fn(int) -> int { ~> it }",
        "cannot return a function value",
    );
    clean("fn make(sink f: box<fn(int) -> int>) -> box<fn(int) -> int> = f");
}

#[test]
fn spawn_moves_what_it_uses() {
    flagged("fn work(xs: [int]) -> int = 1\nfn t() { const data = [1]\n const h = spawn(~> work(data)) }", "must be moved in");
    clean("fn work(xs: [int]) -> int = 1\nfn t() { const data = [1]\n const h = spawn([sink data] ~> work(data))\n h.join!!() }");
    clean("fn t() { const n = 3\n const h = spawn(~> n + 1)\n h.join!!() }");
    flagged(
        "fn t() { var total = 0\n const h = spawn([inout total] ~> total += 1) }",
        "captured with `inout`",
    );
    clean("fn t() { const (tx, rx) = chan<int>()\n spawn([sink tx] ~> { tx.send(1) })\n for x of rx { print(x) } }");
}

#[test]
fn linear_values_are_consumed_exactly_once() {
    let tx = "linear struct txn { id: int\n fn commit(sink self) { _ = self }\n fn rollback(sink self) { _ = self } }\nfn begin() -> txn = txn { id: 1 }\n";
    clean(&format!(
        "{tx}fn t() {{ const t = begin()\n t.commit!!() }}"
    ));
    flagged(
        &format!("{tx}fn t() {{ const t = begin() }}"),
        "must be consumed",
    );
    flagged(
        &format!("{tx}fn t(c: bool) {{ const t = begin()\n if c {{ t.commit!!() }} }}"),
        "must be consumed",
    );
    clean(&format!("{tx}fn t(c: bool) {{ const t = begin()\n if c {{ t.commit!!() }} else {{ t.rollback!!() }} }}"));
    flagged(
        &format!("{tx}fn t(c: bool) {{ const t = begin()\n if c {{ return }}\n t.commit!!() }}"),
        "must be consumed before this `return`",
    );
    flagged(
        &format!("{tx}fn t() {{ begin()\n print(1) }}"),
        "thrown away",
    );
    flagged(
        &format!("{tx}fn t() {{ var t = begin()\n t = begin()\n t.commit!!() }}"),
        "assigning over it would drop",
    );
    flagged(
        &format!("{tx}fn t() {{ const t = begin()\n t.commit!!()\n t.commit!!() }}"),
        "was moved",
    );
    clean(&format!(
        "{tx}fn finish(sink t: txn) {{ t.commit!!() }}\nfn t() {{ finish(sink begin()) }}"
    ));
    flagged(
        &format!("{tx}fn finish(sink t: txn) {{ }}"),
        "must be consumed",
    );
    clean(&format!("{tx}fn peek(t: txn) -> int = t.id"));
    flagged(
        &format!("{tx}struct holder {{ t: txn }}"),
        "must be declared `linear` too",
    );
    clean(&format!("{tx}linear struct holder {{ t: txn }}"));
    flagged(
        "linear struct a { x: int\n deinit() { } }",
        "cannot have `deinit`",
    );
    flagged(&format!("{tx}fn t() -> int ! error {{ const t = begin()\n const n = \"1\".parse_int()?\n t.commit!!()\n ok(n) }}"), "before `?` can return");
}

const TXN: &str = "linear struct txn { id: int\n fn commit(sink self) { _ = self } }\nfn begin() -> txn = txn { id: 1 }\n";

#[test]
fn linear_type_parameters() {
    // A plain type parameter cannot hold a linear value.
    flagged(
        &format!(
            "{TXN}fn keep<T>(x: T) -> T = x\nfn t() {{ const a = keep(begin())\n a.commit!!() }}"
        ),
        "is `linear`, so it cannot be used for `T`",
    );
    clean(&format!("{TXN}fn keep<T: linear>(sink x: T) -> T = x\nfn t() {{ const a = keep(sink begin())\n a.commit!!() }}"));
    clean(&format!(
        "{TXN}fn keep<T>(x: T) -> T = copy x\nfn t() {{ const a = keep(1)\n print(a) }}"
    ));
    // Inside, a `T: linear` value must be consumed.
    flagged("fn drop_it<T: linear>(sink x: T) { }", "must be consumed");
    clean("fn pass<T: linear>(sink x: T) -> T = x");
    clean(
        "fn pass<T>(x: T) -> T where T: linear = x"
            .replace("(x: T)", "(sink x: T)")
            .as_str(),
    );
    // Containers of linear values are linear.
    flagged(
        &format!("{TXN}fn t() {{ var xs: [txn] = []\n xs.push!(begin()) }}"),
        "must be consumed",
    );
}

#[test]
fn linear_values_and_closures() {
    clean(&format!(
        "{TXN}fn t() {{ const a = begin()\n const f = [sink a] ~> a.commit!!()\n f!!() }}"
    ));
    flagged(
        &format!("{TXN}fn t() {{ const a = begin()\n const f = [sink a] ~> print(1)\n f() }}"),
        "must be consumed before the closure ends",
    );
    flagged(
        &format!("{TXN}fn t() {{ const a = begin()\n const f = ~> a.commit!!()\n f() }}"),
        "capture it with `[sink a]`",
    );
}

#[test]
fn a_once_fn_is_used_up_by_its_call() {
    let defs = "fn eat(sink s: string) -> int = s.len()\n";
    flagged(
        &format!("{defs}fn t() {{ const s = \"hi\"\n const g = [sink s] () ~> eat(sink s)\n print(g!!())\n print(g!!()) }}"),
        "was moved",
    );
    // a move the checker does not spot by shape is still refused
    flagged(
        &format!("{defs}fn t() {{ const s = \"hi\"\n const g = [sink s] () ~> {{ const u = s\n u.len() }}\n print(g()) }}"),
        "can be called only once",
    );
}

#[test]
fn unreachable_arms_are_warnings() {
    let mut program = crate::package::Program::with_core();
    program.add_package(
        "app",
        &[(
            "main",
            "fn t(n: int) -> int { switch n { case x: 1\n case 5: 2 } }",
        )],
    );
    let res = resolve(&program);
    let typed = typecheck(&program, &res);
    assert!(typed
        .diagnostics
        .iter()
        .any(|d| !d.is_error() && d.message.contains("can never match")));
    assert!(typed.diagnostics.iter().all(|d| !d.is_error()));
}

#[test]
fn boxes_follow_the_move_rules() {
    flagged(
        "struct p { name: string }\nfn t(b: box<p>) { const n = b.get().name }",
        "write `copy b.get().name`",
    );
    flagged(
        "fn t(b: box<string>) { const s = b.get() }",
        "write `copy b.get()`",
    );
    clean("struct p { name: string }\nfn t(b: box<p>) { const n = copy b.get().name }");
    clean("fn t(b: box<int>) -> int { b.get() + 1 }");
    clean("fn t(sink b: box<string>) -> string { b.take!!() }");
    flagged(
        "fn t(sink b: box<string>) { const s = b.take!!()\n print(b.get()) }",
        "`b`",
    );
    flagged(
        "fn t() { const b = box(1)\n b.set!(2) }",
        "`b` is a `const`",
    );
    clean("fn t() { var b = box(1)\n b.set!(2) }");
}

#[test]
fn scope_tasks_cannot_share_a_changed_variable() {
    flagged(
        "fn t() { var a = 0\n scope s { s.spawn([inout a] ~> { a += 1 })\n s.spawn([inout a] ~> { a += 2 }) } }",
        "captured by two tasks",
    );
    clean("fn t() { var a = 0\n var b = 0\n scope s { s.spawn([inout a] ~> { a += 1 })\n s.spawn([inout b] ~> { b += 2 }) } }");
}

// ---- Names bound by patterns and closure parameters are views (VS3) ---------------------------------

#[test]
fn a_name_bound_over_a_variable_cannot_be_moved_out_without_copy() {
    flagged(
        "fn t() -> string? { const r: string? = \"a\" + \"b\"\n switch r { case some(x): return x\n case _: return none } }",
        "is part of another value",
    );
    flagged(
        "fn t() -> string { const r: string? = \"a\" + \"b\"\n switch r { case some(x): x\n case _: \"\" } }",
        "write `copy x`",
    );
    clean(
        "fn t() -> string { const r: string? = \"a\" + \"b\"\n switch r { case some(x): copy x\n case _: \"\" } }",
    );
    // Over a temporary the names own what they are given, and a `sink` scrutinee hands its parts over.
    clean("fn f() -> string? = \"a\" + \"b\"\nfn t() -> string { switch f() { case some(x): x\n case _: \"\" } }");
    clean(
        "fn t() -> string { const r: string? = \"a\" + \"b\"\n switch sink r { case some(x): x\n case _: \"\" } }",
    );
    // Numbers are not owning: nothing to copy.
    clean("fn t(r: int?) -> int { switch r { case some(x): x\n case _: 0 } }");
}

#[test]
fn a_closure_parameter_is_read_only_like_a_function_parameter() {
    flagged("fn t() { const f = (s: string) ~> s }", "read-only here");
    clean("fn t() { const f = (s: string) ~> copy s }");
    clean("fn t() { const f = (n: int) ~> n + 1 }");
}

#[test]
fn a_window_cannot_change_its_length() {
    flagged(
        "fn t() { var xs = [3, 1, 2]\n xs[0..2].push!(9) }",
        "is only a view of part of a list",
    );
    flagged(
        "fn t() { var xs = [3, 1, 2]\n xs[1..].clear!() }",
        "changes the length",
    );
    clean("fn t() { var xs = [3, 1, 2]\n xs[0..2].sort!()\n xs[1..3].reverse!() }");
    clean("fn t() { var xs = [3, 1, 2]\n xs.push!(4)\n xs[0..2].swap!(0, 1) }");
}

#[test]
fn a_window_parameter_cannot_change_its_length() {
    flagged(
        "fn f(w!: [int..]) { w.push!(1) }\nfn t() { var xs = [1]\n f(xs!) }",
        "is only a view of part of a list",
    );
    clean("fn f(w!: [int..]) { w.sort!() }\nfn t() { var xs = [3, 1]\n f(xs!) }");
}

#[test]
fn a_kept_str_view_stops_being_usable_when_its_text_changes() {
    let stale = "points into `s`";
    // Reassigning, changing in place and moving the source all end the view.
    flagged(
        "fn t() { var s = \"a\" + \"b\"\n var w = s[0..1]\n s = \"x\"\n print(w) }",
        stale,
    );
    flagged(
        "fn t() { var s = \"a\" + \"b\"\n var w = s[0..1]\n s.clear!()\n print(w) }",
        stale,
    );
    flagged("fn take(sink s: string) { }\nfn t() { var s = \"ab\" + \"c\"\n var w = s.trim()\n take(sink s)\n print(w) }", stale);
    // A view of a view follows the same text.
    flagged("fn t() { var s = \"a\" + \"b\"\n var w = s[0..1]\n var v = w[0..1]\n s = \"x\"\n print(v) }", stale);
    // A loop carries the change to the next round.
    flagged("fn t() { var s = \"a\" + \"b\"\n var w = s[0..1]\n for i of 0..2 { print(w)\n s = \"x\" } }", stale);
    // Using the view before the change, rebinding it, or changing other text is fine.
    clean("fn t() { var s = \"a\" + \"b\"\n var w = s[0..1]\n print(w)\n s = \"x\"\n w = s[0..1]\n print(w) }");
    clean("fn t() { var s = \"a\" + \"b\"\n var o = \"c\"\n var w = s[0..1]\n o = \"d\"\n print(w, o) }");
    clean("struct p { a: string\n b: string }\nfn t() { var x = p { a: \"a\", b: \"b\" }\n var w = x.a[0..1]\n x.b = \"z\"\n print(w) }");
    // `copy` and `to string` make a text of its own.
    clean("fn t() { var s = \"a\" + \"b\"\n var w = copy s[0..1]\n s = \"x\"\n print(w) }");
    clean("fn t() { var s = \"a\" + \"b\"\n var w = s[0..1] to string\n s = \"x\"\n print(w) }");
}

#[test]
fn a_fixed_array_cannot_change_its_length() {
    flagged(
        "fn t() { var a: [int; 3] = [3, 1, 2]\n a.push!(9) }",
        "a fixed array has a fixed size",
    );
    flagged(
        "fn t() { var a: [int; 3] = [3, 1, 2]\n const x = a.pop!() }",
        "a fixed array has a fixed size",
    );
    clean("fn t() { var a: [int; 3] = [3, 1, 2]\n a.sort!()\n a.reverse!()\n a.swap!(0, 2) }");
}

#[test]
fn an_element_of_a_loop_stays_where_it_is() {
    flagged(
        "fn t(xs: [string]) -> string { for s of xs { return s }\n \"\" }",
        "`s` is an element",
    );
    flagged(
        "fn t(xs: [string]) { var z = \"\"\n for s of xs { z = s }\n print(z) }",
        "`s` is an element",
    );
    flagged(
        "fn take(sink s: string) {}\nfn t(xs: [string]) { for s of xs { take(sink s) } }",
        "`s` is an element",
    );
    clean("fn t(xs: [string]) { var z = \"\"\n for s of xs { z = copy s }\n print(z) }");
    clean("fn t(xs: [int]) { var z = 0\n for x of xs { z = x }\n print(z) }");
}

#[test]
fn a_type_parameter_is_copied_only_when_the_code_says_so() {
    flagged("fn first<T>(xs: [T]) -> T = xs[0]", "cannot be taken out");
    flagged("fn pick<T>(a: T) -> T = a", "read-only here");
    clean("fn first<T>(xs: [T]) -> T = copy xs[0]");
    clean("fn keep<T>(sink a: T) -> T = a");
    clean("fn same<T: eq>(a: T, b: T) -> bool = a == b");
}

#[test]
fn a_closure_or_view_does_not_outlive_what_it_points_into() {
    const N: &str = "const n = \"a\" + \"b\"";
    clean(&format!(
        "fn t() {{ var fs: [fn(int) -> string] = []\n {{ {N}\n fs.push!(x ~> n + \"#x\") }}\n print(fs.len()) }}"
    ));
    flagged(
        &format!("fn make() -> [fn(int) -> string] {{ {N}\n [x ~> n + \"#x\"] }}"),
        "gone when the function ends",
    );
    flagged(
        &format!("fn fill(inout out: [fn(int) -> string]) {{ {N}\n out.push!(x ~> n + \"#x\") }}"),
        "gone before `out`",
    );
    // A plain string is kept as long as the view of it.
    clean(&format!(
        "fn t() {{ var s: str = \"x\"\n {{ {N}\n s = n[0..] }}\n print(s) }}"
    ));
    // Moved in, plain data, or all in one block.
    clean(&format!(
        "fn make() -> [fn(int) -> string] {{ {N}\n [[sink n] x ~> n + \"#x\"] }}"
    ));
    clean("fn make(k: int) -> [fn(int) -> int] { const m = k + 1\n [x ~> x + m] }");
    clean(&format!("fn t() {{ var fs: [fn(int) -> string] = []\n {N}\n fs.push!(x ~> n + \"#x\")\n print(fs.len()) }}"));
}

#[test]
fn par_for_bodies_change_nothing_from_outside() {
    flagged(
        "fn t() { var xs: [int] = []\n par_for(3, [inout xs] i ~> { xs.push!(i) }) }",
        "several threads",
    );
    flagged(
        "fn t() { var a = 0\n const f = [inout a] (i: int) ~> { a += i }\n par_for(3, f) }",
        "write the closure in the call",
    );
    flagged(
        "fn t() { var a = 0\n const f = [inout a] (i: int) ~> { a += i }\n par_for(3, i ~> f(i)) }",
        "`f` is a closure",
    );
    clean("fn t() { const s = atomic(0)\n par_for(3, i ~> { s.add(i) }) }");
    clean("fn t() { const xs = [1, 2]\n const s = atomic(0)\n par_for(2, i ~> { s.add(xs[i]) }) }");
}

#[test]
fn a_loop_holds_what_it_walks() {
    const XS: &str = "var xs = [\"a\" + \"b\"]";
    for change in [
        "xs.push!(\"z\")",
        "xs.clear!()",
        "xs = []",
        "xs[0] = \"z\"",
        "grow(inout xs)",
    ] {
        for over in ["xs", "xs[0..1]"] {
            flagged(
                &format!("fn grow(inout a: [string]) {{ a.push!(\"z\") }}\nfn t() {{ {XS}\n for x of {over} {{ {change}\n print(x) }} }}"),
                "goes over it",
            );
        }
    }
    flagged(
        &format!("fn t() {{ {XS}\n const f = [inout xs] i ~> xs.push!(\"z\")\n for x of xs {{ f(1)\n print(x) }} }}"),
        "goes over it",
    );
    flagged(
        "fn t() { var s = \"a\" + \"b\"\n for c of s.chars() { s += \"z\"\n print(c) } }",
        "goes over it",
    );
    flagged(
        "struct h { items: [string] }\nfn t() { var v = h { items: [] }\n for x of v.items { v.items.push!(\"z\")\n print(x) } }",
        "goes over it",
    );
    // Writing plain data in place frees nothing, and other lists are free to change.
    clean("fn t() { var xs = [1, 2]\n for i, x of xs { xs[i] = x + 1 } }");
    clean(&format!("fn t() {{ {XS}\n var out: [string] = []\n for x of xs {{ out.push!(copy x) }}\n xs.push!(\"z\") }}"));
    clean(&format!(
        "fn t() {{ {XS}\n for x of copy xs {{ xs.push!(copy x) }} }}"
    ));
}

#[test]
fn a_pattern_name_goes_stale_when_its_source_is_replaced() {
    const E: &str = "enum e { a(s: string), b }\n";
    flagged(
        &format!("{E}fn t() {{ var v: e = .a(s: \"a\" + \"1\")\n switch v {{ case .a(s): {{ v = .b\n print(s) }}\n case .b: {{}} }} }}"),
        "`s`",
    );
    flagged(
        "fn t() { var v: string? = \"a\" + \"1\"\n if v is some(s) { v = none\n print(s) } }",
        "`s`",
    );
    clean("fn t() { var v: string? = \"a\" + \"1\"\n if v is some(s) { print(s) }\n v = none\n print(v ?? \"\") }");
    clean("fn t() { var v: int? = 1\n if v is some(n) { v = none\n print(n) } }");
}

#[test]
fn a_part_of_a_value_dropped_as_a_whole_cannot_be_moved_out() {
    const S: &str = "struct s {\n a: [int]\n deinit { print(1) }\n }\n";
    flagged(
        &format!("{S}fn t() {{ var keep: [[int]] = []\n const s {{ a }} = s {{ a: [1] }}\n keep.push!(sink a) }}"),
        "part of another value",
    );
    flagged(
        "struct s {\n a: [int]\n }\nfn t() { var keep: [[int]] = []\n const [s { a }] = [s { a: [1] }]\n keep.push!(sink a) }",
        "part of another value",
    );
    clean("struct s {\n a: [int]\n }\nfn t() { var keep: [[int]] = []\n const s { a } = s { a: [1] }\n keep.push!(sink a) }");
    clean("fn t() { var keep: [[int]] = []\n const (a, (b, c)) = ([1], ([2], [3]))\n keep.push!(sink b) }");
}

#[test]
fn a_value_made_each_round_can_be_given_to_its_own_task() {
    const E: &str = "fn eat(sink r: string) {}\n";
    clean(&format!(
        "{E}fn t() {{ scope s {{ for i in 0..3 {{ const p = \"a\" + \"b\"\n s.spawn([sink p] () ~> eat(sink p)) }} }} }}"
    ));
    flagged(
        &format!("{E}fn t() {{ const p = \"a\" + \"b\"\n scope s {{ for i in 0..3 {{ s.spawn([sink p] () ~> eat(sink p)) }} }} }}"),
        "`p`",
    );
}

#[test]
fn a_task_cannot_use_views_of_a_block_that_ends_before_the_scope() {
    clean("fn t() { scope s { const n = \"a\" + \"b\"\n s.spawn(() ~> print(n)) } }");
    clean("fn t() { scope s { for i in 0..3 { s.spawn(() ~> print(i)) } } }");
    flagged(
        "fn t() { scope s { for i in 0..3 { const n = \"a\" + \"b\"\n s.spawn(() ~> print(n, i)) } } }",
        "gone when its block ends",
    );
    flagged(
        "fn t() { scope s { if true { var x = 1\n s.spawn([inout x] () ~> { x += 1 }) } } }",
        "gone when its block ends",
    );
}

#[test]
fn a_program_with_workers_has_no_module_var() {
    clean("var n = 0\nvar names: [string] = []\nfn t() { n += 1\n names.push!(\"a\") }");
    clean("const n = atomic(0)\nfn t() { workers(4)\n var local = n.add(1)\n local += 1 }");
    flagged(
        "var n = 0\nfn t() { workers(4) }",
        "the program calls `workers`",
    );
    flagged(
        "var text = \"\"\nfn t() { workers(4) }\nfn u() { text = \"a\" }",
        "the program calls `workers`",
    );
}

#[test]
fn a_dependency_has_no_module_var_and_cannot_call_workers() {
    let found = |app: &str, lib: &str| {
        let mut program = Program::with_core();
        let dep = program.add_package("lib", &[("lib", lib)]);
        let root = program.add_package("app", &[("main", app)]);
        program.packages[dep.0 as usize].dependency = true;
        program.packages[root.0 as usize]
            .imports
            .insert("lib".into(), dep);
        let res = resolve(&program);
        let typed = typecheck(&program, &res);
        let out: Vec<String> = super::check(&program, &res, &typed)
            .into_iter()
            .map(|d| d.message)
            .collect();
        out.join("\n")
    };
    let app = "fn main() {}";
    assert!(found(app, "var n = 0").contains("in a dependency"));
    assert!(found(app, "pub fn f() { workers(4) }").contains("only the program itself"));
    assert!(found(app, "pub const N = 1").is_empty());
    assert!(found("fn main() { workers(4) }", "pub const N = 1").is_empty());
}

#[test]
fn a_module_value_cannot_be_given_away() {
    let eat = "fn eat(sink a: atomic) {}\n";
    clean(&format!(
        "{eat}const h = atomic(1)\nfn t() {{ eat(sink copy h) }}"
    ));
    flagged(
        &format!("{eat}const h = atomic(1)\nfn t() {{ eat(sink h) }}"),
        "cannot be given away",
    );
    flagged(
        &format!("{eat}var h = atomic(1)\nfn t() {{ eat(sink h) }}"),
        "cannot be given away",
    );
}

#[test]
fn a_call_cannot_change_a_module_var_that_is_in_use() {
    let g =
        "var g: [string] = []\nfn w() { g.clear!() }\nfn via() { w() }\nfn read(a: [string]) {}\n";
    flagged(
        &format!("{g}fn f(a: [string]) {{ g.clear!() }}\nfn t() {{ f(g) }}"),
        "can change `g`",
    );
    flagged(
        &format!("{g}fn t() {{ for x in g {{ via() }} }}"),
        "goes over it",
    );
    flagged(
        &format!("{g}fn run(h: fn()) {{ h() }}\nfn f(a: [string], h: fn()) {{ run(h) }}\nfn t() {{ f(g, w) }}"),
        "can change `g`",
    );
    flagged(
        "var s = \"\"\nfn w() { s.clear!() }\nfn t() { var v = s[0..1]\n w()\n print(v) }",
        "points into `s`",
    );
    flagged(
        "fn f(a: [int], h: fn()) {}\nfn t() { var xs = [1]\n f(xs, [inout xs] () ~> { xs.clear!() }) }",
        "changed by the closure",
    );
    clean(&format!(
        "{g}fn t() {{ read(g)\n w()\n for x in copy g {{ via() }} }}"
    ));
    clean(&format!(
        "{g}fn f(a: [string]) {{ g.clear!() }}\nfn t() {{ f(copy g) }}"
    ));
}

const MK: &str = "fn mk() -> string = \"a\" + \"b\"\n";

#[test]
fn views_follow_the_value_that_holds_them() {
    let flag = |body: &str, needle: &str| flagged(&format!("{MK}{body}"), needle);
    flag("fn t() -> str { const s = mk()\n s }", "points into `s`");
    flag(
        "fn t() { var v: str = \"\"\n for i in 0..2 { const s = mk()\n v = s }\n print(v) }",
        "points into `s`",
    );
    for body in [
        "var v: str = s\n s = mk()\n print(v)",
        "var v = same(s)\n s = mk()\n print(v)",
        "var l: [str] = []\n l.push!(s[0..])\n s = mk()\n print(l)",
        "const p = (s[0..], 1)\n s = mk()\n print(p.0)",
        "var v = s[0..]\n const f = [inout s] () ~> { s = mk() }\n f()\n print(v)",
    ] {
        flag(
            &format!("fn same(x: str) -> str = x\nfn t() {{ var s = mk()\n {body} }}"),
            "points into `s`",
        );
    }
    flag("fn t() { var v: str = mk()\n print(v) }", "temporary");
    flag(
        "fn same(x: str) -> str = x\nfn t() { var v = same(mk())\n print(v) }",
        "temporary",
    );
}

#[test]
fn views_that_stay_in_reach_are_fine() {
    for body in [
        "var s = mk()\n const v = s[0..]\n print(v)\n s = mk()\n print(s)",
        "const s = mk()\n var l: [str] = []\n l.push!(s[0..])\n print(l)",
        "var xs = [mk()]\n const f = () ~> print(xs)\n xs = [mk()]\n f()",
    ] {
        clean(&format!("{MK}fn t() {{ {body} }}"));
    }
}

#[test]
fn used_by_something_still_running() {
    const GEN: &str = "fn gen(xs: [int]) -> iter<int> { for x of xs { yield x } }\n";
    flagged(
        &format!("{GEN}fn t() {{ var xs = [1]\n for x of gen(xs) {{ xs.push!(x) }} }}"),
        "while a `for` loop goes over it",
    );
    flagged(
        &format!("{GEN}fn t() {{ var xs = [1]\n const g = gen(xs)\n xs = [2]\n for x of g {{ print(x) }} }}"),
        "points into `xs`",
    );
    flagged(
        "fn walk(inout xs: [int], f: fn()) { f() }\nfn t() { var xs = [1]\n walk(xs!, [inout xs] () ~> { xs.push!(1) }) }",
        "changed by the closure",
    );
    flagged(
        "fn t() { var xs = [1]\n scope s { s.spawn(() ~> print(xs))\n xs.push!(1) } }",
        "still used by a task",
    );
    clean(
        "fn t() { var xs = [1]\n scope s { s.spawn(() ~> print(xs))\n print(xs) }\n xs.push!(1) }",
    );
    flagged(
        "fn t() { const xs = [1]\n const f = () ~> print(xs)\n spawn(f) }",
        "may point at variables",
    );
    flagged("fn t(f: fn()) { spawn(f) }", "may point at variables");
    clean("fn t() { const xs = [1]\n spawn([sink xs] () ~> print(xs)) }");
}

#[test]
fn views_are_followed_through_calls_copies_and_closures() {
    const PRE: &str =
        "fn mk() -> string = \"a\" + \"b\"\nfn keep(inout out: [str], x: str) { out.push!(x) }\n";
    for body in [
        "const a = [s[0..]]\n var h: [[str]] = []\n h.push!(copy a)",
        "var h: [str] = []\n keep(h!, s)",
        "const f = () ~> s[0..]\n var h = f()",
        "var h: [str] = []\n const f = [inout h] (x: str) ~> h.push!(x)\n f(s)",
        "var h: str? = s",
        "var h: str ! int = ok(s)",
        "var h = loop { break s[0..] }",
    ] {
        flagged(
            &format!("{PRE}fn t() {{ var s = mk()\n {body}\n s = mk()\n print(h) }}"),
            "points into `s`",
        );
    }
    flagged(
        &format!("{PRE}fn t() {{ const f = () ~> {{ const s = mk()\n s[0..] }}\n print(f()) }}"),
        "points into `s`",
    );
    flagged(
        &format!("{PRE}fn t(inout o: [str]) {{ const s = mk()\n keep(o!, s) }}"),
        "points into `s`",
    );
}

#[test]
fn a_view_and_a_change_of_its_owner_do_not_share_a_call() {
    const PRE: &str = "fn f(w: str, inout xs: [string]) { print(w) }\nfn g(w: str, sink xs: [string]) { print(w) }\nfn h(w: str, c: fn()) { c()\n print(w) }\nstruct p { a: [string] }\n";
    // A plain text argument is copied instead.
    for call in [
        "f(xs[0][0..1], xs!)",
        "const w = xs[0][0..1]\n f(w, xs!)",
        "g(xs[0][0..1], sink xs)",
        "var q = p { a: [\"x\"] }\n f(q.a[0][0..1], q.a!)",
    ] {
        clean(&format!(
            "{PRE}fn t() {{ var xs = [\"a\" + \"b\"]\n {call} }}"
        ));
    }
    let e = errors(&format!(
        "{PRE}fn t() {{ var xs = [\"a\" + \"b\"]\n h(xs[0][0..1], [inout xs] () ~> {{ xs.clear!() }}) }}"
    ));
    assert!(e.iter().any(|m| m.contains("by this call")), "{e:?}");
    clean(&format!(
        "{PRE}fn t() {{ var xs = [\"a\" + \"b\"]\n var ys = [\"c\"]\n f(xs[0][0..1], ys!)\n print(xs) }}"
    ));
}

#[test]
fn a_braid_is_not_used_while_a_strand_changes_it() {
    let braid = "var b: (int, int; 4) = (1, 2, 3, 4)\n const s = b.firstStrandMut!()\n";
    let used = "cannot be used while `s` is still needed";
    flagged(
        &format!("fn t() {{ {braid} print(b)\n s.set(0, 5) }}"),
        used,
    );
    flagged(
        &format!("fn t() {{ {braid} const x = b[1]\n s.set(0, x) }}"),
        used,
    );
    // Writing a slot in place reads nothing; the strand sees the new value.
    clean(&format!("fn t() {{ {braid} b[1] = 9\n s.set(0, 5) }}"));
    flagged(
        &format!("fn t() {{ {braid} for i in 0..2 {{ s.set(i, 0)\n print(b) }} }}"),
        used,
    );
    clean(&format!("fn t() {{ {braid} s.set(0, 5)\n print(b) }}"));
    // Two strands at once are fine: each reads and writes its slots by copy.
    clean(&format!(
        "fn t() {{ {braid} const u = b.secondStrandMut!()\n s.set(0, 5)\n u.set(0, 6)\n s.set(1, 7) }}"
    ));
    flagged(
        "fn t() { var b: (int, int; 4) = (1, 2, 3, 4)\n for inout x of b.firstStrandMut!() { x += b[1] } }",
        "inside a `for` loop over its `strand_mut`",
    );
    let take = "fn f(x: (int, int; 4), s: strand_mut<int>) {}\n";
    let both = "cannot be passed to a call that is also given its `strand_mut`";
    flagged(
        &format!(
            "{take}fn t() {{ var b: (int, int; 4) = (1, 2, 3, 4)\n f(b, b.firstStrandMut!()) }}"
        ),
        both,
    );
    flagged(&format!("{take}fn t() {{ {braid} f(b, s) }}"), both);
    clean(&format!(
        "{take}fn t() {{ {braid} var c: (int, int; 4) = (1, 2, 3, 4)\n f(c, s) }}"
    ));
}

#[test]
fn a_view_of_a_slot_cannot_outlive_a_write_through_the_strand() {
    let head = "fn f(v: str, s: strand_mut<string>) {}\n\
        fn t() { var b: (int, string; 3) = (1, \"a\" + \"b\", 2)\n const s = b.secondStrandMut!()\n ";
    let used = "is still needed";
    let both = "cannot be passed to a call that is also given its `strand_mut`";
    // A view taken from the braid ends the strand, also through a closure that holds it.
    for held in [
        "var v: str = b[1][0..1]\n s.set(0, v.toString())",
        "var h = () ~> s.set(0, \"z\")\n var v: str = b[1][0..1]\n h()",
        "var h = () ~> s.set(0, \"z\")\n const p = (h, 1)\n var v: str = b[1][0..1]\n p.0()",
    ] {
        flagged(&format!("{head}{held} }}"), used);
    }
    for call in [
        "f(b[1][0..1], s)",
        "f(b[1][0..1], b.secondStrandMut!())",
        "var v: str = b[1][0..1]\n f(v, b.secondStrandMut!())",
    ] {
        flagged(&format!("{head}{call} }}"), both);
    }
    // Writing the slot in place ends the view, as for any other value.
    flagged(
        &format!("{head}var v: str = b[1][0..1]\n b[1] = \"z\"\n print(v) }}"),
        "`v` points into `b`",
    );
}

#[test]
fn a_const_text_takes_a_copy_when_its_source_changes() {
    const PRE: &str = "fn mk() -> string = \"a\" + \"b\"\nfn eat(sink x: string) {}\n";
    for end in ["s = mk()", "s += \"c\"", "eat(sink s)"] {
        clean(&format!(
            "{PRE}fn t() {{ var s = mk()\n const v = s[0..1]\n {end}\n print(v) }}"
        ));
    }
    // The copy is dropped with its block, so it cannot be kept longer than that.
    flagged(
        &format!(
            "{PRE}fn t() {{ var h = \"\"\n {{ var s = mk()\n const v = s[0..]\n s = mk()\n h = v }}\n print(h) }}"
        ),
        "gone before",
    );
}

#[test]
fn a_text_argument_is_copied_when_the_call_changes_its_source() {
    const PRE: &str = "fn mk() -> string = \"a\" + \"b\"\n";
    for call in [
        "fn f(a: str, inout s: string) {}\nfn t() { var s = mk()\n f(s, s!) }",
        "fn f(a: str, sink s: string) {}\nfn t() { var s = mk()\n f(s[0..1], s!!) }",
    ] {
        clean(&format!("{PRE}{call}"));
    }
    // What the callee returns, or keeps somewhere, would still point into the copy.
    for call in [
        "fn f(a: str, inout s: string) -> str = a\nfn t() { var s = mk()\n const v = f(s, s!) }",
        "fn f(a: str, inout s: [str]) { s.push!(a) }\nfn t() { var s: [str] = [\"q\"]\n f(s[0], s!) }",
        "var kept: str = \"\"\nfn f(a: str, inout s: string) { kept = a }\nfn main() { var s = mk()\n f(s, s!) }",
    ] {
        flagged(&format!("{PRE}{call}"), "also used by another argument");
    }
}

#[test]
fn a_source_in_an_inner_block_lives_as_long_as_its_view() {
    const PRE: &str = "fn mk() -> string = \"a\" + \"b\"\n";
    for body in [
        "var h: str = \"\"\n { var s = mk()\n h = s[0..] }\n print(h)",
        "var l: [str] = []\n { const s = mk()\n l.push!(s[0..]) }\n print(l)",
    ] {
        clean(&format!("{PRE}fn t() {{ {body} }}"));
    }
    // Each pass of a loop would need its own, and a parameter cannot be kept longer.
    for body in [
        "var h: str = \"\"\n for i in 0..2 { var s = mk()\n h = s[0..] }\n print(h)",
        "var h: str = \"\"\n { var s = mk()\n h = s[0..]\n s = mk() }\n print(h)",
    ] {
        let e = errors(&format!("{PRE}fn t() {{ {body} }}"));
        assert!(!e.is_empty(), "{body}");
    }
}

#[test]
fn a_copy_of_a_str_owns_its_text() {
    const PRE: &str = "fn mk() -> string = \"a\" + \"b\"\n";
    for body in [
        "var s = mk()\n var o = copy s[0..]\n s = mk()\n o += \"!\"\n print(o)",
        "var s = mk()\n const o: str = copy s[0..]\n s = mk()\n print(o)",
    ] {
        clean(&format!("{PRE}fn t() {{ {body} }}"));
    }
}
