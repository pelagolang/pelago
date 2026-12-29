//! The heap written in the language (`core/heap.pel`): `Alloc`, `Free` and `Realloc`
//! become calls to `heap_alloc`, `heap_free` and `heap_realloc`, with a cast between the pointer and the whole number
//! the library functions use. Run after the optimiser (which knows `Alloc` and `Free`, for example to move a small
//! local block to the stack) and before `prune`, so the heap functions and what they call stay.

use crate::ir::*;

/// The names of the three library functions, in the order allocate, free, reallocate.
pub const HEAP_FNS: [&str; 3] = ["heap_alloc", "heap_free", "heap_realloc"];

/// The domain heap's functions, in the same order.
pub const DOM_FNS: [&str; 3] = ["rtDomAlloc", "rtDomFree", "rtDomRealloc"];

/// The largest block a lane holds (`HEAP_SMALL_MAX` in `heap.pel`).
const LANE_MAX: u32 = 65536;

/// Rewrites every function but the heap's own. Does nothing when the module has no heap functions (the program was not
/// lowered for the language heap). Gives whether anything changed.
pub fn expand_heap(m: &mut Module) -> bool {
    let find = |m: &Module, n: &str| {
        m.funcs
            .iter()
            .position(|f| f.name == n)
            .map(|i| FuncId(i as u32))
    };
    let (Some(alloc), Some(free), Some(realloc)) = (
        find(m, HEAP_FNS[0]),
        find(m, HEAP_FNS[1]),
        find(m, HEAP_FNS[2]),
    ) else {
        return false;
    };
    let on = find(m, "heap_threads_on");
    // A program that starts no thread needs no lock: it calls the routines under the three entry points, and the
    // entry points and their lock are pruned.
    let uses = |kind: OsKind| {
        m.funcs.iter().any(|f| {
            f.blocks.iter().any(|b| {
                b.insts
                    .iter()
                    .any(|&i| matches!(f.insts[i].op, Op::Os(k, ..) if k == kind))
            })
        })
    };
    // C may call a program back on a thread of its own: the heap is shared from the start.
    let callbacks = uses(OsKind::CallbackLeave);
    // So are the callers of a concurrent library.
    let threaded = callbacks || m.concurrent || uses(OsKind::ThreadStart);
    let mut dirty = find(m, "heap_alloc_dirty");
    // A block of known size goes straight to its lane. With threads the lists belong to a shard: the general way.
    let mut sized = None;
    let (alloc, free, realloc) = match (
        threaded,
        find(m, "heap_alloc_raw"),
        find(m, "heap_free_raw"),
        find(m, "heap_realloc_raw"),
    ) {
        (false, Some(a), Some(f), Some(r)) => {
            dirty = find(m, "heap_alloc_dirty_raw");
            sized = find(m, "heap_free_lane_raw");
            (a, f, r)
        }
        _ => (alloc, free, realloc),
    };
    let mut changed = false;
    for f in &mut m.funcs {
        if f.name.starts_with("heap_") {
            continue;
        }
        changed |= expand_func(f, alloc, dirty, free, sized, realloc, on);
    }
    if let (true, Some(on), Some(main)) = (callbacks, on, find(m, "main")) {
        let f = &mut m.funcs[main.0 as usize];
        let call = push(f, None, Op::Call(on, Vec::new()), Span::new(0, 0));
        let entry = f.entry().0 as usize;
        f.blocks[entry].insts.insert(0, call);
        changed = true;
    }
    changed
}

/// A program with `isolate` (it has the domain heap's functions) calls them wherever it would allocate, free or
/// reallocate; they pick the domain's heap or the ordinary one. Run before `expand_heap`.
pub fn expand_dom(m: &mut Module) -> bool {
    let find = |n: &str| {
        m.funcs
            .iter()
            .position(|f| f.name == n)
            .map(|i| FuncId(i as u32))
    };
    let (Some(alloc), Some(free), Some(realloc)) =
        (find(DOM_FNS[0]), find(DOM_FNS[1]), find(DOM_FNS[2]))
    else {
        return false;
    };
    let mut changed = false;
    for f in &mut m.funcs {
        if !f.name.starts_with("rtDom") && !f.name.starts_with("heap_") {
            changed |= expand_func(f, alloc, None, free, None, realloc, None);
        }
    }
    changed
}

fn expand_func(
    f: &mut Func,
    alloc: FuncId,
    dirty: Option<FuncId>,
    free: FuncId,
    sized: Option<FuncId>,
    realloc: FuncId,
    threads_on: Option<FuncId>,
) -> bool {
    let defs = f.defs();
    let mut changed = false;
    for bi in 0..f.blocks.len() {
        let old = std::mem::take(&mut f.blocks[bi].insts);
        let mut out = Vec::with_capacity(old.len());
        for (pos, &i) in old.iter().enumerate() {
            let span = f.insts[i].span;
            match f.insts[i].op.clone() {
                Op::Alloc(n) => {
                    // A block that is wholly written before it can be read is not cleared first.
                    let alloc = match dirty {
                        Some(d) if super::initproof::written_before_read(f, &defs, &old, pos) => d,
                        _ => alloc,
                    };
                    let t = f.new_value(IrTy::I64);
                    out.push(push(f, Some(t), Op::Call(alloc, vec![n]), span));
                    f.insts[i].op = Op::Cast(CastKind::IntToPtr, t, IrTy::Ptr);
                    out.push(i);
                    changed = true;
                }
                Op::Free(p, size) => {
                    let t = f.new_value(IrTy::I64);
                    out.push(push(
                        f,
                        Some(t),
                        Op::Cast(CastKind::PtrToInt, p, IrTy::I64),
                        span,
                    ));
                    f.insts[i].op = match sized {
                        Some(sized) if (1..=LANE_MAX).contains(&size) => {
                            // The place of the lane's list in the heap's words.
                            let lane = size.next_power_of_two().max(16).trailing_zeros() - 4;
                            let at = f.new_value(IrTy::I64);
                            let c = Op::Const(IrTy::I64, Const::Int(i128::from(lane * 16)));
                            out.push(push(f, Some(at), c, span));
                            Op::Call(sized, vec![t, at])
                        }
                        _ => Op::Call(free, vec![t]),
                    };
                    out.push(i);
                    changed = true;
                }
                Op::Realloc(p, n) => {
                    let (a, b) = (f.new_value(IrTy::I64), f.new_value(IrTy::I64));
                    out.push(push(
                        f,
                        Some(a),
                        Op::Cast(CastKind::PtrToInt, p, IrTy::I64),
                        span,
                    ));
                    out.push(push(f, Some(b), Op::Call(realloc, vec![a, n]), span));
                    f.insts[i].op = Op::Cast(CastKind::IntToPtr, b, IrTy::Ptr);
                    out.push(i);
                    changed = true;
                }
                // The heap is locked from the first thread start on.
                Op::Os(OsKind::ThreadStart, ..) if threads_on.is_some() => {
                    out.push(push(f, None, Op::Call(threads_on.unwrap(), vec![]), span));
                    out.push(i);
                    changed = true;
                }
                _ => out.push(i),
            }
        }
        f.blocks[bi].insts = out;
    }
    changed
}

fn push(f: &mut Func, result: Option<Value>, op: Op, span: Span) -> usize {
    f.insts.push(Inst { result, op, span });
    f.insts.len() - 1
}
