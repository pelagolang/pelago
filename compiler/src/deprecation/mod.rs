//! `@deprecated`: warnings at the uses of names that are going away.
//!
//! The resolver and the type checker already record what every name, field, method and case refers to, so
//! the check is one pass over those records. It only ever warns. A use is silent inside a declaration that
//! is itself deprecated, in installed dependencies and the library, in the tests of the declaring package,
//! in code an attribute generated, and for names listed under `deprecated: allow:` in `pelago.yaml`.

mod fix;

use crate::ast::*;
use crate::codes::Code;
use crate::lexer::tokenize;
use crate::package::{Diagnostic, Edit, Fix, ModuleId, PackageId, Program};
use crate::resolve::{DefId, Resolved};
use crate::span::Span;
use crate::token::TokenKind;
use crate::typecheck::Typed;
use crate::visit::{self, Visitor};
use std::collections::{HashMap, HashSet};

/// What one `@deprecated` says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Deprecation {
    pub message: Option<String>,
    pub since: Option<String>,
}

impl Deprecation {
    /// For hover and completion.
    pub fn sentence(&self) -> String {
        let mut out = "**Deprecated**".to_string();
        if let Some(v) = &self.since {
            out.push_str(&format!(" since {v}"));
        }
        if let Some(why) = &self.message {
            out.push_str(&format!(": {why}"));
        }
        out
    }
}

/// The attribute among `attrs`, if it is there.
pub fn read(attrs: &[Attr], src: &str) -> Option<Deprecation> {
    let a = attrs.iter().find(|a| a.name.text(src) == "deprecated")?;
    let mut d = Deprecation::default();
    for (label, arg) in a.labels.iter().zip(&a.args) {
        match label {
            None => d.message = plain_string(arg, src),
            Some(l) if l.text(src) == "since" => d.since = plain_string(arg, src),
            Some(_) => {}
        }
    }
    Some(d)
}

fn text_of(src: &str, span: Span) -> &str {
    src.get(span.start as usize..span.end as usize)
        .unwrap_or("")
}

/// The text of a string literal without interpolation.
pub(crate) fn plain_string(e: &Expr, src: &str) -> Option<String> {
    let ExprKind::Str(parts) = &e.kind else {
        return None;
    };
    let mut out = String::new();
    for part in parts {
        let StrPart::Text(span) = part else {
            return None;
        };
        let mut chars = text_of(src, *span).chars();
        while let Some(c) = chars.next() {
            match c {
                '\\' => out.extend(chars.next()),
                c => out.push(c),
            }
        }
    }
    Some(out)
}

/// `MAJOR.MINOR.PATCH`, with an optional pre-release after `-`.
pub(crate) fn is_version(s: &str) -> bool {
    let core = s.split(['-', '+']).next().unwrap_or("");
    let parts: Vec<&str> = core.split('.').collect();
    parts.len() == 3
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

/// A name that `core` or `std` no longer has: the full path, the release that removed it and what to
/// write instead. A repository test checks that no listed path still exists.
pub(crate) struct Removed {
    pub path: &'static str,
    pub version: &'static str,
    pub instead: &'static str,
}

pub(crate) const REMOVED: &[Removed] = &[];

/// Adds what happened to a removed library name to the errors that say it cannot be found.
pub(crate) fn explain_removed(program: &Program, diags: &mut [Diagnostic], removed: &[Removed]) {
    if removed.is_empty() {
        return;
    }
    for d in diags {
        if !matches!(
            d.code,
            Some(Code::UnknownName | Code::UnknownMember | Code::UnknownMethod)
        ) {
            continue;
        }
        let written = text_of(&program.module(d.module()).src, d.span());
        let written = written.rsplit('.').next().unwrap_or(written);
        for r in removed {
            let name = r.path.rsplit('.').next().unwrap_or(r.path);
            if name == written {
                *d = d.clone().note(format!(
                    "`{}` was removed in {}; use `{}`",
                    r.path, r.version, r.instead
                ));
            }
        }
    }
}

/// The deprecated declarations of the program.
#[derive(Default)]
struct Marked {
    defs: HashMap<DefId, Deprecation>,
    /// The text of the deprecated declarations and of tests: uses in here say nothing.
    declarations: HashMap<ModuleId, Vec<Span>>,
    tests: HashMap<ModuleId, Vec<Span>>,
}

struct Collect<'a> {
    src: &'a str,
    module: ModuleId,
    res: &'a Resolved,
    out: &'a mut Marked,
}

