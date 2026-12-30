//! On-stack replacement for the tiered runtime: lets a loop that is hot inside one call move to optimised code.
//!
//! Moving a running frame from baseline code into optimised code needs a map between two different IRs, which
//! the optimiser does not keep. So the optimised code is made from the same IR instead. For a loop with header
//! `H` in function `f`, the **variant** is a function made of the blocks reachable from `H` (the loop and
//! everything after it, up to the returns). It takes one address: of a block in `f`'s frame that holds the
//! parameters of `H` followed by the values those blocks use that were made before `H` (constants and
//! addresses of static things are made again in the variant instead, so the optimiser still knows them).
//! A small local of `f` whose address goes nowhere else is copied into a local of the variant, so the
//! optimiser can keep it in a register. Calling the variant with what `f` has at `H` and returning its result from `f` is the same as going on in
//! `f`. The optimiser treats the variant as any other function.
//!
//! An inner loop has no variant (entering at its header would skip the outer loop's values), so its
//! iterations count for the outer loop around it: a loop whose few outer turns each do much work is still
//! seen as hot, and moves over at the outer loop's next turn.
//!
//! The baseline copy of `f` is **instrumented**: the edges into `H` go through a block that adds one to a
//! counter in static data and, once the host has stored the variant's address in a second word, calls it and
//! returns what it gives. The host (`native::jit`) watches the counters.
//!
//! Nothing depends on the variant being fast or on it being used: both modules keep the program's meaning, so
//! the only thing that has to hold is that the variant is a valid function. A loop whose variant does not verify
//! (a value defined in the loop and used where the loop can be bypassed, say) is left alone.

use super::dom::Dom;
use super::loops;
use crate::ir::*;

/// The bytes each value takes in the block a variant is handed (the widest, two 64-bit lanes).
const SLOT: u32 = 16;

/// The largest local that a variant takes a copy of.
const MAX_COPIED: u32 = 256;

/// One loop that can move to optimised code.
#[derive(Clone, Debug)]
pub struct OsrLoop {
    /// The function and the number of its variant in both modules.
    pub func: usize,
    pub variant: usize,
    /// Static data blocks: the iteration counter and the word that holds the variant's address (0: none yet).
    pub counter: u32,
    pub target: u32,
}

/// The result of [`plan`].
pub struct Osr {
    /// The module and the variants, with the functions as they were: what the optimiser starts from.
    pub base: Module,
    /// The same functions with the counting code, for the baseline tier.
    pub baseline: Module,
    pub loops: Vec<OsrLoop>,
}

/// The functions `main` can reach.
fn reachable(m: &Module) -> Vec<bool> {
    let mut seen = vec![false; m.funcs.len()];
    let mut stack = Vec::new();
    if let Some(r) = m.funcs.iter().position(|f| f.name == "main") {
        seen[r] = true;
        stack.push(r);
    }
    while let Some(x) = stack.pop() {
        let f = &m.funcs[x];
        for &i in f.blocks.iter().flat_map(|b| b.insts.iter()) {
            if let Op::Call(c, _) | Op::FuncAddr(c) = &f.insts[i].op {
                if !seen[c.0 as usize] {
                    seen[c.0 as usize] = true;
                    stack.push(c.0 as usize);
                }
            }
        }
    }
    seen
}

/// The blocks reachable from `h`.
fn region(f: &Func, h: BlockId) -> Vec<bool> {
    let mut seen = vec![false; f.blocks.len()];
    seen[h.0 as usize] = true;
    let mut stack = vec![h];
    while let Some(b) = stack.pop() {
        for s in f.successors(b) {
            if !seen[s.0 as usize] {
                seen[s.0 as usize] = true;
                stack.push(s);
            }
        }
    }
    seen
}

