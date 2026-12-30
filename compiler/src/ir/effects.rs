//! `@noalloc`, `@nowait` and `@pure`: the check that a function and everything it calls never allocates or
//! frees, never waits, or never touches the outside world or shared state.
//!
//! It runs on the IR before optimisation, once for each promise the program makes. Calls through function values:
//! `apply(xs, f)` must be judged by the `f` that each caller passes, not by every function in the program.
//!
//! Each function gets a summary: what it does itself (`bad`), the calls it makes through a value that came
//! from its own parameters (`needs`), and the parameters it stores through (`writes`). A caller resolves
//! `needs` against what it passes. A closure is two words, code and environment, so a value is followed
//! through stack slots and loads. A function value that cannot be followed (kept in a list, a field of a
//! heap value or a module) may be any function of the program used as a value with the same IR signature.
//! Any other call through an address that cannot be followed fails.
//!
//! Blocks that can only end in a stop are not looked at: building a panic message may allocate.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::{Const, DynCall, Func, FuncId, Module, Op, Promise, Term, Value};
use crate::span::Span;

/// How deep a value may nest (slots inside slots, loads of loads) before it is given up as `Unknown`.
const DEPTH: usize = 6;
/// How many `needs` one function may carry before it is judged as calling something unknown.
const NEEDS: usize = 64;

/// What a value may be.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Atom {
    Unknown,
    /// Zero: the drop table of an environment on the stack. Calling it never happens.
    Null,
    Fn(FuncId),
    /// An address in a stack slot of the function being summed up.
    Slot(u32, i64),
    /// Parameter `.0`, loaded through at the offsets `.1`, then moved by `.2` bytes.
    Param(u32, Vec<i64>, i64),
    /// A slot of a callee, carried out to the caller with what it held: the words by offset, then the
    /// offset of the address itself.
    Obj(BTreeMap<i64, Set>, i64),
}

type Set = BTreeSet<Atom>;

fn one(a: Atom) -> Set {
    Set::from([a])
}

/// A call through a parameter: the code value and the arguments, in terms of the parameters.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
struct Need {
    code: Set,
    args: Vec<Set>,
    /// The location of the call (`Span::at`).
    at: u32,
    /// Set for the call of a function value: the function and instruction, which give its signature.
    origin: Option<(u32, u32)>,
}

/// Why a function is not `@noalloc`: the calls that lead there, then what it does.
#[derive(Clone, Debug)]
struct Bad {
    chain: Vec<(String, Span)>,
    what: &'static str,
    at: Span,
}

#[derive(Clone, Default)]
struct Summary {
    bad: Option<Bad>,
    needs: BTreeSet<Need>,
    writes: BTreeSet<u32>,
}

impl Summary {
    fn fail(&mut self, what: &'static str, at: Span, chain: Vec<(String, Span)>) {
        let shorter = self
            .bad
            .as_ref()
            .is_none_or(|b| chain.len() < b.chain.len());
        if shorter {
            self.bad = Some(Bad { chain, what, at });
        }
    }

    /// Whether `other` says more than `self` (the chain of an equal failure does not count).
    fn grew_from(&self, old: &Summary) -> bool {
        self.bad.is_some() != old.bad.is_some()
            || self.needs != old.needs
            || self.writes != old.writes
    }
}

/// The memory a function can see by offset: its stack slots, and what it stores through parameters.
#[derive(Default, PartialEq)]
struct Mem {
    slots: HashMap<u32, BTreeMap<i64, Set>>,
    params: HashMap<(u32, Vec<i64>, i64), Set>,
    /// Slots a callee wrote into: what they hold is not known.
    clobbered: BTreeSet<u32>,
}

struct Frame<'a> {
    f: &'a Func,
    vals: Vec<Set>,
    mem: Mem,
    /// The integer constants, by value number.
    ints: HashMap<Value, i64>,
    /// The promise being checked.
    promise: Promise,
    /// The fallbacks being looked through, so that they end.
    expanding: Vec<Fallback>,
}

type Signature = (Vec<super::IrTy>, super::IrTy);

