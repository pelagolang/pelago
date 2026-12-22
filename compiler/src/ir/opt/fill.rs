//! Slots that a loop fills completely before anything else touches them.
//!
//! A `Slot` is zero when it comes into use. For a big array written by `[x; n]` that is a second pass
//! over the memory for nothing: the very next loop stores every element. The native code generator
//! asks [`filled_slots`] which slots it may leave uncleared. The shape that qualifies is the loop the
//! front end writes for a repeated array, and nothing looser:
//!
//! ```text
//! H(i):  c = lt i, N ; branch c, B, X          (i starts at the constant 0 on the only other edge)
//! B:     p = ptradd slot, i * w ; store p, v ; jump H(i + 1)
//! ```
//!
//! with `w` the size of the stored value and `N * w` the size of the slot, so every byte is written.
//! Every other use of the slot, or of an address made from it, must lie in a block that `X` dominates,
//! that is, after the loop has run to its end. `X` has no other way in, so the loop cannot be skipped.
//!
//! A small slot qualifies another way: on every path from the `Slot`, stores and copies cover every
//! byte of it before anything else reads it or is given its address (`written_first`). A struct built
//! after a call or a test is the common case.

use super::dom::Dom;
use super::fx::HashSet;
use crate::ir::*;

/// Clearing a small slot is a few moves; only big ones are worth looking at.
const BIG: u32 = 4096;
/// The biggest slot followed byte by byte, and the most blocks one walk visits.
const SMALL: u32 = 128;
const MAX_WALK: usize = 64;

/// The `Slot` instructions (by instruction number) whose clearing is not needed.
pub fn filled_slots(f: &Func) -> HashSet<usize> {
    let mut out = HashSet::default();
    let mut slots = Vec::new();
    let mut small = Vec::new();
    for b in &f.blocks {
        for &i in &b.insts {
            if let (Op::Slot(size, _), Some(r)) = (&f.insts[i].op, f.insts[i].result) {
                if *size >= BIG {
                    slots.push((i, r, *size as i128));
                } else if *size > 0 && *size <= SMALL {
                    small.push((i, r, *size as usize));
                }
            }
        }
    }
    if !small.is_empty() {
        let defs = f.defs();
        for (i, s, size) in small {
            if written_first(f, &defs, i, s, size) {
                out.insert(i);
            }
        }
    }
    if slots.is_empty() {
        return out;
    }
    let dom = Dom::new(f);
    let preds = f.predecessors();
    let defs = f.defs();
    for (i, s, size) in slots {
        if fills(f, &dom, &preds, &defs, s, size) {
            out.insert(i);
        }
    }
    out
}

/// Is every byte of the slot `s` (made by instruction `id`) written, on every path from there,
/// before anything but a store or a copy into it sees it? A path that ends without reading it is as
/// good. Every use this does not know counts as a read, the block's way out included.
fn written_first(f: &Func, defs: &[Option<usize>], id: usize, s: Value, size: usize) -> bool {
    // The addresses made from the slot, with their offsets (`None`: not known).
    let mut at: Vec<(Value, Option<i128>)> = vec![(s, Some(0))];
    let mut k = 0;
    while k < at.len() {
        let (from, off) = at[k];
        k += 1;
        for inst in &f.insts {
            if let (Op::PtrAdd(a, o), Some(r)) = (&inst.op, inst.result) {
                if *a == from && !at.iter().any(|x| x.0 == r) {
                    at.push((r, off.zip(int_of(f, defs, *o)).map(|(x, y)| x + y)));
                }
            }
        }
    }
    let find = |v: Value| at.iter().find(|x| x.0 == v).map(|x| x.1);
    let Some(home) = f.blocks.iter().position(|b| b.insts.contains(&id)) else {
        return false;
    };
    let first = f.blocks[home]
        .insts
        .iter()
        .position(|&j| j == id)
        .unwrap_or(0)
        + 1;
    // Blocks still to walk: where to start in them and which bytes are written by then.
    let mut work = vec![(home, first, vec![false; size])];
    let mut seen: Vec<(usize, Vec<bool>)> = Vec::new();
    while let Some((bi, from, mut written)) = work.pop() {
        let b = &f.blocks[bi];
        let mut done = false;
        for &j in &b.insts[from..] {
            if j == id {
                // Round a loop: a new use of the slot starts here, walked from the top already.
                done = true;
                break;
            }
            let mut cover = |p: Value, len: i128| -> bool {
                let Some(Some(off)) = find(p) else {
                    return false;
                };
                if off < 0 || len < 0 || off + len > size as i128 {
                    return false;
                }
                written[off as usize..(off + len) as usize].fill(true);
                true
            };
            match &f.insts[j].op {
                Op::Store(p, x) if find(*x).is_none() => {
                    if find(*p).is_some() && !cover(*p, bytes(f.ty(*x))) {
                        return false;
                    }
                }
                Op::MemCopy(d, src, n) if find(*src).is_none() && find(*n).is_none() => {
                    if find(*d).is_some() {
                        match int_of(f, defs, *n) {
                            Some(len) if cover(*d, len) => {}
                            _ => return false,
                        }
                    }
                }
                // Making an address reads nothing.
                Op::PtrAdd(_, o) if find(*o).is_none() => {}
                op => {
                    let mut used = false;
                    op.for_each_value(|v| used |= find(v).is_some());
                    if used {
                        return false;
                    }
                }
            }
            if written.iter().all(|w| *w) {
                done = true;
                break;
            }
        }
        if done {
            continue;
        }
        let Some(term) = &b.term else {
            return false;
        };
        let mut used = false;
        term.for_each_value(|v| used |= find(v).is_some());
        if used {
            return false;
        }
        for next in f.successors(BlockId(bi as u32)) {
            let entry = (next.0 as usize, written.clone());
            if !seen.contains(&entry) {
                if seen.len() >= MAX_WALK {
                    return false;
                }
                seen.push(entry);
                work.push((next.0 as usize, 0, written.clone()));
            }
        }
    }
    true
}