/// The values the blocks of `r` read that are made outside them, in order of first use.
fn live_ins(f: &Func, r: &[bool]) -> Vec<Value> {
    let mut defined = vec![false; f.values.len()];
    for (bi, b) in f.blocks.iter().enumerate() {
        if !r[bi] {
            continue;
        }
        for p in &b.params {
            defined[p.0 as usize] = true;
        }
        for &i in &b.insts {
            if let Some(v) = f.insts[i].result {
                defined[v.0 as usize] = true;
            }
        }
    }
    let mut seen = vec![false; f.values.len()];
    let mut out = Vec::new();
    let mut note = |v: Value| {
        if !defined[v.0 as usize] && !seen[v.0 as usize] {
            seen[v.0 as usize] = true;
            out.push(v);
        }
    };
    for (bi, b) in f.blocks.iter().enumerate() {
        if !r[bi] {
            continue;
        }
        for &i in &b.insts {
            f.insts[i].op.for_each_value(&mut note);
        }
        if let Some(t) = &b.term {
            t.for_each_value(&mut note);
        }
    }
    out
}

/// The instruction of `f` that made `v`, when the variant can simply run it again.
fn remade(f: &Func, v: Value) -> Option<Op> {
    f.insts
        .iter()
        .find(|i| i.result == Some(v))
        .filter(|i| {
            matches!(
                i.op,
                Op::Const(..) | Op::DataAddr(_) | Op::FuncAddr(_) | Op::ForeignAddr(_)
            )
        })
        .map(|i| i.op.clone())
}

/// The size and alignment of the local that `v` is the address of, when the variant can work on a copy:
/// a small one that `f` only reads and writes (nothing else can have its address, or an address inside it
/// that the variant is handed).
fn private_local(f: &Func, v: Value, live: &[Value]) -> Option<(u32, u32)> {
    let (size, align) = f
        .insts
        .iter()
        .find(|i| i.result == Some(v))
        .and_then(|i| match i.op {
            Op::Slot(size, align) => Some((size, align)),
            _ => None,
        })?;
    if size > MAX_COPIED {
        return None;
    }
    let mut pointers = vec![v];
    while let Some(p) = pointers.pop() {
        let uses = |op: &Op| {
            let mut n = 0;
            op.for_each_value(&mut |x| n += usize::from(x == p));
            n
        };
        for b in &f.blocks {
            for &i in &b.insts {
                let i = &f.insts[i];
                let allowed = match &i.op {
                    Op::Load(_, at) => usize::from(*at == p),
                    Op::Store(at, value) if *value != p => usize::from(*at == p),
                    Op::MemCopy(to, from, len) if *len != p => {
                        usize::from(*to == p) + usize::from(*from == p)
                    }
                    Op::PtrAdd(base, off) if *base == p && *off != p => {
                        let inner = i.result?;
                        if live.contains(&inner) {
                            return None;
                        }
                        pointers.push(inner);
                        1
                    }
                    _ => 0,
                };
                if uses(&i.op) > allowed {
                    return None;
                }
            }
            let mut escapes = false;
            if let Some(t) = &b.term {
                t.for_each_value(&mut |x| escapes |= x == p);
            }
            if escapes {
                return None;
            }
        }
    }
    Some((size, align))
}

