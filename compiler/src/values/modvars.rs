//! What a call can change among the module variables.
//!
//! A module `var` is in reach of every function, so a callee can replace or clear one that its caller
//! has lent it, is looping over or holds a view of. That would free memory still in use. This module
//! works out which variables each function can write, following the calls it makes, so that the
//! checker can refuse the borrow.
//!
//! A call through a function value may be any function or closure that was ever used as a value, and
//! a call through an `obj` or an interface any method of that name.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::package::{ModuleId, Program};
use crate::resolve::{DefId, DefKind, Resolved};
use crate::typecheck::Typed;
use crate::types::TyKind;
use crate::visit::{self, Visitor};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Node {
    Fn(DefId),
    Closure(ModuleId, u32),
    /// Whatever a call through a value may run.
    Indirect,
}

/// The module variable that `e` is, or is a part of.
pub(super) fn root(res: &Resolved, file: ModuleId, e: &Expr) -> Option<DefId> {
    let var = |at: u32| {
        let d = res.use_at(file, at)?;
        (res.def(d).kind == DefKind::Var && res.def(d).module.is_some()).then_some(d)
    };
    match &e.kind {
        ExprKind::Name(id) => var(id.span.start),
        ExprKind::Field { base, name, .. } => {
            var(name.span.start).or_else(|| root(res, file, base))
        }
        ExprKind::Index { base, .. } | ExprKind::TupleIndex { base, .. } => root(res, file, base),
        ExprKind::Paren(inner) => root(res, file, inner),
        _ => None,
    }
}

#[derive(Default)]
pub(super) struct Effects {
    writes: HashMap<Node, HashSet<DefId>>,
    /// Functions by name, for calls that are dispatched at run time.
    methods: HashMap<String, Vec<DefId>>,
}

impl Effects {
    pub(super) fn new(program: &Program, res: &Resolved, typed: &Typed) -> Effects {
        let own = |m: ModuleId| {
            let name = &program.package(program.module(m).package).name;
            name != "core" && name != "std"
        };
        let any = res
            .defs
            .iter()
            .any(|d| d.kind == DefKind::Var && d.module.is_some() && d.file.is_some_and(own));
        if !any {
            return Effects::default();
        }
        let mut effects = Effects::default();
        for (i, d) in res.defs.iter().enumerate() {
            if d.kind == DefKind::Fn && d.file.is_some_and(own) {
                effects
                    .methods
                    .entry(d.name.clone())
                    .or_default()
                    .push(DefId(i as u32));
            }
        }
        let mut b = Builder {
            res,
            typed,
            effects,
            file: ModuleId(0),
            at: Vec::new(),
            edges: HashMap::new(),
        };
        for m in program.modules.iter().filter(|m| own(m.id)) {
            b.file = m.id;
            b.visit_file(&m.file);
        }
        // What a node can write includes what everything it calls can write.
        loop {
            let mut grew = false;
            for (from, to) in &b.edges {
                for t in to {
                    let more: Vec<DefId> = b
                        .effects
                        .writes
                        .get(t)
                        .into_iter()
                        .flatten()
                        .copied()
                        .collect();
                    if !more.is_empty() {
                        let into = b.effects.writes.entry(*from).or_default();
                        for v in more {
                            grew |= into.insert(v);
                        }
                    }
                }
            }
            if !grew {
                break;
            }
        }
        b.effects
    }

    /// The module variables that the call `e` can change on the callee's side.
    pub(super) fn call(
        &self,
        res: &Resolved,
        typed: &Typed,
        file: ModuleId,
        e: &Expr,
    ) -> Vec<DefId> {
        if self.writes.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<DefId> = self
            .targets(res, typed, file, e)
            .iter()
            .flat_map(|n| self.writes.get(n).into_iter().flatten().copied())
            .collect();
        found.sort_by_key(|d| d.0);
        found.dedup();
        found
    }

