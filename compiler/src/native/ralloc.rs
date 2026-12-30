//! The register allocator for the machine-level IR.
//!
//! It is the allocator of `regs.rs` (stage W3) made independent of the CPU: a target describes its
//! register file through [`Target`], and the allocator rewrites a [`MFunc`] in place so that no
//! virtual register is left.
//!
//! * **Ranges.** Liveness is the usual backward dataflow over the blocks ([`liveness`]); from it each
//!   register, virtual or physical, gets a list of half-open ranges of positions with holes. An
//!   instruction at index `i` reads at position `2i` and writes at `2i + 1`, so a `Def` may take
//!   the register of a `Use` that dies in the same instruction (an [`Role::EarlyDef`] begins at `2i`
//!   and may not).
//! * **Fixed registers.** A physical register named by an instruction has ranges like any other; a
//!   virtual register is never given a register while one of its ranges meets them.
//! * **Choosing.** Virtual registers are taken heaviest first (every read and write weighs `10^depth`
//!   of the loop it is in). A register costs: nothing when it is caller-saved and no call that
//!   destroys it lies inside the range; one store before and one load after each such call when it is
//!   (the value is split around the call, as `Alloc::across` does in `regs.rs`); two when it is
//!   callee-saved and no other value has paid for it yet (the save and restore of the prologue).
//!   Memory costs the weight of the register. The cheapest register is taken when it is no dearer
//!   than memory; copies to or from a register that is already placed lower the cost of that one.
//! * **Rewriting.** A register in memory has a spill slot; each instruction that reads it reloads it
//!   into a scratch register of the target, and each that writes it stores it after. `COPY` and
//!   `PARCOPY` become moves, loads, stores and `lea`s in an order that reads every source before it is
//!   overwritten; a cycle goes through a scratch register. A copy from a register to itself is dropped.
//!
//! After allocation a block may have a reload between two branches; emitters walk the instructions in
//! order, so that is harmless, but [`verify`](super::mir::verify) is for code before allocation.

use super::mir::*;
use std::collections::HashMap;

/// What the allocator did, for tests and for `pelago mir`.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct Stats {
    /// Virtual registers kept in memory.
    pub spilled: usize,
    /// Virtual registers in a caller-saved register that are stored and loaded around a call.
    pub split_around_calls: usize,
    /// Copies that disappeared because source and destination share a register.
    pub copies_removed: usize,
}

/// Where a value is while moves are made.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Loc {
    Reg(PReg),
    Slot(FrameId, Class),
    Imm(i64),
    Addr(FrameId, i32),
}

struct Call {
    pos: u32,
    weight: u64,
    clobbers: RegSet,
    inst: usize,
}

fn add_range(r: &mut Vec<(u32, u32)>, from: u32, to: u32) {
    if from >= to {
        return;
    }
    match r.last_mut() {
        Some(l) if to >= l.0 => {
            l.0 = l.0.min(from);
            l.1 = l.1.max(to);
        }
        _ => r.push((from, to)),
    }
}

/// The register is written at `pos`: its first range begins there.
fn set_from(r: &mut Vec<(u32, u32)>, pos: u32) {
    match r.last_mut() {
        Some(l) if l.0 <= pos && pos < l.1 => l.0 = pos,
        // Never read: a one-position range, so nothing else is overwritten by the write.
        _ => r.push((pos, pos + 1)),
    }
}

/// Is any range of `a` over one of `taken`? `taken` is sorted and its ranges are disjoint.
fn overlaps(a: &[(u32, u32)], taken: &[(u32, u32)]) -> bool {
    a.iter().any(|&(from, to)| {
        let i = taken.partition_point(|x| x.1 <= from);
        i < taken.len() && taken[i].0 < to
    })
}

fn class_of_loc(t: &dyn Target, l: Loc) -> Class {
    match l {
        Loc::Reg(p) => t.regs()[p.0 as usize].class,
        Loc::Slot(_, c) => c,
        _ => Class::Int,
    }
}

/// The scratch registers of a class that a sequence of moves may use: not one the moves read or write,
/// and not one that holds something live across them. The first serves a move from memory to memory,
/// the last breaks a cycle; when only one is free they are the same.
fn free_scratch(t: &dyn Target, c: Class, avoid: RegSet) -> [PReg; 2] {
    let mut it = t.scratch(c).iter().copied().filter(|r| !avoid.contains(*r));
    match it.next() {
        Some(a) => [a, it.next().unwrap_or(a)],
        None => panic!("no scratch register of {c:?} is free for a parallel copy"),
    }
}