/// The variant of `f` for the loop at `h`, if it is a valid function, and the values from before the loop
/// that it is handed (after the parameters of `h`).
fn variant(f: &Func, h: BlockId, name: String) -> Option<(Func, Vec<Value>)> {
    let r = region(f, h);
    if r[0] {
        return None;
    }
    let live = live_ins(f, &r);
    let (made, passed): (Vec<Value>, Vec<Value>) =
        live.iter().copied().partition(|x| remade(f, *x).is_some());
    let hp: Vec<Value> = f.blocks[h.0 as usize].params.clone();
    let mut v = f.clone();
    let e = v.new_block(&[IrTy::Ptr]);
    let block = v.blocks[e.0 as usize].params[0];
    let mut map = std::collections::HashMap::new();
    for x in &made {
        map.insert(*x, v.emit(e, remade(f, *x)?, Some(f.ty(*x)))?);
    }
    let mut args = Vec::with_capacity(hp.len());
    for (k, x) in hp.iter().chain(&passed).enumerate() {
        let off = v.emit(
            e,
            Op::Const(IrTy::I64, Const::Int(i128::from(SLOT) * k as i128)),
            Some(IrTy::I64),
        )?;
        let at = v.emit(e, Op::PtrAdd(block, off), Some(IrTy::Ptr))?;
        let value = v.emit(e, Op::Load(f.ty(*x), at), Some(f.ty(*x)))?;
        if k < hp.len() {
            args.push(value);
        } else if let Some((size, align)) = private_local(f, *x, &live) {
            let own = v.emit(e, Op::Slot(size, align), Some(IrTy::Ptr))?;
            let len = v.emit(
                e,
                Op::Const(IrTy::I64, Const::Int(i128::from(size))),
                Some(IrTy::I64),
            )?;
            v.emit(e, Op::MemCopy(own, value, len), None);
            map.insert(*x, own);
        } else {
            map.insert(*x, value);
        }
    }
    v.replace_uses(&map);
    v.terminate(e, Term::Jump(Target { block: h, args }));
    // The new block becomes the entry: swap it with block 0, fixing every edge.
    let swap = |b: BlockId| match b.0 {
        0 => e,
        n if n == e.0 => BlockId(0),
        _ => b,
    };
    for b in &mut v.blocks {
        if let Some(t) = &mut b.term {
            for tg in t.targets_mut() {
                tg.block = swap(tg.block);
            }
        }
    }
    v.blocks.swap(0, e.0 as usize);
    v.compact();
    v.name = name;
    v.params = vec![IrTy::Ptr];
    v.checkfree = None;
    v.inline_always = None;
    v.leaf = None;
    v.promises = [None; 3];
    v.let_ptrs.clear();
    v.frozen.clear();
    if !crate::ir::verify_func(&v).is_empty() {
        return None;
    }
    Some((v, passed))
}

/// Makes the variants and the instrumented functions of every loop in the functions `main` can reach.
pub fn plan(m: &Module) -> Osr {
    let live = reachable(m);
    let mut base = m.clone();
    let mut baseline = m.clone();
    let mut loops_out = Vec::new();
    for fi in 0..m.funcs.len() {
        if !live[fi] || m.funcs[fi].blocks.len() > 4000 {
            continue;
        }
        let f = &m.funcs[fi];
        let dom = Dom::new(f);
        let mut found = loops::find(f, &dom);
        // Outer loops first: they hold the most code; every header is its own loop.
        found.sort_by_key(|l| std::cmp::Reverse(l.size));
        let mut inst = f.clone();
        let mut any = false;
        // The loops that have a variant, and their counters.
        let mut outer: Vec<(&loops::Loop, u32)> = Vec::new();
        for l in &found {
            let h = l.header;
            let name = format!("{}$osr{}", f.name, h.0);
            let Some((var, ins)) = variant(f, h, name) else {
                // The nearest (last listed, so smallest) loop with a variant around this one.
                if let Some(&(_, counter)) = outer.iter().rev().find(|(o, _)| o.contains(h)) {
                    count_at(&mut inst, h, counter);
                }
                continue;
            };
            let counter = baseline.add_zeroed_data(8);
            let target = baseline.add_zeroed_data(8);
            let vid = base.add(var.clone());
            let vid2 = baseline.add(var);
            debug_assert_eq!(vid, vid2);
            instrument(&mut inst, h, &ins, counter, target);
            outer.push((l, counter));
            any = true;
            loops_out.push(OsrLoop {
                func: fi,
                variant: vid.0 as usize,
                counter,
                target,
            });
        }
        if any {
            baseline.funcs[fi] = inst;
        }
    }
    Osr {
        base,
        baseline,
        loops: loops_out,
    }
}

