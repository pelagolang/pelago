//! One-word values in registers. A struct such as `aref<T>`, or any wrapper of one word, lives in
//! memory and is handed over by address. Where that address is only a way to move eight bytes, the
//! call moves the bytes themselves:
//!
//! - **a result**: a function that only ever writes eight bytes at its first parameter, on every path
//!   that returns, returns them instead. Every caller must hand it a slot of its own, which nothing
//!   else can reach, so writing it late is not seen.
//! - **a `let` parameter** that the function only reads eight bytes through (`Func::let_ptrs`: they do
//!   not change during the call) takes the value; the caller loads it in front of the call.
//!
//! Inside the function the value is put in a slot again, which `promote` turns into a register.
//! Functions whose address is taken, callbacks, `@leaf` ones, `main` and the runtime's (`rt…`, which the code
//! generators may call by name) keep their signatures.

use super::cache::{escape_analysis, param_escapes};
use super::fx::HashSet;
use crate::ir::*;

/// What changes about one function.
#[derive(Clone, Default)]
struct Plan {
    /// The type the function returns in place of writing through its first parameter.
    out: Option<IrTy>,
    /// The parameters (by their old position) that take the value, and its type.
    ins: Vec<(usize, IrTy)>,
}

fn word(t: IrTy) -> bool {
    matches!(t, IrTy::I64 | IrTy::Ptr)
}

fn uses(op: &Op, p: Value) -> bool {
    let mut used = false;
    op.for_each_value(|v| used |= v == p);
    used
}

fn term_uses(b: &Block, p: Value) -> bool {
    let mut used = false;
    if let Some(t) = &b.term {
        t.for_each_value(|v| used |= v == p);
    }
    used
}

fn constant(f: &Func, defs: &[Option<usize>], v: Value) -> Option<i128> {
    match f.insts[defs[v.0 as usize]?].op {
        Op::Const(_, Const::Int(n)) => Some(n),
        _ => None,
    }
}

/// The type to return, if `f` only writes one word at its first parameter and does so before every
/// return.
fn out_type(f: &Func) -> Option<IrTy> {
    if f.ret != IrTy::Void || f.params.first() != Some(&IrTy::Ptr) {
        return None;
    }
    let p = *f.blocks.first()?.params.first()?;
    let defs = f.defs();
    let mut ty = None;
    let mut writes = vec![false; f.blocks.len()];
    for (bi, b) in f.blocks.iter().enumerate() {
        for &i in &b.insts {
            let op = &f.insts[i].op;
            match op {
                Op::Store(a, v) if *a == p && *v != p && word(f.ty(*v)) => {
                    ty = Some(f.ty(*v));
                    writes[bi] = true;
                }
                Op::MemCopy(d, s, n) if *d == p && *s != p && constant(f, &defs, *n) == Some(8) => {
                    ty = ty.or(Some(IrTy::I64));
                    writes[bi] = true;
                }
                op if uses(op, p) => return None,
                _ => {}
            }
        }
        if term_uses(b, p) {
            return None;
        }
    }
    // No way from the entry to a return that writes nothing.
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![0usize];
    while let Some(bi) = work.pop() {
        if std::mem::replace(&mut seen[bi], true) || writes[bi] {
            continue;
        }
        if matches!(f.blocks[bi].term, Some(Term::Return(_))) {
            return None;
        }
        work.extend(
            f.successors(BlockId(bi as u32))
                .into_iter()
                .map(|s| s.0 as usize),
        );
    }
    ty
}

/// The type to take by value, if all `f` does with the pointer parameter `p` is load one word.
fn in_type(f: &Func, p: Value) -> Option<IrTy> {
    let mut ty = None;
    for b in &f.blocks {
        for &i in &b.insts {
            match &f.insts[i].op {
                Op::Load(t, a) if *a == p && word(*t) => {
                    if ty.is_some_and(|x| x != *t) {
                        return None;
                    }
                    ty = Some(*t);
                }
                op if uses(op, p) => return None,
                _ => {}
            }
        }
        if term_uses(b, p) {
            return None;
        }
    }
    ty
}

/// The values made from `s` by adding offsets, `s` among them.
fn derived(f: &Func, s: Value) -> HashSet<Value> {
    let mut all: HashSet<Value> = [s].into_iter().collect();
    loop {
        let before = all.len();
        for inst in &f.insts {
            if let (Op::PtrAdd(a, _), Some(r)) = (&inst.op, inst.result) {
                if all.contains(a) {
                    all.insert(r);
                }
            }
        }
        if all.len() == before {
            return all;
        }
    }
}