impl Frame<'_> {
    fn get(&self, v: Value) -> Set {
        self.vals[v.0 as usize].clone()
    }

    /// The word at the address `a`.
    fn load(&self, a: &Atom) -> Set {
        match a {
            Atom::Slot(s, off) => {
                let mut out = self
                    .mem
                    .slots
                    .get(s)
                    .and_then(|m| m.get(off))
                    .cloned()
                    .unwrap_or_default();
                if self.mem.clobbered.contains(s) {
                    out.insert(Atom::Unknown);
                }
                out
            }
            Atom::Param(k, path, off) if path.len() < DEPTH => {
                let mut deeper = path.clone();
                deeper.push(*off);
                let mut out = one(Atom::Param(*k, deeper, 0));
                if let Some(s) = self.mem.params.get(&(*k, path.clone(), *off)) {
                    out.extend(s.iter().cloned());
                }
                out
            }
            Atom::Obj(words, off) => words
                .get(off)
                .cloned()
                .unwrap_or_else(|| one(Atom::Unknown)),
            Atom::Null => Set::new(),
            _ => one(Atom::Unknown),
        }
    }

    fn load_all(&self, addr: &Set) -> Set {
        addr.iter().flat_map(|a| self.load(a)).collect()
    }

    fn store(&mut self, addr: &Set, value: &Set, writes: &mut BTreeSet<u32>) {
        for a in addr {
            match a {
                Atom::Slot(s, off) => self
                    .mem
                    .slots
                    .entry(*s)
                    .or_default()
                    .entry(*off)
                    .or_default()
                    .extend(value.iter().cloned()),
                Atom::Param(k, path, off) => {
                    writes.insert(*k);
                    self.mem
                        .params
                        .entry((*k, path.clone(), *off))
                        .or_default()
                        .extend(value.iter().cloned());
                }
                _ => {}
            }
        }
    }

    /// `set` made free of this frame's slot numbers, to be put in a `Need`.
    fn export(&self, set: &Set, depth: usize) -> Set {
        set.iter()
            .map(|a| match a {
                Atom::Slot(s, off) if depth < DEPTH => {
                    let words = self.mem.slots.get(s).map_or_else(BTreeMap::new, |m| {
                        m.iter()
                            .map(|(at, v)| (*at, self.export(v, depth + 1)))
                            .collect()
                    });
                    Atom::Obj(words, *off)
                }
                Atom::Slot(..) => Atom::Unknown,
                a => a.clone(),
            })
            .collect()
    }

    /// A callee's `set` in this frame's terms, given what was passed to it.
    fn import(&self, set: &Set, args: &[Set], depth: usize) -> Set {
        let mut out = Set::new();
        for a in set {
            match a {
                Atom::Param(k, path, off) => {
                    let mut now = args.get(*k as usize).cloned().unwrap_or_default();
                    for step in path {
                        now = self.load_all(&moved(&now, *step));
                    }
                    out.extend(moved(&now, *off));
                }
                Atom::Obj(words, off) if depth < DEPTH => {
                    let words = words
                        .iter()
                        .map(|(at, v)| (*at, self.import(v, args, depth + 1)))
                        .collect();
                    out.insert(Atom::Obj(words, *off));
                }
                Atom::Obj(..) => {
                    out.insert(Atom::Unknown);
                }
                a => {
                    out.insert(a.clone());
                }
            }
        }
        out
    }
}

/// `set` moved by `by` bytes.
fn moved(set: &Set, by: i64) -> Set {
    set.iter()
        .map(|a| match a {
            Atom::Slot(s, off) => Atom::Slot(*s, off + by),
            Atom::Param(k, p, off) => Atom::Param(*k, p.clone(), off + by),
            Atom::Obj(w, off) => Atom::Obj(w.clone(), off + by),
            a => a.clone(),
        })
        .collect()
}