/// Adds one to the counter every time the block `h` runs.
fn count_at(f: &mut Func, h: BlockId, counter: u32) {
    let before = f.blocks[h.0 as usize].insts.len();
    add_one(f, h, counter);
    // At the start of the block, ahead of whatever it does.
    let insts = &mut f.blocks[h.0 as usize].insts;
    insts.rotate_left(before);
}

/// Appends to `b` the instructions that add one to the counter.
fn add_one(f: &mut Func, b: BlockId, counter: u32) {
    let i64t = IrTy::I64;
    let ca = f.emit(b, Op::DataAddr(counter), Some(IrTy::Ptr)).unwrap();
    let c = f.emit(b, Op::Load(i64t, ca), Some(i64t)).unwrap();
    let one = f
        .emit(b, Op::Const(i64t, Const::Int(1)), Some(i64t))
        .unwrap();
    let c2 = f.emit(b, Op::Bin(BinOp::Add, c, one), Some(i64t)).unwrap();
    f.emit(b, Op::Store(ca, c2), None);
}

/// Sends the edges into `h` through a block that counts and, when the host allows, runs the variant.
fn instrument(f: &mut Func, h: BlockId, ins: &[Value], counter: u32, target: u32) {
    let hp: Vec<IrTy> = f.blocks[h.0 as usize]
        .params
        .clone()
        .iter()
        .map(|p| f.ty(*p))
        .collect();
    let n = f.new_block(&hp);
    let o = f.new_block(&hp);
    let np = f.blocks[n.0 as usize].params.clone();
    let op = f.blocks[o.0 as usize].params.clone();
    // Every edge into `h` so far goes to `n`.
    let count = f.blocks.len();
    for bi in 0..count {
        if bi == n.0 as usize || bi == o.0 as usize {
            continue;
        }
        if let Some(t) = &mut f.blocks[bi].term {
            for tg in t.targets_mut() {
                if tg.block == h {
                    tg.block = n;
                }
            }
        }
    }
    let i64t = IrTy::I64;
    add_one(f, n, counter);
    let ta = f.emit(n, Op::DataAddr(target), Some(IrTy::Ptr)).unwrap();
    let w = f.emit(n, Op::Load(i64t, ta), Some(i64t)).unwrap();
    let zero = f
        .emit(n, Op::Const(i64t, Const::Int(0)), Some(i64t))
        .unwrap();
    let nz = f
        .emit(n, Op::Cmp(CmpOp::Ne, w, zero), Some(IrTy::Bool))
        .unwrap();
    f.terminate(
        n,
        Term::Branch(
            nz,
            Target {
                block: o,
                args: np.clone(),
            },
            Target { block: h, args: np },
        ),
    );
    let ta2 = f.emit(o, Op::DataAddr(target), Some(IrTy::Ptr)).unwrap();
    let w2 = f.emit(o, Op::Load(i64t, ta2), Some(i64t)).unwrap();
    let fp = f
        .emit(
            o,
            Op::Cast(CastKind::IntToPtr, w2, IrTy::Ptr),
            Some(IrTy::Ptr),
        )
        .unwrap();
    let mut values = op;
    values.extend_from_slice(ins);
    let size = SLOT * values.len().max(1) as u32;
    let block = f.emit(o, Op::Slot(size, SLOT), Some(IrTy::Ptr)).unwrap();
    for (k, value) in values.into_iter().enumerate() {
        let off = f
            .emit(
                o,
                Op::Const(i64t, Const::Int(i128::from(SLOT) * k as i128)),
                Some(i64t),
            )
            .unwrap();
        let at = f.emit(o, Op::PtrAdd(block, off), Some(IrTy::Ptr)).unwrap();
        f.emit(o, Op::Store(at, value), None);
    }
    let ret = f.ret;
    let r = f.emit(
        o,
        Op::CallPtr(vec![IrTy::Ptr], ret, fp, vec![block]),
        (ret != IrTy::Void).then_some(ret),
    );
    f.terminate(o, Term::Return(r));
}