/// One move from `s` to `d`; a slot to a slot goes through the first scratch register.
fn emit_one(t: &dyn Target, d: Loc, s: Loc, avoid: RegSet, out: &mut Vec<MInst>) {
    // A slot knows whether it holds a float or a vector; the registers of both are the same.
    let c = match (d, s) {
        (Loc::Slot(_, c), _) | (_, Loc::Slot(_, c)) => c,
        _ => class_of_loc(t, d),
    };
    match (d, s) {
        (Loc::Reg(a), Loc::Reg(b)) => {
            if a != b {
                out.push(t.mov(c, a, b));
            }
        }
        (Loc::Reg(a), Loc::Slot(f, _)) => out.push(t.load(c, a, f)),
        (Loc::Slot(f, _), Loc::Reg(b)) => out.push(t.store(c, f, b)),
        (Loc::Slot(f1, _), Loc::Slot(f2, _)) => {
            if f1 != f2 {
                let s0 = free_scratch(t, c, avoid)[0];
                out.push(t.load(c, s0, f2));
                out.push(t.store(c, f1, s0));
            }
        }
        (Loc::Reg(a), Loc::Imm(n)) => out.push(t.mov_imm(a, n)),
        (Loc::Slot(f, _), Loc::Imm(n)) => {
            let s0 = free_scratch(t, c, avoid)[0];
            out.push(t.mov_imm(s0, n));
            out.push(t.store(c, f, s0));
        }
        (Loc::Reg(a), Loc::Addr(f, disp)) => out.push(t.lea(a, f, disp)),
        (Loc::Slot(f, _), Loc::Addr(g, disp)) => {
            let s0 = free_scratch(t, c, avoid)[0];
            out.push(t.lea(s0, g, disp));
            out.push(t.store(c, f, s0));
        }
        (d, s) => unreachable!("move {s:?} to {d:?}"),
    }
}

/// Makes all the moves `(to, from)` as if at once: a place that is both written and read is read
/// first. A cycle is broken with the second scratch register of its class.
fn emit_moves(t: &dyn Target, mut pend: Vec<(Loc, Loc)>, mut avoid: RegSet, out: &mut Vec<MInst>) {
    for (d, s) in &pend {
        for l in [d, s] {
            if let Loc::Reg(r) = l {
                avoid.insert(*r);
            }
        }
    }
    pend.retain(|(d, s)| d != s);
    while !pend.is_empty() {
        let ready = (0..pend.len()).find(|&i| {
            !pend
                .iter()
                .enumerate()
                .any(|(j, m)| j != i && m.1 == pend[i].0)
        });
        match ready {
            Some(i) => {
                let (d, s) = pend.remove(i);
                emit_one(t, d, s, avoid, out);
            }
            None => {
                let d0 = pend[0].0;
                let [first, last] = free_scratch(t, class_of_loc(t, d0), avoid);
                // With one register for both uses, a move through memory would overwrite the value set aside.
                assert!(
                    first != last
                        || pend
                            .iter()
                            .all(|(d, s)| matches!((d, s), (Loc::Reg(_), _) | (_, Loc::Reg(_)))),
                    "a cycle and a memory move share one scratch register"
                );
                let tmp = Loc::Reg(last);
                emit_one(t, tmp, d0, avoid, out);
                for m in pend.iter_mut().filter(|m| m.1 == d0) {
                    m.1 = tmp;
                }
            }
        }
    }
}

/// The calls whose position `p` and `p + 1` both lie in one range of the value.
fn crossing(ranges: &[(u32, u32)], calls: &[Call]) -> Vec<usize> {
    let mut out = Vec::new();
    for &(from, to) in ranges {
        let mut k = calls.partition_point(|c| c.pos < from);
        while k < calls.len() && calls[k].pos + 1 < to {
            out.push(k);
            k += 1;
        }
    }
    out
}

/// What the passes over the code learn: live ranges, weights, calls and copies.
struct Analysis {
    ranges: Vec<Vec<(u32, u32)>>,
    weight: Vec<u64>,
    /// The physical registers live after each instruction: a reload must not use them.
    live_phys: Vec<RegSet>,
    calls: Vec<Call>,
    hints: Vec<Vec<(Reg, u64)>>,
    /// Copies between two virtual registers: weight, destination, source.
    copies: Vec<(u64, u32, u32)>,
}

