//! Tables of constants. A module `const` (or a literal) of numbers is built where it is used: one
//! store per element into a slot, on every use. The bytes are all known, so they go into the
//! program's static data once.
//!
//! - A slot (or a list's buffer) that is only ever read after that becomes the address of the
//!   data: nothing is written, allocated or freed at run time.
//! - A slot that may be written again, or whose address goes somewhere this cannot follow, keeps
//!   its memory and takes one copy of the data in place of the stores.
//!
//! A table is a slot or allocation of a known size, at least [`MIN_BYTES`], whose every byte is
//! stored exactly once with a constant, by stores of one block with nothing between them that
//! could read it.

use super::dom::Dom;
use super::fx::{HashMap, HashSet};
use crate::ir::*;
use crate::span::Span;

/// Smaller values are left to the passes that keep them in registers.
const MIN_BYTES: u32 = 32;
/// Far above any table written out in a program.
const MAX_BYTES: i128 = 1 << 24;

/// Gives the functions it changed.
pub fn run(m: &mut Module) -> Vec<usize> {
    let mut changed = Vec::new();
    let Module { funcs, data, .. } = m;
    for (i, f) in funcs.iter_mut().enumerate() {
        if function(f, data) {
            changed.push(i);
        }
    }
    changed
}

/// The stores that fill a slot.
struct Init {
    slot: usize,
    block: usize,
    stores: Vec<usize>,
    bytes: Vec<u8>,
}

fn function(f: &mut Func, data: &mut Vec<Vec<u8>>) -> bool {
    let defs = f.defs();
    let mut inits = Vec::new();
    for b in &f.blocks {
        for &ii in &b.insts {
            let size = match f.insts[ii].op {
                Op::Slot(size, _) => i128::from(size),
                Op::Alloc(n) => match defs[n.0 as usize].map(|d| &f.insts[d].op) {
                    Some(Op::Const(_, Const::Int(n))) => *n,
                    _ => continue,
                },
                _ => continue,
            };
            if (i128::from(MIN_BYTES)..=MAX_BYTES).contains(&size) && f.insts[ii].result.is_some() {
                inits.push((ii, size as u32));
            }
        }
    }
    if inits.is_empty() {
        return false;
    }
    let mut found = Vec::new();
    for (slot, size) in inits {
        let s = f.insts[slot].result.expect("a slot has an address");
        if let Some(init) = initialiser(f, &defs, slot, s, size) {
            // A table of zeros is as short to fill in place, and shares its bytes with variables.
            if init.bytes.iter().any(|b| *b != 0) {
                found.push(init);
            }
        }
    }
    if found.is_empty() {
        return false;
    }
    let dom = Dom::new(f);
    for init in found {
        let index = match data.iter().position(|d| *d == init.bytes) {
            Some(i) => i,
            None => {
                data.push(init.bytes.clone());
                data.len() - 1
            }
        } as u32;
        let s = f.insts[init.slot].result.expect("a slot has an address");
        let gone: HashSet<usize> = init.stores.iter().copied().collect();
        let last = *init.stores.last().expect("a table has stores");
        if let Some(mut frees) = only_read(f, &dom, s, &init) {
            f.insts[init.slot].op = Op::DataAddr(index);
            f.blocks[init.block].insts.retain(|i| !gone.contains(i));
            if !frees.is_empty() {
                frees.extend(gone);
                for b in &mut f.blocks {
                    b.insts.retain(|i| !frees.contains(i));
                }
            }
        } else {
            // One copy where the last store was.
            let span = Span::new(0, 0);
            let from = f.new_value(IrTy::Ptr);
            f.insts.push(Inst {
                result: Some(from),
                op: Op::DataAddr(index),
                span,
            });
            let address = f.insts.len() - 1;
            let n = f.new_value(IrTy::I64);
            f.insts.push(Inst {
                result: Some(n),
                op: Op::Const(IrTy::I64, Const::Int(init.bytes.len() as i128)),
                span,
            });
            let count = f.insts.len() - 1;
            let span = f.insts[last].span;
            f.insts.push(Inst {
                result: None,
                op: Op::MemCopy(s, from, n),
                span,
            });
            let copy = f.insts.len() - 1;
            let insts = &mut f.blocks[init.block].insts;
            let at = insts.iter().position(|i| *i == last).expect("in its block");
            insts.splice(at..=at, [address, count, copy]);
            insts.retain(|i| !gone.contains(i));
        }
    }
    true
}

/// `v` as an offset from the slot's address `s`: `s` itself or a constant number of bytes on.
fn offset(f: &Func, defs: &[Option<usize>], s: Value, v: Value) -> Option<i128> {
    if v == s {
        return Some(0);
    }
    let Op::PtrAdd(base, by) = f.insts[defs[v.0 as usize]?].op else {
        return None;
    };
    let Op::Const(_, Const::Int(k)) = f.insts[defs[by.0 as usize]?].op else {
        return None;
    };
    Some(offset(f, defs, s, base)? + k)
}

