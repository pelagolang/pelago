//! `pelago api <dir>`: the public interface of a package, one declaration per line, so that two versions can be
//! compared as sets of lines.
//!
//! A line is the module, then the declaration's tokens without comments or layout. It holds everything code
//! outside the package can observe at compile time and nothing it cannot: bodies are left out, except those of
//! generic and `meta` functions, which are compiled into the caller. Private fields and members are left out.
//! The rule errs towards showing a difference: renaming a parameter changes the line.

use crate::ast::*;
use crate::lexer::tokenize;
use crate::span::{LineIndex, Span};
use crate::token::TokenKind;
use crate::visit::{self, Visitor};
use std::collections::BTreeSet;
use std::path::Path;

/// The sorted public declarations of the package in `dir`.
pub fn summary(dir: &Path) -> Result<Vec<String>, String> {
    let mut files = Vec::new();
    crate::package::collect_files(dir, dir, &mut files)?;
    files.sort();
    let mut out = BTreeSet::new();
    for (module, src) in &files {
        let (parsed, lex_errors) = crate::parser::parse_source(src);
        let first = lex_errors
            .iter()
            .map(|e| e.span)
            .chain(parsed.errors.iter().map(|e| e.span))
            .next();
        if let Some(span) = first {
            let line = LineIndex::new(src).line_col(src, span.start).0;
            return Err(format!("{module}:{line}: does not parse"));
        }
        let mut marks = Marks {
            src,
            spans: Vec::new(),
        };
        marks.visit_file(&parsed.file);
        let cx = Cx {
            src,
            module,
            deprecated: marks.spans,
        };
        for s in &parsed.file.stmts {
            cx.stmt(s, &mut out);
        }
    }
    Ok(out.into_iter().collect())
}

fn public(v: Vis) -> bool {
    matches!(v, Vis::Pub | Vis::Export)
}

struct Cx<'a> {
    src: &'a str,
    module: &'a str,
    /// The `@deprecated` attributes: marking a declaration does not change what code can do with it.
    deprecated: Vec<Span>,
}

struct Marks<'a> {
    src: &'a str,
    spans: Vec<Span>,
}

impl Marks<'_> {
    fn of(&mut self, attrs: &[Attr]) {
        let src = self.src;
        let found = attrs.iter().filter(|a| a.name.text(src) == "deprecated");
        self.spans.extend(found.map(|a| a.span));
    }
}

impl Visitor for Marks<'_> {
    fn visit_item(&mut self, i: &Item) {
        self.of(&i.attrs);
        match &i.kind {
            ItemKind::Struct(t) | ItemKind::Obj(t) | ItemKind::Interface(t) => {
                for m in &t.members {
                    if let Member::Field(f) = m {
                        self.of(&f.attrs);
                    }
                }
            }
            ItemKind::Enum(e) => e.variants.iter().for_each(|v| self.of(&v.attrs)),
            _ => {}
        }
        visit::walk_item(self, i);
    }
}

