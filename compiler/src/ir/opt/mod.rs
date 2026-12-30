//! The IR optimiser.
//!
//! The lowering is simple on purpose: every variable is a stack slot, every owner has a drop flag in a
//! slot, small library functions are real calls. These passes clean that up. Every pass works on one
//! [`Func`] (inlining on the whole module), keeps the IR valid, and keeps what the program does:
//! output, result, and the interpreter's leak, double-free and use-after-free checks.
//!
//! How to add a pass: write `fn run(f: &mut Func) -> bool` in its own file (true when it changed
//! something), call it from [`optimize_func`] in the right place, and add unit tests on hand-written
//! IR next to it. The differential tests (`lower/tests.rs`, `opt/tests.rs`) run every program with and
//! without the pipeline and compare the results, so a wrong pass shows up there. In debug and test
//! builds the verifier runs after every pass.

#![allow(clippy::needless_range_loop)]

mod bce;
mod byvalue;
mod cache;
mod cfg;
mod constdata;
mod consttable;
mod cse;
mod dce;
mod demand;
mod devirt;
mod divconst;
mod dom;
mod fill;
mod fneg;
pub mod frozen;
pub(crate) mod fx;
mod heapcalls;
mod ifconv;
mod initproof;
mod inline;
mod ivopt;
mod ivtest;
pub use inline::is_cold;
mod layout;
mod licm;
mod loops;
mod marks;
pub mod osr;
mod peel;
mod promote;
/// Promotion on its own, for the native backends' tests of what it makes.
#[cfg(test)]
pub(crate) use promote::run as promote_only;
mod rangecheck;
mod ranges;
mod sccp;
mod scratch;
mod split;
mod stats;
mod tailrec;
#[cfg(test)]
mod tests;
mod thread;
mod undo;
mod unroll;
mod vectorise;

pub use bce::{kept_check_places, kept_checks};
pub use fill::{fill_loops, filled_slots, FillLoop};
pub use fx::{HashMap as FxHashMap, HashSet as FxHashSet};
pub use heapcalls::{expand_heap, HEAP_FNS};
pub use inline::{calls, is_leaf};
pub use inline::{drop_idle_task_drain, prune};
pub use stats::{stats_of, Stats};

use super::*;

/// What the pipeline may do.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// 0: nothing. 1: the passes inside functions. 2: also inlining.
    pub level: u8,
    /// Passes may put new bytes in the module's static data. The tiered runtime says no: the code
    /// of both its tiers reads the one copy, made before this runs.
    pub new_data: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            level: 2,
            new_data: true,
        }
    }
}

/// Optimises a whole module in place.
pub fn optimize(m: &mut Module, opts: Options) {
    if opts.level == 0 {
        return;
    }
    drop_idle_task_drain(m);
    marks::run(m);
    bce::set_grow(Some(m));
    optimize_passes(m, opts);
    bce::set_grow(None);
}

