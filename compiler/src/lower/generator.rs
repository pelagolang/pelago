//! Lowering generators (`yield`, see `crate::generator`).
//!
//! A `for` over a generator call lowers the generator's body where the loop stands. At each `yield` the
//! lowering switches to the loop's own context, lowers the loop body, and switches back. The scopes of the
//! generator stay open underneath the body, so a `break` or `return` there drops their values and runs
//! their `defer`s through the ordinary scope exit. Everywhere else (and for a generator that walks
//! itself, or a method picked at run time) the generator is a normal function that collects into a list.
//!
//! The endings of a chain (`sum`, `any`, ...; see `consume.rs`) walk a generator the same way, and `take(n)`
//! leaves it after `n` values, so an endless generator can end in them.

use super::call::ArgSource;
use super::consume::End;
use super::expr::{strip_parens, LoopBody};
use super::seq::{Adapter, AdapterFn};
use super::*;

/// What `yield` does in the body being lowered.
#[derive(Clone)]
pub(crate) enum Sink<'a> {
    /// Append to the list at `dst`, the function's result.
    Collect { dst: Value, elem: Ty },
    /// Run the body of the `for` that walks this generator.
    Loop(Rc<YieldTo<'a>>),
}

pub(crate) struct YieldTo<'a> {
    /// Where in `FnState::parked` this loop keeps the context it is not in.
    slot: usize,
    elem: Ty,
    body: TurnBody<'a>,
    steps: Vec<Step>,
    label: Option<String>,
    /// Where `break` and the generator's own `return` go, and how many scopes are open there.
    exit: BlockId,
    depth: usize,
    /// The turn number of `for i, x of`.
    count: Option<Value>,
}

/// What runs for each value.
pub(crate) enum TurnBody<'a> {
    /// The body of a `for`.
    Block {
        pats: &'a [Pattern],
        body: &'a Block,
    },
    /// The ending of a chain, building up at `acc`.
    End {
        end: End,
        acc: Value,
        own: Option<AdapterFn>,
    },
}

/// One link of the chain between the generator and what consumes it.
pub(crate) enum Link<'a> {
    Adapter(Adapter<'a>),
    /// `take(n)`.
    Take(&'a Expr),
}

/// A link with its function or count made.
enum Step {
    Adapter(AdapterFn),
    /// Where the number of values still wanted is.
    Take(Value),
}

/// The parts of `FnState` that belong to one function's source text. Swapped when the lowering goes from
/// a generator's body to the body of the loop over it and back.
pub(crate) struct SourceCtx<'a> {
    file: ModuleId,
    subst: HashMap<DefId, Ty>,
    ret_ty: Ty,
    sret: Option<Value>,
    cur_def: Option<DefId>,
    locals: HashMap<DefId, Local>,
    loops: Vec<LoopCtx>,
    stops: HashMap<(String, Span), BlockId>,
    pending_label: Option<String>,
    tail_head: Option<BlockId>,
    sink: Option<Sink<'a>>,
    inlining: Vec<DefId>,
}

/// One walk in place. Scopes `from..to` were opened by a generator whose context is parked here while a loop body is lowered.
pub(crate) struct Parked<'a> {
    pub from: usize,
    /// Equal to `from` while `ctx` holds the loop's context rather than the generator's.
    pub to: usize,
    /// Taken out while it is the current context.
    pub ctx: Option<SourceCtx<'a>>,
}

impl<'a> Lowerer<'a> {
    pub(crate) fn swap_ctx(&mut self, c: &mut SourceCtx<'a>) {
        use std::mem::swap;
        swap(&mut self.f.file, &mut c.file);
        swap(&mut self.f.subst, &mut c.subst);
        swap(&mut self.f.ret_ty, &mut c.ret_ty);
        swap(&mut self.f.sret, &mut c.sret);
        swap(&mut self.f.cur_def, &mut c.cur_def);
        swap(&mut self.f.locals, &mut c.locals);
        swap(&mut self.f.loops, &mut c.loops);
        swap(&mut self.f.stops, &mut c.stops);
        swap(&mut self.f.pending_label, &mut c.pending_label);
        swap(&mut self.f.tail_head, &mut c.tail_head);
        swap(&mut self.f.sink, &mut c.sink);
        swap(&mut self.f.inlining, &mut c.inlining);
    }

