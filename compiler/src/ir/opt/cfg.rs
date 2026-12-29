//! Simplify the control-flow graph: fold branches whose result is known without analysis, skip empty
//! blocks, merge a block into its only predecessor, drop blocks nobody can reach.

use super::fx::HashMap;
use crate::ir::*;

pub fn run(f: &mut Func) -> bool {
    let mut changed = false;
    loop {
        let mut round = false;
        round |= fold_branches(f);
        round |= skip_empty(f);
        round |= merge_blocks(f);
        let before = f.blocks.len();
        f.compact();
        round |= f.blocks.len() != before;
        if !round {
            return changed;
        }
        changed = true;
    }
}

/// `branch c, B(args), B(args)` is a jump; a branch on a constant is a jump too.
fn fold_branches(f: &mut Func) -> bool {
    let defs = f.defs();
    let mut changed = false;
    for bi in 0..f.blocks.len() {
        let Some(Term::Branch(c, a, b)) = f.blocks[bi].term.clone() else {
            continue;
        };
        let known = defs[c.0 as usize].and_then(|i| match f.insts[i].op {
            Op::Const(_, Const::Bool(v)) => Some(v),
            _ => None,
        });
        let pick = if a == b {
            Some(a)
        } else {
            known.map(|v| if v { a } else { b })
        };
        if let Some(t) = pick {
            f.blocks[bi].term = Some(Term::Jump(t));
            changed = true;
        }
    }
    changed
}

/// A block with no parameters and no instructions that only jumps on: its predecessors go straight
/// to its target. A chain of them is followed to its end in one pass over the terminators.
fn skip_empty(f: &mut Func) -> bool {
    // Where each empty block leads.
    let next: Vec<Option<Target>> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(bi, b)| match &b.term {
            Some(Term::Jump(t)) if bi > 0 && b.params.is_empty() && b.insts.is_empty() => {
                Some(t.clone())
            }
            _ => None,
        })
        .collect();
    // The last empty block of each chain; a chain that loops back on itself has none.
    let mut end: Vec<Option<usize>> = vec![None; next.len()];
    let mut walked = vec![false; next.len()];
    let mut path = Vec::new();
    for start in 0..next.len() {
        let mut b = start;
        while next[b].is_some() && !walked[b] {
            walked[b] = true;
            path.push(b);
            b = next[b].as_ref().map_or(b, |t| t.block.0 as usize);
        }
        let last = if next[b].is_some() {
            // Met before: by an earlier walk, whose answer holds, or by this one (a cycle).
            end[b]
        } else {
            path.last().copied()
        };
        for p in path.drain(..) {
            end[p] = last;
        }
    }
    let mut changed = false;
    for b in &mut f.blocks {
        let Some(term) = &mut b.term else { continue };
        for tg in term.targets_mut() {
            if let Some(t) = end[tg.block.0 as usize].and_then(|e| next[e].as_ref()) {
                *tg = t.clone();
                changed = true;
            }
        }
    }
    changed
}

/// `A: ... jump B(args)` where B has no other predecessor: B's code continues A. Merging keeps the
/// number of ways into every other block, so one count and one renaming serve all the merges.
fn merge_blocks(f: &mut Func) -> bool {
    let preds = f.predecessors();
    let mut map: HashMap<Value, Value> = HashMap::default();
    let mut changed = false;
    for ai in 0..f.blocks.len() {
        while let Some(Term::Jump(t)) = &f.blocks[ai].term {
            let bi = t.block.0 as usize;
            if bi == 0 || bi == ai || preds[bi].len() != 1 {
                break;
            }
            // Renamed as they go in, so that a chain of merges stays one step long.
            let args: Vec<Value> = t.args.iter().map(|a| *map.get(a).unwrap_or(a)).collect();
            let params = std::mem::take(&mut f.blocks[bi].params);
            map.extend(params.into_iter().zip(args));
            let insts = std::mem::take(&mut f.blocks[bi].insts);
            let term = f.blocks[bi].term.take();
            f.blocks[ai].insts.extend(insts);
            f.blocks[ai].term = term;
            changed = true;
        }
    }
    f.replace_uses(&map);
    changed
}
