//! The endings of an iterator chain (`sum`, `count`, `each`, `fold`, `any`, `all`, `toList`) run as one
//! loop over the source, with no temporary list.
//!
//! The loop is the one a `for` over the same chain makes (`for_each`), so elements go through the
//! `map` and `filter` steps one at a time. Anything not recognised here calls the library, which
//! works on a list.

use super::call::ArgSource;
use super::expr::{strip_parens, Incl, LoopBody};
use super::generator::{Link, TurnBody};
use super::seq::{Adapter, AdapterFn};
use super::*;

/// The element of the current turn of a loop, as the loop left it.
#[derive(Clone, Copy)]
pub(crate) enum LoopItem {
    /// A counter of a range.
    Val(Value),
    /// Where the element is, and its type.
    At(Value, Ty),
}

/// The pattern of a loop whose element nothing binds.
static WILD: Pattern = Pattern {
    kind: PatternKind::Wildcard,
    span: Span::new(0, 0),
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum End {
    Count,
    Sum,
    Each,
    Fold,
    Any,
    All,
    ToList,
}

impl<'a> Lowerer<'a> {
    /// `chain.sum()` and the other endings, as a loop. `None` leaves the call to the library.
    pub(crate) fn fused_consumer(
        &mut self,
        e: &'a Expr,
        def: DefId,
        recv: Option<&'a Expr>,
        args: &'a [Arg],
        dst: Option<Value>,
    ) -> Option<Res> {
        let recv = recv?;
        let end = match self.res.def(def).name.as_str() {
            "count" => End::Count,
            "sum" => End::Sum,
            "each" => End::Each,
            "fold" => End::Fold,
            "any" => End::Any,
            "all" => End::All,
            "toList" => End::ToList,
            _ => return None,
        };
        let in_core = self.fns.get(&def).is_some_and(|f| {
            self.program
                .package(self.program.module(f.file).package)
                .name
                == "core"
        });
        if !in_core {
            return None;
        }
        // A generator is walked in place (`generator.rs`), so an ending can stop it early.
        let (source, links) = self.peel_links(recv);
        let generator = self.generator_source(source);
        let walked = generator.is_some();
        let rt = self.ty_of(recv)?;
        let TyKind::Iter(elem) = self.kind(rt) else {
            return None;
        };
        let result = self.ty_of(e)?;
        if self.needs_drop(elem) && (!walked || matches!(end, End::Sum | End::ToList))
            || self.layout(elem).size == 0
            || self.needs_drop(result) && end != End::ToList
        {
            return None;
        }
        if end == End::Fold && !matches!(self.repr(result), Repr::Scalar(_)) {
            return None;
        }
        if args
            .iter()
            .any(|a| a.mode.is_some() || a.label.is_some() || a.spread)
        {
            return None;
        }
        let (init, f) = match (end, args) {
            (End::Count | End::Sum | End::ToList, []) => (None, None),
            (End::Each | End::Any | End::All, [f]) => (None, Some(&f.value)),
            (End::Fold, [i, f]) => (Some(&i.value), Some(&f.value)),
            _ => return None,
        };
        if f.is_some_and(|f| {
            !matches!(
                strip_parens(f).kind,
                ExprKind::Closure(_) | ExprKind::Name(_)
            )
        }) {
            return None;
        }
        let (source, adapters) = if walked {
            (source, Vec::new())
        } else {
            self.peel_adapters(recv)
        };
        let fns: Vec<&'a Expr> = adapters
            .iter()
            .map(|a| match a {
                Adapter::Map(f) | Adapter::Filter(f) => *f,
            })
            .chain(f)
            .collect();
        // The consumer's own arguments are made before the source, which must not be able to change them.
        let quiet = match &strip_parens(source).kind {
            ExprKind::Call { args, .. } if walked => {
                args.iter().all(|a| quiet_source(&a.value))
                    && links.iter().all(|l| match l {
                        Link::Take(n) => quiet_source(n),
                        Link::Adapter(_) => true,
                    })
            }
            _ => quiet_source(source),
        };
        if f.is_some() && !quiet {
            return None;
        }
        if let Some(i) = init {
            let plain = match &strip_parens(i).kind {
                ExprKind::Int | ExprKind::Float | ExprKind::Char | ExprKind::Bool(_) => true,
                ExprKind::Name(id) => !self.captured_by_ref(&fns, self.src_text(id.span)),
                _ => false,
            };
            if !plain {
                return None;
            }
        }
        let range = self.range_of_iter(source);
        let in_place = self.list_in_place(source, &fns);
        // A receiver that is a list already has nothing to fuse.
        if !walked
            && adapters.is_empty()
            && range.is_none()
            && in_place.is_none()
            && self.fused_source(source).is_none()
        {
            return None;
        }

        // Where the answer builds up.
        let acc = match end {
            End::ToList => match dst {
                Some(d) => d,
                None => self.slot_for(result),
            },
            End::Each => self.i64c(0),
            _ => self.slot_for(result),
        };
        match end {
            End::Count => {
                let z = self.i64c(0);
                self.store_at(acc, 0, z);
            }
            End::Sum => {
                let ty = self.scalar_of(result)?;
                let z = if ty.is_float() {
                    self.konst(ty, Const::Float(0.0), e.span)
                } else {
                    self.konst(ty, Const::Int(0), e.span)
                };
                self.store_scalar_ty(acc, z);
            }
            End::Any | End::All => {
                let v = self.konst(IrTy::Bool, Const::Bool(end == End::All), e.span);
                self.store_scalar_ty(acc, v);
            }
            End::Fold => {
                if let Res::Never = self.into(init?, acc, result) {
                    return Some(Res::Never);
                }
            }
            End::ToList => {
                let z = self.i64c(0);
                let null = self
                    .emit(
                        Op::Cast(CastKind::IntToPtr, z, IrTy::Ptr),
                        Some(IrTy::Ptr),
                        e.span,
                    )
                    .unwrap_or(acc);
                self.store_at(acc, 0, null);
                self.store_at(acc, 8, z);
                self.store_at(acc, 16, z);
            }
            End::Each => {}
        }

        self.push_scope();
        let own = match f {
            Some(f) => self.eval_adapters(&[Adapter::Filter(f)], e.span).pop(),
            None => None,
        };
        let span = e.span;
        let r = if let Some(call) = generator {
            let body = TurnBody::End { end, acc, own };
            self.inline_generator(None, call, links, body)
        } else if let Some((start, stop, inclusive)) = range {
            let ety = self.ty_of(start)?;
            let ty = self.scalar_of(ety)?;
            let signed = self.is_signed(ety);
            match (self.scalar(start), self.scalar(stop)) {
                (Some(a), Some(b)) => {
                    let steps = self.eval_adapters(&adapters, span);
                    let mut body = |l: &mut Lowerer<'a>| -> Res {
                        let Some(LoopItem::Val(v)) = l.f.item else {
                            return Res::Never;
                        };
                        let slot = l.slot_for(ety);
                        l.store_scalar_ty(slot, v);
                        let Some(next) = l.f.loops.last().map(|c| c.cont) else {
                            return Res::Never;
                        };
                        match l.apply_adapters(&steps, slot, ety, next, span) {
                            Some((p, t)) => l.consume_item(end, acc, own.as_ref(), p, t, span),
                            None => Res::Never,
                        }
                    };
                    self.for_range_vals(
                        None,
                        None,
                        ty,
                        signed,
                        a,
                        b,
                        Incl::Static(inclusive),
                        None,
                        &mut LoopBody::Code(&mut body),
                        span,
                    )
                }
                _ => Res::Never,
            }
        } else {
            let mut body = |l: &mut Lowerer<'a>| -> Res {
                let Some(LoopItem::At(p, t)) = l.f.item else {
                    return Res::Never;
                };
                l.consume_item(end, acc, own.as_ref(), p, t, span)
            };
            self.f.in_place_source = in_place.map(|b| (b.span.start, b.span.end));
            self.for_each(
                None,
                std::slice::from_ref(&WILD),
                recv,
                &mut LoopBody::Code(&mut body),
                false,
            )
        };
        if matches!(r, Res::Never) {
            self.f.scopes.pop();
            return Some(Res::Never);
        }
        self.pop_scope();

        Some(match end {
            End::Each => Res::Unit,
            End::ToList => {
                if dst.is_none() {
                    self.own(acc, result, false);
                }
                Res::Val(acc)
            }
            _ => {
                let ty = self.scalar_of(result)?;
                let v = self.load_at(acc, 0, ty);
                Res::Val(v)
            }
        })
    }

    /// One element reaches the end of the chain.
    pub(crate) fn consume_item(
        &mut self,
        end: End,
        acc: Value,
        own: Option<&AdapterFn>,
        p: Value,
        t: Ty,
        span: Span,
    ) -> Res {
        match end {
            End::Count => {
                let n = self.load_at(acc, 0, IrTy::I64);
                let one = self.i64c(1);
                if let Some(n) = self.emit(Op::Bin(BinOp::Add, n, one), Some(IrTy::I64), span) {
                    self.store_at(acc, 0, n);
                }
            }
            End::Sum => {
                let Some(ty) = self.scalar_of(t) else {
                    return self.unsupported(span, "the sum of this type");
                };
                let total = self.load_at(acc, 0, ty);
                let x = self.load_at(p, 0, ty);
                // The addition is written in the library, so it traps as the eager `sum` does.
                let add = if ty.is_float() {
                    "rtSumFloat"
                } else {
                    "rtSumInt"
                };
                let Some(total) = self.call_core(add, vec![total, x]) else {
                    return Res::Never;
                };
                self.store_scalar_ty(acc, total);
            }
            End::Each => {
                let Some(f) = own else {
                    return Res::Never;
                };
                if let Res::Never =
                    self.call_fn_at(span, f.ft, f.fv, vec![ArgSource::Addr(p)], None)
                {
                    return Res::Never;
                }
            }
            End::Fold => {
                let Some(f) = own else {
                    return Res::Never;
                };
                let srcs = vec![ArgSource::Addr(acc), ArgSource::Addr(p)];
                let Res::Val(v) = self.call_fn_at(span, f.ft, f.fv, srcs, None) else {
                    return Res::Never;
                };
                self.store_scalar_ty(acc, v);
            }
            End::Any | End::All => {
                let Some(f) = own else {
                    return Res::Never;
                };
                let Res::Val(v) = self.call_fn_at(span, f.ft, f.fv, vec![ArgSource::Addr(p)], None)
                else {
                    return Res::Never;
                };
                let Some((exit, depth)) = self.f.loops.last().map(|c| (c.exit, c.break_depth))
                else {
                    return Res::Never;
                };
                let found = self.new_block(&[]);
                let next = self.new_block(&[]);
                if end == End::Any {
                    self.branch(v, found, next);
                } else {
                    self.branch(v, next, found);
                }
                self.start(found);
                let answer = self.konst(IrTy::Bool, Const::Bool(end == End::Any), span);
                self.store_scalar_ty(acc, answer);
                // Out of a generator: its drops and `defer`s run.
                if let Some(depth) = depth {
                    self.exit_scopes(depth);
                }
                self.jump(exit, vec![]);
                self.start(next);
            }
            End::ToList => {
                let size = self.layout(t).size as i64;
                let len = self.load_at(acc, 8, IrTy::I64);
                let one = self.i64c(1);
                let need = self
                    .emit(Op::Bin(BinOp::Add, len, one), Some(IrTy::I64), span)
                    .unwrap_or(len);
                let sz = self.i64c(size);
                self.call_core("rtGrow", vec![acc, sz, need]);
                let data = self.load_at(acc, 0, IrTy::Ptr);
                let off = self
                    .emit(Op::Bin(BinOp::Mul, len, sz), Some(IrTy::I64), span)
                    .unwrap_or(len);
                let at = self
                    .emit(Op::PtrAdd(data, off), Some(IrTy::Ptr), span)
                    .unwrap_or(data);
                self.copy_mem(at, p, t);
                self.store_at(acc, 8, need);
            }
        }
        Res::Unit
    }

    /// `(a..b).iter()` over plain integers, with no `step`: the ends and whether `b` belongs.
    fn range_of_iter(&mut self, e: &'a Expr) -> Option<(&'a Expr, &'a Expr, bool)> {
        let base = iter_base(e, &self.program.module(self.f.file).src)?;
        let ExprKind::Range {
            start: Some(start),
            end: Some(end),
            inclusive,
            step: None,
        } = &strip_parens(base).kind
        else {
            return None;
        };
        let t = self.ty_of(start)?;
        matches!(self.kind(t), TyKind::Int(k) if k.words() == 0)
            .then_some((&**start, &**end, *inclusive))
    }

    /// `xs.iter()` where `xs` is a local list that no step of the chain can change: the loop may read
    /// `xs` itself instead of a copy.
    fn list_in_place(&mut self, e: &'a Expr, fns: &[&'a Expr]) -> Option<&'a Expr> {
        let base = iter_base(e, &self.program.module(self.f.file).src)?;
        let ExprKind::Name(id) = &base.kind else {
            return None;
        };
        let def = self.res.use_at(self.f.file, id.span.start)?;
        if !self.f.locals.contains_key(&def) {
            return None;
        }
        let bt = self.ty_of(base)?;
        if !matches!(self.kind(bt), TyKind::List(_)) {
            return None;
        }
        // A function held in a local may have captured the list by reference.
        let opaque = fns.iter().any(|f| match &strip_parens(f).kind {
            ExprKind::Name(n) => self
                .res
                .use_at(self.f.file, n.span.start)
                .is_none_or(|d| self.f.locals.contains_key(&d)),
            _ => false,
        });
        (!opaque && !self.captured_by_ref(fns, self.src_text(id.span))).then_some(base)
    }

    /// Does any of these closures capture `name` by `inout` or `sink`?
    fn captured_by_ref(&self, fns: &[&'a Expr], name: &str) -> bool {
        fns.iter().any(|f| match &strip_parens(f).kind {
            ExprKind::Closure(c) => c
                .captures
                .iter()
                .any(|cap| cap.mode.is_some() && self.src_text(cap.name.span) == name),
            _ => false,
        })
    }
}