    /// Exchanges the current context with the one parked at `slot`.
    pub(crate) fn swap_parked(&mut self, slot: usize) -> bool {
        let Some(mut ctx) = self.f.parked.get_mut(slot).and_then(|p| p.ctx.take()) else {
            return false;
        };
        self.swap_ctx(&mut ctx);
        self.f.parked[slot].ctx = Some(ctx);
        true
    }

    /// The body of a generator as a function of its own: start an empty list, append at each `yield`.
    pub(crate) fn collect_body(&mut self, decl: &'a FnDecl, sig: &Sig, elem: Ty) -> Res {
        let Some(dst) = self.f.sret else {
            return self.unsupported(decl.name.span, "a generator of this type");
        };
        let elem = self.conc(elem);
        let z = self.i64c(0);
        let np = self
            .emit(
                Op::Cast(CastKind::IntToPtr, z, IrTy::Ptr),
                Some(IrTy::Ptr),
                decl.name.span,
            )
            .unwrap_or(dst);
        self.store_at(dst, 0, np);
        for off in [8, 16] {
            let z = self.i64c(0);
            self.store_at(dst, off, z);
        }
        self.f.sink = Some(Sink::Collect { dst, elem });
        let _ = sig;
        self.generator_body(decl)
    }

    fn generator_body(&mut self, decl: &'a FnDecl) -> Res {
        let void = self.types.void;
        match &decl.body {
            FnBody::Block(b) => self.block(b, None, void),
            FnBody::Expr(e) => {
                self.push_scope();
                let r = self.expr(e);
                if matches!(r, Res::Never) {
                    self.f.scopes.pop();
                } else {
                    self.pop_scope();
                }
                r
            }
            FnBody::None => Res::Unit,
        }
    }

    /// `return` inside a generator: the sequence ends here.
    pub(crate) fn generator_return(&mut self) -> Option<Res> {
        match self.f.sink.clone()? {
            Sink::Collect { .. } => {
                self.exit_scopes(0);
                self.terminate(Term::Return(None));
            }
            Sink::Loop(to) => {
                self.exit_scopes(to.depth);
                self.jump(to.exit, vec![]);
            }
        }
        Some(Res::Never)
    }

    pub(crate) fn yield_expr(&mut self, e: &'a Expr, v: &'a Expr) -> Res {
        match self.f.sink.clone() {
            Some(Sink::Collect { dst, elem }) => self.yield_push(v, dst, elem),
            Some(Sink::Loop(to)) => self.yield_turn(v, &to),
            None => self.unsupported(e.span, "`yield` here"),
        }
    }

    /// Writes the yielded value to `p`.
    fn yield_value(&mut self, v: &'a Expr, p: Value, elem: Ty) -> Res {
        if matches!(self.repr(elem), Repr::Scalar(_)) {
            let Some(val) = self.consume_scalar(v) else {
                return Res::Never;
            };
            self.store_scalar_ty(p, val);
            Res::Unit
        } else {
            self.into(v, p, elem)
        }
    }

    fn yield_push(&mut self, v: &'a Expr, dst: Value, elem: Ty) -> Res {
        let sp = v.span;
        // The value is made first: making it may run a loop that yields too.
        let tmp = self.slot_for(elem);
        if let Res::Never = self.yield_value(v, tmp, elem) {
            return Res::Never;
        }
        let esize = self.layout(elem).size as i64;
        let len = self.load_at(dst, 8, IrTy::I64);
        let one = self.i64c(1);
        let need = self
            .emit(Op::Bin(BinOp::Add, len, one), Some(IrTy::I64), sp)
            .unwrap_or(len);
        let sz = self.i64c(esize);
        self.call_core("rtGrow", vec![dst, sz, need]);
        let data = self.load_at(dst, 0, IrTy::Ptr);
        let off = self
            .emit(Op::Bin(BinOp::Mul, len, sz), Some(IrTy::I64), sp)
            .unwrap_or(len);
        let p = self
            .emit(Op::PtrAdd(data, off), Some(IrTy::Ptr), sp)
            .unwrap_or(data);
        self.copy_mem(p, tmp, elem);
        self.store_at(dst, 8, need);
        Res::Unit
    }

