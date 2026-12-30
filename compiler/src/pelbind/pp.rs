//! The preprocessor: directives and macro expansion (C11, with the GNU and C23 forms headers use).
//!
//! Expansion follows Dave Prosser's algorithm: every token carries the set of macros that produced it, and none
//! of those expands it again. A header is untrusted input, so include depth, output size and nesting are all
//! capped and nothing here panics.

use super::cond;
use super::lex::{lex, Hide, Kind, Token};
use super::paths::{Found, Search};
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

const MAX_INCLUDE_DEPTH: usize = 200;
const MAX_EXPANSIONS: usize = 20_000_000;
const MAX_OUTPUT: usize = 8_000_000;
const MAX_NESTING: usize = 512;

/// A macro definition. `params` is `None` for an object-like macro.
#[derive(Clone, Debug)]
pub struct Macro {
    pub params: Option<Vec<Rc<str>>>,
    /// The name of the variable arguments, `__VA_ARGS__` unless the GNU form named them.
    pub variadic: Option<Rc<str>>,
    pub body: Vec<Token>,
}

/// One `#define` or `#undef`, in order, for emitting constants later.
#[derive(Clone, Debug)]
pub struct Definition {
    pub name: Rc<str>,
    pub mac: Option<Rc<Macro>>,
    pub file: u32,
}

/// A source file being read.
struct Frame {
    tokens: Vec<Token>,
    at: usize,
    file: u32,
    /// Where it was found in the search path, for `#include_next`.
    found: Option<usize>,
    /// How many conditionals were open when it was entered.
    conditions: usize,
}

struct Condition {
    /// Some branch has been taken already.
    taken: bool,
    seen_else: bool,
    line: u32,
}

pub struct Preprocessor {
    pub search: Search,
    macros: HashMap<Rc<str>, Rc<Macro>>,
    pub history: Vec<Definition>,
    /// The path of each file read, indexed by `Token::file`.
    pub files: Vec<String>,
    once: HashSet<String>,
    frames: Vec<Frame>,
    conditions: Vec<Condition>,
    /// Tokens produced by expansion that are still to be rescanned.
    pending: VecDeque<Token>,
    out: Vec<Token>,
    pub warnings: Vec<String>,
    expansions: usize,
    counter: u32,
    depth: usize,
    /// Whether an `#if` line is being expanded: a macro may produce `defined`, whose operand stays as written.
    in_condition: bool,
    /// `#line` moves what `__LINE__` and `__FILE__` say.
    line_shift: i64,
    file_name: Option<Rc<str>>,
}

fn token(kind: Kind, text: impl Into<Rc<str>>, from: &Token) -> Token {
    Token {
        kind,
        text: text.into(),
        hide: Hide::default(),
        ..from.clone()
    }
}

/// The text of a token list as `#` writes it.
fn stringize(arg: &[Token]) -> String {
    let mut s = String::from("\"");
    for (i, t) in arg.iter().enumerate() {
        if i > 0 && (t.space || t.bol) {
            s.push(' ');
        }
        if matches!(t.kind, Kind::Str | Kind::Char) {
            for c in t.text.chars() {
                if matches!(c, '"' | '\\') {
                    s.push('\\');
                }
                s.push(c);
            }
        } else {
            s.push_str(&t.text);
        }
    }
    s.push('"');
    s
}

impl Preprocessor {
    pub fn new(search: Search) -> Preprocessor {
        Preprocessor {
            search,
            macros: HashMap::new(),
            history: Vec::new(),
            files: Vec::new(),
            once: HashSet::new(),
            frames: Vec::new(),
            conditions: Vec::new(),
            pending: VecDeque::new(),
            out: Vec::new(),
            warnings: Vec::new(),
            expansions: 0,
            counter: 0,
            depth: 0,
            in_condition: false,
            line_shift: 0,
            file_name: None,
        }
    }

    pub fn macro_named(&self, name: &str) -> Option<&Macro> {
        self.macros.get(name).map(|m| &**m)
    }

    /// Preprocesses `source` as a file called `name`, adding to what earlier calls defined and produced.
    pub fn run(&mut self, name: &str, source: &str) -> Result<(), String> {
        let base = self.frames.len();
        self.enter(name.to_string(), source, None)?;
        while self.frames.len() > base {
            match self.step() {
                Ok(()) => {}
                Err(e) => return Err(self.located(e)),
            }
        }
        Ok(())
    }

