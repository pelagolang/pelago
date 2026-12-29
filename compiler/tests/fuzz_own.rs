//! Random programs that pass owned values around: `copy`, `sink`, containers, destructuring, `init()`
//! and lookups. Every program the checker accepts must run under the interpreter without a double free,
//! a use after free or a leak. `PELAGO_FUZZ_OWN=N` sets how many are made (default 150).

use std::process::Command;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

const PRELUDE: &str = "struct box1 {
    a: [string]
    b: string
    fn out(sink self) -> [string] {
        const box1 { a, b } = self
        a
    }
}
struct outer {
    one: box1
    two: string
}
struct holder {
    name: string
    all: [string]
    init(sink s: string) {
        self.name = copy s
        self.all = [s]
    }
}
fn peek(s: string) -> int = s.len()
fn take(sink s: string) -> int = s.len()
fn pair(sink a: string, sink b: string) -> (string, string)? {
    (a, b)
}
fn make(n: int) -> string = \"made-#n\"
";

struct Gen {
    r: Rng,
    out: String,
    /// Strings in scope that have not been moved, and the loop depth each was declared at.
    live: Vec<(String, u32)>,
    next: u32,
    depth: u32,
}

impl Gen {
    fn name(&mut self, p: &str) -> String {
        self.next += 1;
        format!("{p}{}", self.next)
    }

    fn line(&mut self, s: String) {
        self.out.push_str(&"    ".repeat(self.depth as usize + 1));
        self.out.push_str(&s);
        self.out.push('\n');
    }

    fn declare(&mut self) -> String {
        let s = self.name("s");
        let n = self.r.below(20);
        match self.r.below(3) {
            0 => self.line(format!("const {s} = \"text-\" + \"{n}\"")),
            1 => self.line(format!("var {s} = make({n})")),
            _ => self.line(format!("const {s} = \"k#({n})\"")),
        }
        self.live.push((s.clone(), self.depth));
        s
    }

    fn pick(&mut self) -> String {
        if self.live.is_empty() {
            return self.declare();
        }
        let i = self.r.below(self.live.len());
        self.live[i].0.clone()
    }

    /// An argument for a `sink` parameter: a copy, or the variable itself when it may be moved here.
    fn give(&mut self) -> String {
        let s = self.pick();
        let at = self.live.iter().position(|(n, _)| *n == s).unwrap();
        if self.live[at].1 == self.depth && self.r.below(2) == 0 {
            self.live.remove(at);
            format!("sink {s}")
        } else {
            format!("copy {s}")
        }
    }

    /// The same inside a literal, where a move is not written out.
    fn value(&mut self) -> String {
        let v = self.give();
        v.strip_prefix("sink ").map_or(v.clone(), str::to_string)
    }