    fn yield_turn(&mut self, v: &'a Expr, to: &Rc<YieldTo<'a>>) -> Res {
        let item = self.f.scopes.len();
        self.push_scope();
        let slot = self.slot_for(to.elem);
        if let Res::Never = self.yield_value(v, slot, to.elem) {
            self.f.scopes.pop();
            return Res::Never;
        }
        self.own(slot, to.elem, false);
        // To the loop's context.
        if !self.swap_parked(to.slot) {
            return self.unsupported(v.span, "`yield` outside its loop");
        }
        self.f.parked[to.slot].to = item;
        let done = self.new_block(&[]);
        self.turn(to, slot, item, done, v.span);
        // And back to the generator's.
        self.f.parked[to.slot].to = self.f.parked[to.slot].from;
        self.swap_parked(to.slot);
        self.start(done);
        self.f.scopes.truncate(item);
        Res::Unit
    }

    /// One turn of the loop: the value at `slot` through the links, then the pattern and body, or the ending.
    fn turn(&mut self, to: &YieldTo<'a>, slot: Value, item: usize, done: BlockId, span: Span) {
        // `continue` and a `filter` that says no skip the rest.
        let skip = self.new_block(&[]);
        let (mut ep, mut elem) = (slot, to.elem);
        for step in &to.steps {
            match step {
                Step::Adapter(a) => {
                    let one = std::slice::from_ref(a);
                    let Some(next) = self.apply_adapters(one, ep, elem, skip, span) else {
                        return;
                    };
                    (ep, elem) = next;
                }
                Step::Take(left) => {
                    let n = self.load_at(*left, 0, IrTy::I64);
                    let one = self.i64c(1);
                    if let Some(n) = self.emit(Op::Bin(BinOp::Sub, n, one), Some(IrTy::I64), span) {
                        self.store_at(*left, 0, n);
                    }
                }
            }
        }
        self.f.loops.push(LoopCtx {
            label: to.label.clone(),
            cont: skip,
            exit: to.exit,
            break_ty: None,
            break_dst: None,
            scope_depth: item,
            break_depth: Some(to.depth),
        });
        let r = match &to.body {
            TurnBody::Block { pats, body } => self.turn_body(to.count, pats, body, ep, elem, span),
            TurnBody::End { end, acc, own } => {
                self.consume_item(*end, *acc, own.as_ref(), ep, elem, span)
            }
        };
        self.f.loops.pop();
        if !matches!(r, Res::Never) {
            self.jump(skip, vec![]);
        }
        self.start(skip);
        // A `take` that has its last value leaves before the generator makes another.
        for step in &to.steps {
            if let Step::Take(left) = step {
                self.leave_if_taken(*left, to.depth, to.exit, span);
            }
        }
        let items = std::mem::take(&mut self.f.scopes[item]);
        self.run_scope_items(&items);
        self.f.scopes[item] = items;
        self.jump(done, vec![]);
    }

    /// Jumps out of the walk when the count at `left` has reached zero.
    fn leave_if_taken(&mut self, left: Value, depth: usize, exit: BlockId, span: Span) {
        let n = self.load_at(left, 0, IrTy::I64);
        let zero = self.i64c(0);
        let Some(more) = self.emit(Op::Cmp(CmpOp::Gt, n, zero), Some(IrTy::Bool), span) else {
            return;
        };
        let out = self.new_block(&[]);
        let on = self.new_block(&[]);
        self.branch(more, on, out);
        self.start(out);
        self.exit_scopes(depth);
        self.jump(exit, vec![]);
        self.start(on);
    }