impl Cx<'_> {
    /// The tokens of `span` that are in none of the `skip` spans.
    fn text(&self, span: Span, skip: &[Span]) -> String {
        let part = &self.src[span.start as usize..span.end as usize];
        let mut words = Vec::new();
        for t in tokenize(part).tokens {
            if t.kind.is_trivia() || matches!(t.kind, TokenKind::Newline | TokenKind::Eof) {
                continue;
            }
            let (a, b) = (span.start + t.span.start, span.start + t.span.end);
            if !skip
                .iter()
                .chain(&self.deprecated)
                .any(|s| a >= s.start && b <= s.end)
            {
                words.push(&self.src[a as usize..b as usize]);
            }
        }
        words.join(" ")
    }

    fn line(&self, text: String, out: &mut BTreeSet<String>) {
        out.insert(format!("{}: {text}", self.module));
    }

    fn stmt(&self, s: &Stmt, out: &mut BTreeSet<String>) {
        if let StmtKind::Item(item) = &s.kind {
            self.item(item, "", out);
        }
    }

    /// The body to leave out of a function's line, if it cannot be seen from outside.
    fn hidden_body(&self, f: &FnDecl, item: &Item, in_generic: bool) -> Option<Span> {
        if in_generic || item.mods.is_meta || !f.generics.params.is_empty() {
            return None;
        }
        match &f.body {
            FnBody::Block(b) => Some(b.span),
            FnBody::Expr(e) => Some(e.span),
            FnBody::None => None,
        }
    }

    /// One public item. `owner` is the header of the type or `impl` it is a member of.
    fn item(&self, item: &Item, owner: &str, out: &mut BTreeSet<String>) {
        let seen = public(item.mods.vis);
        match &item.kind {
            ItemKind::Impl(i) => {
                // An `impl` has no visibility of its own.
                let head = self.header(item, &i.members);
                if i.for_type.is_some() {
                    self.line(head.clone(), out);
                }
                self.members(&i.members, &head, !i.generics.params.is_empty(), false, out);
            }
            _ if !seen => {}
            ItemKind::Fn(f) => {
                let skip: Vec<Span> = self.hidden_body(f, item, false).into_iter().collect();
                self.line(join(owner, &self.text(item.span, &skip)), out);
            }
            ItemKind::Struct(t) | ItemKind::Obj(t) | ItemKind::Interface(t) => {
                let head = self.header(item, &t.members);
                self.line(head.clone(), out);
                let all = matches!(item.kind, ItemKind::Interface(_));
                self.members(&t.members, &head, !t.generics.params.is_empty(), all, out);
            }
            ItemKind::Mod {
                body: Some(body), ..
            } => {
                for s in body {
                    self.stmt(s, out);
                }
            }
            ItemKind::Decl(d) => {
                // A `var`'s first value is not part of its type; a constant's value is.
                let skip: Vec<Span> = match (&d.kind, &d.ty, &d.init) {
                    (DeclKind::Var, Some(_), Some(e)) => vec![e.span],
                    _ => Vec::new(),
                };
                let text = self.text(item.span, &skip);
                self.line(text.trim_end_matches([' ', '=']).to_string(), out);
            }
            ItemKind::Test { .. } => {}
            _ => self.line(join(owner, &self.text(item.span, &[])), out),
        }
    }

    /// The declaration up to its members.
    fn header(&self, item: &Item, members: &[Member]) -> String {
        let end = members
            .iter()
            .map(|m| match m {
                Member::Field(f) => f.span.start,
                Member::Item(i) => i.span.start,
            })
            .min()
            .unwrap_or(item.span.end);
        let text = self.text(Span::new(item.span.start, end), &[]);
        // With no members the closing brace is still there; with members it is not.
        text.trim_end_matches(['{', '}', ' ']).to_string()
    }

    fn members(
        &self,
        members: &[Member],
        owner: &str,
        generic: bool,
        all: bool,
        out: &mut BTreeSet<String>,
    ) {
        for m in members {
            match m {
                Member::Field(f) if all || public(f.vis) => {
                    self.line(join(owner, &self.text(f.span, &[])), out);
                }
                Member::Field(_) => {}
                Member::Item(i) => {
                    if !(all || public(i.mods.vis)) {
                        continue;
                    }
                    match &i.kind {
                        ItemKind::Fn(f) => {
                            let skip: Vec<Span> =
                                self.hidden_body(f, i, generic).into_iter().collect();
                            self.line(join(owner, &self.text(i.span, &skip)), out);
                        }
                        _ => self.line(join(owner, &self.text(i.span, &[])), out),
                    }
                }
            }
        }
    }
}

fn join(owner: &str, text: &str) -> String {
    if owner.is_empty() {
        text.to_string()
    } else {
        format!("{owner} :: {text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(src: &str) -> Vec<String> {
        let dir =
            std::env::temp_dir().join(format!("pelago-api-{}-{}", std::process::id(), src.len()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("m.pel"), src).unwrap();
        let out = summary(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        out
    }

    #[test]
    fn bodies_private_items_and_layout_are_not_part_of_it() {
        let a = of("pub fn f(x: int) -> int { x + 1 }\nfn g() {}\n");
        let b = of("//~ Adds.\npub fn f(x: int) -> int {\n    /// two\n    x + 2\n}\n");
        assert_eq!(a, b);
        assert_eq!(a.len(), 1, "{a:?}");
        assert!(a[0].contains("fn f") && !a[0].contains('+'), "{a:?}");
    }

    #[test]
    fn signatures_members_constants_and_generic_bodies_are() {
        let got = of("pub const max = 10\npub fn id<T>(x: T) -> T { x }\npub struct p {\n    pub x: int\n    y: int\n}\nprivate_less()\n");
        let text = got.join("\n");
        assert!(text.contains("max = 10"), "{text}");
        assert!(text.contains("{ x }"), "{text}");
        assert!(text.contains(":: pub x : int"), "{text}");
        assert!(!text.contains("y : int"), "{text}");
    }
}