fn int_of(f: &Func, defs: &[Option<usize>], v: Value) -> Option<i128> {
    match f.insts[defs[v.0 as usize]?].op {
        Op::Const(_, Const::Int(n)) => Some(n),
        _ => None,
    }
}

fn bytes(t: IrTy) -> i128 {
    match t {
        IrTy::Int(b) => (b / 8).max(1) as i128,
        IrTy::Bool => 1,
        IrTy::F32 => 4,
        _ => 8,
    }
}

fn fills(
    f: &Func,
    dom: &Dom,
    preds: &[Vec<BlockId>],
    defs: &[Option<usize>],
    s: Value,
    size: i128,
) -> bool {
    // The addresses made from the slot.
    let mut derived: HashSet<Value> = [s].into_iter().collect();
    loop {
        let before = derived.len();
        for inst in &f.insts {
            if let (Op::PtrAdd(a, _), Some(r)) = (&inst.op, inst.result) {
                if derived.contains(a) {
                    derived.insert(r);
                }
            }
        }
        if derived.len() == before {
            break;
        }
    }
    for b in 0..f.blocks.len() {
        if !dom.reachable(BlockId(b as u32)) {
            continue;
        }
        if let Some(l) = fill_loop(f, preds, defs, BlockId(b as u32)) {
            if l.base == s && !derived.contains(&l.value) && l.count * l.width as i128 == size {
                return after(f, dom, &derived, l.exit, &l.skip);
            }
        }
    }
    false
}

/// A loop that stores one value, `count` times, at consecutive addresses from `base`.
pub struct FillLoop {
    /// The block that jumps into the loop with the counter at zero.
    pub pre: BlockId,
    pub head: BlockId,
    pub body: BlockId,
    pub exit: BlockId,
    pub base: Value,
    pub value: Value,
    pub count: i128,
    /// Bytes per element.
    pub width: u8,
    /// The address and store instructions of the body.
    skip: Vec<usize>,
}

/// The fill loops of a function that write at least `min_bytes` and are entered by a plain jump from
/// one block, so that the generator can replace the whole loop with a string store.
pub fn fill_loops(f: &Func, min_bytes: i128) -> Vec<FillLoop> {
    let dom = Dom::new(f);
    let preds = f.predecessors();
    let defs = f.defs();
    (0..f.blocks.len())
        .filter(|b| dom.reachable(BlockId(*b as u32)))
        .filter_map(|b| fill_loop(f, &preds, &defs, BlockId(b as u32)))
        .filter(|l| {
            l.count * l.width as i128 >= min_bytes
                && matches!(f.blocks[l.pre.0 as usize].term, Some(Term::Jump(_)))
        })
        .collect()
}