    fn turn_body(
        &mut self,
        count: Option<Value>,
        pats: &'a [Pattern],
        body: &'a Block,
        ep: Value,
        elem: Ty,
        span: Span,
    ) -> Res {
        let bind_fail = self.stop_block("pattern did not match");
        let bound = match (pats, count) {
            ([p], _) => self.pat_test(p, ep, elem, bind_fail),
            ([pi, pe], Some(count)) => {
                let int = self.types.int;
                let n = self.load_at(count, 0, IrTy::I64);
                let at = self.slot_for(int);
                self.store_scalar_ty(at, n);
                let one = self.i64c(1);
                if let Some(next) = self.emit(Op::Bin(BinOp::Add, n, one), Some(IrTy::I64), span) {
                    self.store_at(count, 0, next);
                }
                self.pat_test(pi, at, int, bind_fail) && self.pat_test(pe, ep, elem, bind_fail)
            }
            _ => false,
        };
        if !bound {
            return Res::Never;
        }
        let void = self.types.void;
        self.block(body, None, void)
    }

    /// The links of a chain down to its source: `map`, `filter` and `take`.
    pub(crate) fn peel_links(&mut self, e: &'a Expr) -> (&'a Expr, Vec<Link<'a>>) {
        let mut links = Vec::new();
        let mut cur = e;
        loop {
            let (source, adapters) = self.peel_adapters(cur);
            links.splice(0..0, adapters.into_iter().map(Link::Adapter));
            cur = source;
            let ExprKind::Call { callee, args, .. } = &strip_parens(cur).kind else {
                break;
            };
            let ExprKind::Field {
                base,
                name,
                optional: false,
            } = &strip_parens(callee).kind
            else {
                break;
            };
            let [a] = args.as_slice() else {
                break;
            };
            if a.mode.is_some()
                || a.label.is_some()
                || a.spread
                || self.src_text(name.span) != "take"
            {
                break;
            }
            let iter = self
                .ty_of(base)
                .is_some_and(|t| matches!(self.kind(t), TyKind::Iter(_)));
            if !iter {
                break;
            }
            links.insert(0, Link::Take(&a.value));
            cur = base;
        }
        (cur, links)
    }