impl Collect<'_> {
    fn mark(&mut self, d: &Deprecation, name: &Ident) {
        if let Some(def) = self.res.decls.get(&(self.module, name.span.start)) {
            self.out.defs.insert(*def, d.clone());
        }
    }

    fn silence(&mut self, span: Span) {
        self.out
            .declarations
            .entry(self.module)
            .or_default()
            .push(span);
    }

    fn fields(&mut self, members: &[Member]) {
        for m in members {
            if let Member::Field(f) = m {
                if let Some(d) = read(&f.attrs, self.src) {
                    self.mark(&d, &f.name);
                    self.silence(f.span);
                }
            }
        }
    }
}

impl Visitor for Collect<'_> {
    fn visit_item(&mut self, i: &Item) {
        if matches!(i.kind, ItemKind::Test { .. }) {
            self.out.tests.entry(self.module).or_default().push(i.span);
        }
        if let Some(d) = read(&i.attrs, self.src) {
            self.silence(i.span);
            match &i.kind {
                ItemKind::Fn(f) => self.mark(&d, &f.name),
                ItemKind::Struct(t) | ItemKind::Obj(t) | ItemKind::Interface(t) => {
                    self.mark(&d, &t.name)
                }
                ItemKind::Enum(e) => self.mark(&d, &e.name),
                ItemKind::TypeAlias { name, .. } => self.mark(&d, name),
                ItemKind::Decl(decl) => {
                    let mut names = Vec::new();
                    crate::resolve::collect_pattern_names(&decl.pattern, &mut names);
                    for (name, _) in names {
                        self.mark(&d, &name);
                    }
                }
                // A re-export is followed by the resolver.
                _ => {}
            }
        }
        match &i.kind {
            ItemKind::Struct(t) | ItemKind::Obj(t) | ItemKind::Interface(t) => {
                self.fields(&t.members)
            }
            ItemKind::Enum(e) => {
                for v in &e.variants {
                    if let Some(d) = read(&v.attrs, self.src) {
                        self.mark(&d, &v.name);
                        self.silence(v.span);
                    }
                }
            }
            _ => {}
        }
        visit::walk_item(self, i);
    }
}

fn collect(program: &Program, res: &Resolved) -> Marked {
    let mut out = Marked::default();
    for m in &program.modules {
        // Walking a module is only worth it if it has something to find.
        let test = m.src.contains("test");
        if !m.src.contains("@deprecated") && !test {
            continue;
        }
        Collect {
            src: &m.src,
            module: m.id,
            res,
            out: &mut out,
        }
        .visit_file(&m.file);
    }
    out
}

/// What is deprecated, by definition.
pub(crate) fn marked(program: &Program, res: &Resolved) -> HashMap<DefId, Deprecation> {
    collect(program, res).defs
}

fn yours(program: &Program, package: PackageId) -> bool {
    let p = program.package(package);
    !p.dependency && p.name != "core" && p.name != "std"
}

/// The full name of a definition without its package: `text.parse`, `net.server.timeout`.
fn path_of(program: &Program, res: &Resolved, def: DefId) -> (Option<PackageId>, String) {
    let d = res.def(def);
    let mut parts = vec![d.name.clone()];
    if let Some(parent) = d.parent {
        parts.push(res.def(parent).name.clone());
    }
    let package = d.file.map(|f| {
        let m = program.module(f);
        parts.push(m.path.clone());
        m.package
    });
    parts.reverse();
    (package, parts.join("."))
}

/// The entry of `allow` that covers `def`, as written.
fn allowed<'a>(
    program: &Program,
    res: &Resolved,
    def: DefId,
    allow: &'a [String],
) -> Option<&'a String> {
    if allow.is_empty() {
        return None;
    }
    let (package, path) = path_of(program, res, def);
    let full = package.map(|p| format!("{}.{path}", program.package(p).name));
    allow
        .iter()
        .find(|a| **a == path || Some(*a) == full.as_ref())
}

