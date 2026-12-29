//! The quick fix of a deprecated use, read from the old declaration's own body.
//!
//! The body is compiled like any other code, so it cannot go stale. A fix is offered only where the rewrite
//! behaves the same:
//!
//! - `fn old(a, b) = new(a, b)`, or a method `old(a) = self.new(a)`: one call that passes each parameter
//!   once, in order, with the same access mode. Other arguments are literals. One method chain may follow
//!   (`new(a).ok()`), with literal arguments.
//! - `type old = new` and `const old = new`.
//! - `pub import { new: old } = m`.
//!
//! The new name must be declared beside the old one and be visible where the use is.

use crate::ast::*;
use crate::package::{Edit, Fix, ModuleId, Program};
use crate::resolve::{DefId, Resolved};
use crate::span::Span;
use crate::token::TokenKind;
use crate::visit::{self, Visitor};
use crate::lexer::tokenize;

/// What the old declaration forwards to.
enum Body<'p> {
    /// A call of `target`, on the receiver when `method`; `chain` is the text after it.
    Call {
        params: &'p [Param],
        args: &'p [Arg],
        target: Ident,
        method: bool,
        chain: String,
    },
    /// Another name for the same thing.
    Alias(Ident),
}

fn slice(src: &str, span: Span) -> &str {
    src.get(span.start as usize..span.end as usize)
        .unwrap_or("")
}

fn literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int | ExprKind::Float | ExprKind::Char | ExprKind::Bool(_) => true,
        ExprKind::Str(parts) => parts.iter().all(|p| matches!(p, StrPart::Text(_))),
        _ => false,
    }
}

/// The callee of a plain call: a name, or a method of `self`.
fn callee(e: &Expr) -> Option<(Ident, bool)> {
    match &e.kind {
        ExprKind::Name(id) => Some((*id, false)),
        ExprKind::Field {
            base,
            name,
            optional: false,
        } if matches!(base.kind, ExprKind::SelfValue) => Some((*name, true)),
        _ => None,
    }
}

fn forwarded<'p>(f: &'p FnDecl, src: &str) -> Option<Body<'p>> {
    let FnBody::Expr(body) = &f.body else {
        return None;
    };
    let ExprKind::Call {
        callee: target,
        args,
        ..
    } = &body.kind
    else {
        return None;
    };
    let (mut call_args, mut target, mut chain) = (args, &**target, String::new());
    // One method chain: `new(a).ok()`.
    if callee(target).is_none() {
        let ExprKind::Field { base, .. } = &target.kind else {
            return None;
        };
        let ExprKind::Call {
            callee: inner,
            args: inner_args,
            ..
        } = &base.kind
        else {
            return None;
        };
        if !args.iter().all(|a| literal(&a.value)) {
            return None;
        }
        chain = slice(src, Span::new(base.span.end, body.span.end)).to_string();
        (call_args, target) = (inner_args, &**inner);
    }
    let (target, method) = callee(target)?;
    let params: &[Param] = &f.params;
    let mut passed = params.iter().filter(|p| !p.is_self);
    for a in call_args {
        if a.label.is_some() || a.spread {
            return None;
        }
        if literal(&a.value) {
            continue;
        }
        let ExprKind::Name(n) = &a.value.kind else {
            return None;
        };
        let p = passed.next()?;
        if n.text(src) != p.name.text(src) || a.mode != p.mode || p.variadic {
            return None;
        }
    }
    if passed.next().is_some() {
        return None;
    }
    Some(Body::Call {
        params,
        args: call_args,
        target,
        method,
        chain,
    })
}

/// The body of the declaration named at `at`, if it only forwards.
fn body_at<'p>(file: &'p File, src: &str, at: Span) -> Option<Body<'p>> {
    struct Find<'p, 's> {
        src: &'s str,
        at: u32,
        stmts: &'p [Stmt],
        found: Option<Body<'p>>,
    }
    fn of_item<'p>(item: &'p Item, src: &str, at: u32) -> Option<Option<Body<'p>>> {
        match &item.kind {
            ItemKind::Fn(f) if f.name.span.start == at => Some(forwarded(f, src)),
            ItemKind::TypeAlias { name, ty, .. } if name.span.start == at => Some(match &ty.kind {
                TypeKind::Path { path, args } if args.is_empty() && path.segments.len() == 1 => {
                    Some(Body::Alias(path.segments[0]))
                }
                _ => None,
            }),
            ItemKind::Decl(d) if d.pattern.span.start == at => {
                Some(match d.init.as_ref().map(|e| &e.kind) {
                    Some(ExprKind::Name(n)) if d.kind == DeclKind::Const => Some(Body::Alias(*n)),
                    _ => None,
                })
            }
            ItemKind::Struct(t) | ItemKind::Obj(t) | ItemKind::Interface(t) => {
                t.members.iter().find_map(|m| match m {
                    Member::Item(i) => of_item(i, src, at),
                    Member::Field(_) => None,
                })
            }
            ItemKind::Impl(i) => i.members.iter().find_map(|m| match m {
                Member::Item(i) => of_item(i, src, at),
                Member::Field(_) => None,
            }),
            ItemKind::Mod {
                body: Some(body), ..
            } => body.iter().find_map(|s| match &s.kind {
                StmtKind::Item(i) => of_item(i, src, at),
                _ => None,
            }),
            _ => None,
        }
    }
    let mut find = Find {
        src,
        at: at.start,
        stmts: &file.stmts,
        found: None,
    };
    for s in find.stmts {
        if let StmtKind::Item(item) = &s.kind {
            if let Some(body) = of_item(item, find.src, find.at) {
                find.found = body;
                break;
            }
        }
    }
    find.found
}