/// The natural loops of the function, one per header: the header and, for each block, whether it is in
/// the loop. A loop is the natural loop of a back edge (an edge to a block still on the depth-first
/// path), not a stretch of the layout: an out-of-line block that jumps back into the middle of a loop
/// (the slow path of a push) is no loop.
fn natural_loops(f: &MFunc) -> Vec<(usize, Vec<bool>)> {
    let nb = f.blocks.len();
    let succ: Vec<Vec<usize>> = (0..nb).map(|b| successors(f, b)).collect();
    let mut pred: Vec<Vec<usize>> = vec![Vec::new(); nb];
    for (b, ss) in succ.iter().enumerate() {
        for &s in ss {
            pred[s].push(b);
        }
    }
    // Back edges by an iterative depth-first search from the entry.
    let mut state = vec![0u8; nb]; // 0 new, 1 on the path, 2 done
    let mut back: Vec<(usize, usize)> = Vec::new();
    let mut stack: Vec<(usize, usize)> = vec![(0, 0)];
    state[0] = 1;
    while let Some(&mut (b, ref mut k)) = stack.last_mut() {
        if *k < succ[b].len() {
            let s = succ[b][*k];
            *k += 1;
            match state[s] {
                0 => {
                    state[s] = 1;
                    stack.push((s, 0));
                }
                1 => back.push((b, s)),
                _ => {}
            }
        } else {
            state[b] = 2;
            stack.pop();
        }
    }
    // The body of each header: the blocks that reach a tail of one of its back edges without passing it.
    let mut headers: Vec<usize> = back.iter().map(|e| e.1).collect();
    headers.sort_unstable();
    headers.dedup();
    let mut out = Vec::new();
    for h in headers {
        let mut inside = vec![false; nb];
        inside[h] = true;
        let mut work: Vec<usize> = Vec::new();
        for &(t, _) in back.iter().filter(|e| e.1 == h) {
            if !inside[t] {
                inside[t] = true;
                work.push(t);
            }
        }
        while let Some(b) = work.pop() {
            for &p in &pred[b] {
                if !inside[p] {
                    inside[p] = true;
                    work.push(p);
                }
            }
        }
        out.push((h, inside));
    }
    out
}

/// How many loops each block is in.
fn loop_depths(f: &MFunc) -> Vec<u32> {
    let mut depth = vec![0u32; f.blocks.len()];
    for (_, inside) in natural_loops(f) {
        for (b, d) in depth.iter_mut().enumerate() {
            if inside[b] {
                *d += 1;
            }
        }
    }
    depth
}

/// Values that live across a loop without being touched in it keep a register all the way round when
/// the loop has more values than registers, and a value the loop does use ends up in memory for it. So
/// when a loop has more values of a class than the target has registers for, the values it only passes
/// through are stored before it (on every edge into the header) and loaded after it (on a new block on
/// every edge that leaves it where they are still needed): they are dead inside the loop and their
/// registers are free for the values the loop works on. Returns the slots it made.
fn split_around_loops(f: &mut MFunc, t: &dyn Target, limit: usize) -> Vec<FrameId> {
    let mut made_slots = Vec::new();
    let nphys = t.regs().len();
    let mut loops = natural_loops(f);
    // The outermost first: a value unused in an outer loop is split there, once.
    loops.sort_by_key(|(_, inside)| std::cmp::Reverse(inside.iter().filter(|b| **b).count()));
    let nb_old = f.blocks.len();
    for (header, inside) in loops {
        if header == 0 {
            continue;
        }
        let nb = f.blocks.len();
        let inside_of = |b: usize| b < nb_old && inside[b];
        // What the loop touches, and what lives across it untouched.
        let nv = f.vclass.len();
        let mut touched = vec![false; nv];
        for b in (0..nb).filter(|b| inside_of(*b)) {
            for i in &f.blocks[b].insts {
                visit_regs(i, |r, _| {
                    if let Reg::Virt(v) = r {
                        touched[v as usize] = true;
                    }
                });
            }
        }
        let live = liveness(f, nphys);
        let through: Vec<usize> = (0..nv)
            .filter(|v| !touched[*v] && live.live_in[header].contains(nphys + v))
            .filter(|v| f.vclass[*v] != Class::Vec)
            .collect();
        if through.is_empty() {
            continue;
        }
        let mut split: Vec<usize> = Vec::new();
        for c in [Class::Int, Class::Float] {
            let regs = t.allocatable(c).len().min(limit);
            let busy = (0..nv).filter(|v| f.vclass[*v] == c && touched[*v]).count();
            let idle: Vec<usize> = through
                .iter()
                .copied()
                .filter(|v| f.vclass[*v] == c)
                .collect();
            if busy + idle.len() >= regs && !idle.is_empty() {
                split.extend(idle);
            }
        }
        if split.is_empty() {
            continue;
        }
        let slots: Vec<(usize, FrameId)> = split
            .iter()
            .map(|&v| {
                let c = f.vclass[v];
                (v, f.new_frame(c.size(), c.size(), FrameKind::Spill))
            })
            .collect();
        made_slots.extend(slots.iter().map(|s| s.1));
        // Stores before the loop: at the end of each block outside it that jumps to or falls into the header.
        let preds: Vec<usize> = (0..nb)
            .filter(|b| !inside_of(*b) && successors(f, *b).contains(&header))
            .collect();
        for p in preds {
            let insts = &mut f.blocks[p].insts;
            let mut at = insts.len();
            while at > 0 && insts[at - 1].flags.has(IFlags::BRANCH) {
                at -= 1;
            }
            for (k, (v, fr)) in slots.iter().enumerate() {
                let c = f.vclass[*v];
                let mut st = t.store(c, *fr, PReg(0));
                for o in &mut st.ops {
                    if let Operand::Reg(r, Role::Use) = o {
                        *r = Reg::Virt(*v as u32);
                    }
                }
                insts.insert(at + k, st);
            }
        }
        // Loads after the loop: a block on each edge that leaves it.
        let mut made: HashMap<(usize, usize), u32> = HashMap::new();
        for b in (0..nb).filter(|b| inside_of(*b)) {
            for s in successors(f, b) {
                if inside_of(s) || made.contains_key(&(b, s)) {
                    continue;
                }
                let needed: Vec<&(usize, FrameId)> = slots
                    .iter()
                    .filter(|(v, _)| live.live_in[s].contains(nphys + v))
                    .collect();
                if needed.is_empty() {
                    continue;
                }
                let e = f.new_block();
                for (v, fr) in needed {
                    let c = f.vclass[*v];
                    let mut ld = t.load(c, PReg(0), *fr);
                    for o in &mut ld.ops {
                        if let Operand::Reg(r, Role::Def) = o {
                            *r = Reg::Virt(*v as u32);
                        }
                    }
                    f.push(e, ld);
                }
                f.push(e, t.jump(s as u32));
                made.insert((b, s), e);
                // Send the edge there: the branches to `s` in `b`, or the fall-through.
                let blk = &mut f.blocks[b];
                let mut redirected = false;
                for i in &mut blk.insts {
                    if i.flags.has(IFlags::BRANCH) {
                        for o in &mut i.ops {
                            if let Operand::Block(x) = o {
                                if *x as usize == s {
                                    *x = e;
                                    redirected = true;
                                }
                            }
                        }
                    }
                }
                let falls = blk
                    .insts
                    .last()
                    .is_none_or(|i| !i.flags.has(IFlags::NOFALL));
                if falls && b + 1 == s {
                    blk.insts.push(t.jump(e));
                    redirected = true;
                }
                debug_assert!(redirected, "an edge out of a loop was not redirected");
            }
        }
    }
    made_slots
}