fn word_at(src: &str, start: usize) -> &str {
    let rest = &src[start..];
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    &rest[..end]
}

/// The warnings of a program, in module and then source order.
pub fn check(program: &Program, res: &Resolved, typed: &Typed) -> Vec<Diagnostic> {
    let marked = collect(program, res);
    let mut out = comments(program);
    settings(program, res, &marked, &mut out);
    if marked.defs.is_empty() && res.import_uses.is_empty() {
        return out;
    }
    let mut uses: Vec<(ModuleId, u32, DefId, Option<&Deprecation>, bool)> = res
        .uses
        .iter()
        .chain(typed.member_uses.iter())
        .filter(|(_, def)| marked.defs.contains_key(def))
        .map(|(&(m, at), &def)| (m, at, def, marked.defs.get(&def), false))
        .collect();
    uses.extend(
        res.import_uses
            .iter()
            .map(|u| (u.module, u.start, u.def, res.import_notes.get(u.note), true)),
    );
    uses.sort_by_key(|u| (u.0 .0, u.1));
    uses.dedup_by_key(|u| (u.0, u.1));
    for (module, start, def, note, reexport) in uses {
        let m = program.module(module);
        let Some(note) = note else {
            continue;
        };
        if !yours(program, m.package) {
            continue;
        }
        let inside = |spans: Option<&Vec<Span>>| {
            spans.is_some_and(|s| s.iter().any(|s| s.start <= start && start < s.end))
        };
        if inside(marked.declarations.get(&module)) {
            continue;
        }
        let own = res
            .def(def)
            .file
            .is_some_and(|f| program.module(f).package == m.package);
        let in_tests = m.path.split('.').any(|seg| seg == "tests");
        if own && (in_tests || inside(marked.tests.get(&module))) {
            continue;
        }
        if m.generated
            .first()
            .is_some_and(|b| start as usize >= b.start)
        {
            continue;
        }
        let allow = &program.package(m.package).allow_deprecated;
        if allowed(program, res, def, allow).is_some() {
            continue;
        }
        let word = word_at(&m.src, start as usize);
        let mut message = format!("`{word}` is deprecated");
        if let Some(v) = &note.since {
            message.push_str(&format!(" since {v}"));
        }
        if let Some(why) = &note.message {
            message.push_str(&format!(": {why}"));
        }
        let span = Span::new(start, start + word.len() as u32);
        let mut d = Diagnostic::warning(Code::Deprecated, module, span, message);
        let repair = if reexport {
            rename_import(program, res, module, span, def)
        } else {
            fix::fix(program, res, module, span, def)
        };
        if let Some(f) = repair {
            d = d.fix(f.title, f.edits);
        }
        out.push(d);
    }
    out
}

/// The repair of a use of a moved or renamed re-export: the name it stands for.
fn rename_import(
    program: &Program,
    res: &Resolved,
    module: ModuleId,
    at: Span,
    def: DefId,
) -> Option<Fix> {
    let src = &program.module(module).src;
    let old = text_of(src, at);
    let new = &res.def(def).name;
    if old == new {
        return None;
    }
    let before = src[..at.start as usize].trim_end();
    let text = if before.ends_with('.') {
        new.clone()
    } else if before.ends_with('{') || before.ends_with(',') {
        // In an import list: the local name can stay as it is.
        format!("{new}: {old}")
    } else {
        return None;
    };
    Some(Fix {
        title: format!("Use `{new}`"),
        edits: vec![Edit {
            module,
            span: at,
            text,
        }],
    })
}

