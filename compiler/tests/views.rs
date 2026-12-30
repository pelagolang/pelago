//! The ownership checker, both ways, over every pairing of a way to hold a view with a way to end what it
//! points into. A program that reads through the view afterwards must be rejected; the same program reading
//! only before must compile, run without leaking and print the original text. A `const` text may instead be
//! accepted and given its own copy (or its source kept alive), and then reading it afterwards must print the original text too.

use std::process::Command;

const TEXT: &str = "value-1-abcdefghijklmnopqrstuvwxyz";

const PRELUDE: &str = r#"fn mk(n: int) -> string = "value-#n-abcdefghijklmnopqrstuvwxyz"
fn same(x: str) -> str = x
fn pick(a: str, b: str) -> str = if a.len() > 0 { a } else { b }
fn keep(inout out: [str], x: str) { out.push!(x) }
fn eat(sink x: string) {}
fn change(inout x: string) { x = mk(2) }
fn through(sink x: str) -> str = x
fn id<T>(sink x: T) -> T = x
fn set(inout out: str, x: str) { out = x }
struct Keeper { n: int }
impl Keeper { fn keep(self, inout out: [str], x: str) { out.push!(x) } }
"#;

/// (name, statements that make `h` from `s`, the expression that reads through `h`)
const HOLDERS: &[(&str, &str, &str)] = &[
    ("slice", "const h: str = s[0..]", "h"),
    ("call", "const h = same(s)", "h"),
    ("two-arguments", "const h = pick(s, \"other\")", "h"),
    ("second-argument", "const h = pick(\"\", s)", "h"),
    ("tuple", "const h = (s[0..], 1)", "h.0"),
    ("list", "const h = [s[0..]]", "h[0]"),
    ("push", "var h: [str] = []\n h.push!(s[0..])", "h[0]"),
    ("inout-argument", "var h: [str] = []\n keep(h!, s)", "h[0]"),
    ("if", "const h = if true { s[0..] } else { same(s) }", "h"),
    (
        "switch",
        "const h = switch 1 {\n case 1: s[0..]\n case _: same(s)\n }",
        "h",
    ),
    (
        "copy-of-holder",
        "const a = [s[0..]]\n const h = copy a",
        "h[0]",
    ),
    ("reassigned", "var h: str = \"\"\n h = s[0..]", "h"),
    (
        "copy-of-element",
        "const a = [s[0..]]\n const h = copy a[0]",
        "h",
    ),
    ("sink-result", "const h = through(sink s[0..])", "h"),
    ("generic-sink-result", "const h = id(s[0..])", "h"),
    ("inout-assign", "var h: str = \"\"\n set(h!, s)", "h"),
    (
        "method-inout-argument",
        "var h: [str] = []\n Keeper { n: 1 }.keep(h!, s)",
        "h[0]",
    ),
    (
        "lock",
        "const h = lock<[str]>([])\n h.with(v ~> { v.push!(s[0..]) })",
        "h.with(v ~> copy v)[0]",
    ),
];

/// Ways to end or change `s`.
const ENDINGS: &[(&str, &str)] = &[
    ("assign", "s = mk(2)"),
    ("move", "eat(sink s)"),
    ("inout-call", "change(s!)"),
    ("branch", "if s.len() > 0 { s = mk(2) }"),
    ("loop", "for _ of 0..1 { s = mk(2) }"),
    ("closure", "const f = [inout s] () ~> { s = mk(2) }\n f()"),
];

struct Dir(std::path::PathBuf);