    /// What the name of an object-like macro comes to now.
    pub fn expand_name(&mut self, name: &str) -> Result<Vec<Token>, String> {
        if !self.macros.contains_key(name) {
            return Ok(Vec::new());
        }
        let at = Token {
            kind: Kind::Ident,
            text: name.into(),
            space: false,
            bol: false,
            file: 0,
            line: 0,
            hide: Hide::default(),
        };
        self.expand_list(&[at])
    }

    /// The names of a function-like macro's parameters; `None` for anything else or for a variadic one.
    pub fn parameters(mac: &Macro) -> Option<&[Rc<str>]> {
        mac.params.as_deref().filter(|_| mac.variadic.is_none())
    }

    /// What `text`, such as a call of a macro, expands to.
    pub fn expand_text(&mut self, text: &str) -> Result<Vec<Token>, String> {
        let tokens = super::lex::lex(text, 0);
        self.expand_list(&tokens)
    }

    /// What has been produced so far.
    pub fn take_output(&mut self) -> Vec<Token> {
        std::mem::take(&mut self.out)
    }

    /// Adds the file, line and include chain to a message.
    fn located(&self, message: String) -> String {
        let mut s = message;
        for f in self.frames.iter().rev() {
            let line = f.tokens.get(f.at.saturating_sub(1)).map_or(1, |t| t.line);
            s.push_str(&format!("\n  at {}:{line}", self.files[f.file as usize]));
        }
        s
    }

    fn enter(&mut self, path: String, source: &str, found: Option<usize>) -> Result<(), String> {
        if self.frames.len() >= MAX_INCLUDE_DEPTH {
            return Err(format!(
                "includes are nested more than {MAX_INCLUDE_DEPTH} files deep"
            ));
        }
        let file = self.files.len() as u32;
        self.files.push(path);
        let tokens = lex(source, file);
        self.frames.push(Frame {
            tokens,
            at: 0,
            file,
            found,
            conditions: self.conditions.len(),
        });
        Ok(())
    }

    /// The next token of the current file, unless it starts a directive or the file is over.
    fn file_token(&mut self) -> Option<Token> {
        let f = self.frames.last_mut()?;
        let t = f.tokens.get(f.at)?.clone();
        f.at += 1;
        Some(t)
    }

    fn peek_file(&self) -> Option<&Token> {
        let f = self.frames.last()?;
        f.tokens.get(f.at)
    }

    /// The rest of the current line.
    fn rest_of_line(&mut self) -> Vec<Token> {
        let mut line = Vec::new();
        while self.peek_file().is_some_and(|t| !t.bol) {
            line.extend(self.file_token());
        }
        line
    }

    fn step(&mut self) -> Result<(), String> {
        if let Some(t) = self.pending.pop_front() {
            return self.consider(t);
        }
        let Some(t) = self.file_token() else {
            let f = self.frames.pop().expect("a frame is open");
            if self.conditions.len() > f.conditions {
                let line = self.conditions[f.conditions].line;
                self.conditions.truncate(f.conditions);
                return Err(format!(
                    "the `#if` at {}:{line} has no `#endif`",
                    self.files[f.file as usize]
                ));
            }
            self.line_shift = 0;
            self.file_name = None;
            return Ok(());
        };
        if t.bol && t.is("#") {
            return self.directive();
        }
        self.consider(t)
    }

    fn emit(&mut self, t: Token) -> Result<(), String> {
        if self.out.len() >= MAX_OUTPUT {
            return Err(format!("the headers come to more than {MAX_OUTPUT} tokens"));
        }
        self.out.push(t);
        Ok(())
    }

    /// Emits `t`, or expands it if it is a macro.
    fn consider(&mut self, t: Token) -> Result<(), String> {
        if t.kind != Kind::Ident {
            return self.emit(t);
        }
        if self.in_condition && &*t.text == "defined" {
            self.emit(t)?;
            let paren = self.pending.front().is_some_and(|t| t.is("("));
            for _ in 0..if paren { 3 } else { 1 } {
                if let Some(t) = self.pending.pop_front() {
                    self.emit(t)?;
                }
            }
            return Ok(());
        }
        if &*t.text == "_Pragma" && self.pragma_operator(&t)? {
            return Ok(());
        }
        if let Some(b) = self.builtin(&t) {
            return self.emit(b);
        }
        let Some(m) = self.macros.get(&t.text).cloned() else {
            return self.emit(t);
        };
        if t.hide.contains(&t.text) {
            return self.emit(t);
        }
        self.expansions += 1;
        if self.expansions > MAX_EXPANSIONS {
            return Err("macro expansion does not end".into());
        }
        let replaced = if m.params.is_none() {
            let hide = t.hide.with(&t.text);
            self.substitute(&m, &[], &t, &hide)?
        } else {
            if !self.opening_parenthesis_follows() {
                return self.emit(t);
            }
            let (args, close) = self.arguments(&t, &m)?;
            let hide = t.hide.intersection(&close.hide).with(&t.text);
            self.substitute(&m, &args, &t, &hide)?
        };
        for r in replaced.into_iter().rev() {
            self.pending.push_front(r);
        }
        Ok(())
    }

