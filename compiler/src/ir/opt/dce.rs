//! Dead code: values nobody reads, stores into slots nobody reads, block parameters nobody reads.

use super::fx::HashSet;
use crate::ir::*;

pub fn run(f: &mut Func) -> bool {
    let mut changed = false;
    loop {
        let mut round = false;
        round |= dead_stores(f);
        round |= dead_insts(f);
        round |= dead_params(f);
        if !round {
            return changed;
        }
        changed = true;
    }
}

fn remove_insts(f: &mut Func, dead: &HashSet<usize>) {
    if dead.is_empty() {
        return;
    }
    for b in &mut f.blocks {
        b.insts.retain(|i| !dead.contains(i));
    }
}

/// Instructions that make a value nobody reads and change nothing. Removing one lowers the counts of
/// what it read, so a whole dead chain goes in one walk.
fn dead_insts(f: &mut Func) -> bool {
    let mut uses = f.use_counts();
    let defs = f.defs();
    let mut listed = vec![false; f.insts.len()];
    for b in &f.blocks {
        for &i in &b.insts {
            listed[i] = true;
        }
    }
    let removable = |i: usize, uses: &[u32]| {
        let inst = &f.insts[i];
        inst.result
            .is_some_and(|r| uses[r.0 as usize] == 0 && inst.op.is_pure())
    };
    let mut work: Vec<usize> = (0..f.insts.len())
        .filter(|&i| listed[i] && removable(i, &uses))
        .collect();
    let mut dead = HashSet::default();
    while let Some(i) = work.pop() {
        if !dead.insert(i) {
            continue;
        }
        f.insts[i].op.for_each_value(|v| {
            uses[v.0 as usize] -= 1;
            if let Some(d) = defs[v.0 as usize] {
                if listed[d] && removable(d, &uses) {
                    work.push(d);
                }
            }
        });
    }
    remove_insts(f, &dead);
    !dead.is_empty()
}

/// A slot that is only ever written: the stores and the slot go.
fn dead_stores(f: &mut Func) -> bool {
    let mut slots: Vec<Value> = Vec::new();
    for b in &f.blocks {
        for &i in &b.insts {
            if let (Op::Slot(..), Some(r)) = (&f.insts[i].op, f.insts[i].result) {
                slots.push(r);
            }
        }
    }
    if slots.is_empty() {
        return false;
    }
    let mut only_stored: HashSet<Value> = slots.iter().copied().collect();
    // Any use other than as the address of a store keeps the slot alive.
    for b in &f.blocks {
        for &i in &b.insts {
            match &f.insts[i].op {
                Op::Store(a, v) => {
                    // Storing the address itself somewhere lets it escape.
                    if only_stored.contains(v) {
                        only_stored.remove(v);
                    }
                    let _ = a;
                }
                op => op.for_each_value(|v| {
                    only_stored.remove(&v);
                }),
            }
        }
        if let Some(t) = &b.term {
            t.for_each_value(|v| {
                only_stored.remove(&v);
            });
        }
    }
    if only_stored.is_empty() {
        return false;
    }
    let mut dead = HashSet::default();
    for b in &f.blocks {
        for &i in &b.insts {
            match &f.insts[i].op {
                Op::Store(a, _) if only_stored.contains(a) => {
                    dead.insert(i);
                }
                Op::Slot(..) if f.insts[i].result.is_some_and(|r| only_stored.contains(&r)) => {
                    dead.insert(i);
                }
                _ => {}
            }
        }
    }
    remove_insts(f, &dead);
    !dead.is_empty()
}

/// Block parameters nobody reads: dropped together with the argument every jump passes for them.
/// A parameter only counts as read when something that matters reads it, so a counter that feeds
/// nothing but its own next value goes too.
fn dead_params(f: &mut Func) -> bool {
    let defs = f.defs();
    let mut param_of: Vec<Option<(usize, usize)>> = vec![None; f.values.len()];
    for (bi, b) in f.blocks.iter().enumerate() {
        for (i, p) in b.params.iter().enumerate() {
            param_of[p.0 as usize] = Some((bi, i));
        }
    }
    let mut live = vec![false; f.values.len()];
    let mut work: Vec<Value> = Vec::new();
    let mark = |v: Value, live: &mut Vec<bool>, work: &mut Vec<Value>| {
        if !live[v.0 as usize] {
            live[v.0 as usize] = true;
            work.push(v);
        }
    };
    for b in &f.blocks {
        for &i in &b.insts {
            let inst = &f.insts[i];
            if inst.result.is_none() || !inst.op.is_pure() {
                inst.op.for_each_value(|v| mark(v, &mut live, &mut work));
            }
        }
        match &b.term {
            Some(Term::Branch(c, ..)) => mark(*c, &mut live, &mut work),
            Some(Term::Return(Some(v))) => mark(*v, &mut live, &mut work),
            _ => {}
        }
    }
    // The jumps that reach each block, so a parameter's arguments are found without a search.
    let mut into: Vec<Vec<&[Value]>> = vec![Vec::new(); f.blocks.len()];
    for b in &f.blocks {
        match &b.term {
            Some(Term::Jump(t)) => into[t.block.0 as usize].push(&t.args),
            Some(Term::Branch(_, t, e)) => {
                into[t.block.0 as usize].push(&t.args);
                into[e.block.0 as usize].push(&e.args);
            }
            _ => {}
        }
    }
    while let Some(v) = work.pop() {
        if let Some(i) = defs[v.0 as usize] {
            f.insts[i]
                .op
                .for_each_value(|x| mark(x, &mut live, &mut work));
        } else if let Some((bi, idx)) = param_of[v.0 as usize] {
            for args in &into[bi] {
                mark(args[idx], &mut live, &mut work);
            }
        }
    }
    // Which parameters each block keeps, then one walk over the blocks and their jumps.
    let keep: Vec<Vec<bool>> = f
        .blocks
        .iter()
        .enumerate()
        .map(|(bi, b)| {
            b.params
                .iter()
                .map(|p| bi == 0 || live[p.0 as usize])
                .collect()
        })
        .collect();
    if keep.iter().all(|k| k.iter().all(|x| *x)) {
        return false;
    }
    let filter = |list: &mut Vec<Value>, keep: &[bool]| {
        let mut k = 0;
        list.retain(|_| {
            let r = keep.get(k).copied().unwrap_or(true);
            k += 1;
            r
        });
    };
    for (bi, b) in f.blocks.iter_mut().enumerate() {
        filter(&mut b.params, &keep[bi]);
        if let Some(t) = &mut b.term {
            for tg in t.targets_mut() {
                filter(&mut tg.args, &keep[tg.block.0 as usize]);
            }
        }
    }
    true
}