impl Dir {
    fn new(name: &str) -> Dir {
        let dir = std::env::temp_dir().join(format!("pelago-views-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Dir(dir)
    }

    /// Whether `src` type checks; the diagnostics with it.
    fn check(&self, name: &str, src: &str) -> (bool, String) {
        let file = self.0.join(format!("{name}.pel"));
        std::fs::write(&file, src).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .arg("check")
            .arg(&file)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stderr).into_owned()
            + &String::from_utf8_lossy(&out.stdout);
        (out.status.success(), text)
    }

    /// Builds with the leak check, runs, and returns what was printed, or what went wrong.
    fn run(&self, name: &str) -> Result<String, String> {
        let exe = self.0.join(name);
        let built = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["build", "--leak-check", "-o"])
            .arg(&exe)
            .arg(self.0.join(format!("{name}.pel")))
            .output()
            .unwrap();
        if !built.status.success() {
            return Err(String::from_utf8_lossy(&built.stderr).into_owned());
        }
        let out = Command::new(&exe).output().unwrap();
        if !out.status.success() {
            return Err(format!(
                "{:?} {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A rejection that is about something else would hide a hole, so it must be one of the ownership rules.
fn about_ownership(diagnostics: &str) -> bool {
    [
        "points into",
        "still used",
        "goes over it",
        "temporary",
        "may point at",
        "changed by the closure",
    ]
    .iter()
    .any(|s| diagnostics.contains(s))
}

#[allow(clippy::too_many_arguments)]
fn judge(
    dir: &Dir,
    name: &str,
    bad: &str,
    good: &str,
    want: &str,
    native: bool,
    may_copy: bool,
    failures: &mut Vec<String>,
) {
    let bad_name = format!("{name}-bad");
    let (accepted, said) = dir.check(&bad_name, bad);
    if accepted && may_copy {
        if native {
            match dir.run(&bad_name) {
                Ok(out) if out == want => {}
                other => failures.push(format!("{name}: copied text gave {other:?}\n{bad}")),
            }
        }
    } else if accepted {
        failures.push(format!("{name}: accepted an unsafe program\n{bad}"));
    } else if !about_ownership(&said) {
        failures.push(format!(
            "{name}: rejected for another reason\n{said}\n{bad}"
        ));
    }
    let good_name = format!("{name}-good");
    let (accepted, said) = dir.check(&good_name, good);
    if !accepted {
        failures.push(format!("{name}: rejected a safe program\n{said}\n{good}"));
    } else if native {
        match dir.run(&good_name) {
            Ok(out) if out == want => {}
            other => failures.push(format!("{name}: safe program gave {other:?}\n{good}")),
        }
    }
}

const NATIVE: bool = cfg!(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
));

fn report(failures: Vec<String>) {
    assert!(
        failures.is_empty(),
        "{} failures:\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

#[test]
fn a_view_is_rejected_after_its_source_ends_and_accepted_before() {
    let dir = Dir::new("ends");
    let mut failures = Vec::new();
    for (h, make, read) in HOLDERS {
        for (e, end) in ENDINGS {
            let body = |first: &str, last: &str| {
                format!(
                    "{PRELUDE}\nfn main() {{\n var s = mk(1)\n {make}\n {first}\n {end}\n const junk = mk(3)\n {last}\n}}\n"
                )
            };
            let show = format!("print({read})");
            judge(
                &dir,
                &format!("{h}-{e}"),
                &body("", &show),
                &body(&show, ""),
                &format!("{TEXT}\n"),
                NATIVE,
                make.contains("const h"),
                &mut failures,
            );
        }
    }
    report(failures);
}

#[test]
fn a_view_may_not_outlive_the_block_of_its_source() {
    let dir = Dir::new("scope");
    let mut failures = Vec::new();
    // (name, the declaration outside the block, how the view gets out of it, the read)
    let ways = [
        ("assign", "var h: str = \"\"", "h = s[0..]", "h"),
        ("call", "var h: str = \"\"", "h = same(s)", "h"),
        ("push", "var h: [str] = []", "h.push!(s[0..])", "h[0]"),
        ("keep", "var h: [str] = []", "keep(h!, s)", "h[0]"),
        ("element", "var h: [str] = [\"\"]", "h[0] = s[0..]", "h[0]"),
    ];
    for (name, outer, store, read) in ways {
        let bad = format!(
            "{PRELUDE}\nfn main() {{\n {outer}\n {{\n  const s = mk(1)\n  {store}\n }}\n const junk = mk(3)\n print({read})\n}}\n"
        );
        let good = format!(
            "{PRELUDE}\nfn main() {{\n const s = mk(1)\n {outer}\n {{\n  {store}\n }}\n const junk = mk(3)\n print({read})\n}}\n"
        );
        judge(
            &dir,
            name,
            &bad,
            &good,
            &format!("{TEXT}\n"),
            NATIVE,
            true,
            &mut failures,
        );
    }
    for (name, ty, ret) in [
        ("return-slice", "str", "s[0..]"),
        ("return-call", "str", "same(s)"),
        ("return-list", "[str]", "[s[0..]]"),
        ("return-tuple", "(str, int)", "(s[0..], 1)"),
    ] {
        let bad = format!(
            "{PRELUDE}\nfn f() -> {ty} {{\n const s = mk(1)\n {ret}\n}}\nfn main() {{ const h = f()\n }}\n"
        );
        let good = format!(
            "{PRELUDE}\nfn f(s: str) -> {ty} {{\n {ret}\n}}\nfn main() {{ const s = mk(1)\n const h = f(s)\n print(s) }}\n"
        );
        judge(
            &dir,
            name,
            &bad,
            &good,
            &format!("{TEXT}\n"),
            NATIVE,
            false,
            &mut failures,
        );
    }
    report(failures);
}

#[test]
fn what_a_running_loop_or_task_uses_cannot_be_changed_under_it() {
    let dir = Dir::new("running");
    let mut failures = Vec::new();
    let generator = "fn each(xs: [string]) -> iter<string> { for x of xs { yield copy x } }\n";
    let changes = [
        ("push", "xs.push!(mk(2))"),
        ("assign", "xs = [mk(2)]"),
        ("clear", "xs.clear!()"),
    ];
    let loops = [
        ("list", "for x of xs {", "}"),
        ("generator", "for x of each(xs) {", "}"),
        ("stored-generator", "const g = each(xs)\n for x of g {", "}"),
        ("task", "scope t {\n t.spawn(() ~> print(xs[0]))", "}"),
    ];
    for (l, open, close) in loops {
        for (c, change) in changes {
            let read = if l == "task" { "" } else { "print(x)" };
            let bad = format!(
                "{PRELUDE}{generator}\nfn main() {{\n var xs = [mk(1)]\n {open}\n  {change}\n  {read}\n {close}\n}}\n"
            );
            let good = format!(
                "{PRELUDE}{generator}\nfn main() {{\n var xs = [mk(1)]\n {open}\n  {read}\n {close}\n {change}\n}}\n"
            );
            judge(
                &dir,
                &format!("{l}-{c}"),
                &bad,
                &good,
                &format!("{TEXT}\n"),
                NATIVE,
                false,
                &mut failures,
            );
        }
    }
    report(failures);
}