/// Whether `inst` only keeps a value that is in memory anyway: a store or load [`split_around_loops`] made for a
/// register that ended up in a slot of its own. That slot holds it all the way round the loop, so there is nothing to copy.
fn moves_a_spilled_value(inst: &MInst, split: &[FrameId], assign: &[Option<PReg>]) -> bool {
    let on_split_slot = inst
        .ops
        .iter()
        .any(|o| matches!(o, Operand::Mem { base: MemBase::Frame(fr), .. } if split.contains(fr)));
    on_split_slot
        && inst
            .ops
            .iter()
            .any(|o| matches!(o, Operand::Reg(Reg::Virt(v), _) if assign[*v as usize].is_none()))
}

fn analyse(f: &MFunc, nphys: usize) -> Analysis {
    let nv = f.vclass.len();
    let nb = f.blocks.len();
    // Positions, loop depths and weights.
    let mut start = vec![0u32; nb];
    let mut end = vec![0u32; nb];
    let mut at = 0u32;
    for (bi, b) in f.blocks.iter().enumerate() {
        start[bi] = at;
        at += 2 * b.insts.len() as u32;
        end[bi] = at;
    }
    let depth = loop_depths(f);
    let block_weight = |bi: usize| 10u64.pow(depth[bi].min(6));

    // Ranges (built from the last block to the first), weights, calls and copies.
    let live = liveness(f, nphys);
    let mut ranges: Vec<Vec<(u32, u32)>> = vec![Vec::new(); nphys + nv];
    let mut weight = vec![0u64; nv];
    // The physical registers live after each instruction: a reload must not use them.
    let ninst: usize = f.blocks.iter().map(|b| b.insts.len()).sum();
    let mut live_phys: Vec<RegSet> = vec![RegSet::default(); ninst];
    let mut calls: Vec<Call> = Vec::new();
    let mut copies: Vec<(u64, u32, u32)> = Vec::new();
    let mut hints: Vec<Vec<(Reg, u64)>> = vec![Vec::new(); nv];
    let first_inst: Vec<usize> = {
        let mut n = 0;
        f.blocks
            .iter()
            .map(|b| {
                n += b.insts.len();
                n - b.insts.len()
            })
            .collect()
    };
    for bi in (0..nb).rev() {
        let (bs, be) = (start[bi], end[bi]);
        let w = block_weight(bi);
        let mut now = live.live_end[bi].clone();
        for id in live.live_end[bi].iter() {
            add_range(&mut ranges[id], bs, be);
        }
        for (k, inst) in f.blocks[bi].insts.iter().enumerate().rev() {
            let p = bs + 2 * k as u32;
            // A branch: what its targets need is live up to here.
            if inst.flags.has(IFlags::BRANCH) {
                if inst.flags.has(IFlags::NOFALL) {
                    now = Bits::new(nphys + nv);
                }
                for o in &inst.ops {
                    if let Operand::Block(t) = o {
                        for id in live.live_in[*t as usize].iter() {
                            if !now.contains(id) {
                                add_range(&mut ranges[id], bs, p + 1);
                                now.insert(id);
                            }
                        }
                    }
                }
            } else if inst.flags.has(IFlags::NOFALL) {
                now = Bits::new(nphys + nv);
            }
            for id in now.iter().take_while(|id| *id < nphys) {
                live_phys[first_inst[bi] + k].insert(PReg(id as u8));
            }
            let (mut defs, mut uses) = (Vec::new(), Vec::new());
            let mut dying: Vec<Reg> = Vec::new();
            let mut results: Vec<Reg> = Vec::new();
            visit_regs(inst, |r, a| {
                let id = reg_id(r, nphys);
                match a {
                    Acc::Use => {
                        uses.push(id);
                        if !now.contains(id) {
                            dying.push(r);
                        }
                    }
                    Acc::Def => {
                        defs.push((id, p + 1));
                        results.push(r);
                    }
                    Acc::EarlyDef => defs.push((id, p)),
                }
            });
            // A result takes the register of an operand that dies here when it can: the operation then
            // works in place and no move is needed before or after it.
            if inst.op != COPY && inst.op != PARCOPY {
                for d in &results {
                    for u in &dying {
                        if let Reg::Virt(v) = d {
                            hints[*v as usize].push((*u, w));
                        }
                        if let Reg::Virt(v) = u {
                            hints[*v as usize].push((*d, w));
                        }
                    }
                }
            }
            for (id, pos) in defs {
                set_from(&mut ranges[id], pos);
                now.remove(id);
                if id >= nphys {
                    weight[id - nphys] += w;
                }
            }
            for id in uses {
                if !now.contains(id) {
                    add_range(&mut ranges[id], bs, p + 1);
                    now.insert(id);
                }
                if id >= nphys {
                    weight[id - nphys] += w;
                }
            }
            if inst.flags.has(IFlags::CALL) {
                let cold =
                    matches!(inst.ops.first(), Some(Operand::Sym(n)) if f.cold_syms.contains(n));
                calls.push(Call {
                    pos: p,
                    weight: if cold { 1 } else { w },
                    clobbers: inst.clobbers,
                    inst: first_inst[bi] + k,
                });
            }
            let pairs: Vec<(&Operand, &Operand)> = match inst.op {
                COPY => vec![(&inst.ops[0], &inst.ops[1])],
                PARCOPY => {
                    let n = inst.ops.len() / 2;
                    inst.ops[..n].iter().zip(&inst.ops[n..]).collect()
                }
                _ => Vec::new(),
            };
            for (d, s) in pairs {
                if let (Operand::Reg(d, _), Operand::Reg(s, _)) = (d, s) {
                    if let (Reg::Virt(a), Reg::Virt(b)) = (d, s) {
                        copies.push((w, *a, *b));
                    }
                    if let Reg::Virt(v) = d {
                        hints[*v as usize].push((*s, w));
                    }
                    if let Reg::Virt(v) = s {
                        hints[*v as usize].push((*d, w));
                    }
                }
            }
        }
    }
    for r in &mut ranges {
        r.reverse();
    }
    calls.sort_by_key(|c| c.pos);
    Analysis {
        ranges,
        weight,
        live_phys,
        calls,
        hints,
        copies,
    }
}

