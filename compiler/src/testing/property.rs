//! Test blocks with parameters. Each becomes two functions: the block itself, taking the values, and
//! a driver that draws the values of one case after another from `std.gen` and calls it.
//!
//! All cases of a test run in one process, which announces each before it starts. When a case stops
//! the process, that case is run again alone with its values and choices reported. To shrink it, the
//! choices are edited and run again, which needs no knowledge of the types.

use super::{json_str, Run};
use crate::ast::{Expr, ExprKind, ItemKind, StmtKind, Type};
use crate::draw::Drawer;
use crate::lexer::tokenize;
use crate::token::{Punct, TokenKind};
use std::collections::HashSet;

/// What the lines a test process prints for the runner start with.
const MARK: &str = "~gen~ ";

/// The import the generated code goes through.
const GEN: &str = "gen__";

/// One `test "name" (...)` block of a source file.
pub struct Property {
    /// Where the `test` word starts and where the body's `{` and `}` are.
    pub start: usize,
    open: usize,
    end: usize,
    pub name: String,
    params: Vec<(String, Option<Type>, Option<Expr>)>,
    /// `@cases(n)`.
    pub cases: Option<u32>,
    /// The token of each `@replay("...")`.
    pub replays: Vec<String>,
    /// Where those attributes are.
    attrs: Vec<(usize, usize)>,
}

/// The parameterised blocks of a file. A file that does not parse has none: checking the rewritten
/// package reports what is wrong with it.
pub fn find(src: &str) -> Vec<Property> {
    let (parsed, _) = crate::parser::parse_source(src);
    let text = |a: u32, b: u32| src[a as usize..b as usize].to_string();
    if !parsed.errors.is_empty() {
        return Vec::new();
    }
    let mut found = Vec::new();
    for stmt in &parsed.file.stmts {
        let StmtKind::Item(item) = &stmt.kind else {
            continue;
        };
        let ItemKind::Test {
            name: Some(name),
            params,
            from,
            body,
        } = &item.kind
        else {
            continue;
        };
        if params.is_empty() {
            continue;
        }
        let (mut cases, mut replays, mut attrs) = (None, Vec::new(), Vec::new());
        for a in &item.attrs {
            let word = text(a.name.span.start, a.name.span.end);
            let arg = a.args.first().map(|e| text(e.span.start, e.span.end));
            match (word.as_str(), arg) {
                ("cases", arg) => cases = arg.and_then(|n| n.replace('_', "").parse().ok()),
                ("replay", Some(token)) => replays.push(token.trim_matches('"').to_string()),
                _ => continue,
            }
            let at = src[..a.name.span.start as usize].rfind('@').unwrap_or(0);
            attrs.push((at, a.span.end as usize));
        }
        found.push(Property {
            cases,
            replays,
            attrs,
            // The `test` word, which attributes may come before.
            start: src[..name.span.start as usize]
                .rfind("test")
                .unwrap_or(item.span.start as usize),
            open: body.span.start as usize,
            end: body.span.end as usize,
            name: text(name.span.start, name.span.end)
                .trim_matches('"')
                .to_string(),
            params: params
                .iter()
                .zip(from)
                .map(|(p, from)| {
                    (
                        text(p.name.span.start, p.name.span.end),
                        p.ty.clone(),
                        from.clone(),
                    )
                })
                .collect(),
        });
    }
    found
}