/// The blocks that can reach a return: the others only stop.
fn live_blocks(f: &Func) -> Vec<bool> {
    let succ = |t: &Term| match t {
        Term::Jump(a) => vec![a.block.0 as usize],
        Term::Branch(_, a, b) => vec![a.block.0 as usize, b.block.0 as usize],
        _ => Vec::new(),
    };
    let mut live: Vec<bool> = f
        .blocks
        .iter()
        .map(|b| matches!(b.term, Some(Term::Return(_))))
        .collect();
    loop {
        let mut grew = false;
        for (i, b) in f.blocks.iter().enumerate() {
            if !live[i]
                && b.term
                    .as_ref()
                    .is_some_and(|t| succ(t).iter().any(|&s| live[s]))
            {
                live[i] = true;
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    // A loop with no way out never stops either: look at it.
    for (i, b) in f.blocks.iter().enumerate() {
        if !live[i] && !matches!(b.term, Some(Term::Stop(..))) {
            let mut seen = BTreeSet::new();
            let mut todo = vec![i];
            let mut stops = false;
            while let Some(at) = todo.pop() {
                if seen.insert(at) {
                    match &f.blocks[at].term {
                        Some(Term::Stop(..)) => stops = true,
                        Some(t) => todo.extend(succ(t)),
                        None => {}
                    }
                }
            }
            live[i] = !stops;
        }
    }
    live
}

/// The summary of one function, given what is known about the others.
fn sum_up(m: &Module, promise: Promise, id: usize, all: &[Summary]) -> Summary {
    let f = &m.funcs[id];
    let mut fr = Frame {
        f,
        vals: vec![Set::new(); f.values.len()],
        mem: Mem::default(),
        expanding: Vec::new(),
        promise,
        ints: f
            .insts
            .iter()
            .filter_map(|i| match (&i.result, &i.op) {
                (Some(r), Op::Const(_, Const::Int(n))) => Some((*r, *n as i64)),
                _ => None,
            })
            .collect(),
    };
    // The runtime's own one-time set-up is not held against a caller that must not wait or share.
    if f.boundary && promise != Promise::NoAlloc {
        return Summary::default();
    }
    for (i, p) in f.blocks[0].params.iter().enumerate() {
        fr.vals[p.0 as usize] = one(Atom::Param(i as u32, Vec::new(), 0));
    }
    let live = live_blocks(f);
    let mut out = Summary::default();
    // Values and memory only grow, so this ends; the bound is a safety net.
    for _ in 0..32 {
        let before: usize = size(&fr);
        for (bi, block) in f.blocks.iter().enumerate() {
            if !live[bi] {
                continue;
            }
            for &i in &block.insts {
                let inst = &fr.f.insts[i];
                let at = inst.span;
                let result = step(m, &mut fr, (id, i), at, all, &mut out);
                if let Some(r) = inst.result {
                    fr.vals[r.0 as usize].extend(result);
                }
            }
            let targets = match &block.term {
                Some(Term::Jump(a)) => vec![a],
                Some(Term::Branch(_, a, b)) => vec![a, b],
                _ => Vec::new(),
            };
            for t in targets {
                let params = f.blocks[t.block.0 as usize].params.clone();
                for (p, a) in params.iter().zip(&t.args) {
                    let v = fr.get(*a);
                    fr.vals[p.0 as usize].extend(v);
                }
            }
        }
        if size(&fr) == before {
            return out;
        }
    }
    out.fail(
        "builds a value the compiler cannot follow",
        Span::default(),
        Vec::new(),
    );
    out
}

fn size(fr: &Frame) -> usize {
    let vals: usize = fr.vals.iter().map(Set::len).sum();
    let slots: usize = fr
        .mem
        .slots
        .values()
        .flat_map(|m| m.values())
        .map(Set::len)
        .sum();
    let params: usize = fr.mem.params.values().map(Set::len).sum();
    vals + slots + params + fr.mem.clobbered.len()
}

/// What `op` does that breaks the promise, if anything. Calls are judged by what they reach.
fn breaks(promise: Promise, op: &Op, mark: Option<DynCall>) -> Option<&'static str> {
    use super::OsKind as Os;
    let assumed = matches!(mark, Some(DynCall::Assumed(bits)) if bits & promise.bit() != 0);
    match (promise, op) {
        (Promise::NoAlloc, Op::Alloc(_)) => Some("allocates"),
        (Promise::NoAlloc, Op::Realloc(..)) => Some("grows a heap block"),
        (Promise::NoAlloc, Op::Free(..)) => Some("frees heap memory"),
        (_, Op::CallForeign(..)) if !assumed => Some("calls C code"),
        (_, Op::Os(Os::Syscall, ..)) => Some("makes a raw system call"),
        // What it does cannot be read off the IR.
        (_, Op::Asm(..)) => Some("has an `asm` block"),
        (Promise::NoWait | Promise::Pure, Op::Print(..)) => Some("prints"),
        (Promise::NoWait, Op::Os(Os::Sleep, ..)) => Some("sleeps"),
        (Promise::NoWait, Op::Os(Os::FutexWait, ..)) => Some("waits for another thread"),
        (Promise::NoWait, Op::CtxSwitch(..)) => Some("lets another task run"),
        (
            Promise::NoWait,
            Op::Os(Os::Write | Os::Read | Os::Open | Os::Close | Os::Fs | Os::Dents | Os::Io, ..),
        ) => Some("waits for a file or the console"),
        (Promise::Pure, Op::Os(Os::Clock, ..)) => Some("reads the clock"),
        (Promise::Pure, Op::Os(Os::Random, ..)) => Some("reads random bytes"),
        (Promise::Pure, Op::Os(Os::AtomicCas | Os::AtomicAdd | Os::AtomicSwap, ..)) => {
            Some("uses an atomic or a lock")
        }
        (
            Promise::Pure,
            Op::Os(Os::ThreadStart | Os::FutexWait | Os::FutexWake, ..)
            | Op::CtxInit(..)
            | Op::CtxSwitch(..),
        ) => Some("works with tasks or threads"),
        (
            Promise::Pure,
            Op::Os(
                Os::Write
                | Os::Read
                | Os::Open
                | Os::Close
                | Os::Fs
                | Os::Dents
                | Os::Io
                | Os::Exit
                | Os::Sleep
                | Os::Argv,
                ..,
            ),
        ) => Some("does I/O"),
        (Promise::Pure, _) if mark == Some(DynCall::ModuleVar) => {
            Some("reads or writes a module `var`")
        }
        _ => None,
    }
}

/// Runs one instruction over the abstract values.
fn step(
    m: &Module,
    fr: &mut Frame,
    (id, inst): (usize, usize),
    at: Span,
    all: &[Summary],
    out: &mut Summary,
) -> Set {
    let func = fr.f;
    let op = &func.insts[inst].op;
    let mark = func.dyn_calls.get(&inst).copied();
    if let Some(what) = breaks(fr.promise, op, mark) {
        out.fail(what, at, Vec::new());
    }
    match op {
        Op::Const(_, Const::Int(0)) => one(Atom::Null),
        Op::Const(..) => Set::new(),
        Op::FuncAddr(f) => one(Atom::Fn(*f)),
        // The instruction's number names the slot.
        Op::Slot(..) => one(Atom::Slot(inst as u32, 0)),
        Op::PtrAdd(p, by) => match fr.ints.get(by) {
            Some(&n) => moved(&fr.get(*p), n),
            None => one(Atom::Unknown),
        },
        Op::Cast(_, v, _) => fr.get(*v),
        Op::Select(_, a, b) => fr.get(*a).union(&fr.get(*b)).cloned().collect(),
        Op::Load(_, p) => fr.load_all(&fr.get(*p)),
        Op::Store(p, v) => {
            let (p, v) = (fr.get(*p), fr.get(*v));
            fr.store(&p, &v, &mut out.writes);
            Set::new()
        }
        Op::MemCopy(dst, src, n) => {
            let (dst, src) = (fr.get(*dst), fr.get(*src));
            let len = fr.ints.get(n).copied();
            // Word by word; an unknown or long copy gives up on what was moved.
            match len {
                Some(len) if len <= 256 => {
                    for off in (0..len).step_by(8) {
                        let v = fr.load_all(&moved(&src, off));
                        fr.store(&moved(&dst, off), &v, &mut out.writes);
                    }
                }
                _ => fr.store(&dst, &one(Atom::Unknown), &mut out.writes),
            }
            Set::new()
        }
        Op::Alloc(_) | Op::Realloc(..) => one(Atom::Unknown),
        Op::Free(..) => Set::new(),
        Op::CallForeign(_, args) => {
            // A C function taken at its word is not taken for what it may call back.
            if matches!(mark, Some(DynCall::Assumed(_))) {
                for &a in args {
                    for atom in fr.get(a) {
                        if let Atom::Fn(g) = atom {
                            call(m, fr, g, &[], at, all, out);
                        }
                    }
                }
            }
            one(Atom::Unknown)
        }
        Op::Call(g, args) => {
            let args: Vec<Set> = args.iter().map(|a| fr.get(*a)).collect();
            call(m, fr, *g, &args, at, all, out);
            one(Atom::Unknown)
        }
        Op::CallPtr(_, _, code, args) => {
            let args: Vec<Set> = args.iter().map(|a| fr.get(*a)).collect();
            match mark {
                // Through a method table: every method the slot can hold.
                Some(DynCall::Any(key)) if !super::glue_slot::is_glue(key) => {
                    for &g in m.methods.get(&key).into_iter().flatten() {
                        call(m, fr, g, &args, at, all, out);
                    }
                }
                // A promised method: what each one does itself is its own error, but the function
                // values passed to it are still this call's.
                Some(DynCall::Promised(key, bits)) => {
                    let trusted = bits & fr.promise.bit() != 0;
                    for &g in m.methods.get(&key).into_iter().flatten() {
                        let before = out.bad.clone();
                        let own = trusted && all[g.0 as usize].bad.is_some();
                        call(m, fr, g, &args, at, all, out);
                        if own {
                            out.bad = before;
                        }
                    }
                }
                Some(DynCall::Frees) if fr.promise == Promise::NoAlloc => {
                    out.fail("frees heap memory", at, Vec::new())
                }
                Some(DynCall::Frees) => {
                    let key = super::glue_slot::ANY_DROP;
                    for &g in m.methods.get(&key).into_iter().flatten() {
                        call(m, fr, g, &args, at, all, out);
                    }
                }
                _ => {
                    let code = fr.get(*code);
                    let origin = matches!(mark, Some(DynCall::Value | DynCall::Any(_)))
                        .then_some((id as u32, inst as u32));
                    call_value(m, fr, &code, &args, origin, at, all, out, 0);
                }
            }
            one(Atom::Unknown)
        }
        // Anything else could be an address made some way that is not followed.
        _ => one(Atom::Unknown),
    }
}

/// A call of the function `g`: its own failure, its writes, and what it needs from these arguments.
fn call(
    m: &Module,
    fr: &mut Frame,
    g: FuncId,
    args: &[Set],
    at: Span,
    all: &[Summary],
    out: &mut Summary,
) {
    let name = &m.funcs[g.0 as usize].name;
    let s = &all[g.0 as usize];
    if let Some(b) = &s.bad {
        if b.chain.len() < 16 {
            let mut chain = vec![(name.clone(), at)];
            chain.extend(b.chain.iter().cloned());
            out.fail(b.what, b.at, chain);
        }
    }
    // What the callee stores through an argument is not known here.
    for &k in &s.writes {
        if let Some(a) = args.get(k as usize) {
            for atom in a {
                match atom {
                    Atom::Slot(n, _) => {
                        fr.mem.clobbered.insert(*n);
                    }
                    Atom::Param(k, ..) => {
                        out.writes.insert(*k);
                    }
                    _ => {}
                }
            }
        }
    }
    for need in &s.needs {
        let code = fr.import(&need.code, args, 0);
        let passed: Vec<Set> = need.args.iter().map(|a| fr.import(a, args, 0)).collect();
        let mut inner = Summary::default();
        let at_need = Span {
            start: need.at,
            end: need.at,
        };
        call_value(
            m,
            fr,
            &code,
            &passed,
            need.origin,
            at_need,
            all,
            &mut inner,
            0,
        );
        // Seen from here the chain goes through `g`.
        if let Some(b) = inner.bad {
            let mut chain = vec![(name.clone(), at)];
            chain.extend(b.chain);
            out.fail(b.what, b.at, chain);
        }
        out.needs.extend(inner.needs);
        out.writes.extend(inner.writes);
    }
    if out.needs.len() > NEEDS {
        out.needs.clear();
        out.fail("passes on too many function values", at, Vec::new());
    }
}

/// A call through a value that may be any of `code`.
#[allow(clippy::too_many_arguments)]
fn call_value(
    m: &Module,
    fr: &mut Frame,
    code: &Set,
    args: &[Set],
    origin: Option<(u32, u32)>,
    at: Span,
    all: &[Summary],
    out: &mut Summary,
    depth: usize,
) {
    for a in code {
        match a {
            Atom::Fn(g) if depth < DEPTH => call(m, fr, *g, args, at, all, out),
            Atom::Null => {}
            Atom::Param(..) => {
                let code = fr.export(&one(a.clone()), 0);
                let args = args.iter().map(|a| fr.export(a, 0)).collect();
                out.needs.insert(Need {
                    code,
                    args,
                    at: at.start,
                    origin,
                });
            }
            _ => match origin.and_then(|o| fallback(m, o)) {
                Some(f) => any_of(m, fr, f, args, at, all, out),
                None => out.fail(
                    "calls through an address the compiler cannot trace",
                    at,
                    Vec::new(),
                ),
            },
        }
    }
}

/// What the call at `origin` may run when the address cannot be traced.
#[derive(Clone, PartialEq, Eq)]
enum Fallback {
    Signature(Signature),
    Glue((u32, u32)),
}

fn fallback(m: &Module, (f, inst): (u32, u32)) -> Option<Fallback> {
    let func = &m.funcs[f as usize];
    match (
        func.dyn_calls.get(&(inst as usize)),
        &func.insts[inst as usize].op,
    ) {
        (Some(DynCall::Value), Op::CallPtr(params, ret, ..)) => {
            Some(Fallback::Signature((params.clone(), *ret)))
        }
        (Some(DynCall::Any(key)), _) => Some(Fallback::Glue(*key)),
        _ => None,
    }
}

/// A call that could be any of what the fallback names.
fn any_of(
    m: &Module,
    fr: &mut Frame,
    what: Fallback,
    args: &[Set],
    at: Span,
    all: &[Summary],
    out: &mut Summary,
) {
    // Looked at already further up: one of them calling on in the same way adds nothing.
    if fr.expanding.contains(&what) {
        return;
    }
    // Bounded, so that many signatures calling into each other cannot take for ever.
    if fr.expanding.len() >= DEPTH {
        out.fail("passes on too many function values", at, Vec::new());
        return;
    }
    let targets: Vec<FuncId> = match &what {
        Fallback::Signature((params, ret)) => m
            .values
            .iter()
            .copied()
            .filter(|g| {
                let f = &m.funcs[g.0 as usize];
                f.params == *params && f.ret == *ret
            })
            .collect(),
        Fallback::Glue(key) => m.methods.get(key).into_iter().flatten().copied().collect(),
    };
    fr.expanding.push(what);
    for g in targets {
        call(m, fr, g, args, at, all, out);
    }
    fr.expanding.pop();
}

/// A broken promise.
pub struct Broken {
    pub promise: Promise,
    /// The function that promised, and where: the file's module number and the name's span.
    pub name: String,
    pub at: (u32, Span),
    /// What it can do: "allocates", "frees heap memory", ...
    pub what: &'static str,
    /// The way there, as locations (`Span::at`) with what is at each: the calls, then the operation.
    pub places: Vec<(Span, String)>,
}

pub fn check(m: &Module) -> Vec<Broken> {
    let mut out = Vec::new();
    for (n, promise) in Promise::ALL.into_iter().enumerate() {
        if m.funcs.iter().any(|f| f.promises[n].is_some()) {
            check_one(m, n, promise, &mut out);
        }
    }
    out
}

fn check_one(m: &Module, n: usize, promise: Promise, out: &mut Vec<Broken>) {
    // Only what a promised function can reach is summed up.
    let mut reach: Vec<bool> = m.funcs.iter().map(|f| f.promises[n].is_some()).collect();
    let mut todo: Vec<usize> = (0..m.funcs.len()).filter(|&i| reach[i]).collect();
    while let Some(i) = todo.pop() {
        for inst in &m.funcs[i].insts {
            if let Op::Call(g, _) | Op::FuncAddr(g) = &inst.op {
                if !reach[g.0 as usize] {
                    reach[g.0 as usize] = true;
                    todo.push(g.0 as usize);
                }
            }
        }
        for call in m.funcs[i].dyn_calls.values() {
            let targets = match call {
                DynCall::Any(key) | DynCall::Promised(key, _) => m.methods.get(key),
                DynCall::Value => Some(&m.values),
                DynCall::Frees => m.methods.get(&super::glue_slot::ANY_DROP),
                DynCall::Assumed(_) | DynCall::ModuleVar => None,
            };
            for g in targets.into_iter().flatten() {
                if !reach[g.0 as usize] {
                    reach[g.0 as usize] = true;
                    todo.push(g.0 as usize);
                }
            }
        }
    }
    let mut all = vec![Summary::default(); m.funcs.len()];
    // Summaries only grow. Recursion that keeps making new needs is cut by `NEEDS` and `DEPTH`.
    for _ in 0..64 {
        let mut grew = false;
        for id in (0..m.funcs.len()).filter(|&i| reach[i]) {
            let s = sum_up(m, promise, id, &all);
            if s.grew_from(&all[id]) {
                grew = true;
            }
            all[id] = s;
        }
        if !grew {
            break;
        }
    }
    for (f, s) in m.funcs.iter().zip(all) {
        let (Some(at), Some(b)) = (f.promises[n], s.bad) else {
            continue;
        };
        let mut places: Vec<(Span, String)> = b
            .chain
            .into_iter()
            .map(|(name, at)| (at, format!("this calls `{name}`")))
            .collect();
        places.push((b.at, format!("this {}", b.what)));
        out.push(Broken {
            promise,
            name: f.name.clone(),
            at,
            what: b.what,
            places,
        });
    }
}