    /// Everything that running `e` may enter: the function it names and the functions handed to it.
    fn targets(&self, res: &Resolved, typed: &Typed, file: ModuleId, e: &Expr) -> Vec<Node> {
        let mut out = Vec::new();
        let is_fn_value = |a: &Expr| {
            typed
                .tys
                .get(&(file, a.span.start, a.span.end))
                .is_some_and(|t| matches!(typed.types.kind_of(*t), TyKind::Fn(..)))
        };
        let target = typed.calls.get(&(file, e.span.start, e.span.end));
        if let Some(t) = target {
            let def = res.def(t.def);
            let dynamic = def
                .parent
                .is_some_and(|p| matches!(res.def(p).kind, DefKind::Obj | DefKind::Interface));
            if dynamic {
                let same = self.methods.get(&def.name).into_iter().flatten();
                out.extend(same.map(|d| Node::Fn(*d)));
            } else {
                out.push(Node::Fn(t.def));
            }
        }
        let ExprKind::Call { callee, args, .. } = &e.kind else {
            return out;
        };
        if target.is_none() && is_fn_value(callee) {
            match named_fn(res, file, callee) {
                Some(d) => out.push(Node::Fn(d)),
                None => out.push(Node::Indirect),
            }
        }
        for a in args {
            match &a.value.kind {
                ExprKind::Closure(_) => out.push(Node::Closure(file, a.value.span.start)),
                _ => match named_fn(res, file, &a.value) {
                    Some(d) => out.push(Node::Fn(d)),
                    None if is_fn_value(&a.value) => out.push(Node::Indirect),
                    None => {}
                },
            }
        }
        out
    }
}

/// The function `e` names, if it is a name or a path of one.
fn named_fn(res: &Resolved, file: ModuleId, e: &Expr) -> Option<DefId> {
    let at = match &e.kind {
        ExprKind::Name(id) => id.span.start,
        ExprKind::Field { name, .. } => name.span.start,
        _ => return None,
    };
    res.use_at(file, at)
        .filter(|d| res.def(*d).kind == DefKind::Fn)
}

struct Builder<'a> {
    res: &'a Resolved,
    typed: &'a Typed,
    effects: Effects,
    file: ModuleId,
    /// The functions and closures being walked, innermost last.
    at: Vec<Node>,
    edges: HashMap<Node, HashSet<Node>>,
}

impl Builder<'_> {
    fn writes(&mut self, e: &Expr) {
        if let (Some(&at), Some(v)) = (self.at.last(), root(self.res, self.file, e)) {
            self.effects.writes.entry(at).or_default().insert(v);
        }
    }

    fn edge(&mut self, from: Node, to: Node) {
        self.edges.entry(from).or_default().insert(to);
    }

    /// A function used as a value: a later call through a value may be this one.
    fn taken(&mut self, e: &Expr) {
        if let Some(d) = named_fn(self.res, self.file, e) {
            self.edge(Node::Indirect, Node::Fn(d));
        }
    }
}

impl Visitor for Builder<'_> {
    fn visit_fn(&mut self, f: &FnDecl) {
        let def = self.res.decls.get(&(self.file, f.name.span.start)).copied();
        let outer = std::mem::take(&mut self.at);
        self.at.extend(def.map(Node::Fn));
        visit::walk_fn(self, f);
        self.at = outer;
    }

    fn visit_expr(&mut self, e: &Expr) {
        if let Some(&at) = self.at.last() {
            for t in self.effects.targets(self.res, self.typed, self.file, e) {
                self.edge(at, t);
            }
        }
        match &e.kind {
            ExprKind::Closure(c) => {
                let node = Node::Closure(self.file, e.span.start);
                if let Some(&outer) = self.at.last() {
                    self.edge(outer, node);
                }
                self.edge(Node::Indirect, node);
                self.at.push(node);
                for cap in &c.captures {
                    if matches!(cap.mode, Some(Mode::Inout | Mode::Sink)) {
                        self.writes(&Expr {
                            span: cap.name.span,
                            kind: ExprKind::Name(cap.name),
                        });
                    }
                }
                visit::walk_expr(self, e);
                self.at.pop();
                return;
            }
            ExprKind::Name(_) => self.taken(e),
            ExprKind::Assign { lhs, .. } => self.writes(lhs),
            ExprKind::Call { callee, args, mark } => {
                if *mark != CallMark::None {
                    if let ExprKind::Field { base, .. } = &callee.kind {
                        self.writes(base);
                    }
                }
                for a in args {
                    if matches!(a.mode, Some(Mode::Inout | Mode::Sink)) {
                        self.writes(&a.value);
                    }
                }
                // The callee itself is called, not kept.
                match &callee.kind {
                    ExprKind::Name(_) => {}
                    ExprKind::Field { base, .. } => self.visit_expr(base),
                    _ => self.visit_expr(callee),
                }
                for a in args {
                    self.visit_expr(&a.value);
                }
                return;
            }
            _ => {}
        }
        visit::walk_expr(self, e);
    }
}