/// The changes to the block itself: its head becomes a function's, and `assume(c)` leaves early.
/// Lines stay where they were, so that failures point at them.
pub fn edits(src: &str, func: &str, p: &Property) -> Vec<(usize, usize, String)> {
    let params: Vec<String> = p
        .params
        .iter()
        .map(|(name, ty, _)| match ty {
            Some(t) => format!(
                "{name}: {}",
                &src[t.span.start as usize..t.span.end as usize]
            ),
            None => name.clone(),
        })
        .collect();
    let mut head = format!(
        "fn {func}__case(inout tp__: {GEN}.tape, {}) ",
        params.join(", ")
    )
    .replace('\n', " ");
    head.push_str(&"\n".repeat(src[p.start..p.open].matches('\n').count()));
    let mut edits = vec![(p.start, p.open, head)];
    for &(from, to) in &p.attrs {
        edits.push((from, to, "\n".repeat(src[from..to].matches('\n').count())));
    }
    let body = &src[p.open..p.end];
    let lex = tokenize(body);
    let toks: Vec<_> = lex.tokens.iter().filter(|t| !t.kind.is_trivia()).collect();
    for (i, t) in toks.iter().enumerate() {
        let word = &body[t.span.start as usize..t.span.end as usize];
        let after_dot = i > 0 && toks[i - 1].kind == TokenKind::Punct(Punct::Dot);
        if word != "assume" || after_dot {
            continue;
        }
        if toks.get(i + 1).map(|n| n.kind) != Some(TokenKind::Punct(Punct::LParen)) {
            continue;
        }
        let mut depth = 0;
        for close in &toks[i + 1..] {
            match close.kind {
                TokenKind::Punct(Punct::LParen) => depth += 1,
                TokenKind::Punct(Punct::RParen) => depth -= 1,
                _ => {}
            }
            if depth == 0 {
                let at = |x: u32| p.open + x as usize;
                edits.push((at(t.span.start), at(toks[i + 1].span.end), "if !(".into()));
                edits.push((
                    at(close.span.start),
                    at(close.span.end),
                    ") { tp__.reject!(); return }".into(),
                ));
                break;
            }
        }
    }
    edits
}

/// The drivers and generator functions of one file, added after its text.
#[derive(Default)]
pub struct Appended {
    code: String,
    /// The types whose `<name>Arbitrary` the drivers call.
    custom: Vec<String>,
}

impl Appended {
    /// What goes after the file's own text. A type that the file imports brings its generator along.
    pub fn text(&self, src: &str) -> String {
        if self.code.is_empty() {
            return String::new();
        }
        let mut imports = format!("\nimport {GEN} = std.gen\n");
        imports.push_str(&generator_imports(src, &self.custom));
        format!("{imports}{}", self.code)
    }

    pub fn add(&mut self, src: &str, func: &str, p: &Property, functions: &HashSet<String>) {
        let mut drawer = Drawer::new(GEN, func.to_string());
        let mut draws = String::new();
        let mut names = String::new();
        for (name, ty, from) in &p.params {
            let value = match (from, ty) {
                (Some(e), _) => narrowed(src, e, functions),
                (None, Some(t)) => drawer.draw(src, t),
                // A parameter without a type is refused by the check of the block itself.
                (None, None) => "0".to_string(),
            };
            let ty = ty.as_ref().map_or_else(String::new, |t| {
                format!(": {}", &src[t.span.start as usize..t.span.end as usize])
            });
            draws.push_str(&format!("    const {name}{ty} = {value}\n"));
            names.push_str(&format!(", {name}"));
        }
        let notes: String = p
            .params
            .iter()
            .map(|(name, ..)| format!("        {GEN}.note(\"{name}\", \"#{name}\")\n"))
            .collect();
        self.code.push_str(&drawer.code);
        self.custom.append(&mut drawer.custom);
        self.code.push_str(&format!(
            "fn {func}__one(inout tp__: {GEN}.tape, report__: bool) {{\n{draws}    if report__ {{\n{notes}    }}\n    {func}__case(inout tp__{names})\n}}\n\
             pub fn {func}(args__: [string]) {{\n    var run__ = {GEN}.open(args__)\n    while run__.more() {{\n        var tp__ = run__.take!()\n        {func}__one(inout tp__, run__.reporting())\n        run__.done!(tp__)\n    }}\n    run__.finish()\n}}\n"
        ));
    }
}