fn optimize_passes(m: &mut Module, opts: Options) {
    // Divisions by constants become multiplications only after inlining: a callee's `n / 10` may
    // turn out to have a dividend known to be non-negative, which makes a cheaper sequence.
    let inlining = opts.level >= 2;
    for f in &mut m.funcs {
        frozen::mark(f);
    }
    for i in 0..m.funcs.len() {
        passes(&mut m.funcs[i], !inlining);
    }
    if inlining {
        inline::run(m);
        // Before `cache`, so that it does not copy slots around calls that no longer get them.
        byvalue::run(m);
        cache::run(m);
        for i in 0..m.funcs.len() {
            passes(&mut m.funcs[i], true);
        }
        // Pointers to functions that the inlining made visible: call them directly and inline those.
        if devirt::run(m) {
            inline::run(m);
            for i in 0..m.funcs.len() {
                passes(&mut m.funcs[i], true);
            }
        }
        if opts.new_data {
            for i in consttable::run(m) {
                passes(&mut m.funcs[i], true);
            }
        }
        if constdata::run(m) {
            for i in 0..m.funcs.len() {
                passes(&mut m.funcs[i], true);
            }
        }
    }
    if opts.level >= 2 {
        // What a call may skip is read off the functions before the tail-call pass changes their entry.
        let exits: Vec<Option<peel::Exit>> = m.funcs.iter().map(peel::analyze).collect();
        // Only a function that calls itself twice or more (a tree of calls) gains from a copy of itself.
        let tree: Vec<bool> = m
            .funcs
            .iter()
            .enumerate()
            .map(|(i, f)| inline::self_calls(f, FuncId(i as u32)) >= 2)
            .collect();
        for i in 0..m.funcs.len() {
            let me = FuncId(i as u32);
            let mut changed = tailrec::run(&mut m.funcs[i], me);
            if let Some(exit) = &exits[i] {
                changed |= peel::apply(&mut m.funcs[i], me, exit);
            }
            if tree[i] {
                changed |= inline::recursive_once(&mut m.funcs[i], me);
            }
            if changed {
                // A tail call turned into a loop passes new arguments each time round: the marks are about one call.
                m.funcs[i].frozen.clear();
                optimize_func(&mut m.funcs[i]);
            }
        }
    }
    // Last of all: the algebra in the passes above would turn `(x + 2) - 2` back into `x`.
    for f in &mut m.funcs {
        step(f, "undo", undo::run);
    }
    check_module(m, "the pipeline");
}

pub use inline::set_profile;

/// The passes that work inside one function, repeated until nothing changes (at most a few rounds).
pub fn optimize_func(f: &mut Func) {
    passes(f, true);
}

fn passes(f: &mut Func, divs: bool) {
    // What the passes look at besides the function: which run, and the list's growth routine.
    let grow = bce::grow().map_or(0, |g| g + 1).to_le_bytes();
    let context = [u8::from(divs), grow[0], grow[1], grow[2], grow[3]];
    crate::mircache::memo(f, &context, |f| run_passes(f, divs));
}

fn run_passes(f: &mut Func, divs: bool) {
    rounds(f, divs);
    // After inlining, once: the copies it makes must not be unrolled again.
    if divs {
        // The vectoriser goes first: the unroller must leave the loops it made.
        let vectorised = step(f, "vectorise", vectorise::run);
        let unrolled = step(f, "unroll", unroll::run);
        if vectorised || unrolled {
            rounds(f, divs);
        }
    }
    // After the unrolling, which needs the counter the loop test reads.
    if divs && step(f, "ivtest", ivtest::run) {
        rounds(f, divs);
    }
    // Last, because every pass above is free to renumber and reorder blocks.
    step(f, "layout", layout::run);
}

fn rounds(f: &mut Func, divs: bool) {
    for _ in 0..6 {
        let mut changed = false;
        changed |= step(f, "simplify", cfg::run);
        changed |= step(f, "dce", dce::run);
        changed |= step(f, "scratch", scratch::run);
        changed |= step(f, "promote", promote::run);
        changed |= step(f, "split", split::run);
        changed |= step(f, "sccp", sccp::run);
        changed |= step(f, "ranges", ranges::run);
        changed |= step(f, "demand", demand::run);
        if divs {
            changed |= step(f, "divconst", divconst::run);
        }
        changed |= step(f, "fneg", fneg::run);
        changed |= step(f, "cse", cse::run);
        changed |= step(f, "licm", licm::run);
        changed |= step(f, "ivopt", ivopt::run);
        if divs {
            changed |= step(f, "bce", bce::run);
            changed |= step(f, "thread", thread::run);
            changed |= step(f, "ifconv", ifconv::run);
            changed |= step(f, "rangecheck", rangecheck::run);
        }
        changed |= step(f, "simplify", cfg::run);
        changed |= step(f, "dce", dce::run);
        if !changed {
            break;
        }
    }
}

/// What the baseline tier of the tiered runtime does to the IR before compiling it: locals become values
/// (so they can live in registers) and what nothing reads goes. Both are a small part of a full
/// optimisation and take well under a millisecond on the benchmark programs.
pub fn baseline(m: &mut Module) {
    for f in &mut m.funcs {
        promote::run(f);
        dce::run(f);
    }
}