    fn builtin(&mut self, t: &Token) -> Option<Token> {
        Some(match &*t.text {
            "__LINE__" => token(
                Kind::Number,
                (t.line as i64 + self.line_shift).to_string(),
                t,
            ),
            "__FILE__" => {
                let name = self.file_name.clone().map(|n| n.to_string());
                let name = name.unwrap_or_else(|| self.files[t.file as usize].clone());
                let quoted = name.replace('\\', "\\\\").replace('"', "\\\"");
                token(Kind::Str, format!("\"{quoted}\""), t)
            }
            "__COUNTER__" => {
                self.counter += 1;
                token(Kind::Number, (self.counter - 1).to_string(), t)
            }
            _ => return None,
        })
    }

    /// `_Pragma("...")`.
    fn pragma_operator(&mut self, at: &Token) -> Result<bool, String> {
        if !self.opening_parenthesis_follows() {
            return Ok(false);
        }
        let m = Macro {
            params: Some(vec!["x".into()]),
            variadic: None,
            body: Vec::new(),
        };
        let (args, _) = self.arguments(at, &m)?;
        if let Some(s) = args
            .first()
            .and_then(|a| a.first())
            .filter(|t| t.kind == Kind::Str)
        {
            let text = &s.text[s.text.find('"').map_or(0, |i| i + 1)..];
            let text = text
                .strip_suffix('"')
                .unwrap_or(text)
                .replace("\\\"", "\"")
                .replace("\\\\", "\\");
            let mut tokens = lex(&text, at.file);
            for t in &mut tokens {
                t.line = at.line;
            }
            self.pragma(at, tokens)?;
        }
        Ok(true)
    }

    fn opening_parenthesis_follows(&mut self) -> bool {
        match self.pending.front() {
            Some(t) => t.is("("),
            None => self.peek_file().is_some_and(|t| t.is("(")),
        }
    }

    /// The next token while reading a macro's arguments, which may span lines and hold directives.
    fn argument_token(&mut self) -> Result<Option<Token>, String> {
        loop {
            if let Some(t) = self.pending.pop_front() {
                return Ok(Some(t));
            }
            match self.file_token() {
                Some(t) if t.bol && t.is("#") => self.directive()?,
                t => return Ok(t),
            }
        }
    }

    fn arguments(&mut self, name: &Token, m: &Macro) -> Result<(Vec<Vec<Token>>, Token), String> {
        let unterminated = || {
            format!(
                "the call of `{}` at line {} has no `)`",
                name.text, name.line
            )
        };
        let params = m.params.as_ref().map_or(0, Vec::len);
        self.argument_token()?.ok_or_else(unterminated)?;
        let mut args: Vec<Vec<Token>> = vec![Vec::new()];
        let mut open = 0usize;
        let close = loop {
            let t = self.argument_token()?.ok_or_else(unterminated)?;
            if t.is("(") {
                open += 1;
            } else if t.is(")") {
                if open == 0 {
                    break t;
                }
                open -= 1;
            } else if t.is(",") && open == 0 && (m.variadic.is_none() || args.len() <= params) {
                args.push(Vec::new());
                continue;
            }
            args.last_mut().expect("starts with one").push(t);
        };
        let wanted = params + usize::from(m.variadic.is_some());
        if wanted == 0 && args.len() == 1 && args[0].is_empty() {
            args.clear();
        }
        // The variable arguments may be left out altogether.
        if m.variadic.is_some() && args.len() == params {
            args.push(Vec::new());
        }
        if args.len() != wanted {
            return Err(format!(
                "`{}` takes {params} argument(s), but line {} gives {}",
                name.text,
                name.line,
                args.len()
            ));
        }
        Ok((args, close))
    }

    /// Expands a list of tokens on its own, as arguments and `#if` lines are.
    fn expand_list(&mut self, tokens: &[Token]) -> Result<Vec<Token>, String> {
        self.depth += 1;
        if self.depth > MAX_NESTING {
            return Err(format!(
                "macros are nested more than {MAX_NESTING} levels deep"
            ));
        }
        let pending = std::mem::replace(&mut self.pending, tokens.iter().cloned().collect());
        let out = std::mem::take(&mut self.out);
        // Nothing may be read from the file while doing this.
        let frames = std::mem::take(&mut self.frames);
        let mut result = Ok(());
        while let Some(t) = self.pending.pop_front() {
            result = self.consider(t);
            if result.is_err() {
                break;
            }
        }
        self.frames = frames;
        self.pending = pending;
        let expanded = std::mem::replace(&mut self.out, out);
        self.depth -= 1;
        result.map(|()| expanded)
    }