/// `import { pointArbitrary } = ..geo` for each drawn type that came in with `import { point } = ..geo`.
fn generator_imports(src: &str, custom: &[String]) -> String {
    let (parsed, _) = crate::parser::parse_source(src);
    let text = |s: crate::span::Span| &src[s.start as usize..s.end as usize];
    let mut done: HashSet<String> = HashSet::new();
    let mut out = String::new();
    for stmt in &parsed.file.stmts {
        let StmtKind::Item(item) = &stmt.kind else {
            continue;
        };
        if !matches!(item.kind, ItemKind::Import(_)) {
            continue;
        }
        let line = text(item.span);
        let Some((head, from)) = line.split_once('=') else {
            continue;
        };
        let names: Vec<&str> = head
            .trim_start_matches("pub")
            .trim()
            .trim_start_matches("import")
            .trim()
            .trim_matches(|c| c == '{' || c == '}')
            .split(',')
            .map(str::trim)
            .collect();
        for name in &names {
            let generator = format!("{name}Arbitrary");
            if head.contains('{')
                && custom.iter().any(|c| c == name)
                && !names.contains(&generator.as_str())
                && done.insert(generator.clone())
            {
                out.push_str(&format!("import {{ {generator} }} ={from}\n"));
            }
        }
    }
    out
}

/// The names of the top-level functions of a file, so that `from name` can tell a generator from a list.
pub fn functions(src: &str, into: &mut HashSet<String>) {
    let (parsed, _) = crate::parser::parse_source(src);
    for stmt in &parsed.file.stmts {
        if let StmtKind::Item(item) = &stmt.kind {
            if let ItemKind::Fn(f) = &item.kind {
                into.insert(src[f.name.span.start as usize..f.name.span.end as usize].to_string());
            }
        }
    }
}

/// The expression for `from e`: a number in a range, one of a list, or what a generator function makes.
fn narrowed(src: &str, e: &Expr, functions: &HashSet<String>) -> String {
    let text = |e: &Expr| src[e.span.start as usize..e.span.end as usize].to_string();
    let written = text(e);
    let last = written.rsplit('.').next().unwrap_or_default();
    let is_path = written
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '.');
    if is_path && functions.contains(last) {
        return format!("{written}(inout tp__)");
    }
    match &e.kind {
        ExprKind::Range {
            start: Some(lo),
            end: Some(hi),
            inclusive,
            step: None,
        } => {
            let less = if *inclusive { "" } else { " - 1" };
            format!("tp__.between!({}, ({}){less})", text(lo), text(hi))
        }
        _ => format!(
            "{{ const all__ = {}; copy all__[tp__.below!(all__.len())] }}",
            text(e)
        ),
    }
}

/// `--seed`.
#[derive(Clone, Copy)]
pub enum Seed {
    Given(u64),
    Random,
}

impl Seed {
    pub fn parse(text: &str) -> Option<Seed> {
        if text == "random" {
            Some(Seed::Random)
        } else {
            text.parse().ok().map(Seed::Given)
        }
    }

    /// The number to run with; a random one is taken from the clock and fits an `int`.
    pub fn number(self) -> u64 {
        match self {
            Seed::Given(n) => n & (u64::MAX >> 1),
            Seed::Random => {
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_nanos() as u64)
                    & (u64::MAX >> 1)
            }
        }
    }
}

/// `--replay`: which test, and the choices its values are made from.
pub struct Replay {
    test: u32,
    choices: Vec<u64>,
}

impl Replay {
    /// `3f9a0c11-2.0.1f`: the test, then each choice in hexadecimal.
    pub fn parse(token: &str) -> Option<Replay> {
        let (test, rest) = token.split_once('-')?;
        let choices = rest
            .split('.')
            .filter(|c| !c.is_empty())
            .map(|c| u64::from_str_radix(c, 16).ok())
            .collect::<Option<_>>()?;
        Some(Replay {
            test: u32::from_str_radix(test, 16).ok()?,
            choices,
        })
    }