pub fn run(m: &mut Module) -> bool {
    let mut taken = vec![false; m.funcs.len()];
    for f in &m.funcs {
        for b in &f.blocks {
            for &i in &b.insts {
                if let Op::FuncAddr(g) = f.insts[i].op {
                    taken[g.0 as usize] = true;
                }
            }
        }
    }
    let mut plans: Vec<Plan> = m
        .funcs
        .iter()
        .enumerate()
        .map(|(fi, f)| {
            if taken[fi]
                || f.c_callback
                || f.leaf.is_some()
                || f.name == "main"
                || f.name.starts_with("rt")
            {
                return Plan::default();
            }
            let params = f.blocks.first().map(|b| b.params.as_slice()).unwrap_or(&[]);
            Plan {
                out: out_type(f),
                ins: params
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| f.let_ptrs.contains(p))
                    .filter_map(|(k, p)| Some((k, in_type(f, *p)?)))
                    .collect(),
            }
        })
        .collect();
    // Every caller must hand a result slot that only it and the call can see.
    let escapes = escape_analysis(m);
    for f in &m.funcs {
        let defs = f.defs();
        for b in &f.blocks {
            for &i in &b.insts {
                let Op::Call(c, args) = &f.insts[i].op else {
                    continue;
                };
                let c = c.0 as usize;
                if plans[c].out.is_none() {
                    continue;
                }
                let s = args[0];
                let own = defs[s.0 as usize]
                    .is_some_and(|d| matches!(f.insts[d].op, Op::Slot(8, _)))
                    && !param_escapes(f, s, &escapes)
                    && {
                        let all = derived(f, s);
                        args[1..].iter().all(|a| !all.contains(a))
                    };
                if !own {
                    plans[c].out = None;
                }
            }
        }
    }
    if plans.iter().all(|p| p.out.is_none() && p.ins.is_empty()) {
        return false;
    }
    for f in &mut m.funcs {
        calls(f, &plans);
    }
    for (f, plan) in m.funcs.iter_mut().zip(&plans) {
        signature(f, plan);
    }
    true
}

/// Puts a new instruction into no block yet, and gives its number.
fn make(f: &mut Func, op: Op, ty: Option<IrTy>, span: crate::span::Span) -> (usize, Option<Value>) {
    let result = ty.map(|t| f.new_value(t));
    f.insts.push(Inst { result, op, span });
    (f.insts.len() - 1, result)
}

/// The calls of `f` to the functions that change.
fn calls(f: &mut Func, plans: &[Plan]) {
    for bi in 0..f.blocks.len() {
        let mut list = Vec::with_capacity(f.blocks[bi].insts.len());
        for i in std::mem::take(&mut f.blocks[bi].insts) {
            let span = f.insts[i].span;
            let Op::Call(c, mut args) = f.insts[i].op.clone() else {
                list.push(i);
                continue;
            };
            let plan = &plans[c.0 as usize];
            if plan.out.is_none() && plan.ins.is_empty() {
                list.push(i);
                continue;
            }
            for &(k, t) in &plan.ins {
                let (load, v) = make(f, Op::Load(t, args[k]), Some(t), span);
                list.push(load);
                args[k] = v.expect("a load makes a value");
            }
            let out = plan.out.map(|t| (args.remove(0), t));
            f.insts[i].op = Op::Call(c, args);
            list.push(i);
            if let Some((slot, t)) = out {
                let v = f.new_value(t);
                f.insts[i].result = Some(v);
                list.push(make(f, Op::Store(slot, v), None, span).0);
            }
        }
        f.blocks[bi].insts = list;
    }
}

/// The function's own side: the values arrive and leave by value, and pass through a slot.
fn signature(f: &mut Func, plan: &Plan) {
    if plan.out.is_none() && plan.ins.is_empty() {
        return;
    }
    let span = crate::span::Span::new(0, 0);
    let mut head = Vec::new();
    for &(k, t) in &plan.ins {
        let p = f.blocks[0].params[k];
        let new = f.new_value(t);
        f.blocks[0].params[k] = new;
        f.params[k] = t;
        f.let_ptrs.retain(|v| *v != p);
        // The old value is now the slot's address, so its uses stand.
        let (slot, _) = make(f, Op::Slot(8, 8), None, span);
        f.insts[slot].result = Some(p);
        head.push(slot);
        head.push(make(f, Op::Store(p, new), None, span).0);
    }
    if let Some(t) = plan.out {
        let p = f.blocks[0].params.remove(0);
        f.params.remove(0);
        f.ret = t;
        let (slot, _) = make(f, Op::Slot(8, 8), None, span);
        f.insts[slot].result = Some(p);
        head.push(slot);
        for bi in 0..f.blocks.len() {
            if matches!(f.blocks[bi].term, Some(Term::Return(_))) {
                let v = f.emit(BlockId(bi as u32), Op::Load(t, p), Some(t));
                f.blocks[bi].term = Some(Term::Return(v));
            }
        }
    }
    head.append(&mut f.blocks[0].insts);
    f.blocks[0].insts = head;
    f.frozen.clear();
}
