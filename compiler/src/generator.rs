//! Generators: a function whose body says `yield` and returns `iter<T>`.
//!
//! - `for x of g(...)` runs the body of `g` in place: each `yield v` runs the loop body with `x = v`.
//!   Nothing is allocated and there is no second stack. `break`, `continue`, `return` and `?` in the
//!   loop body end the generator's scopes like any other exit, so its drops and `defer`s run.
//! - Anywhere else the generator runs to its end and its values are collected, like every `iter`.

use crate::ast::{Expr, ExprKind, FnBody};
use crate::visit::{walk_expr, Visitor};

/// Does the body say `yield`? A closure's body is its own function and does not count.
pub fn yields(body: &FnBody) -> bool {
    struct Find(bool);
    impl Visitor for Find {
        fn visit_expr(&mut self, e: &Expr) {
            match &e.kind {
                ExprKind::Yield(_) => self.0 = true,
                ExprKind::Closure(_) => {}
                _ => walk_expr(self, e),
            }
        }
    }
    let mut find = Find(false);
    match body {
        FnBody::Block(b) => find.visit_block(b),
        FnBody::Expr(e) => find.visit_expr(e),
        FnBody::None => {}
    }
    find.0
}
