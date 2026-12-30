//! Windows that outlive the function that gives them.
//!
//! A window points at data someone else owns, so a function may only return one onto static data: an
//! embed, a module constant holding one, a slice of one, or what another function declared to return a
//! window gives. The rule needs no lifetimes: every such function keeps it, so calls can rely on it.

use super::*;
use crate::embedfile::Kind;

impl<'p> Checker<'p> {
    /// Checks a value leaving a function whose result holds a window.
    pub(crate) fn check_static_result(&mut self, e: &'p Expr, ret: Ty) {
        if !is_window(&self.tt, ret) {
            return;
        }
        if let Some(bad) = self.not_static(self.file, e) {
            self.err(
                Code::ViewNotStorable,
                bad,
                "a returned window must be onto static data (an embedded file, or a constant holding one): this one points into something that may be gone when the function ends; return a list (`copy w`)",
            );
        }
    }

    /// Every module constant holding a window onto static data.
    pub(crate) fn static_consts(&self) -> std::collections::HashSet<DefId> {
        self.nodes
            .iter()
            .filter(|(_, n)| match n {
                Node::Global { file, decl, .. } => decl
                    .init
                    .as_ref()
                    .is_some_and(|i| self.static_init(*file, i, 0)),
                _ => false,
            })
            .map(|(def, _)| *def)
            .collect()
    }

    /// The place in `e` that is not static, if there is one.
    fn not_static(&self, file: ModuleId, e: &Expr) -> Option<Span> {
        let block = |b: &Block| b.tail.as_ref().and_then(|t| self.not_static(file, t));
        match &e.kind {
            ExprKind::Paren(x) | ExprKind::Meta(x) => self.not_static(file, x),
            ExprKind::Return(_) => None,
            ExprKind::Ternary { then, else_, .. } => self
                .not_static(file, then)
                .or_else(|| self.not_static(file, else_)),
            ExprKind::Block(b) | ExprKind::Unsafe(b) => block(b),
            ExprKind::If(i) | ExprKind::Unless(i) | ExprKind::MetaIf(i) => {
                block(&i.then).or_else(|| i.else_.as_ref().and_then(|x| self.not_static(file, x)))
            }
            ExprKind::Switch(s) => s.arms.iter().find_map(|a| block(&a.body)),
            ExprKind::Index { base, index } if matches!(index.kind, ExprKind::Range { .. }) => {
                self.not_static(file, base)
            }
            ExprKind::Name(id) => (!self.static_const(file, id)).then_some(e.span),
            ExprKind::Field { base, name, .. } => {
                if self.res.use_at(file, name.span.start).is_some() {
                    (!self.static_const(file, name)).then_some(e.span)
                } else {
                    let _ = base;
                    Some(e.span)
                }
            }
            // Only a function whose declared result is a window was held to this rule: a generic one
            // that hands back what it was given was not.
            ExprKind::Call { .. } => {
                let kept = self
                    .calls
                    .iter()
                    .rev()
                    .find(|(f, s, ..)| *f == file && s.start == e.span.start && s.end == e.span.end)
                    .and_then(|(_, _, def, _)| self.fn_sigs.get(def))
                    .is_some_and(|sig| is_window(&self.tt, sig.ret));
                (!kept).then_some(e.span)
            }
            _ => Some(e.span),
        }
    }

    /// Is this name a module constant whose window is onto static data?
    fn static_const(&self, file: ModuleId, id: &Ident) -> bool {
        self.static_name(file, id, 0)
    }

    /// `seen` bounds the walk: constants may name each other in a circle.
    fn static_name(&self, file: ModuleId, id: &Ident, seen: u32) -> bool {
        if seen > 32 {
            return false;
        }
        let Some(def) = self.res.use_at(file, id.span.start) else {
            return false;
        };
        match self.nodes.get(&def) {
            Some(Node::Global { file, decl, .. }) => decl
                .init
                .as_ref()
                .is_some_and(|i| self.static_init(*file, i, seen + 1)),
            _ => false,
        }
    }

    fn static_init(&self, file: ModuleId, e: &Expr, seen: u32) -> bool {
        match &e.kind {
            ExprKind::Paren(x) | ExprKind::Meta(x) => self.static_init(file, x, seen),
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Name(id) => matches!(
                    Kind::of(id.text(&self.program.module(file).src)),
                    Some(Kind::Bytes)
                ),
                _ => false,
            },
            ExprKind::Index { base, index } if matches!(index.kind, ExprKind::Range { .. }) => {
                self.static_init(file, base, seen)
            }
            ExprKind::Name(id) => self.static_name(file, id, seen),
            _ => false,
        }
    }
}

/// Is this a window?
pub(crate) fn is_window(tt: &TypeTable, t: Ty) -> bool {
    matches!(tt.kind(tt.shallow(t)), TyKind::Slice(_))
}