    /// The generator a `for` can walk in place: the function, its type arguments, the receiver and the
    /// arguments of the call. `for x of value` calls the value's `iter` method.
    pub(crate) fn generator_source(&mut self, e: &'a Expr) -> Option<GenCall<'a>> {
        let e = strip_parens(e);
        let (def, map) = self.call_target(e.span)?;
        let (def, map) = self.resolve_dispatch(def, map);
        if !self.typed.generators.contains_key(&def) {
            return None;
        }
        if self.f.cur_def == Some(def)
            || self.f.inlining.contains(&def)
            || self.virtual_slot(def).is_some()
        {
            return None;
        }
        let (recv, args): (Option<&'a Expr>, &'a [Arg]) = match &e.kind {
            ExprKind::Call { callee, args, .. } => {
                let recv = match &strip_parens(callee).kind {
                    ExprKind::Field { base, name, .. }
                        if self.res.use_at(self.f.file, name.span.start).is_none() =>
                    {
                        Some(&**base)
                    }
                    _ => None,
                };
                // A call whose result is walked through its `iter` method is recorded at the same place.
                let t = self.ty_of(e)?;
                if !matches!(self.kind(t), TyKind::Iter(_)) {
                    return None;
                }
                (recv, args)
            }
            _ => (Some(e), &[]),
        };
        Some(GenCall {
            def,
            map,
            recv,
            args,
            span: e.span,
        })
    }

    /// Lowers `for pats of g(...)` with the body of `g` in place; `None` when `iter` is not such a call.
    pub(crate) fn for_generator(
        &mut self,
        label: Option<String>,
        pats: &'a [Pattern],
        iter: &'a Expr,
        body: &mut LoopBody<'a, '_>,
    ) -> Option<Res> {
        let LoopBody::Block(body) = body else {
            return None;
        };
        let body: &'a Block = body;
        if pats.len() > 2 {
            return None;
        }
        let (iter, links) = if pats.len() == 1 {
            self.peel_links(iter)
        } else {
            (iter, Vec::new())
        };
        let call = self.generator_source(iter)?;
        let body = TurnBody::Block { pats, body };
        Some(self.inline_generator(label, call, links, body))
    }

    /// Walks the generator `call` in place, giving each value to `body` through `links`.
    pub(crate) fn inline_generator(
        &mut self,
        label: Option<String>,
        call: GenCall<'a>,
        links: Vec<Link<'a>>,
        body: TurnBody<'a>,
    ) -> Res {
        let GenCall {
            def,
            map,
            recv,
            args,
            span,
        } = call;
        let unsupported = "a generator of this form";
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            return self.unsupported(span, unsupported);
        };
        let Some((file, decl)) = self.fns.get(&def).map(|f| (f.file, f.decl)) else {
            return self.unsupported(span, unsupported);
        };
        let mut sources: Vec<ArgSource<'a>> = Vec::new();
        if info.has_self {
            let Some(r) = recv else {
                return self.unsupported(span, "a method called without a receiver");
            };
            sources.push(ArgSource::Expr(r));
        }
        match self.match_args(&info, def, args, span) {
            Some(mut v) => sources.append(&mut v),
            None => return Res::Never,
        }
        let info = self.fn_info_for(def, &info);
        let sig = self.sig_of(&info, &map);
        let depth = self.f.scopes.len();
        self.push_scope();
        let mut values = Vec::new();
        for ((pass, ty, mode), src) in sig.params.iter().zip(sources) {
            let saved_free = std::mem::replace(&mut self.f.free_call, !info.has_self);
            let v = self.lower_arg(*pass, *ty, *mode, src, span);
            self.f.free_call = saved_free;
            if v.is_none() && !matches!(pass, Pass::Skip) {
                self.f.scopes.pop();
                return Res::Never;
            }
            values.push(v);
        }
        let mut steps = Vec::new();
        for link in links {
            match link {
                Link::Adapter(a) => {
                    let made = self.eval_adapters(&[a], span);
                    steps.extend(made.into_iter().map(Step::Adapter));
                }
                Link::Take(n) => {
                    let Some(n) = self.scalar(n) else {
                        self.f.scopes.pop();
                        return Res::Never;
                    };
                    let int = self.types.int;
                    let left = self.slot_for(int);
                    self.store_scalar_ty(left, n);
                    steps.push(Step::Take(left));
                }
            }
        }
        let numbered = matches!(&body, TurnBody::Block { pats, .. } if pats.len() == 2);
        let count = numbered.then(|| {
            let int = self.types.int;
            let slot = self.slot_for(int);
            let z = self.i64c(0);
            self.store_at(slot, 0, z);
            slot
        });
        let exit = self.new_block(&[]);
        let yielded = self.typed.generators.get(&def).copied();
        let elem = yielded.map(|t| self.conc_with(t, &map));
        let Some(elem) = elem else {
            return self.unsupported(span, unsupported);
        };
        for step in &steps {
            if let Step::Take(left) = step {
                self.leave_if_taken(*left, depth, exit, span);
            }
        }
        let to = Rc::new(YieldTo {
            slot: self.f.parked.len(),
            elem,
            body,
            steps,
            label,
            exit,
            depth,
            count,
        });
        // To the generator's context, keeping the loop's.
        let void = self.types.void;
        let mut inlining = self.f.inlining.clone();
        inlining.push(def);
        let mut ctx = SourceCtx {
            inlining,
            file,
            subst: map,
            ret_ty: void,
            sret: None,
            cur_def: Some(def),
            locals: HashMap::new(),
            loops: Vec::new(),
            stops: HashMap::new(),
            pending_label: None,
            tail_head: None,
            sink: Some(Sink::Loop(to)),
        };
        self.swap_ctx(&mut ctx);
        self.f.parked.push(Parked {
            from: depth,
            to: depth,
            ctx: Some(ctx),
        });
        self.bind_params(decl, &info, &sig, &values);
        let r = self.generator_body(decl);
        if let Some(mut ctx) = self.f.parked.pop().and_then(|p| p.ctx) {
            self.swap_ctx(&mut ctx);
        }
        if matches!(r, Res::Never) {
            self.f.scopes.truncate(depth);
        } else {
            self.pop_scope();
            self.jump(exit, vec![]);
        }
        self.start(exit);
        Res::Unit
    }
}

pub(crate) struct GenCall<'a> {
    def: DefId,
    map: HashMap<DefId, Ty>,
    recv: Option<&'a Expr>,
    args: &'a [Arg],
    span: Span,
}