    pub fn names(&self, label: &str) -> bool {
        hash(label) as u32 == self.test
    }

    fn token(label: &str, choices: &[u64]) -> String {
        let choices: Vec<String> = choices.iter().map(|c| format!("{c:x}")).collect();
        format!("{:08x}-{}", hash(label) as u32, choices.join("."))
    }
}

/// 64-bit FNV-1a.
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// What a failed property adds to the report.
#[derive(Default)]
pub struct Report {
    cases: Option<u32>,
    shrunk: u32,
    pub values: Vec<(String, String)>,
    pub token: Option<String>,
}

impl Report {
    pub fn after(&self) -> String {
        self.cases.map_or_else(String::new, |n| {
            let shrunk = match self.shrunk {
                0 => String::new(),
                1 => ", shrunk once".to_string(),
                k => format!(", shrunk {k} times"),
            };
            format!(
                "  (after {n} case{}{shrunk})",
                if n == 1 { "" } else { "s" }
            )
        })
    }

    /// The fields added to a `--json` record.
    pub fn json(&self) -> String {
        let values: Vec<String> = self
            .values
            .iter()
            .map(|(n, v)| format!("{{\"name\":{},\"value\":{}}}", json_str(n), json_str(v)))
            .collect();
        format!(
            ",\"cases\":{},\"inputs\":[{}],\"replay\":{}",
            self.cases.unwrap_or(0),
            values.join(","),
            json_str(self.token.as_deref().unwrap_or(""))
        )
    }
}

#[derive(Default)]
struct Said {
    case: Option<u32>,
    rejected: Option<u32>,
    values: Vec<(String, String)>,
    choices: Vec<u64>,
    /// What the test itself printed.
    rest: String,
}

/// Takes the runner's lines out of what a run printed: the last case announced, how many were thrown
/// away, the values reported, and the rest.
fn read(output: &str) -> Said {
    let mut all = Said::default();
    for line in output.split_inclusive('\n') {
        let Some(said) = line.strip_prefix(MARK) else {
            all.rest.push_str(line);
            continue;
        };
        let said = said.trim_end_matches('\n');
        if let Some(n) = said.strip_prefix("case ") {
            all.case = n.parse().ok();
        } else if let Some(n) = said.strip_prefix("rejected ") {
            all.rejected = n.parse().ok();
        } else if let Some(c) = said.strip_prefix("choice ") {
            // The test prints an `int`; the choice is its bits.
            all.choices.extend(c.parse::<i64>().ok().map(|c| c as u64));
        } else if let Some((name, value)) = said
            .strip_prefix("value ")
            .and_then(|v| v.split_once(" = "))
        {
            all.values.push((name.to_string(), value.to_string()));
        }
    }
    all
}

/// The most candidates tried while shrinking one failure.
const ATTEMPTS: u32 = 1000;

/// The most characters of choices passed to a process (Windows bounds a command line).
const ARGUMENT: usize = 30_000;

/// A case that stopped, with the choices that lead there.
struct Failure {
    run: Run,
    values: Vec<(String, String)>,
    choices: Vec<u64>,
}

/// Shorter is simpler, then smaller.
fn simpler(a: &[u64], b: &[u64]) -> bool {
    (a.len(), a) < (b.len(), b)
}

struct Shrinker<'a, F: Fn(Option<&[u64]>) -> Option<Failure>> {
    attempt: F,
    best: &'a mut Failure,
    left: u32,
    shrunk: u32,
}