fn find(rep: &mut [u32], mut x: u32) -> u32 {
    while rep[x as usize] != x {
        rep[x as usize] = rep[rep[x as usize] as usize];
        x = rep[x as usize];
    }
    x
}

/// Joins virtual registers that a copy connects when their live ranges never meet (the copy is where
/// one ends and the other begins): they get one name, so they get one register and the copy goes.
/// Heaviest copies first. Returns whether anything was joined (the code is renamed then).
fn coalesce(f: &mut MFunc, nphys: usize, an: &Analysis) -> bool {
    let nv = f.vclass.len();
    let mut rep: Vec<u32> = (0..nv as u32).collect();
    let mut ranges: Vec<Vec<(u32, u32)>> = an.ranges[nphys..].to_vec();
    let mut copies = an.copies.clone();
    copies.sort_by_key(|c| (std::cmp::Reverse(c.0), c.1, c.2));
    let mut joined = false;
    for (_, a, b) in copies {
        if f.vclass[a as usize] != f.vclass[b as usize] {
            continue;
        }
        let (ra, rb) = (find(&mut rep, a), find(&mut rep, b));
        if ra == rb || overlaps(&ranges[ra as usize], &ranges[rb as usize]) {
            continue;
        }
        let (keep, gone) = (ra.min(rb), ra.max(rb));
        let mut g = std::mem::take(&mut ranges[gone as usize]);
        ranges[keep as usize].append(&mut g);
        ranges[keep as usize].sort_unstable();
        rep[gone as usize] = keep;
        joined = true;
    }
    if !joined {
        return false;
    }
    let mut root = |r: &mut Reg| {
        if let Reg::Virt(v) = *r {
            *r = Reg::Virt(find(&mut rep, v));
        }
    };
    for b in &mut f.blocks {
        for inst in &mut b.insts {
            for o in &mut inst.ops {
                match o {
                    Operand::Reg(r, _) => root(r),
                    Operand::Mem { base, index, .. } => {
                        if let MemBase::Reg(r) = base {
                            root(r);
                        }
                        if let Some((r, _)) = index {
                            root(r);
                        }
                    }
                    _ => {}
                }
            }
        }
        // A copy of a register to itself is gone.
        let old = std::mem::take(&mut b.insts);
        for inst in old {
            if inst.op == COPY && inst.ops[0] == inst.ops[1] {
                continue;
            }
            if inst.op == PARCOPY {
                let n = inst.ops.len() / 2;
                let pairs: Vec<(Reg, Operand)> = (0..n)
                    .filter(|&k| inst.ops[k] != inst.ops[n + k])
                    .map(|k| {
                        let Operand::Reg(d, _) = inst.ops[k] else {
                            unreachable!("a parallel copy writes registers")
                        };
                        (d, inst.ops[n + k].clone())
                    })
                    .collect();
                match pairs.len() {
                    0 => {}
                    1 => b.insts.push(MInst::copy(pairs[0].0, pairs[0].1.clone())),
                    _ if pairs.len() == n => b.insts.push(inst),
                    _ => b.insts.push(MInst::parcopy(pairs)),
                }
                continue;
            }
            b.insts.push(inst);
        }
    }
    true
}
/// Gives every virtual register of `f` a physical register or a slot and rewrites the code.
/// `limit` keeps only the first registers of each class (tests use it to force spills).
/// Turns `copy d, a; d op= b` into `copy d, b; d op= a` when `a` is read later and `b` is not, so that
/// the copy can disappear into `b`'s register ([`coalesce`]) and `a` stays where it is.
fn commute(f: &mut MFunc, t: &dyn Target) {
    let nphys = t.regs().len();
    let live = liveness(f, nphys);
    // Where a block-parameter copy sends each value: `d -> p` for every `p <- d`.
    let mut sent: HashMap<u32, u32> = HashMap::new();
    for i in f
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.op == PARCOPY)
    {
        let n = i.ops.len() / 2;
        for (d, s) in i.ops[..n].iter().zip(&i.ops[n..]) {
            if let (Operand::Reg(Reg::Virt(d), _), Operand::Reg(Reg::Virt(s), _)) = (d, s) {
                sent.insert(*s, *d);
            }
        }
    }
    // Through plain copies: a value that is a copy of a block parameter shares its register.
    let mut origin: HashMap<u32, u32> = HashMap::new();
    for i in f
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .filter(|i| i.op == COPY)
    {
        if let [Operand::Reg(Reg::Virt(d), _), Operand::Reg(Reg::Virt(s), _)] = i.ops[..] {
            origin.insert(d, s);
        }
    }
    let root = |mut v: u32| {
        for _ in 0..8 {
            match origin.get(&v) {
                Some(&s) => v = s,
                None => break,
            }
        }
        v
    };
    for bi in 0..f.blocks.len() {
        let mut now = live.live_end[bi].clone();
        let mut swaps = Vec::new();
        for (k, i) in f.blocks[bi].insts.iter().enumerate().rev() {
            if k > 0 && t.commutes(i) {
                let prev = &f.blocks[bi].insts[k - 1];
                if let (
                    true,
                    [Operand::Reg(Reg::Virt(d), Role::Def), Operand::Reg(Reg::Virt(a), Role::Use)],
                    [Operand::Reg(Reg::Virt(d2), Role::UseDef), Operand::Reg(Reg::Virt(b), Role::Use), ..],
                ) = (prev.op == COPY, &prev.ops[..], &i.ops[..])
                {
                    let (ia, ib) = (nphys + *a as usize, nphys + *b as usize);
                    // The one that is read later keeps its register; when neither is, the copy goes
                    // to the one the result is passed on to (`t = t + x` in a loop).
                    let keep_a = now.contains(ia) && !now.contains(ib);
                    let both_die = !now.contains(ia) && !now.contains(ib);
                    if d == d2
                        && a != b
                        && b != d
                        && (keep_a || (both_die && sent.get(d) == Some(&root(*b))))
                    {
                        swaps.push(k);
                    }
                }
            }
            step_back(i, &mut now, &live.live_in, nphys);
        }
        for k in swaps {
            let insts = &mut f.blocks[bi].insts;
            let (a, b) = (insts[k - 1].ops[1].clone(), insts[k].ops[1].clone());
            insts[k - 1].ops[1] = b;
            insts[k].ops[1] = a;
        }
    }
}