    fn parameter(m: &Macro, t: &Token) -> Option<usize> {
        if t.kind != Kind::Ident {
            return None;
        }
        let params = m.params.as_ref()?;
        if m.variadic.as_ref().is_some_and(|v| *v == t.text) {
            return Some(params.len());
        }
        params.iter().position(|p| *p == t.text)
    }

    /// Replaces parameters in a macro's body and applies `#`, `##` and `__VA_OPT__`.
    fn substitute(
        &mut self,
        m: &Macro,
        args: &[Vec<Token>],
        name: &Token,
        hide: &Hide,
    ) -> Result<Vec<Token>, String> {
        let mut out = self.replace(m, args, &m.body)?;
        out.retain(|t| t.kind != Kind::Placemarker);
        if out.len() > MAX_OUTPUT {
            return Err(format!("`{}` expands to too many tokens", name.text));
        }
        for (i, t) in out.iter_mut().enumerate() {
            t.hide = t.hide.union(hide);
            t.file = name.file;
            t.line = name.line;
            t.bol = false;
            if i == 0 {
                t.space = name.space;
                t.bol = name.bol;
            }
        }
        Ok(out)
    }

    fn replace(
        &mut self,
        m: &Macro,
        args: &[Vec<Token>],
        body: &[Token],
    ) -> Result<Vec<Token>, String> {
        let mut out: Vec<Token> = Vec::new();
        let mut i = 0;
        let function = m.params.is_some();
        while i < body.len() {
            let t = &body[i];
            if function && t.is("#") {
                if let Some(p) = body.get(i + 1).and_then(|n| Self::parameter(m, n)) {
                    out.push(token(Kind::Str, stringize(&args[p]), t));
                    i += 2;
                    continue;
                }
            }
            if t.is("##") && i + 1 < body.len() {
                let next = &body[i + 1];
                let (right, used) = match Self::parameter(m, next) {
                    Some(p) => {
                        // GNU: `, ## __VA_ARGS__` drops the comma when there are no variable arguments.
                        let variable = m.variadic.as_ref().is_some_and(|v| *v == next.text);
                        if variable && out.last().is_some_and(|l| l.is(",")) {
                            if args[p].is_empty() {
                                out.pop();
                            } else {
                                out.extend(args[p].iter().cloned());
                            }
                            i += 2;
                            continue;
                        }
                        (args[p].clone(), 2)
                    }
                    None => (vec![next.clone()], 2),
                };
                if let Some((first, rest)) = right.split_first() {
                    match out.pop() {
                        Some(left) => out.extend(paste(&left, first)),
                        None => out.push(first.clone()),
                    }
                    out.extend(rest.iter().cloned());
                }
                i += used;
                continue;
            }
            if m.variadic.is_some()
                && &*t.text == "__VA_OPT__"
                && body.get(i + 1).is_some_and(|n| n.is("("))
            {
                let mut open = 0usize;
                let mut j = i + 1;
                while j < body.len() {
                    if body[j].is("(") {
                        open += 1;
                    } else if body[j].is(")") {
                        open -= 1;
                        if open == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                let inner = &body[i + 2..j.min(body.len())];
                let variable = args.last().cloned().unwrap_or_default();
                let mut piece = if self.expand_list(&variable)?.is_empty() {
                    Vec::new()
                } else {
                    self.replace(m, args, inner)?
                };
                if piece.is_empty() {
                    piece.push(token(Kind::Placemarker, "", t));
                }
                out.extend(piece);
                i = j + 1;
                continue;
            }
            if let Some(p) = Self::parameter(m, t) {
                let pasted = body.get(i + 1).is_some_and(|n| n.is("##"));
                let mut piece = if pasted {
                    args[p].clone()
                } else {
                    self.expand_list(&args[p])?
                };
                if let Some(first) = piece.first_mut() {
                    first.space = t.space;
                } else if pasted {
                    piece.push(token(Kind::Placemarker, "", t));
                }
                out.extend(piece);
                i += 1;
                continue;
            }
            out.push(t.clone());
            i += 1;
        }
        Ok(out)
    }

    fn directive(&mut self) -> Result<(), String> {
        // A `#` on a line of its own does nothing.
        if self.peek_file().is_none_or(|t| t.bol) {
            return Ok(());
        }
        let name = self.file_token().expect("just peeked");
        match &*name.text {
            "if" | "ifdef" | "ifndef" => {
                let line = self.rest_of_line();
                let taken = self.test(&name, line)?;
                if self.conditions.len() >= MAX_NESTING {
                    return Err("conditionals are nested too deeply".into());
                }
                self.conditions.push(Condition {
                    taken,
                    seen_else: false,
                    line: name.line,
                });
                if !taken {
                    self.skip()?;
                }
            }
            "elif" | "elifdef" | "elifndef" | "else" => {
                // Reaching one while reading means the branch before it was taken.
                self.rest_of_line();
                let open = self.frames.last().map_or(0, |f| f.conditions);
                if self.conditions.len() <= open {
                    return Err(format!("`#{}` without `#if`", name.text));
                }
                let c = self.conditions.last_mut().expect("checked");
                if c.seen_else {
                    return Err(format!("`#{}` after `#else`", name.text));
                }
                c.seen_else = &*name.text == "else";
                self.skip()?;
            }
            "endif" => {
                self.rest_of_line();
                let open = self.frames.last().map_or(0, |f| f.conditions);
                if self.conditions.len() <= open {
                    return Err("`#endif` without `#if`".into());
                }
                self.conditions.pop();
            }
            "define" => {
                let line = self.rest_of_line();
                self.define(line)?;
            }
            "undef" => {
                let line = self.rest_of_line();
                if let Some(n) = line.first().filter(|t| t.kind == Kind::Ident) {
                    if self.macros.remove(&n.text).is_some() {
                        self.history.push(Definition {
                            name: n.text.clone(),
                            mac: None,
                            file: n.file,
                        });
                    }
                }
            }
            "include" | "include_next" | "import" => {
                let line = self.rest_of_line();
                self.include(&name, line)?;
            }
            "pragma" => {
                let line = self.rest_of_line();
                self.pragma(&name, line)?;
            }
            "error" => {
                let line = self.rest_of_line();
                return Err(format!("#error {}", join(&line)));
            }
            "warning" => {
                let line = self.rest_of_line();
                let at = &self.files[name.file as usize];
                self.warnings
                    .push(format!("{at}:{}: #warning {}", name.line, join(&line)));
            }
            "line" => {
                let line = self.rest_of_line();
                let line = self.expand_list(&line)?;
                if let Some(n) = line.first().and_then(|t| t.text.parse::<i64>().ok()) {
                    self.line_shift = n - (name.line as i64 + 1);
                }
                if let Some(f) = line.get(1).filter(|t| t.kind == Kind::Str) {
                    self.file_name = Some(f.text.trim_matches('"').into());
                }
            }
            "ident" | "sccs" => {
                self.rest_of_line();
            }
            _ if name.kind == Kind::Number => {
                self.rest_of_line();
            }
            other => return Err(format!("unknown directive `#{other}`")),
        }
        Ok(())
    }

    /// Whether an `#if`, `#ifdef` or `#elif...` line holds.
    fn test(&mut self, name: &Token, line: Vec<Token>) -> Result<bool, String> {
        if name.text.ends_with("def") {
            let Some(n) = line.first().filter(|t| t.kind == Kind::Ident) else {
                return Err(format!("`#{}` needs a name", name.text));
            };
            return Ok(self.is_defined(&n.text) != name.text.ends_with("ndef"));
        }
        let line = self.answer_queries(line)?;
        self.in_condition = true;
        let expanded = self.expand_list(&line);
        self.in_condition = false;
        let expanded = expanded?;
        // A macro may produce `defined` or `__has_...` itself.
        let expanded = self.answer_queries(expanded)?;
        Ok(cond::evaluate(&expanded)?.truthy())
    }

    fn is_defined(&self, name: &str) -> bool {
        self.macros.contains_key(name)
            || is_query(name)
            || matches!(name, "__LINE__" | "__FILE__" | "__COUNTER__")
    }

    /// Replaces `defined X` and the `__has_...` forms by 0 or 1.
    fn answer_queries(&mut self, line: Vec<Token>) -> Result<Vec<Token>, String> {
        let mut out = Vec::with_capacity(line.len());
        let mut i = 0;
        while i < line.len() {
            let t = &line[i];
            let answer = |v: i64| token(Kind::Number, v.to_string(), t);
            if t.kind == Kind::Ident && &*t.text == "defined" {
                let paren = line.get(i + 1).is_some_and(|n| n.is("("));
                let at = i + 1 + usize::from(paren);
                let Some(n) = line.get(at).filter(|n| n.kind == Kind::Ident) else {
                    return Err("`defined` needs a name".into());
                };
                out.push(answer(self.is_defined(&n.text) as i64));
                i = at + 1 + usize::from(paren);
                continue;
            }
            if t.kind == Kind::Ident
                && is_query(&t.text)
                && line.get(i + 1).is_some_and(|n| n.is("("))
            {
                let mut open = 0usize;
                let mut j = i + 1;
                while j < line.len() {
                    if line[j].is("(") {
                        open += 1;
                    } else if line[j].is(")") {
                        open -= 1;
                        if open == 0 {
                            break;
                        }
                    }
                    j += 1;
                }
                let inner = &line[i + 2..j.min(line.len())];
                let v = if t.text.starts_with("__has_include") {
                    let next = t.text.ends_with("next__") || &*t.text == "__has_include_next";
                    let mut inner = inner.to_vec();
                    if !inner
                        .first()
                        .is_some_and(|f| f.is("<") || f.kind == Kind::Str)
                    {
                        inner = self.expand_list(&inner)?;
                    }
                    let (header, angle) =
                        header_name(&inner).ok_or("`__has_include` needs a header name")?;
                    self.find(t, &header, angle, next).is_some() as i64
                } else {
                    let name: String = inner.iter().map(|t| &*t.text).collect();
                    has_feature(&t.text, &name)
                };
                out.push(answer(v));
                i = j + 1;
                continue;
            }
            out.push(t.clone());
            i += 1;
        }
        Ok(out)
    }

    /// Skips a branch not taken, up to the branch that is taken or past `#endif`.
    fn skip(&mut self) -> Result<(), String> {
        let mut nested = 0usize;
        while let Some(t) = self.file_token() {
            if !(t.bol && t.is("#")) || self.peek_file().is_none_or(|n| n.bol) {
                continue;
            }
            let name = self.file_token().expect("just peeked");
            match &*name.text {
                "if" | "ifdef" | "ifndef" => nested += 1,
                "endif" if nested > 0 => nested -= 1,
                "endif" => {
                    self.rest_of_line();
                    self.conditions.pop();
                    return Ok(());
                }
                "else" | "elif" | "elifdef" | "elifndef" if nested == 0 => {
                    let line = self.rest_of_line();
                    let c = self
                        .conditions
                        .last()
                        .expect("skipping inside a conditional");
                    if c.seen_else {
                        return Err(format!("`#{}` after `#else`", name.text));
                    }
                    let taken = c.taken;
                    let otherwise = &*name.text == "else";
                    let holds = !taken && (otherwise || self.test(&name, line)?);
                    let c = self.conditions.last_mut().expect("still open");
                    c.seen_else |= otherwise;
                    if holds {
                        c.taken = true;
                        return Ok(());
                    }
                }
                _ => {}
            }
        }
        // The end of the file reports the missing `#endif`.
        Ok(())
    }

    /// Defines a macro from the text after `#define`.
    pub fn define(&mut self, line: Vec<Token>) -> Result<(), String> {
        let Some(name) = line.first().filter(|t| t.kind == Kind::Ident).cloned() else {
            return Err("`#define` needs a name".into());
        };
        let mut params = None;
        let mut variadic = None;
        let mut at = 1;
        if line.get(1).is_some_and(|t| t.is("(") && !t.space) {
            let mut list = Vec::new();
            at = 2;
            loop {
                let bad = || format!("the parameters of `{}` are malformed", name.text);
                let t = line.get(at).ok_or_else(bad)?;
                at += 1;
                if t.is(")") {
                    break;
                } else if t.is("...") {
                    variadic = Some("__VA_ARGS__".into());
                } else if t.kind == Kind::Ident {
                    if line.get(at).is_some_and(|n| n.is("...")) {
                        at += 1;
                        variadic = Some(t.text.clone());
                    } else {
                        list.push(t.text.clone());
                    }
                } else if !t.is(",") {
                    return Err(bad());
                }
            }
            params = Some(list);
        }
        let mut body = line[at.min(line.len())..].to_vec();
        if let Some(first) = body.first_mut() {
            first.space = false;
        }
        let mac = Rc::new(Macro {
            params,
            variadic,
            body,
        });
        self.history.push(Definition {
            name: name.text.clone(),
            mac: Some(mac.clone()),
            file: name.file,
        });
        self.macros.insert(name.text, mac);
        Ok(())
    }

    fn find(&self, at: &Token, header: &str, angle: bool, next: bool) -> Option<Found> {
        let frame = self
            .frames
            .iter()
            .rev()
            .find(|f| f.file == at.file)
            .or(self.frames.last());
        let after = if next {
            frame.and_then(|f| f.found)
        } else {
            None
        };
        let beside = frame.map(|f| self.files[f.file as usize].as_str());
        self.search.find(header, angle, beside, after)
    }

    fn include(&mut self, name: &Token, line: Vec<Token>) -> Result<(), String> {
        let mut line = line;
        if !line
            .first()
            .is_some_and(|f| f.is("<") || f.kind == Kind::Str)
        {
            line = self.expand_list(&line)?;
        }
        let Some((header, angle)) = header_name(&line) else {
            return Err("`#include` needs a header name".into());
        };
        let next = &*name.text == "include_next";
        let Some(found) = self.find(name, &header, angle, next) else {
            return Err(format!("cannot find the header `{header}`"));
        };
        if self.once.contains(&found.path) {
            return Ok(());
        }
        let source = self.search.read(&found)?;
        self.enter(found.path, &source, found.index)
    }

    fn pragma(&mut self, at: &Token, line: Vec<Token>) -> Result<(), String> {
        match line.first().map(|t| &*t.text) {
            Some("once") => {
                if let Some(f) = self.frames.last() {
                    self.once.insert(self.files[f.file as usize].clone());
                }
            }
            // `pack` changes layout, so it goes on to the parser as tokens: `#pragma pack ( ... )`.
            Some("pack") => {
                let mut hash = token(Kind::Punct, "#", at);
                hash.bol = true;
                self.emit(hash)?;
                let mut word = token(Kind::Ident, "pragma", at);
                word.bol = false;
                self.emit(word)?;
                let rest = self.expand_list(&line[1..])?;
                let mut pack = line[0].clone();
                pack.bol = false;
                self.emit(pack)?;
                for mut t in rest {
                    t.bol = false;
                    t.line = at.line;
                    self.emit(t)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// `a ## b`: the two spellings as one token. If they do not make one, both stay.
fn paste(left: &Token, right: &Token) -> Vec<Token> {
    if left.kind == Kind::Placemarker {
        return vec![right.clone()];
    }
    if right.kind == Kind::Placemarker {
        return vec![left.clone()];
    }
    let joined = format!("{}{}", left.text, right.text);
    let tokens = lex(&joined, left.file);
    match tokens.as_slice() {
        [one] => vec![Token {
            kind: one.kind,
            text: one.text.clone(),
            hide: left.hide.intersection(&right.hide),
            ..left.clone()
        }],
        _ => vec![left.clone(), right.clone()],
    }
}

/// `"x.h"` or `<x.h>`, and whether it was the angle form.
fn header_name(line: &[Token]) -> Option<(String, bool)> {
    let first = line.first()?;
    if first.kind == Kind::Str {
        return Some((first.text.trim_matches('"').to_string(), false));
    }
    if !first.is("<") {
        return None;
    }
    let mut name = String::new();
    for t in &line[1..] {
        if t.is(">") {
            return Some((name, true));
        }
        if t.space && !name.is_empty() {
            name.push(' ');
        }
        name.push_str(&t.text);
    }
    None
}

fn join(line: &[Token]) -> String {
    let mut s = String::new();
    for (i, t) in line.iter().enumerate() {
        if i > 0 && t.space {
            s.push(' ');
        }
        s.push_str(&t.text);
    }
    s
}

fn is_query(name: &str) -> bool {
    matches!(
        name,
        "__has_include"
            | "__has_include_next"
            | "__has_attribute"
            | "__has_c_attribute"
            | "__has_cpp_attribute"
            | "__has_declspec_attribute"
            | "__has_builtin"
            | "__has_feature"
            | "__has_extension"
            | "__has_warning"
    )
}

/// The attributes and built-ins that the parser and translator understand.
fn has_feature(query: &str, name: &str) -> i64 {
    let name = name.trim_start_matches("__").trim_end_matches("__");
    const ATTRIBUTES: &[&str] = &[
        "access",
        "alias",
        "aligned",
        "alloc_align",
        "alloc_size",
        "always_inline",
        "artificial",
        "cold",
        "const",
        "constructor",
        "deprecated",
        "destructor",
        "error",
        "externally_visible",
        "fallthrough",
        "flatten",
        "format",
        "format_arg",
        "gnu_inline",
        "hot",
        "indirect_return",
        "leaf",
        "malloc",
        "may_alias",
        "mode",
        "no_instrument_function",
        "noinline",
        "nonnull",
        "noreturn",
        "nothrow",
        "packed",
        "pure",
        "returns_nonnull",
        "returns_twice",
        "sentinel",
        "transparent_union",
        "unavailable",
        "unused",
        "used",
        "vector_size",
        "visibility",
        "warn_unused_result",
        "warning",
        "weak",
    ];
    const BUILTINS: &[&str] = &[
        "add_overflow",
        "builtin_bswap16",
        "builtin_bswap32",
        "builtin_bswap64",
        "builtin_clz",
        "builtin_ctz",
        "builtin_expect",
        "builtin_popcount",
        "builtin_unreachable",
        "builtin_add_overflow",
        "builtin_sub_overflow",
        "builtin_mul_overflow",
        "builtin_offsetof",
        "builtin_va_list",
        "builtin_object_size",
        "builtin_constant_p",
    ];
    let known = match query {
        "__has_attribute" => ATTRIBUTES.contains(&name),
        "__has_builtin" => {
            BUILTINS.contains(&format!("builtin_{}", name.trim_start_matches("builtin_")).as_str())
        }
        _ => false,
    };
    known as i64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(source: &str) -> String {
        let mut p = Preprocessor::new(Search::default());
        p.run("t.h", source).unwrap();
        p.take_output()
            .iter()
            .map(|t| t.text.to_string())
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn fails(source: &str) -> String {
        Preprocessor::new(Search::default())
            .run("t.h", source)
            .unwrap_err()
    }

    #[test]
    fn macros_expand_as_the_standard_says() {
        // The rescanning example of C11 6.10.3.4 and friends.
        assert_eq!(
            expand("#define f(a) f(2 * a)\nf(f(z))"),
            "f ( 2 * f ( 2 * z ) )"
        );
        assert_eq!(expand("#define x x y\n#define y y x\nx"), "x y x");
        assert_eq!(
            expand("#define F(a) a+G\n#define G(a) F(a)\nF(1)(2)"),
            "1 + 2 + G"
        );
        assert_eq!(
            expand("#define s(a) #a\ns( x  \"q\\n\" )"),
            "\"x \\\"q\\\\n\\\"\""
        );
        assert_eq!(
            expand("#define c(a,b) a##b\n#define xy 7\nc(x,y) c(,z) c(w,)"),
            "7 z w"
        );
        assert_eq!(
            expand("#define v(f, ...) g(f, ##__VA_ARGS__)\nv(1) v(1,2,3)"),
            "g ( 1 ) g ( 1 , 2 , 3 )"
        );
        assert_eq!(
            expand("#define o(...) a __VA_OPT__(, __VA_ARGS__) b\no() o(1)"),
            "a b a , 1 b"
        );
        assert_eq!(expand("#define n(args...) [args]\nn(1,2)"), "[ 1 , 2 ]");
        assert_eq!(expand("#define f(a) a\nf\n(\n1\n) f"), "1 f");
        assert_eq!(expand("__LINE__\n__COUNTER__ __COUNTER__"), "1 0 1");
    }

    #[test]
    fn conditionals() {
        let src =
            "#define A 2\n#if A == 1\none\n#elif defined(A) && A == 2\ntwo\n#else\nthree\n#endif";
        assert_eq!(expand(src), "two");
        assert_eq!(expand("#ifndef G\n#define G\nin\n#endif\n#ifdef NO\n#error no\n#if x\n#endif\n#endif\nafter"), "in after");
        assert!(fails("#if 1\n").contains("no `#endif`"));
        assert!(fails("#else\n").contains("without `#if`"));
        assert!(fails("#error bad thing\n").starts_with("#error bad thing"));
    }

    #[test]
    fn defined_from_a_macro_keeps_its_operand() {
        let src = "#define HAS_f\n#define P(n) !defined(HAS_##n)\n#if P(f)\nno\n#else\nyes\n#endif\n#if P(g)\ng\n#endif";
        assert_eq!(expand(src), "yes g");
    }

    #[test]
    fn runaway_input_stops() {
        assert!(fails("#define f(x) f\nf(").contains("no `)`"));
        let mut bomb = String::from("#define a0 x x x x x x x x x x\n");
        for i in 1..12 {
            let p = format!("a{} ", i - 1).repeat(10);
            bomb.push_str(&format!("#define a{i} {p}\n"));
        }
        bomb.push_str("a11\n");
        assert!(!fails(&bomb).is_empty());
    }

    #[test]
    fn never_panics_on_damaged_input() {
        let text = "#define F(a,...) #a ## __VA_ARGS__ __VA_OPT__(x)\n#if F(1) || defined F\n#include <x>\n#endif\nF((,),)";
        for i in 0..text.len() {
            for j in [i + 1, i + 5, text.len()] {
                let cut = format!("{}{}", &text[..i], &text[j.min(text.len())..]);
                let _ = Preprocessor::new(Search::default()).run("t.h", &cut);
            }
        }
    }
}