/// `x` of `x.iter()`.
fn iter_base<'e>(e: &'e Expr, src: &str) -> Option<&'e Expr> {
    let ExprKind::Call { callee, args, .. } = &strip_parens(e).kind else {
        return None;
    };
    let ExprKind::Field {
        base,
        name,
        optional: false,
    } = &strip_parens(callee).kind
    else {
        return None;
    };
    (args.is_empty() && &src[name.span.start as usize..name.span.end as usize] == "iter")
        .then_some(&**base)
}

/// A source that cannot change a variable: a name, a literal, a range or a method of one with plain
/// arguments.
fn quiet_source(e: &Expr) -> bool {
    match &strip_parens(e).kind {
        ExprKind::Int | ExprKind::Char | ExprKind::Str(_) | ExprKind::Name(_) => true,
        ExprKind::Range { start, end, .. } => {
            start.as_deref().is_none_or(quiet_source) && end.as_deref().is_none_or(quiet_source)
        }
        ExprKind::Call {
            callee,
            args,
            mark: CallMark::None,
        } => {
            matches!(&strip_parens(callee).kind, ExprKind::Field { base, .. } if quiet_source(base))
                && args
                    .iter()
                    .all(|a| a.mode.is_none() && quiet_source(&a.value))
        }
        _ => false,
    }
}
