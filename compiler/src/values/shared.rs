//! The rules for module variables.
//!
//! A module `var` is seen by every thread, and nothing stops two threads changing it: a number loses
//! updates, and a `string`, list or map can free memory still in use. So a plain module `var` is for a
//! program with one thread:
//!
//! - a program that calls `workers` has none: what its tasks share is a `const` holding `atomic`, `lock`
//!   or `rwlock`;
//! - a dependency has none, since it cannot know whether its caller has threads;
//! - a dependency does not call `workers`, so it cannot give its caller threads.
//!
//! The program is its own packages: the project and the other members of its repository. The library's
//! own modules are not held to this: the scheduler guards its variables itself.

use std::collections::HashSet;

use crate::ast::{CallMark, Expr, ExprKind, Mode};
use crate::package::{Diagnostic, ModuleId, PackageId, Program};
use crate::resolve::{DefId, DefKind, Resolved};
use crate::span::Span;
use crate::typecheck::Typed;
use crate::visit::{self, Visitor};

pub(super) fn check(program: &Program, res: &Resolved, typed: &Typed) -> Vec<Diagnostic> {
    let own = |m: ModuleId| {
        let name = &program.package(program.module(m).package).name;
        name != "core" && name != "std"
    };
    let mut found = Writes {
        res,
        typed,
        file: ModuleId(0),
        program,
        starts: Vec::new(),
        moved: Vec::new(),
    };
    for m in program.modules.iter().filter(|m| own(m.id)) {
        found.file = m.id;
        for s in &m.file.stmts {
            found.visit_stmt(s);
        }
    }
    let mut diags = found.moved;
    diags.extend(variables(program, res, &found.starts, own));
    diags
}

/// The declarations and `workers` calls the rules refuse.
fn variables(
    program: &Program,
    res: &Resolved,
    starts: &[(ModuleId, Span)],
    own: impl Fn(ModuleId) -> bool,
) -> Vec<Diagnostic> {
    let package = |m: ModuleId| program.module(m).package;
    let dependency = |m: ModuleId| program.package(package(m)).dependency;
    let mut diags = Vec::new();
    for &(m, span) in starts.iter().filter(|(m, _)| dependency(*m)) {
        diags.push(Diagnostic {
            module: m,
            span,
            message: "only the program itself may call `workers`: a dependency cannot give its caller threads".into(),
            warning: false,
        });
    }
    // The packages that run in the same program as a call of `workers`: the caller, what it imports,
    // and what imports it. Projects checked together and unrelated are left alone.
    let callers: HashSet<PackageId> = starts.iter().map(|&(m, _)| package(m)).collect();
    let imports = |id: PackageId| {
        let p = program.package(id);
        p.imports.values().chain(p.majors.values()).copied()
    };
    let mut threaded = callers.clone();
    let mut next: Vec<PackageId> = callers.iter().copied().collect();
    while let Some(id) = next.pop() {
        next.extend(imports(id).filter(|i| threaded.insert(*i)));
    }
    let mut users = callers;
    loop {
        let before = users.len();
        for p in &program.packages {
            if imports(p.id).any(|i| users.contains(&i)) {
                users.insert(p.id);
            }
        }
        if users.len() == before {
            break;
        }
    }
    threaded.extend(users);
    for def in &res.defs {
        let Some(m) = def.file.filter(|m| def.kind == DefKind::Var && own(*m)) else {
            continue;
        };
        let n = &def.name;
        let message = if dependency(m) {
            format!("`{n}` is a module `var` in a dependency, which every thread of its caller would share: make it a `const` holding `atomic` or `lock`, or let the caller keep it")
        } else if threaded.contains(&package(m)) {
            format!("`{n}` is a module `var` and the program calls `workers`, so every thread would share it: make it a `const` holding `atomic` or `lock`")
        } else {
            continue;
        };
        diags.push(Diagnostic {
            module: m,
            span: def.span,
            message,
            warning: false,
        });
    }
    diags
}

struct Writes<'a> {
    program: &'a Program,
    res: &'a Resolved,
    typed: &'a Typed,
    file: ModuleId,
    /// Where `workers` is named.
    starts: Vec<(ModuleId, Span)>,
    /// Module values given away.
    moved: Vec<Diagnostic>,
}

impl Writes<'_> {
    /// The module variable that `e` is, or is a part of.
    fn root(&self, e: &Expr) -> Option<DefId> {
        match &e.kind {
            ExprKind::Name(id) => self.var(id.span.start),
            ExprKind::Field { base, name, .. } => {
                self.var(name.span.start).or_else(|| self.root(base))
            }
            ExprKind::Index { base, .. } | ExprKind::TupleIndex { base, .. } => self.root(base),
            ExprKind::Paren(inner) => self.root(inner),
            _ => None,
        }
    }

    /// The module-level `var` or `const` named at `at`.
    fn var(&self, at: u32) -> Option<DefId> {
        let d = self.res.use_at(self.file, at)?;
        matches!(self.res.def(d).kind, DefKind::Var | DefKind::Const).then_some(d)
    }

    /// A module value that is stored once lives as long as the program: giving it away (`sink`, `!!`)
    /// would free what the next use reads.
    fn given_away(&mut self, e: &Expr) {
        let Some(d) = self.root(e) else {
            return;
        };
        let def = self.res.def(d);
        let Some(&t) = self.typed.local_tys.get(&d) else {
            return;
        };
        let stored = self.typed.holds_sync(self.res, self.program, t)
            || (def.kind == DefKind::Var && self.typed.may_own(t));
        if stored && def.module.is_some() {
            let n = &def.name;
            self.moved.push(Diagnostic {
                module: self.file,
                span: e.span,
                message: format!(
                    "`{n}` belongs to the whole module and cannot be given away: pass `copy {n}`"
                ),
                warning: false,
            });
        }
    }
}

impl Visitor for Writes<'_> {
    fn visit_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Name(id) => {
                if let Some(d) = self.res.use_at(self.file, id.span.start) {
                    let def = self.res.def(d);
                    if def.kind == DefKind::Fn
                        && def.name == "workers"
                        && def
                            .file
                            .is_some_and(|f| self.program.module(f).name == "tasks")
                    {
                        self.starts.push((self.file, id.span));
                    }
                }
            }
            ExprKind::Call { callee, args, mark } => {
                if *mark == CallMark::Consumes {
                    if let ExprKind::Field { base, .. } = &callee.kind {
                        self.given_away(base);
                    }
                }
                for a in args {
                    if a.mode == Some(Mode::Sink) {
                        self.given_away(&a.value);
                    }
                }
            }
            ExprKind::Closure(c) => {
                for cap in &c.captures {
                    if cap.mode == Some(Mode::Sink) && self.var(cap.name.span.start).is_some() {
                        let at = Expr {
                            span: cap.name.span,
                            kind: ExprKind::Name(cap.name),
                        };
                        self.given_away(&at);
                    }
                }
            }
            _ => {}
        }
        visit::walk_expr(self, e);
    }
}