/// Per pass: its name, the time spent in it and how often it ran.
pub type PassTimes = Vec<(&'static str, std::time::Duration, u32)>;

thread_local! {
    static PASS_TIMES: std::cell::RefCell<Option<PassTimes>> =
        const { std::cell::RefCell::new(None) };
}

/// Starts counting the time spent in each optimiser pass (for `pelago build --timings`).
pub fn time_passes() {
    PASS_TIMES.with(|t| *t.borrow_mut() = Some(Vec::new()));
}

/// The time and number of runs per pass since `time_passes`, slowest first.
pub fn pass_times() -> PassTimes {
    let mut v = PASS_TIMES
        .with(|t| t.borrow_mut().take())
        .unwrap_or_default();
    v.sort_by_key(|&(_, d, _)| std::cmp::Reverse(d));
    v
}

fn step(f: &mut Func, name: &'static str, pass: fn(&mut Func) -> bool) -> bool {
    let timed = PASS_TIMES.with(|t| t.borrow().is_some());
    let start = timed.then(std::time::Instant::now);
    let changed = pass(f);
    if let Some(start) = start {
        let d = start.elapsed();
        PASS_TIMES.with(|t| {
            if let Some(v) = t.borrow_mut().as_mut() {
                match v.iter_mut().find(|e| e.0 == name) {
                    Some(e) => {
                        e.1 += d;
                        e.2 += 1;
                    }
                    None => v.push((name, d, 1)),
                }
            }
        });
    }
    if changed && !f.frozen.is_empty() {
        // A pass may delete or rewrite a marked load: its mark goes with it.
        let placed: std::collections::HashSet<usize> = f
            .blocks
            .iter()
            .flat_map(|b| b.insts.iter().copied())
            .collect();
        let insts = &f.insts;
        f.frozen
            .retain(|i| placed.contains(i) && matches!(insts[*i].op, Op::Load(..)));
    }
    #[cfg(debug_assertions)]
    if changed {
        let errs = verify_func(f);
        assert!(
            errs.is_empty(),
            "pass `{name}` broke `{}`: {errs:?}\n{}",
            f.name,
            print_func(f, None)
        );
    }
    let _ = name;
    changed
}

#[cfg(debug_assertions)]
fn check_module(m: &Module, what: &str) {
    let errs = verify_module(m);
    assert!(errs.is_empty(), "{what} broke the module: {errs:?}");
}

#[cfg(not(debug_assertions))]
fn check_module(_m: &Module, _what: &str) {}

// ---- Shared helpers ------------------------------------------------------------------------------------

impl Op {
    /// Calls `f` on every value the operation reads.
    pub fn for_each_value(&self, mut f: impl FnMut(Value)) {
        match self {
            Op::Const(..)
            | Op::Slot(..)
            | Op::DataAddr(_)
            | Op::ForeignAddr(_)
            | Op::FuncAddr(_) => {}
            Op::Asm(_, p) => f(*p),
            Op::Bin(_, a, b)
            | Op::Checked(_, _, a, b)
            | Op::Cmp(_, a, b)
            | Op::VBin(_, a, b)
            | Op::PtrAdd(a, b)
            | Op::ScanSet(a, b)
            | Op::VecWide(_, a, b)
            | Op::Print(a, b)
            | Op::Realloc(a, b)
            | Op::CtxSwitch(a, b)
            | Op::Store(a, b) => {
                f(*a);
                f(*b);
            }
            Op::CtxInit(a, b, c, d) => {
                f(*a);
                f(*b);
                f(*c);
                f(*d);
            }
            Op::Os(k, a, b, c) => {
                let all = [*a, *b, *c];
                all[..k.arity()].iter().for_each(|v| f(*v));
            }
            Op::Neg(a)
            | Op::FUn(_, a)
            | Op::Bits(_, a)
            | Op::Scan(_, a)
            | Op::Not(a)
            | Op::VUn(_, a)
            | Op::Cast(_, a, _)
            | Op::Load(_, a)
            | Op::Alloc(a)
            | Op::Free(a, _) => f(*a),
            Op::CheckedIf(_, _, test, a, b) => {
                test.for_each_value(&mut f);
                f(*a);
                f(*b);
            }
            Op::Select(a, b, c) | Op::Fma(a, b, c) | Op::MemCopy(a, b, c) => {
                f(*a);
                f(*b);
                f(*c);
            }
            Op::Call(_, args) => args.iter().for_each(|v| f(*v)),
            Op::CallPtr(_, _, p, args) => {
                f(*p);
                args.iter().for_each(|v| f(*v));
            }
            Op::CallForeign(_, args) => args.iter().for_each(|v| f(*v)),
        }
    }

    /// Replaces every value the operation reads.
    pub fn map_values(&mut self, mut f: impl FnMut(Value) -> Value) {
        match self {
            Op::Const(..)
            | Op::Slot(..)
            | Op::DataAddr(_)
            | Op::ForeignAddr(_)
            | Op::FuncAddr(_) => {}
            Op::Asm(_, p) => *p = f(*p),
            Op::Bin(_, a, b)
            | Op::Checked(_, _, a, b)
            | Op::Cmp(_, a, b)
            | Op::VBin(_, a, b)
            | Op::PtrAdd(a, b)
            | Op::ScanSet(a, b)
            | Op::VecWide(_, a, b)
            | Op::Print(a, b)
            | Op::Realloc(a, b)
            | Op::CtxSwitch(a, b)
            | Op::Store(a, b) => {
                *a = f(*a);
                *b = f(*b);
            }
            Op::CtxInit(a, b, c, d) => {
                *a = f(*a);
                *b = f(*b);
                *c = f(*c);
                *d = f(*d);
            }
            Op::Os(_, a, b, c) => {
                *a = f(*a);
                *b = f(*b);
                *c = f(*c);
            }
            Op::Neg(a)
            | Op::FUn(_, a)
            | Op::Bits(_, a)
            | Op::Scan(_, a)
            | Op::Not(a)
            | Op::VUn(_, a)
            | Op::Cast(_, a, _)
            | Op::Load(_, a)
            | Op::Alloc(a)
            | Op::Free(a, _) => *a = f(*a),
            Op::CheckedIf(_, _, test, a, b) => {
                test.map_values(&mut f);
                *a = f(*a);
                *b = f(*b);
            }
            Op::Select(a, b, c) | Op::Fma(a, b, c) | Op::MemCopy(a, b, c) => {
                *a = f(*a);
                *b = f(*b);
                *c = f(*c);
            }
            Op::Call(_, args) => args.iter_mut().for_each(|v| *v = f(*v)),
            Op::CallPtr(_, _, p, args) => {
                *p = f(*p);
                args.iter_mut().for_each(|v| *v = f(*v));
            }
            Op::CallForeign(_, args) => args.iter_mut().for_each(|v| *v = f(*v)),
        }
    }

    /// Can the operation be removed when its result is not used? (It changes nothing and cannot stop.)
    pub fn is_pure(&self) -> bool {
        match self {
            Op::Const(..)
            | Op::Cmp(..)
            | Op::Select(..)
            | Op::Fma(..)
            | Op::Neg(_)
            | Op::FUn(..)
            | Op::Bits(..)
            | Op::Scan(..)
            | Op::ScanSet(..)
            | Op::Not(_)
            | Op::VUn(..)
            | Op::VBin(..)
            | Op::Cast(..)
            | Op::Slot(..)
            | Op::PtrAdd(..)
            | Op::DataAddr(_)
            | Op::ForeignAddr(_)
            | Op::FuncAddr(_)
            | Op::Load(..) => true,
            // Division can stop on zero; the rest of `Bin` cannot.
            Op::Bin(o, ..) => !matches!(o, BinOp::Div | BinOp::Rem | BinOp::UDiv | BinOp::URem),
            _ => false,
        }
    }
}

impl Term {
    pub fn for_each_value(&self, mut f: impl FnMut(Value)) {
        match self {
            Term::Jump(t) => t.args.iter().for_each(|v| f(*v)),
            Term::Branch(c, a, b) => {
                f(*c);
                a.args.iter().for_each(|v| f(*v));
                b.args.iter().for_each(|v| f(*v));
            }
            Term::Return(Some(v)) => f(*v),
            _ => {}
        }
    }

    pub fn map_values(&mut self, mut f: impl FnMut(Value) -> Value) {
        match self {
            Term::Jump(t) => t.args.iter_mut().for_each(|v| *v = f(*v)),
            Term::Branch(c, a, b) => {
                *c = f(*c);
                a.args.iter_mut().for_each(|v| *v = f(*v));
                b.args.iter_mut().for_each(|v| *v = f(*v));
            }
            Term::Return(Some(v)) => *v = f(*v),
            _ => {}
        }
    }

    pub fn targets_mut(&mut self) -> Vec<&mut Target> {
        match self {
            Term::Jump(t) => vec![t],
            Term::Branch(_, a, b) => vec![a, b],
            _ => Vec::new(),
        }
    }
}

impl Func {
    /// Replaces every use of the values in `map` (following chains) in all instructions and
    /// terminators.
    pub fn replace_uses<S: std::hash::BuildHasher>(
        &mut self,
        map: &std::collections::HashMap<Value, Value, S>,
    ) {
        if map.is_empty() {
            return;
        }
        let find = |mut v: Value| {
            let mut n = 0;
            while let Some(w) = map.get(&v) {
                v = *w;
                n += 1;
                if n > map.len() {
                    break;
                }
            }
            v
        };
        for i in &mut self.insts {
            i.op.map_values(find);
        }
        for b in &mut self.blocks {
            if let Some(t) = &mut b.term {
                t.map_values(find);
            }
        }
    }

    /// How many times each value is read.
    pub fn use_counts(&self) -> Vec<u32> {
        let mut n = vec![0u32; self.values.len()];
        for b in &self.blocks {
            for &i in &b.insts {
                self.insts[i].op.for_each_value(|v| n[v.0 as usize] += 1);
            }
            if let Some(t) = &b.term {
                t.for_each_value(|v| n[v.0 as usize] += 1);
            }
        }
        n
    }

    /// The predecessors of every block (a block appears once per edge).
    pub fn predecessors(&self) -> Vec<Vec<BlockId>> {
        let mut p = vec![Vec::new(); self.blocks.len()];
        for i in 0..self.blocks.len() {
            for s in self.successors(BlockId(i as u32)) {
                p[s.0 as usize].push(BlockId(i as u32));
            }
        }
        p
    }

    /// May `op` be run where the program did not ask for it (hoisted out of a loop, or both sides of
    /// a branch at once)? A division stops on zero, and a shift on a count of the width or more, so a
    /// shift qualifies only when its count is a constant in range: the program's own test of the
    /// count may be what keeps it from running.
    pub fn may_speculate(&self, op: &Op, defs: &[Option<usize>]) -> bool {
        match op {
            Op::Bin(BinOp::Div | BinOp::Rem | BinOp::UDiv | BinOp::URem, ..) => false,
            Op::Bin(BinOp::Shl | BinOp::Shr | BinOp::UShr, a, k) => {
                let IrTy::Int(bits) = self.ty(*a) else {
                    return false;
                };
                defs[k.0 as usize].is_some_and(|d| {
                    matches!(self.insts[d].op, Op::Const(_, Const::Int(n)) if (0..i128::from(bits)).contains(&n))
                })
            }
            _ => true,
        }
    }

    /// The instruction that makes each value (`None` for parameters).
    pub fn defs(&self) -> Vec<Option<usize>> {
        let mut d = vec![None; self.values.len()];
        for b in &self.blocks {
            for &i in &b.insts {
                if let Some(r) = self.insts[i].result {
                    d[r.0 as usize] = Some(i);
                }
            }
        }
        d
    }
}
