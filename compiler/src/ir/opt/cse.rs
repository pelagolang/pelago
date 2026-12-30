//! Common subexpressions: when an operation is computed again on the same operands and an
//! earlier copy dominates it, the later one reuses the earlier result. `n % 10` and `n / 10` each
//! become a high multiply and shifts; after this pass they share the multiply.
//!
//! Only operations that depend on nothing but their operands are joined: arithmetic (checked or not),
//! comparisons, negation, casts and address arithmetic. Calls, slots and allocations are
//! never joined. A load is joined with an earlier load of the same address when nothing that may
//! write memory lies between them on the only way in (a block with one predecessor continues from it). Joining a checked operation is exact: the earlier copy dominates, so if the later
//! one would stop the program the earlier one already did. Equal constants count as the same
//! operand, so `mulhi x, 0x6666..` written twice with two constants is one operation. Also
//! `or x, x` and `and x, x` are `x`; so are `x + 0`, `x - 0`, `x * 1`, `x / 1`, `x | 0`, `x ^ 0` and `x << 0`
//! (checked or not), which the constants of inlined code and struct fields leave behind.

use super::dom::Dom;
use super::fx::HashMap;
use crate::ir::*;
use std::mem::{discriminant, Discriminant};
use std::ops::Range;

#[derive(Clone, PartialEq, Eq, Hash)]
enum Key {
    Bin(Discriminant<BinOp>, u64, u64),
    Checked(Discriminant<BinOp>, bool, u64, u64),
    Cmp(Discriminant<CmpOp>, u64, u64),
    Neg(u64),
    Not(u64),
    Cast(Discriminant<CastKind>, IrTy, u64),
    PtrAdd(u64, u64),
}

/// A constant, as something that can be a hash key.
type ConstKey = (IrTy, u8, i128);

fn const_key(ty: IrTy, c: Const) -> ConstKey {
    match c {
        Const::Int(n) => (ty, 0, n),
        Const::Float(x) => (ty, 1, x.to_bits() as i128),
        Const::Bool(b) => (ty, 2, b as i128),
    }
}

fn commutative(op: BinOp) -> bool {
    matches!(
        op,
        BinOp::Add | BinOp::Mul | BinOp::And | BinOp::Or | BinOp::Xor
    )
}

fn ordered(a: u64, b: u64) -> (u64, u64) {
    if a <= b {
        (a, b)
    } else {
        (b, a)
    }
}

