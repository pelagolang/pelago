//! Which new blocks need no clearing: an `Alloc` of a constant size whose every byte is written, in its own
//! basic block, before anything could read it. The rule is conservative: whatever it cannot follow keeps the
//! clearing.

use super::fx::HashMap;
use crate::ir::*;

/// The largest block looked at, in bytes.
const MAX_BLOCK: i128 = 256;

/// Whether the block made by instruction `at` (the `pos`-th of `block`) is wholly written before it can be read.
pub fn written_before_read(f: &Func, defs: &[Option<usize>], block: &[usize], pos: usize) -> bool {
    let at = block[pos];
    let (Op::Alloc(n), Some(r)) = (&f.insts[at].op, f.insts[at].result) else {
        return false;
    };
    let constant = |v: Value| match defs[v.0 as usize].map(|d| &f.insts[d].op) {
        Some(Op::Const(_, Const::Int(k))) => Some(*k),
        _ => None,
    };
    let Some(size) = constant(*n).filter(|s| (1..=MAX_BLOCK).contains(s)) else {
        return false;
    };
    let mut written = vec![false; size as usize];
    // The block's address and what is a constant number of bytes from it.
    let mut derived: HashMap<Value, i128> = HashMap::default();
    derived.insert(r, 0);
    for &i in &block[pos + 1..] {
        if written.iter().all(|w| *w) {
            return true;
        }
        let inst = &f.insts[i];
        let range = |addr: Value, len: i128| {
            let o = *derived.get(&addr)?;
            (o >= 0 && len >= 0 && o + len <= size).then_some(o as usize..(o + len) as usize)
        };
        match &inst.op {
            Op::PtrAdd(a, k) if derived.contains_key(a) => match (constant(*k), inst.result) {
                (Some(k), Some(res)) => {
                    let o = derived[a] + k;
                    derived.insert(res, o);
                }
                _ => return false,
            },
            Op::Store(a, v) if derived.contains_key(a) && !derived.contains_key(v) => {
                let Some(range) = range(*a, f.ty(*v).size() as i128) else {
                    return false;
                };
                written[range].fill(true);
            }
            Op::MemCopy(d, s, len) if derived.contains_key(d) && !derived.contains_key(s) => {
                let Some(range) = constant(*len).and_then(|len| range(*d, len)) else {
                    return false;
                };
                written[range].fill(true);
            }
            Op::Load(ty, a) if derived.contains_key(a) => {
                match range(*a, ty.size() as i128) {
                    Some(range) if written[range.clone()].iter().all(|w| *w) => {}
                    _ => return false,
                }
            }
            // Anything else that is given the address may read it.
            op => {
                let mut hit = false;
                op.for_each_value(|v| hit |= derived.contains_key(&v));
                if hit {
                    return false;
                }
            }
        }
    }
    written.iter().all(|w| *w)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One block: `alloc 16`, then what `body` adds; gives whether the block needs no clearing.
    fn proven(body: impl FnOnce(&mut Func, Value) -> Vec<Inst>) -> bool {
        let mut f = Func::new("main", &[], IrTy::I64);
        let mut insts = Vec::new();
        let n = f.new_value(IrTy::I64);
        let p = f.new_value(IrTy::Ptr);
        let inst = |result, op| Inst {
            result,
            op,
            span: Span::new(0, 0),
        };
        insts.push(inst(Some(n), Op::Const(IrTy::I64, Const::Int(16))));
        insts.push(inst(Some(p), Op::Alloc(n)));
        insts.extend(body(&mut f, p));
        let block: Vec<usize> = (0..insts.len()).collect();
        f.insts = insts;
        f.blocks[0].insts = block.clone();
        written_before_read(&f, &f.defs(), &block, 1)
    }

    fn store(f: &mut Func, p: Value, at: i128) -> Vec<Inst> {
        let k = f.new_value(IrTy::I64);
        let q = f.new_value(IrTy::Ptr);
        [
            (Some(k), Op::Const(IrTy::I64, Const::Int(at))),
            (Some(q), Op::PtrAdd(p, k)),
            (None, Op::Store(q, k)),
        ]
        .into_iter()
        .map(|(result, op)| Inst {
            result,
            op,
            span: Span::new(0, 0),
        })
        .collect()
    }

    #[test]
    fn only_a_wholly_written_block_is_left_dirty() {
        assert!(proven(|f, p| {
            let mut a = store(f, p, 0);
            a.extend(store(f, p, 8));
            a
        }));
        // Half written, and then nothing.
        assert!(!proven(|f, p| store(f, p, 0)));
        // Read before the second half is written.
        assert!(!proven(|f, p| {
            let mut a = store(f, p, 0);
            let v = f.new_value(IrTy::I64);
            let q = f.new_value(IrTy::Ptr);
            let k = f.new_value(IrTy::I64);
            for (result, op) in [
                (Some(k), Op::Const(IrTy::I64, Const::Int(8))),
                (Some(q), Op::PtrAdd(p, k)),
                (Some(v), Op::Load(IrTy::I64, q)),
            ] {
                a.push(Inst {
                    result,
                    op,
                    span: Span::new(0, 0),
                });
            }
            a.extend(store(f, p, 8));
            a
        }));
    }
}