/// Is `body` the body of a loop that fills memory?
fn fill_loop(
    f: &Func,
    preds: &[Vec<BlockId>],
    defs: &[Option<usize>],
    body: BlockId,
) -> Option<FillLoop> {
    let b = &f.blocks[body.0 as usize];
    let Some(Term::Jump(back)) = &b.term else {
        return None;
    };
    let head = back.block;
    let [next] = back.args[..] else {
        return None;
    };
    let h = &f.blocks[head.0 as usize];
    let [i] = h.params[..] else {
        return None;
    };
    let [cmp] = h.insts[..] else {
        return None;
    };
    let Op::Cmp(CmpOp::Lt, ci, n) = f.insts[cmp].op else {
        return None;
    };
    let Some(Term::Branch(c, yes, no)) = &h.term else {
        return None;
    };
    if ci != i
        || f.insts[cmp].result != Some(*c)
        || yes.block != body
        || !yes.args.is_empty()
        || !no.args.is_empty()
    {
        return None;
    }
    let exit = no.block;
    let count = int_of(f, defs, n)?;
    // The header has the loop's edge and one more, which starts the counter at zero.
    let hp = &preds[head.0 as usize];
    if hp.len() != 2
        || !hp.contains(&body)
        || preds[body.0 as usize] != [head]
        || preds[exit.0 as usize] != [head]
    {
        return None;
    }
    let start = *hp.iter().find(|p| **p != body)?;
    let targets: Vec<&Target> = match &f.blocks[start.0 as usize].term {
        Some(Term::Jump(t)) => vec![t],
        Some(Term::Branch(_, a, c)) => vec![a, c],
        _ => Vec::new(),
    };
    let from_zero = targets
        .iter()
        .filter(|t| t.block == head)
        .all(|t| matches!(t.args[..], [a] if int_of(f, defs, a) == Some(0)));
    if !from_zero {
        return None;
    }
    // The body: an offset, an address, one store, the next counter.
    let (mut stride, mut width) = (None, None);
    let (mut off, mut addr, mut base, mut value) = (None, None, None, None);
    let mut skip: Vec<usize> = Vec::new();
    let (mut stored, mut counted) = (false, false);
    for &k in &b.insts {
        let inst = &f.insts[k];
        match (&inst.op, inst.result) {
            (Op::Const(..), _) => {}
            (Op::Bin(BinOp::Mul, a, m), Some(r)) if *a == i && off.is_none() => {
                stride = Some(int_of(f, defs, *m)?);
                off = Some(r);
            }
            (Op::PtrAdd(b, o), Some(r))
                if *b != i && Some(*o) == off && addr.is_none() && f.ty(*b) == IrTy::Ptr =>
            {
                addr = Some(r);
                base = Some(*b);
                skip.push(k);
            }
            (Op::Store(p, v), None) if Some(*p) == addr && *v != i && !stored => {
                value = Some(*v);
                width = Some(bytes(f.ty(*v)));
                stored = true;
                skip.push(k);
            }
            (Op::Bin(BinOp::Add, a, one), Some(r))
                if *a == i && r == next && !counted && int_of(f, defs, *one) == Some(1) =>
            {
                counted = true;
            }
            _ => return None,
        }
    }
    if !stored || !counted {
        return None;
    }
    let (stride, width) = (stride?, width?);
    if stride != width || count <= 0 {
        return None;
    }
    // What is stored must not depend on the counter.
    let v = value?;
    if Some(v) == off || Some(v) == addr || v == next {
        return None;
    }
    Some(FillLoop {
        pre: start,
        head,
        body,
        exit,
        base: base?,
        value: value?,
        count,
        width: width as u8,
        skip,
    })
}

/// Does every other use of the slot lie after the loop?
fn after(f: &Func, dom: &Dom, derived: &HashSet<Value>, exit: BlockId, skip: &[usize]) -> bool {
    for (bi, b) in f.blocks.iter().enumerate() {
        let late = !dom.reachable(BlockId(bi as u32)) || dom.dominates(exit, BlockId(bi as u32));
        for &k in &b.insts {
            if skip.contains(&k) {
                continue;
            }
            let mut touches = false;
            f.insts[k]
                .op
                .for_each_value(|v| touches |= derived.contains(&v));
            if touches && !late {
                return false;
            }
        }
        if let Some(t) = &b.term {
            let mut touches = false;
            t.for_each_value(|v| touches |= derived.contains(&v));
            if touches && !late {
                return false;
            }
        }
    }
    true
}
