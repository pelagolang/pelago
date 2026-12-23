//! Module variables in a program that runs tasks on several threads.
//!
//! A program that calls `workers` has tasks that run at the same time, and every one of them sees the
//! module's variables. Changing a `string`, a list, a map or any value wider than a number while another
//! thread reads or changes it can free memory still in use. Until the language has a full rule for this,
//! such a program may not change a module variable unless it is a number, `bool` or `char`: what the
//! tasks share goes behind `lock`, `rwlock` or `atomic`, which are changed through their methods.
//! The library's own modules are not held to this: the scheduler guards its variables itself.

use crate::ast::{CallMark, Expr, ExprKind, Mode};
use crate::package::{Diagnostic, ModuleId, Program};
use crate::resolve::{DefId, DefKind, Resolved};
use crate::typecheck::Typed;
use crate::types::TyKind;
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
        threaded: false,
        diags: Vec::new(),
        moved: Vec::new(),
    };
    for m in program.modules.iter().filter(|m| own(m.id)) {
        found.file = m.id;
        for s in &m.file.stmts {
            found.visit_stmt(s);
        }
    }
    if !found.threaded {
        found.diags.clear();
    }
    found.diags.extend(found.moved);
    found.diags
}

struct Writes<'a> {
    program: &'a Program,
    res: &'a Resolved,
    typed: &'a Typed,
    file: ModuleId,
    /// The program calls `workers`.
    threaded: bool,
    /// Writes, reported only for a program with threads.
    diags: Vec<Diagnostic>,
    /// Module values given away, reported always.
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

    fn written(&mut self, e: &Expr) {
        let Some(d) = self.root(e) else {
            return;
        };
        let def = self.res.def(d);
        if def.kind != DefKind::Var {
            return;
        }
        let plain = self.typed.local_tys.get(&d).is_some_and(|t| {
            matches!(
                self.typed.types.kind_of(*t),
                TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
            )
        });
        if plain || def.module.is_none() {
            return;
        }
        let n = &def.name;
        self.diags.push(Diagnostic {
            module: self.file,
            span: e.span,
            message: format!(
                "`{n}` is shared by every thread once the program calls `workers`, so it cannot be changed: put it behind `lock`, `rwlock` or `atomic`"
            ),
            warning: false,
        });
    }
}

impl Visitor for Writes<'_> {
    fn visit_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Name(id) => {
                if let Some(d) = self.res.use_at(self.file, id.span.start) {
                    let def = self.res.def(d);
                    self.threaded |= def.kind == DefKind::Fn
                        && def.name == "workers"
                        && def
                            .file
                            .is_some_and(|f| self.program.module(f).name == "tasks");
                }
            }
            ExprKind::Assign { lhs, .. } => self.written(lhs),
            ExprKind::Call { callee, args, mark } => {
                if *mark != CallMark::None {
                    if let ExprKind::Field { base, .. } = &callee.kind {
                        self.written(base);
                        if *mark == CallMark::Consumes {
                            self.given_away(base);
                        }
                    }
                }
                for a in args {
                    if matches!(a.mode, Some(Mode::Inout | Mode::Sink)) {
                        self.written(&a.value);
                    }
                    if a.mode == Some(Mode::Sink) {
                        self.given_away(&a.value);
                    }
                }
            }
            ExprKind::Closure(c) => {
                for cap in &c.captures {
                    if matches!(cap.mode, Some(Mode::Inout | Mode::Sink)) {
                        if let Some(d) = self.var(cap.name.span.start) {
                            let name = cap.name;
                            let at = Expr {
                                span: name.span,
                                kind: ExprKind::Name(name),
                            };
                            debug_assert_eq!(self.root(&at), Some(d));
                            self.written(&at);
                            if cap.mode == Some(Mode::Sink) {
                                self.given_away(&at);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        visit::walk_expr(self, e);
    }
}