/// The call whose callee name starts at `at`.
fn call_at(file: &File, at: u32) -> Option<(Vec<Arg>, Span)> {
    struct Find {
        at: u32,
        found: Option<(Vec<Arg>, Span)>,
    }
    impl Visitor for Find {
        fn visit_expr(&mut self, e: &Expr) {
            if let ExprKind::Call { callee, args, .. } = &e.kind {
                let name = match &callee.kind {
                    ExprKind::Name(id) => Some(id.span.start),
                    ExprKind::Field { name, .. } => Some(name.span.start),
                    _ => None,
                };
                if name == Some(self.at) {
                    self.found = Some((args.clone(), Span::new(callee.span.end, e.span.end)));
                }
            }
            visit::walk_expr(self, e);
        }
    }
    let mut find = Find { at, found: None };
    find.visit_file(file);
    find.found
}

/// Is the name at `at` written after a dot (`io.name`, `value.name`)?
fn qualified(src: &str, at: u32) -> bool {
    src[..at as usize].ends_with('.')
}

/// Makes `target`, declared in `owner`, usable by its bare name in `module`: nothing, or one more name in
/// the import that brought the old one. `None` when that cannot be done.
fn bring(
    program: &Program,
    res: &Resolved,
    module: ModuleId,
    owner: ModuleId,
    target: DefId,
    word: &str,
) -> Option<Vec<Edit>> {
    if module == owner {
        return Some(Vec::new());
    }
    // Already in scope under the same name.
    let src = &program.module(module).src;
    if res
        .uses
        .iter()
        .any(|((m, at), d)| *m == module && *d == target && !qualified(src, *at))
    {
        return Some(Vec::new());
    }
    let new = &res.def(target).name;
    for s in &program.module(module).file.stmts {
        let StmtKind::Item(item) = &s.kind else {
            continue;
        };
        let ItemKind::Import(Import {
            kind: ImportKind::Names { names, glob },
            ..
        }) = &item.kind
        else {
            continue;
        };
        let imports_old = names
            .iter()
            .find(|n| n.alias.unwrap_or(n.name).text(src) == word);
        if let Some(old) = imports_old {
            if *glob || names.iter().any(|n| n.name.text(src) == new) {
                return Some(Vec::new());
            }
            let end = old.alias.unwrap_or(old.name).span.end;
            return Some(vec![Edit {
                module,
                span: Span::new(end, end),
                text: format!(", {new}"),
            }]);
        }
    }
    None
}

/// In an import list, the old name is dropped once nothing else in the file says it. `None` elsewhere.
fn import_list(program: &Program, module: ModuleId, at: Span) -> Option<Option<Fix>> {
    let m = program.module(module);
    for s in &m.file.stmts {
        let StmtKind::Item(item) = &s.kind else {
            continue;
        };
        let ItemKind::Import(Import {
            kind: ImportKind::Names { names, glob },
            ..
        }) = &item.kind
        else {
            continue;
        };
        let Some(i) = names.iter().position(|n| n.name.span.start == at.start) else {
            continue;
        };
        let word = slice(&m.src, names[i].alias.unwrap_or(names[i].name).span);
        let elsewhere = tokenize(&m.src).tokens.iter().any(|t| {
            let outside = t.span.end <= item.span.start || t.span.start >= item.span.end;
            outside
                && match t.kind {
                    TokenKind::Ident => slice(&m.src, t.span) == word,
                    TokenKind::Str => slice(&m.src, t.span).contains(word),
                    _ => false,
                }
        });
        if elsewhere {
            return Some(None);
        }
        let span = if names.len() == 1 && !glob {
            item.span
        } else if let Some(next) = names.get(i + 1) {
            Span::new(at.start, next.name.span.start)
        } else if i > 0 {
            let before = names[i - 1].alias.unwrap_or(names[i - 1].name).span.end;
            Span::new(
                before,
                names[i].alias.unwrap_or(names[i].name).span.end,
            )
        } else {
            return Some(None);
        };
        return Some(Some(Fix {
            title: format!("Remove `{word}` from the import"),
            edits: vec![Edit {
                module,
                span,
                text: String::new(),
            }],
        }));
    }
    None
}

