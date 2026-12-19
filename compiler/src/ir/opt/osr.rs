//! On-stack replacement for the tiered runtime: lets a loop that is hot inside one call move to optimised code.
//!
//! Moving a running frame from baseline code into optimised code needs a map between two different IRs, which
//! the optimiser does not keep. So the optimised code is made from the same IR instead. For a loop with header
//! `H` in function `f`, the **variant** is a function made of the blocks reachable from `H` (the loop and
//! everything after it, up to the returns); its parameters are the parameters of `H` followed by the values
//! those blocks use that were made before `H`. Calling the variant with the values `f` has at `H` and returning
//! its result from `f` is the same as going on in `f`. The optimiser treats the variant as any other function.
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

/// The most values a variant takes (the parameters of the header and the values from before it).
const MAX_PARAMS: usize = 6;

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

/// The variant of `f` for the loop at `h`, if it is a valid function.
fn variant(f: &Func, h: BlockId, name: String) -> Option<(Func, Vec<Value>)> {
    let r = region(f, h);
    if r[0] {
        return None;
    }
    let ins = live_ins(f, &r);
    // Arguments past the registers are not worth it: the code generator wants scratch registers for the copy.
    if ins.len() + f.blocks[h.0 as usize].params.len() > MAX_PARAMS {
        return None;
    }
    let hp: Vec<Value> = f.blocks[h.0 as usize].params.clone();
    let mut v = f.clone();
    let mut types: Vec<IrTy> = hp.iter().map(|p| f.ty(*p)).collect();
    types.extend(ins.iter().map(|x| f.ty(*x)));
    let e = v.new_block(&types);
    let ep: Vec<Value> = v.blocks[e.0 as usize].params.clone();
    let map: std::collections::HashMap<Value, Value> = ins
        .iter()
        .enumerate()
        .map(|(j, x)| (*x, ep[hp.len() + j]))
        .collect();
    v.replace_uses(&map);
    v.terminate(
        e,
        Term::Jump(Target {
            block: h,
            args: ep[..hp.len()].to_vec(),
        }),
    );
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
    v.params = types;
    v.checkfree = None;
    v.inline_always = None;
    v.leaf = None;
    v.let_ptrs.clear();
    v.frozen.clear();
    if !crate::ir::verify_func(&v).is_empty() {
        return None;
    }
    Some((v, ins))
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
        for l in &found {
            let h = l.header;
            let name = format!("{}$osr{}", f.name, h.0);
            let Some((var, ins)) = variant(f, h, name) else {
                continue;
            };
            let counter = baseline.add_zeroed_data(8);
            let target = baseline.add_zeroed_data(8);
            let vid = base.add(var.clone());
            let vid2 = baseline.add(var);
            debug_assert_eq!(vid, vid2);
            instrument(&mut inst, h, &ins, counter, target);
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
    let ca = f.emit(n, Op::DataAddr(counter), Some(IrTy::Ptr)).unwrap();
    let c = f.emit(n, Op::Load(i64t, ca), Some(i64t)).unwrap();
    let one = f
        .emit(n, Op::Const(i64t, Const::Int(1)), Some(i64t))
        .unwrap();
    let c2 = f.emit(n, Op::Bin(BinOp::Add, c, one), Some(i64t)).unwrap();
    f.emit(n, Op::Store(ca, c2), None);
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
    let mut args = op;
    args.extend_from_slice(ins);
    let sig: Vec<IrTy> = args.iter().map(|a| f.ty(*a)).collect();
    let ret = f.ret;
    let r = f.emit(
        o,
        Op::CallPtr(sig, ret, fp, args),
        (ret != IrTy::Void).then_some(ret),
    );
    f.terminate(o, Term::Return(r));
}