/// The bytes a constant puts in memory.
fn constant_bytes(f: &Func, defs: &[Option<usize>], v: Value) -> Option<Vec<u8>> {
    let size = f.ty(v).size() as usize;
    let bits: u64 = match f.insts[defs[v.0 as usize]?].op {
        Op::Const(_, Const::Int(n)) => n as u64,
        Op::Const(_, Const::Bool(b)) => u64::from(b),
        Op::Const(IrTy::F32, Const::Float(x)) => u64::from((x as f32).to_bits()),
        Op::Const(IrTy::F64, Const::Float(x)) => x.to_bits(),
        _ => return None,
    };
    (1..=8)
        .contains(&size)
        .then(|| bits.to_le_bytes()[..size].to_vec())
}

/// The run of stores that fills all `size` bytes of the slot, if there is one.
fn initialiser(f: &Func, defs: &[Option<usize>], slot: usize, s: Value, size: u32) -> Option<Init> {
    let size = size as usize;
    'blocks: for (bi, b) in f.blocks.iter().enumerate() {
        let mut bytes = vec![0u8; size];
        let mut written = vec![false; size];
        let mut left = size;
        let mut stores = Vec::new();
        for &ii in &b.insts {
            match &f.insts[ii].op {
                Op::Store(a, v) if offset(f, defs, s, *a).is_some() => {
                    let at = usize::try_from(offset(f, defs, s, *a)?).ok()?;
                    let Some(value) = constant_bytes(f, defs, *v) else {
                        continue 'blocks;
                    };
                    for (k, byte) in value.into_iter().enumerate() {
                        if at + k >= size || written[at + k] {
                            continue 'blocks;
                        }
                        written[at + k] = true;
                        bytes[at + k] = byte;
                        left -= 1;
                    }
                    stores.push(ii);
                    if left == 0 {
                        return Some(Init {
                            slot,
                            block: bi,
                            stores,
                            bytes,
                        });
                    }
                }
                // Between the stores: only what cannot read the slot.
                Op::Const(..) | Op::PtrAdd(..) | Op::Slot(..) | Op::DataAddr(_) => {}
                _ if stores.is_empty() => {}
                _ => continue 'blocks,
            }
        }
    }
    None
}

/// Is the slot never written but by its initialiser, its address followed everywhere it goes, and
/// every read after the initialiser? If so, gives the instructions that free it (none for a slot),
/// which go when the memory does.
fn only_read(f: &Func, dom: &Dom, s: Value, init: &Init) -> Option<HashSet<usize>> {
    let mut frees = HashSet::default();
    let allocated = matches!(f.insts[init.slot].op, Op::Alloc(_));
    // The values that may hold an address inside the slot.
    let mut inside: HashSet<Value> = HashSet::default();
    inside.insert(s);
    loop {
        let before = inside.len();
        for b in &f.blocks {
            for &ii in &b.insts {
                if let (Op::PtrAdd(a, _), Some(r)) = (&f.insts[ii].op, f.insts[ii].result) {
                    if inside.contains(a) {
                        inside.insert(r);
                    }
                }
            }
            if let Some(t) = &b.term {
                let mut t = t.clone();
                for target in t.targets_mut() {
                    let params = &f.blocks[target.block.0 as usize].params;
                    for (arg, p) in target.args.iter().zip(params) {
                        if inside.contains(arg) {
                            inside.insert(*p);
                        }
                    }
                }
            }
        }
        if inside.len() == before {
            break;
        }
    }
    let initialising: HashMap<usize, ()> = init.stores.iter().map(|i| (*i, ())).collect();
    for (bi, b) in f.blocks.iter().enumerate() {
        // In the block of the initialiser, reads come after its last store.
        let mut filled = bi != init.block;
        for &ii in &b.insts {
            let op = &f.insts[ii].op;
            if initialising.contains_key(&ii) {
                filled = ii == *init.stores.last().expect("a table has stores");
                continue;
            }
            let reads = match op {
                Op::Free(a, _) if allocated && *a == s => {
                    frees.insert(ii);
                    continue;
                }
                Op::PtrAdd(_, by) if !inside.contains(by) => continue,
                Op::Load(_, a) => inside.contains(a),
                Op::MemCopy(d, from, n) if !inside.contains(d) && !inside.contains(n) => {
                    inside.contains(from)
                }
                _ => {
                    let mut used = false;
                    op.for_each_value(|v| used |= inside.contains(&v));
                    if used {
                        return None;
                    }
                    false
                }
            };
            if reads && !(filled && dom.dominates(BlockId(init.block as u32), BlockId(bi as u32))) {
                return None;
            }
        }
        // Handing the address to a parameter is followed above; anything else is not.
        if let Some(t) = &b.term {
            let mut passed = HashSet::default();
            let mut copy = t.clone();
            for target in copy.targets_mut() {
                passed.extend(target.args.iter().copied());
            }
            let mut leaks = false;
            t.for_each_value(|v| leaks |= inside.contains(&v) && !passed.contains(&v));
            if leaks {
                return None;
            }
        }
    }
    Some(frees)
}