/// `@deprecated` in a doc comment alone does nothing, which is worth saying.
fn comments(program: &Program) -> Vec<Diagnostic> {
    /// Where each declaration starts, and whether it carries the attribute.
    struct Starts<'a> {
        src: &'a str,
        items: Vec<(u32, bool)>,
    }
    impl Visitor for Starts<'_> {
        fn visit_item(&mut self, i: &Item) {
            let marked = read(&i.attrs, self.src).is_some();
            self.items.push((i.span.start, marked));
            visit::walk_item(self, i);
        }
    }
    let mut out = Vec::new();
    for m in &program.modules {
        if !yours(program, m.package) || !m.src.contains("@deprecated") {
            continue;
        }
        // The compiler's parse drops doc comments, so they are read from the text again.
        let written = tokenize(&m.src).tokens;
        let written: Vec<Span> = written
            .iter()
            .filter(|t| {
                matches!(
                    t.kind,
                    TokenKind::DocLineComment | TokenKind::DocBlockComment
                ) && text_of(&m.src, t.span).lines().any(|l| {
                    l.trim_start_matches(|c: char| c.is_whitespace() || "/~*".contains(c))
                        .starts_with("@deprecated")
                })
            })
            .map(|t| t.span)
            .collect();
        if written.is_empty() {
            continue;
        }
        let mut starts = Starts {
            src: &m.src,
            items: Vec::new(),
        };
        starts.visit_file(&m.file);
        for doc in written {
            let next = starts
                .items
                .iter()
                .filter(|(at, _)| *at >= doc.end)
                .min_by_key(|(at, _)| *at);
            if next.is_some_and(|(_, marked)| !marked) {
                out.push(Diagnostic::warning(
                    Code::DeprecatedComment,
                    m.id,
                    doc,
                    "a comment deprecates nothing: write the `@deprecated` attribute",
                ));
            }
        }
    }
    out
}

/// Warnings about `pelago.yaml`: unreadable, or an entry that names nothing deprecated.
fn settings(program: &Program, res: &Resolved, marked: &Marked, out: &mut Vec<Diagnostic>) {
    for p in &program.packages {
        let Some(&first) = p.roots.first() else {
            continue;
        };
        let nowhere = Span::new(0, 0);
        if let Some(problem) = &p.settings_error {
            let message = format!("the settings are not used: {problem}");
            out.push(Diagnostic::warning(
                Code::UnusedAllow,
                first,
                nowhere,
                message,
            ));
        }
        if p.allow_deprecated.is_empty() {
            continue;
        }
        let named: HashSet<&String> = marked
            .defs
            .keys()
            .chain(res.import_uses.iter().map(|u| &u.def))
            .filter_map(|&d| allowed(program, res, d, &p.allow_deprecated))
            .collect();
        for entry in &p.allow_deprecated {
            if !named.contains(entry) {
                let message = format!(
                    "`deprecated: allow:` in `pelago.yaml` lists `{entry}`, which names nothing deprecated"
                );
                out.push(Diagnostic::warning(
                    Code::UnusedAllow,
                    first,
                    nowhere,
                    message,
                ));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_removed_name_is_explained_on_the_error() {
        let mut program = crate::warm::prepare();
        let pid = program.add_package("p", &[("main", "fn main() { print(toInt(\"1\")) }")]);
        let _ = pid;
        let res = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &res);
        let mut diags = typed.diagnostics.clone();
        let removed = [Removed {
            path: "std.text.toInt",
            version: "0.4.0",
            instead: "parseInt(s)",
        }];
        explain_removed(&program, &mut diags, &removed);
        assert!(
            diags.iter().any(|d| d
                .notes
                .iter()
                .any(|n| n.text.contains("was removed in 0.4.0"))),
            "{diags:?}"
        );
    }

    /// Every `@deprecated` in the library says since when, and nothing listed as removed still exists.
    #[test]
    fn the_library_keeps_its_own_rules() {
        let mut program = crate::warm::prepare();
        program.add_package("p", &[("main", "import std.io\nfn main() { io.stdout() }")]);
        let res = crate::resolve::resolve(&program);
        for (def, d) in &collect(&program, &res).defs {
            let (package, path) = path_of(&program, &res, *def);
            if package.is_some_and(|p| !yours(&program, p)) {
                assert!(d.since.is_some(), "{path}: `@deprecated` needs `since:`");
            }
        }
        for def in 0..res.defs.len() {
            let (package, path) = path_of(&program, &res, DefId(def as u32));
            let Some(package) = package else {
                continue;
            };
            let full = format!("{}.{path}", program.package(package).name);
            assert!(
                REMOVED.iter().all(|r| r.path != full),
                "{full} is listed as removed and still exists"
            );
        }
    }
}