impl<F: Fn(Option<&[u64]>) -> Option<Failure>> Shrinker<'_, F> {
    /// Takes `choices` if the test still fails the same way on them and they end up simpler.
    fn offer(&mut self, choices: &[u64]) -> bool {
        if self.left == 0 || !simpler(choices, &self.best.choices) {
            return false;
        }
        self.left -= 1;
        let Some(found) = (self.attempt)(Some(choices)) else {
            return false;
        };
        let same = found.run.message == self.best.run.message && found.run.at == self.best.run.at;
        if !same || !simpler(&found.choices, &self.best.choices) {
            return false;
        }
        *self.best = found;
        self.shrunk += 1;
        true
    }

    /// Offers the best choices with position `i` set to `v`.
    fn set(&mut self, i: usize, v: u64) -> bool {
        let mut c = self.best.choices.clone();
        match c.get_mut(i) {
            Some(at) => *at = v,
            None => return false,
        }
        self.offer(&c)
    }

    /// Binary search for the smallest choice `i`, among those a multiple of `step` below it.
    fn search(&mut self, i: usize, step: u64) {
        let Some(&top) = self.best.choices.get(i) else {
            return;
        };
        let mut low = top % step;
        while let Some(&high) = self.best.choices.get(i) {
            if high < low || (high - low) / step <= 1 || self.left == 0 {
                break;
            }
            let mid = low + (high - low) / step / 2 * step;
            if !self.set(i, mid) {
                low = mid;
            }
        }
        while let Some(&v) = self.best.choices.get(i) {
            if v < step || !self.set(i, v - step) {
                break;
            }
        }
    }

    fn pair(&mut self, i: usize, j: usize) {
        for up in [false, true] {
            let (Some(&a), Some(&b)) = (self.best.choices.get(i), self.best.choices.get(j)) else {
                return;
            };
            // Even amounts keep the sign of a signed number.
            let mut d = if up { a } else { a.min(b) } & !1;
            while d >= 2 && self.left > 0 {
                let mut c = self.best.choices.clone();
                let Some(other) = (if up { b.checked_add(d) } else { Some(b - d) }) else {
                    d /= 2;
                    d &= !1;
                    continue;
                };
                (c[i], c[j]) = (a - d, other);
                if self.offer(&c) {
                    break;
                }
                d = (d / 2) & !1;
            }
        }
    }

    fn shrink(&mut self) {
        loop {
            let before = self.shrunk;
            // Drop runs of choices: list items, mostly.
            for size in [16, 8, 4, 3, 2, 1] {
                let mut end = self.best.choices.len();
                while end >= size {
                    let mut c = self.best.choices.clone();
                    c.drain(end - size..end);
                    end = if self.offer(&c) {
                        self.best.choices.len().min(end - size)
                    } else {
                        end - 1
                    };
                }
            }
            // Lower each number: straight to 0, else by halving the gap to the last value that passed.
            // Signed numbers alternate in their codes, so also search among those of the same sign.
            let mut i = 0;
            while i < self.best.choices.len() {
                if self.best.choices[i] > 0 && !self.set(i, 0) {
                    for step in [1, 2] {
                        self.search(i, step);
                    }
                }
                i += 1;
            }
            // Put neighbours in order, and lower equal numbers together.
            let mut i = 1;
            while i < self.best.choices.len() {
                let mut c = self.best.choices.clone();
                if c[i - 1] > c[i] {
                    c.swap(i - 1, i);
                    self.offer(&c);
                }
                i += 1;
            }
            // Two nearby numbers at once: both lower by the same amount (values that must stay equal),
            // or one lower and the other higher (a sum that must stay large).
            let mut i = 0;
            while i < self.best.choices.len() {
                for j in i + 1..i + 4 {
                    self.pair(i, j);
                }
                i += 1;
            }
            if self.shrunk == before || self.left == 0 {
                break;
            }
        }
    }
}