pub fn allocate(f: &mut MFunc, t: &dyn Target, limit: usize) -> Stats {
    commute(f, t);
    let split_slots = split_around_loops(f, t, limit);
    let nphys = t.regs().len();
    let nv = f.vclass.len();
    let nb = f.blocks.len();
    let mut stats = Stats::default();

    let mut an = analyse(f, nphys);
    if coalesce(f, nphys, &an) {
        an = analyse(f, nphys);
    }
    let Analysis {
        ranges,
        weight,
        live_phys,
        calls,
        hints,
        ..
    } = an;

    // Assignment, heaviest first.
    let mut occupied: Vec<Vec<(u32, u32)>> = ranges[..nphys].to_vec();
    let mut assign: Vec<Option<PReg>> = vec![None; nv];
    let mut slot: Vec<Option<FrameId>> = vec![None; nv];
    let mut used_callee = RegSet::default();
    let mut order: Vec<usize> = (0..nv).filter(|v| !ranges[nphys + v].is_empty()).collect();
    // Densest first: a short value that is used often beats a long one used as often, because the
    // long one blocks a register for longer.
    let len = |v: usize| -> u64 {
        ranges[nphys + v]
            .iter()
            .map(|r| u64::from(r.1 - r.0))
            .sum::<u64>()
            .max(1)
    };
    // The length counts with a root: a plain division starved the long invariants of an inner loop
    // (kostya_matmul, levenshtein), a plain weight starved the loop's temporaries.
    order.sort_by_key(|v| {
        let key = (weight[*v] as f64 * 4096.0 / (len(*v) as f64).powf(0.25)) as u64;
        (std::cmp::Reverse(key), *v)
    });
    let mut splits: Vec<(u32, PReg, Vec<usize>)> = Vec::new();
    for v in order {
        let c = f.vclass[v];
        let all = t.allocatable(c);
        let cands = &all[..all.len().min(limit)];
        let cross = crossing(&ranges[nphys + v], &calls);
        let mut best: Option<((i64, usize), u64, PReg)> = None;
        for &r in cands {
            if overlaps(&ranges[nphys + v], &occupied[r.0 as usize]) {
                continue;
            }
            let mut cost = 0u64;
            if t.regs()[r.0 as usize].callee_saved && !used_callee.contains(r) {
                cost += 2;
            }
            for &ci in &cross {
                if calls[ci].clobbers.contains(r) {
                    cost += 2 * calls[ci].weight;
                }
            }
            let bonus: u64 = hints[v]
                .iter()
                .filter(|(o, _)| match o {
                    Reg::Phys(p) => *p == r,
                    Reg::Virt(u) => assign[*u as usize] == Some(r),
                })
                .map(|(_, w)| *w)
                .sum();
            // On a tie the register that needs no stores around calls wins.
            let hits = cross
                .iter()
                .filter(|&&ci| calls[ci].clobbers.contains(r))
                .count();
            let key = (cost as i64 - bonus as i64, hits);
            if best.is_none_or(|(k, ..)| key < k) {
                best = Some((key, cost, r));
            }
        }
        match best {
            Some((_, cost, r)) if cost <= weight[v] => {
                assign[v] = Some(r);
                if t.regs()[r.0 as usize].callee_saved {
                    used_callee.insert(r);
                }
                for &rg in &ranges[nphys + v] {
                    let i = occupied[r.0 as usize].partition_point(|x| x.0 < rg.0);
                    occupied[r.0 as usize].insert(i, rg);
                }
                let hit: Vec<usize> = cross
                    .into_iter()
                    .filter(|&ci| calls[ci].clobbers.contains(r))
                    .collect();
                if !hit.is_empty() {
                    stats.split_around_calls += 1;
                    splits.push((v as u32, r, hit));
                }
            }
            _ => {
                slot[v] = Some(f.new_frame(c.size(), c.size(), FrameKind::Spill));
                stats.spilled += 1;
            }
        }
    }
    // An `asm` block destroys what it names, whatever the allocator put there: the prologue saves those.
    for b in &f.blocks {
        for i in b.insts.iter().filter(|i| i.flags.has(IFlags::CALL)) {
            for r in i.clobbers.iter() {
                if t.regs()[r.0 as usize].callee_saved {
                    used_callee.insert(r);
                }
            }
        }
    }
    f.used_callee_saved = used_callee;

    // The stores and loads around calls, by instruction.
    let mut home: HashMap<u32, FrameId> = HashMap::new();
    let mut around: HashMap<usize, Vec<(u32, PReg, FrameId)>> = HashMap::new();
    for (v, r, hit) in splits {
        let c = f.vclass[v as usize];
        let h = *home
            .entry(v)
            .or_insert_with(|| f.new_frame(c.size(), c.size(), FrameKind::Spill));
        for ci in hit {
            around.entry(calls[ci].inst).or_default().push((v, r, h));
        }
    }

    // Rewriting.
    let loc = |r: Reg, f: &MFunc| -> Loc {
        match r {
            Reg::Phys(p) => Loc::Reg(p),
            Reg::Virt(v) => match assign[v as usize] {
                Some(p) => Loc::Reg(p),
                None => Loc::Slot(
                    slot[v as usize].expect("a spilled register has a slot"),
                    f.vclass[v as usize],
                ),
            },
        }
    };
    let mut gidx = 0usize;
    for bi in 0..nb {
        let old = std::mem::take(&mut f.blocks[bi].insts);
        let mut out: Vec<MInst> = Vec::with_capacity(old.len());
        for inst in old {
            let idx = gidx;
            gidx += 1;
            if moves_a_spilled_value(&inst, &split_slots, &assign) {
                continue;
            }
            if inst.op == COPY || inst.op == PARCOPY {
                let n = if inst.op == COPY {
                    1
                } else {
                    inst.ops.len() / 2
                };
                let mut pend = Vec::new();
                for k in 0..n {
                    let (Operand::Reg(d, _), s) = (&inst.ops[k], &inst.ops[n + k]) else {
                        unreachable!("a copy writes a register")
                    };
                    let s = match s {
                        Operand::Reg(r, _) => loc(*r, f),
                        Operand::Imm(x) => Loc::Imm(*x),
                        Operand::Frame(id, disp) => Loc::Addr(*id, *disp),
                        o => unreachable!("copy from {o:?}"),
                    };
                    pend.push((loc(*d, f), s));
                }
                let total = pend.iter().filter(|(d, s)| d != s).count();
                let live = live_phys[idx];
                emit_moves(t, pend, live, &mut out);
                stats.copies_removed += n - total.min(n);
                continue;
            }
            let mut inst = inst;
            // Registers this instruction names, to keep the scratch registers off them.
            let mut busy: Vec<PReg> = live_phys[idx].iter().chain(inst.clobbers.iter()).collect();
            let mut spilled: Vec<(u32, bool, bool)> = Vec::new();
            visit_regs(&inst, |r, a| match r {
                Reg::Phys(p) => busy.push(p),
                Reg::Virt(v) => match assign[v as usize] {
                    Some(p) => busy.push(p),
                    None => {
                        let (u, d) = (a == Acc::Use, a != Acc::Use);
                        match spilled.iter_mut().find(|s| s.0 == v) {
                            Some(s) => {
                                s.1 |= u;
                                s.2 |= d;
                            }
                            None => spilled.push((v, u, d)),
                        }
                    }
                },
            });
            // A spilled integer that the instruction only reads, once, where the target takes a memory
            // operand, is read from its slot directly.
            let mut k = 0;
            while k < spilled.len() {
                let (v, used, defd) = spilled[k];
                if used && !defd && f.vclass[v as usize] == Class::Int {
                    let is_v = |r: &Reg| *r == Reg::Virt(v);
                    let at: Vec<usize> = (0..inst.ops.len())
                        .filter(|&i| matches!(&inst.ops[i], Operand::Reg(r, _) if is_v(r)))
                        .collect();
                    let in_mem = inst.ops.iter().any(|o| match o {
                        Operand::Mem { base, index, .. } => {
                            matches!(base, MemBase::Reg(r) if is_v(r))
                                || matches!(index, Some((r, _)) if is_v(r))
                        }
                        _ => false,
                    });
                    if at.len() == 1 && !in_mem && t.mem_operand(&inst, at[0]) {
                        let fr = slot[v as usize].expect("a spilled register has a slot");
                        inst.ops[at[0]] = Operand::Mem {
                            base: MemBase::Frame(fr),
                            index: None,
                            disp: 0,
                        };
                        spilled.remove(k);
                        continue;
                    }
                }
                k += 1;
            }
            let mut picked: Vec<(u32, PReg)> = Vec::new();
            let mut after: Vec<MInst> = Vec::new();
            if let Some(list) = around.get(&idx) {
                for &(v, r, h) in list {
                    let c = f.vclass[v as usize];
                    out.push(t.store(c, h, r));
                    after.push(t.load(c, r, h));
                }
            }
            for &(v, used, defd) in &spilled {
                let c = f.vclass[v as usize];
                let s = *t
                    .scratch(c)
                    .iter()
                    .find(|s| !busy.contains(s) && !picked.iter().any(|p| p.1 == **s))
                    .unwrap_or_else(|| {
                        panic!(
                            "mir `{}`: not enough scratch registers for {:?}",
                            f.name, inst
                        )
                    });
                picked.push((v, s));
                let fr = slot[v as usize].expect("a spilled register has a slot");
                // The store that ended the instruction before has left the value in this very
                // register: no need to read it back.
                if used && out.last() != Some(&t.store(c, fr, s)) {
                    out.push(t.load(c, s, fr));
                }
                if defd {
                    after.insert(0, t.store(c, fr, s));
                }
            }
            let map = |r: &mut Reg| {
                if let Reg::Virt(v) = *r {
                    *r = Reg::Phys(match assign[v as usize] {
                        Some(p) => p,
                        None => picked.iter().find(|p| p.0 == v).expect("picked").1,
                    });
                }
            };
            for o in &mut inst.ops {
                match o {
                    Operand::Reg(r, _) => map(r),
                    Operand::Mem { base, index, .. } => {
                        if let MemBase::Reg(b) = base {
                            map(b);
                        }
                        if let Some((x, _)) = index {
                            map(x);
                        }
                    }
                    _ => {}
                }
            }
            out.push(inst);
            out.extend(after);
        }
        f.blocks[bi].insts = out;
    }
    stats
}
