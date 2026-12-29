//! Test blocks with parameters. Each becomes two functions: the block itself, taking the values, and
//! a driver that draws the values of one case after another from `std.gen` and calls it.
//!
//! All cases of a test run in one process, which announces each before it starts. When a case stops
//! the process, that case is run again alone with its values reported, which its seed and number
//! make possible.

use super::{json_str, Run};
use crate::ast::{Expr, ExprKind, ItemKind, StmtKind, Type, TypeKind};
use crate::lexer::tokenize;
use crate::token::{Punct, TokenKind};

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
}

/// The parameterised blocks of a file. A file that does not parse has none: checking the rewritten
/// package reports what is wrong with it.
pub fn find(src: &str) -> Vec<Property> {
    let (parsed, _) = crate::parser::parse_source(src);
    let text = |a: u32, b: u32| src[a as usize..b as usize].to_string();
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
        found.push(Property {
            start: item.span.start as usize,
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
    made: usize,
}

impl Appended {
    pub fn text(&self) -> String {
        if self.code.is_empty() {
            String::new()
        } else {
            format!("\nimport {GEN} = std.gen\n{}", self.code)
        }
    }

    pub fn add(&mut self, src: &str, func: &str, p: &Property) {
        let mut draws = String::new();
        let mut names = String::new();
        for (name, ty, from) in &p.params {
            let value = match (from, ty) {
                (Some(e), _) => narrowed(src, e),
                (None, Some(t)) => self.draw(src, func, t),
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
        self.code.push_str(&format!(
            "fn {func}__one(inout tp__: {GEN}.tape, report__: bool) {{\n{draws}    if report__ {{\n{notes}    }}\n    {func}__case(inout tp__{names})\n}}\n\
             pub fn {func}(args__: [string]) {{\n    var run__ = {GEN}.open(args__)\n    while run__.more() {{\n        var tp__ = run__.take!()\n        {func}__one(inout tp__, run__.reporting())\n        run__.done!(tp__)\n    }}\n    run__.finish()\n}}\n"
        ));
    }

    /// The expression that draws one value of type `t`, adding the functions it needs.
    fn draw(&mut self, src: &str, func: &str, t: &Type) -> String {
        let written = &src[t.span.start as usize..t.span.end as usize];
        match &t.kind {
            TypeKind::Path { .. } => match written {
                "int" | "int64" => "tp__.whole!()".into(),
                "int8" => "tp__.between!(-128, 127).wrapToInt8()".into(),
                "int16" => "tp__.between!(-32768, 32767).wrapToInt16()".into(),
                "int32" => "tp__.between!(-2147483648, 2147483647).wrapToInt32()".into(),
                "uint8" | "byte" => "tp__.between!(0, 255).wrapToByte()".into(),
                "uint16" => "tp__.between!(0, 65535).wrapToUint16()".into(),
                "uint32" => "tp__.between!(0, 4294967295).wrapToUint32()".into(),
                "bool" => "tp__.boolean!()".into(),
                "float" | "float64" => "tp__.real!()".into(),
                "char" => "tp__.letter!()".into(),
                "string" => "tp__.text!()".into(),
                // No generator: a name that does not exist, so that the check says which type it is.
                _ => format!("{GEN}.no_generator_for_{}()", plain(written)),
            },
            TypeKind::List(item) => {
                let item = self.draw(src, func, item);
                self.helper(
                    func,
                    written,
                    &format!(
                        "    var xs: {written} = []\n    for k of 0..tp__.length!() {{ xs.push!({item}) }}\n    xs\n"
                    ),
                )
            }
            TypeKind::Option(inner) => {
                let inner = self.draw(src, func, inner);
                self.helper(
                    func,
                    written,
                    &format!("    if tp__.below!(4) == 0 {{ return none }}\n    {inner}\n"),
                )
            }
            TypeKind::Tuple(items) => {
                let items: Vec<String> = items.iter().map(|i| self.draw(src, func, i)).collect();
                format!("({})", items.join(", "))
            }
            _ => format!("{GEN}.no_generator_for_{}()", plain(written)),
        }
    }

    fn helper(&mut self, func: &str, ty: &str, body: &str) -> String {
        let name = format!("{func}__draw{}", self.made);
        self.made += 1;
        self.code.push_str(&format!(
            "fn {name}(inout tp__: {GEN}.tape) -> {ty} {{\n{body}}}\n"
        ));
        format!("{name}(inout tp__)")
    }
}

/// A type's text as part of a name.
fn plain(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_alphanumeric() { c } else { '_' })
        .collect()
}

/// The expression for `from e`: a number in a range, or one of a list.
fn narrowed(src: &str, e: &Expr) -> String {
    let text = |e: &Expr| src[e.span.start as usize..e.span.end as usize].to_string();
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

/// `--replay`: which test, and which case of which seed.
pub struct Replay {
    test: u32,
    seed: u64,
    case: u32,
}

impl Replay {
    pub fn parse(token: &str) -> Option<Replay> {
        let mut parts = token.split('-');
        let replay = Replay {
            test: u32::from_str_radix(parts.next()?, 16).ok()?,
            seed: parts.next()?.parse().ok()?,
            case: parts.next()?.parse().ok()?,
        };
        parts.next().is_none().then_some(replay)
    }

    pub fn names(&self, label: &str) -> bool {
        hash(label) as u32 == self.test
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
    pub values: Vec<(String, String)>,
    pub token: Option<String>,
}

impl Report {
    pub fn after(&self) -> String {
        self.cases.map_or_else(String::new, |n| {
            format!("  (after {n} case{})", if n == 1 { "" } else { "s" })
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
        } else if let Some((name, value)) = said
            .strip_prefix("value ")
            .and_then(|v| v.split_once(" = "))
        {
            all.values.push((name.to_string(), value.to_string()));
        }
    }
    all
}

/// Runs one property: `count` cases, or the one `replay` names. `execute` starts the test's process.
pub fn run(
    label: &str,
    seed: Option<u64>,
    count: u32,
    replay: Option<&Replay>,
    execute: impl Fn(&[String]) -> Run,
) -> (Run, Report) {
    // Without `--seed` the label gives the seed, so two runs of unchanged code are equal.
    let seed = replay
        .map(|r| r.seed)
        .or(seed)
        .unwrap_or_else(|| hash(label) >> 1);
    let cases = |first: u32, count: u32, report: bool| {
        execute(&[
            seed.to_string(),
            first.to_string(),
            count.to_string(),
            u32::from(report).to_string(),
        ])
    };
    let (first, count) = replay.map_or((0, count), |r| (r.case, 1));
    let mut all = cases(first, count, false);
    let said = read(&all.output);
    all.output = said.rest;
    if all.passed {
        let rejected = said.rejected.unwrap_or(0);
        if replay.is_none() && u64::from(rejected) * 10 > u64::from(count) * 9 {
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
    let mut alone = cases(case, 1, true);
    let said = read(&alone.output);
    alone.output = said.rest;
    let report = Report {
        cases: Some(case - first + 1),
        values: said.values,
        token: Some(format!("{:08x}-{seed}-{case}", hash(label) as u32)),
    };
    if alone.passed {
        all.message.push_str(
            " (it passed when run alone: it depends on earlier cases, or is not deterministic)",
        );
        return (all, report);
    }
    (alone, report)
}