    fn statement(&mut self) {
        match self.r.below(17) {
            14 => {
                let (a, b) = (self.give(), self.give());
                let (x, y) = (self.name("x"), self.name("y"));
                self.line(format!("if pair({a}, {b}) is some(({x}, {y})) {{"));
                self.line(format!("    total += peek({x})"));
                self.line(format!("    list.push!(sink {y})"));
                self.line("}".to_string());
            }
            15 => {
                let (a, b) = (self.give(), self.give());
                let (x, y) = (self.name("x"), self.name("y"));
                self.line(format!("guard pair({a}, {b}) is some(({x}, {y})) else {{ return }}"));
                self.line(format!("total += peek({x})"));
                self.line(format!("kept.push!(sink {y})"));
            }
            16 => {
                let (a, b) = (self.give(), self.give());
                let y = self.name("y");
                self.line(format!("switch pair({a}, {b}) {{"));
                self.line(format!("    case some((_, {y})): {{ kept.push!(sink {y}) }}"));
                self.line("    case none: {}".to_string());
                self.line("}".to_string());
            }
            0 => {
                self.declare();
            }
            1 => {
                let v = self.give();
                self.line(format!("list.push!({v})"));
            }
            2 => {
                let v = self.give();
                let n = self.r.below(9);
                self.line(format!("_ = map.insert!({v}, {n})"));
            }
            3 => {
                let s = self.pick();
                self.line(format!("if map.containsKey({s}) {{ total += map[{s}] + map[{s}] }}"));
                self.line(format!("total += peek({s})"));
            }
            4 => {
                let s = self.pick();
                self.line(format!("_ = map.remove!({s})"));
            }
            5 => self.line(
                "for n of list { if map.containsKey(n) { total += map[n] }\n total += peek(n)\n kept.push!(copy n) }"
                    .to_string(),
            ),
            6 => {
                let (a, b) = (self.value(), self.value());
                let (x, y) = (self.name("a"), self.name("b"));
                self.line(format!("const box1 {{ a: {x}, b: {y} }} = box1 {{ a: [{a}], b: {b} }}"));
                match self.r.below(3) {
                    0 => self.line(format!("kept.push!(sink {y})")),
                    1 => self.line(format!("for n of {x} {{ total += peek(n) }}\n total += take(sink {y})")),
                    _ => self.line(format!("total += {x}.len() + peek({y})")),
                }
            }
            7 => {
                let (a, b) = (self.value(), self.value());
                self.line(format!("total += box1 {{ a: [{a}], b: {b} }}.out!!().len()"));
            }
            8 => {
                let (a, b, c) = (self.value(), self.value(), self.value());
                let (x, y, z) = (self.name("x"), self.name("y"), self.name("z"));
                self.line(format!("const ({x}, ({y}, {z})) = ({a}, ({b}, {c}))"));
                let used = [x, y, z][self.r.below(3)].clone();
                self.line(format!("list.push!(sink {used})"));
            }
            9 => {
                let (a, b, c) = (self.value(), self.value(), self.value());
                let (y, z) = (self.name("y"), self.name("z"));
                self.line(format!(
                    "const outer {{ one: box1 {{ b: {y}, .. }}, two: {z} }} = outer {{ one: box1 {{ a: [{a}], b: {b} }}, two: {c} }}"
                ));
                self.line(format!("kept.push!(sink {y})"));
                self.line(format!("total += peek({z})"));
            }
            10 => {
                let v = self.give();
                let h = self.name("h");
                self.line(format!("const {h} = holder({v})"));
                self.line(format!("total += peek({h}.name) + {h}.all.len()"));
            }
            11 => {
                let s = self.pick();
                let (o, x) = (self.name("o"), self.name("q"));
                self.line(format!("const {o}: string? = copy {s}"));
                self.line(format!("if {o} is some({x}) {{ total += peek({x}) }}"));
                self.line(format!("total += peek({o} ?? {s})"));
            }
            12 => {
                let s = self.pick();
                let l = self.name("l");
                self.line(format!("const {l} = box1 {{ a: [copy {s}], b: copy {s} }}.out!!()"));
                self.line(format!("switch {l} {{\n case [first]: {{ total += peek(first) }}\n default: {{}}\n }}"));
            }
            _ if self.depth < 2 => {
                let i = self.name("i");
                self.line(format!("for {i} in 0..3 {{"));
                self.depth += 1;
                for _ in 0..1 + self.r.below(4) {
                    self.statement();
                }
                self.depth -= 1;
                let d = self.depth;
                self.live.retain(|(_, at)| *at <= d);
                self.line("}".to_string());
            }
            _ => {
                self.declare();
            }
        }
    }
}

fn program(seed: u64) -> String {
    let mut g = Gen {
        r: Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1),
        out: String::new(),
        live: Vec::new(),
        next: 0,
        depth: 0,
    };
    g.line("var list: [string] = []".into());
    g.line("var kept: [string] = []".into());
    g.line("var map: map<string, int> = {:}".into());
    g.line("var total = 0".into());
    for _ in 0..6 + g.r.below(18) {
        g.statement();
    }
    g.line("print(total, list, kept, map.len())".into());
    format!("{PRELUDE}fn run() {{\n{}}}\nfn main() {{ run() }}\n", g.out)
}

#[test]
fn accepted_programs_free_everything_once() {
    let count: u64 = std::env::var("PELAGO_FUZZ_OWN")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(150);
    let dir = std::env::temp_dir().join(format!("pelago-fuzz-own-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("p.pel");
    let mut ran = 0;
    let mut refused = std::collections::BTreeMap::new();
    for seed in 0..count {
        let src = program(seed);
        std::fs::write(&path, &src).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_pelago"))
            .args(["run", "--interp", "--error-format=short"])
            .arg(&path)
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        if out.status.success() && err.is_empty() {
            ran += 1;
            continue;
        }
        *refused
            .entry(
                err.lines()
                    .next()
                    .unwrap_or("")
                    .split_once(": error[")
                    .map_or(String::new(), |x| x.1.to_string()),
            )
            .or_insert(0) += 1;
        // A program the checker refuses is fine; one that goes wrong while running is not.
        assert!(
            err.contains(": error[") && !err.contains("stopped"),
            "seed {seed}:\n{err}\n{src}"
        );
    }
    // The generator is only worth something while most of what it makes is accepted.
    eprintln!("{ran} of {count} ran; refused: {refused:#?}");
    assert!(ran * 4 > count * 3, "only {ran} of {count} programs ran");
    let _ = std::fs::remove_dir_all(&dir);
}