/// Runs one property: `count` cases, or the values `replay` names. `execute` starts the test's process.
pub fn run(
    label: &str,
    seed: Option<u64>,
    count: u32,
    replay: Option<&Replay>,
    kept: &[String],
    execute: impl Fn(&[String]) -> Run,
) -> (Run, Report) {
    // Without `--seed` the label gives the seed, so two runs of unchanged code are equal.
    let seed = seed.unwrap_or_else(|| hash(label) >> 1);
    let start = |first: u32, count: u32, report: bool, choices: Option<&[u64]>| {
        let given = choices.map_or_else(
            || "-".to_string(),
            |c| c.iter().map(|&c| format!("{},", c as i64)).collect(),
        );
        execute(&[
            seed.to_string(),
            first.to_string(),
            count.to_string(),
            u32::from(report).to_string(),
            given,
        ])
    };
    // One case with what it draws; `None` when it passes.
    let alone = |case: u32, choices: Option<&[u64]>| {
        let mut run = start(case, 1, true, choices);
        let said = read(&run.output);
        run.output = said.rest;
        (!run.passed).then_some(Failure {
            run,
            values: said.values,
            choices: said.choices,
        })
    };

    if let Some(replay) = replay {
        let Some(found) = alone(0, Some(&replay.choices)) else {
            let mut run = start(0, 1, false, Some(&replay.choices));
            run.output = read(&run.output).rest;
            return (run, Report::default());
        };
        let report = Report {
            cases: Some(1),
            shrunk: 0,
            token: Some(Replay::token(label, &found.choices)),
            values: found.values,
        };
        let mut run = found.run;
        if found.choices != replay.choices {
            run.message
                .push_str(" (the replay token no longer matches this test's parameters)");
        }
        return (run, report);
    }

    // The cases kept with `@replay` come first.
    for token in kept {
        let Some(replay) = Replay::parse(token).filter(|r| r.names(label)) else {
            return (
                Run {
                    passed: false,
                    message: format!("`@replay(\"{token}\")` is not a token of this test"),
                    at: None,
                    output: String::new(),
                },
                Report::default(),
            );
        };
        if let Some(found) = alone(0, Some(&replay.choices)) {
            let report = Report {
                cases: Some(1),
                shrunk: 0,
                token: Some(token.clone()),
                values: found.values,
            };
            return (found.run, report);
        }
    }

    // The interpreter's step limit is for a whole process. When the cases before one used it up, the
    // rest run in a new process, so that the limit stops only a case that runs too long by itself.
    let (mut first, mut rejected) = (0, 0);
    let (case, mut best) = loop {
        let mut all = start(first, count - first, false, None);
        let said = read(&all.output);
        all.output = said.rest;
        if all.passed {
            rejected += said.rejected.unwrap_or(0);
            if u64::from(rejected) * 10 > u64::from(count) * 9 {
                all.passed = false;
                all.message = format!(
                    "`assume` threw away {rejected} of {count} cases; narrow the values with `from`"
                );
            }
            all.output.clear();
            return (all, Report::default());
        }
        // A failure before the first case is not about any value.
        let Some(case) = said.case else {
            return (all, Report::default());
        };
        if let Some(best) = alone(case, None) {
            break (case, best);
        }
        if case > first && all.message.contains("step limit") {
            // That case passed by itself. A process that stops reports no count of the cases it
            // threw away, so those are not counted.
            first = case + 1;
            if first < count {
                continue;
            }
            all.passed = true;
            all.message.clear();
            all.output.clear();
            all.at = None;
            return (all, Report::default());
        }
        all.message.push_str(
            " (it passed when run alone: it depends on earlier cases, or is not deterministic)",
        );
        let report = Report {
            cases: Some(case + 1),
            ..Report::default()
        };
        return (all, report);
    };
    // The values are only simpler if running them again gets the same failure.
    let room = best.choices.len() * 21 < ARGUMENT;
    let mut shrinker = Shrinker {
        attempt: |c: Option<&[u64]>| alone(0, c),
        left: if room { ATTEMPTS } else { 0 },
        shrunk: 0,
        best: &mut best,
    };
    shrinker.shrink();
    let shrunk = shrinker.shrunk;
    let report = Report {
        cases: Some(case + 1),
        shrunk,
        token: Some(Replay::token(label, &best.choices)),
        values: best.values,
    };
    (best.run, report)
}