pub fn run(f: &mut Func) -> bool {
    let dom = Dom::new(f);
    let defs = f.defs();
    // Operand identity: a constant is named by its value, anything else by its number.
    let mut consts: HashMap<ConstKey, u64> = HashMap::default();
    let mut name: Vec<u64> = (0..f.values.len() as u64).collect();
    for (v, d) in defs.iter().enumerate() {
        if let Some(d) = d {
            if let Op::Const(ty, c) = &f.insts[*d].op {
                let next = (1u64 << 40) + consts.len() as u64;
                name[v] = *consts.entry(const_key(*ty, *c)).or_insert(next);
            }
        }
    }
    // The value of each integer constant.
    let mut cval: Vec<Option<i128>> = vec![None; f.values.len()];
    for (v, d) in defs.iter().enumerate() {
        if let Some(Op::Const(IrTy::Int(_), Const::Int(n))) = d.map(|d| &f.insts[d].op) {
            cval[v] = Some(*n);
        }
    }
    let mut rep: HashMap<Value, Value> = HashMap::default();
    let mut gone: Vec<usize> = Vec::new();
    // The earlier copies of each operation, each with the range of blocks it dominates. A copy is
    // only added where none dominates, so the ranges are apart and sorted by where they start.
    let mut seen: HashMap<Key, Vec<(Range<u32>, Value)>> = HashMap::default();
    // The loads whose value is still known: a block with one way in starts with what that way
    // ended with; any instruction that may write memory forgets them all.
    let preds = f.predecessors();
    let mut loads_out: Vec<Option<HashMap<(u64, IrTy), Value>>> = vec![None; f.blocks.len()];
    for &b in &dom.rpo {
        let mut loads: HashMap<(u64, IrTy), Value> = match preds[b.0 as usize].as_slice() {
            [p] => loads_out[p.0 as usize].clone().unwrap_or_default(),
            _ => HashMap::default(),
        };
        for pos in 0..f.blocks[b.0 as usize].insts.len() {
            let ii = f.blocks[b.0 as usize].insts[pos];
            if writes_memory(&f.insts[ii].op) {
                loads.clear();
            }
            let Some(r) = f.insts[ii].result else {
                continue;
            };
            if let Op::Load(ty, a) = &f.insts[ii].op {
                let a = get_name(*a, &rep, &name);
                match loads.get(&(a, *ty)) {
                    Some(&w) => {
                        rep.insert(r, w);
                        gone.push(ii);
                    }
                    None => {
                        loads.insert((a, *ty), r);
                    }
                }
                continue;
            }
            let get = |v: Value, rep: &HashMap<Value, Value>| {
                let v = *rep.get(&v).unwrap_or(&v);
                (v, name[v.0 as usize])
            };
            if let Op::Bin(o, a, c) | Op::Checked(o, _, a, c) = &f.insts[ii].op {
                let (a, c) = (get(*a, &rep).0, get(*c, &rep).0);
                let (ka, kc) = (cval[a.0 as usize], cval[c.0 as usize]);
                let same = match o {
                    BinOp::Add | BinOp::Or | BinOp::Xor if ka == Some(0) => Some(c),
                    BinOp::Add
                    | BinOp::Sub
                    | BinOp::Or
                    | BinOp::Xor
                    | BinOp::Shl
                    | BinOp::Shr
                    | BinOp::UShr
                        if kc == Some(0) =>
                    {
                        Some(a)
                    }
                    BinOp::Mul if ka == Some(1) => Some(c),
                    BinOp::Mul | BinOp::Div | BinOp::UDiv if kc == Some(1) => Some(a),
                    _ => None,
                };
                if let Some(w) = same {
                    rep.insert(r, w);
                    gone.push(ii);
                    continue;
                }
            }
            let key = match &f.insts[ii].op {
                Op::Bin(o, a, c) => {
                    let ((a, na), (c, nc)) = (get(*a, &rep), get(*c, &rep));
                    if a == c && matches!(o, BinOp::And | BinOp::Or) {
                        rep.insert(r, a);
                        gone.push(ii);
                        continue;
                    }
                    let (x, y) = if commutative(*o) {
                        ordered(na, nc)
                    } else {
                        (na, nc)
                    };
                    Key::Bin(discriminant(o), x, y)
                }
                Op::Checked(o, s, a, c) => {
                    let ((_, na), (_, nc)) = (get(*a, &rep), get(*c, &rep));
                    let (x, y) = if commutative(*o) {
                        ordered(na, nc)
                    } else {
                        (na, nc)
                    };
                    Key::Checked(discriminant(o), *s, x, y)
                }
                Op::Cmp(o, a, c) => {
                    let ((_, na), (_, nc)) = (get(*a, &rep), get(*c, &rep));
                    let (x, y) = if matches!(o, CmpOp::Eq | CmpOp::Ne) {
                        ordered(na, nc)
                    } else {
                        (na, nc)
                    };
                    Key::Cmp(discriminant(o), x, y)
                }
                Op::Neg(a) => Key::Neg(get(*a, &rep).1),
                Op::Not(a) => Key::Not(get(*a, &rep).1),
                Op::Cast(k, a, ty) => Key::Cast(discriminant(k), *ty, get(*a, &rep).1),
                Op::PtrAdd(a, c) => Key::PtrAdd(get(*a, &rep).1, get(*c, &rep).1),
                _ => continue,
            };
            let list = seen.entry(key).or_default();
            // Searched, not scanned: a long function repeats one address in thousands of blocks.
            let here = dom.range(b);
            let at = list.partition_point(|(d, _)| d.start <= here.start);
            match list[..at].last() {
                Some((d, w)) if d.contains(&here.start) => {
                    rep.insert(r, *w);
                    gone.push(ii);
                }
                _ => list.insert(at, (here, r)),
            }
        }
        loads_out[b.0 as usize] = Some(loads);
    }
    if gone.is_empty() {
        return false;
    }
    f.replace_uses(&rep);
    let gone_set: std::collections::HashSet<usize> = gone.into_iter().collect();
    for blk in &mut f.blocks {
        blk.insts.retain(|i| !gone_set.contains(i));
    }
    true
}

/// The name of an operand after replacements: a constant by its value, anything else by its number.
fn get_name(v: Value, rep: &HashMap<Value, Value>, name: &[u64]) -> u64 {
    let v = *rep.get(&v).unwrap_or(&v);
    name[v.0 as usize]
}

/// May the instruction change memory (or hand control to code that may)?
fn writes_memory(op: &Op) -> bool {
    matches!(
        op,
        Op::Store(..)
            | Op::Call(..)
            | Op::CallPtr(..)
            | Op::CallForeign(..)
            | Op::MemCopy(..)
            | Op::VecWide(..)
            | Op::Alloc(_)
            | Op::Realloc(..)
            | Op::Os(..)
            | Op::Asm(..)
            | Op::Free(..)
            | Op::CtxInit(..)
            | Op::CtxSwitch(..)
            | Op::Print(..)
    )
}