/// The repair of the use of `def` at `at`, if one is safe.
pub(super) fn fix(
    program: &Program,
    res: &Resolved,
    module: ModuleId,
    at: Span,
    def: DefId,
) -> Option<Fix> {
    if let Some(found) = import_list(program, module, at) {
        return found;
    }
    let old = res.def(def);
    let owner = old.file?;
    let m = program.module(module);
    let word = slice(&m.src, at);
    let owner_module = program.module(owner);
    let body = body_at(&owner_module.file, &owner_module.src, old.span)?;
    // What the forwarding declaration names, which must be visible from the use.
    let target_of = |id: &Ident| -> Option<DefId> {
        let t = res
            .uses
            .get(&(owner, id.span.start))
            .copied()
            .or_else(|| {
                res.defs
                    .iter()
                    .position(|d| {
                        d.parent == old.parent
                            && d.file == Some(owner)
                            && d.name == id.text(&owner_module.src)
                    })
                    .map(|i| DefId(i as u32))
            })?;
        let d = res.def(t);
        let public = matches!(d.vis, Vis::Pub | Vis::Export)
            || d.file == Some(module)
            || (d.vis == Vis::PubPkg && owner_module.package == m.package);
        (d.file == Some(owner) && public && t != def).then_some(t)
    };
    let mut edits;
    let title;
    match body {
        Body::Alias(name) => {
            let target = target_of(&name)?;
            let new = res.def(target).name.clone();
            edits = if qualified(&m.src, at.start) {
                Vec::new()
            } else {
                bring(program, res, module, owner, target, word)?
            };
            edits.push(Edit {
                module,
                span: at,
                text: new.clone(),
            });
            title = format!("Use `{new}`");
        }
        Body::Call {
            params,
            args,
            target,
            method,
            chain,
        } => {
            let new = target.text(&owner_module.src).to_string();
            if method {
                // The receiver stays; only the name and the constants change.
                old.parent?;
                target_of(&target)
                    .or_else(|| res.member(old.parent?, &new).filter(|t| *t != def))?;
                edits = Vec::new();
            } else {
                let t = target_of(&target)?;
                edits = if qualified(&m.src, at.start) {
                    Vec::new()
                } else {
                    bring(program, res, module, owner, t, word)?
                };
            }
            let (written, parens) = call_at(&m.file, at.start)?;
            // Named arguments and spreads would have to be moved about.
            if written.iter().any(|a| a.label.is_some() || a.spread) {
                return None;
            }
            // An untyped number could take another type in the new signature.
            let generic = body_is_generic(&owner_module.file, target.span.start);
            if generic
                && written
                    .iter()
                    .any(|a| matches!(a.value.kind, ExprKind::Int | ExprKind::Float))
            {
                return None;
            }
            let mut given = written.iter();
            let mut wanted = params.iter().filter(|p| !p.is_self);
            let mut out = Vec::new();
            for a in args {
                if literal(&a.value) {
                    out.push(slice(&owner_module.src, a.value.span).to_string());
                    continue;
                }
                let p = wanted.next()?;
                match given.next() {
                    Some(g) => {
                        let mark = match g.mode {
                            Some(mode) => mark_text(&m.src, g, mode),
                            None => None,
                        };
                        out.push(mark.unwrap_or_else(|| slice(&m.src, g.value.span).to_string()));
                    }
                    // Left to its default: write it out if it is a literal.
                    None => {
                        let d = p.default.as_ref().filter(|d| literal(d))?;
                        out.push(slice(&owner_module.src, d.span).to_string());
                    }
                }
            }
            if given.next().is_some() {
                return None;
            }
            // `!` after the name (a receiver that changes) stays between it and the parentheses.
            let head = slice(&m.src, Span::new(at.end, parens.end));
            let open = head.find('(')?;
            let text = format!("{new}{}({}){chain}", &head[..open], out.join(", "));
            edits.push(Edit {
                module,
                span: Span::new(at.start, parens.end),
                text: text.clone(),
            });
            title = format!("Write `{text}`");
        }
    }
    Some(Fix { title, edits })
}

/// An argument with its access mark, as it was written.
fn mark_text(src: &str, a: &Arg, _mode: Mode) -> Option<String> {
    let after = &src[a.value.span.end as usize..];
    let bangs = after.len() - after.trim_start_matches('!').len();
    if bangs > 0 {
        let end = a.value.span.end + bangs as u32;
        return Some(slice(src, Span::new(a.value.span.start, end)).to_string());
    }
    let before = src[..a.value.span.start as usize].trim_end();
    ["inout", "sink"]
        .iter()
        .find(|w| before.ends_with(**w))
        .map(|w| format!("{w} {}", slice(src, a.value.span)))
}

/// Does the function named at `at` take type parameters?
fn body_is_generic(file: &File, at: u32) -> bool {
    struct Find {
        at: u32,
        generic: bool,
    }
    impl Visitor for Find {
        fn visit_fn(&mut self, f: &FnDecl) {
            if f.name.span.start == self.at && !f.generics.params.is_empty() {
                self.generic = true;
            }
            visit::walk_fn(self, f);
        }
    }
    let mut find = Find { at, generic: false };
    find.visit_file(file);
    find.generic
}
