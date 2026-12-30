//! Stage 5 of the checker: value semantics. What the types cannot say: who may change what, and
//! when a value is gone.
//!
//! The rules:
//!
//! - **Changing needs permission.** A place can be changed (assigned to, passed as `inout`, used
//!   as the receiver of `c.bump!()`) only when its root variable allows it: a `var`, an `inout` or
//!   `sink` parameter, `inout self`. A `const`, a read-only parameter and a name bound by a pattern
//!   are fixed all the way down (`const` depth): `const xs = [1]; xs[0] = 2` is an error.
//! - **Owning values move.** A value that owns something (`string`, a list, a map, an `obj`, a
//!   struct holding one) is moved, not copied, when it is assigned, passed to a `sink` parameter or
//!   an enum case, returned, or put in a literal. The old variable is then unusable until it gets a
//!   new value. Taking part of a variable (`a.items`) needs `copy`, and so does taking a read-only
//!   parameter. Plain values (numbers, `bool`, plain structs) copy freely.
//! - **Exclusive access.** A call may not change a place and also pass an overlapping place to
//!   another argument: `swap(inout a[0], inout a[1])`, `xs.extend!(xs)`. Temporaries computed by
//!   other arguments are evaluated first and do not count.
//! - **Views follow their text.** A `str`, a window, a strand or an iterator, and whatever holds one, is
//!   unusable once what it points into is reassigned, changed in place or moved, and may not outlive it. A
//!   view a call returns may point into any argument it was not given with `sink` (`views.rs`).
//!   A `strand` follows its braid the same way, but only a move leaves it behind: writing the braid's slots
//!   is writing what the strand reads.
//! - **Lent until done.** What a `scope` task or a `for` loop still uses stays as it is until it ends, and a
//!   closure that points at local variables cannot go to a `sink` parameter, which may keep it.
//! - **Closures** change outer variables only when they capture them with `inout`.
//!
//! Moves are tracked through branches and loops: after an `if`, a variable is moved when either
//! side moved it; a loop body is walked twice so a move in one pass shows up as a use after a move
//! in the next. Code after `return`, `break` and `continue` is not checked.

use crate::ast::*;
use crate::codes::Code;
use crate::package::{Diagnostic, Edit, ModuleId, Program};
use crate::resolve::{DefId, DefKind, Resolved};
use crate::span::Span;
use crate::typecheck::Typed;
use crate::types::{Ty, TyKind};
use crate::visit::{self, Visitor};
use std::collections::{HashMap, HashSet};

mod modvars;
mod shared;
#[cfg(test)]
mod tests;
mod views;

/// Checks moves, exclusive access and `const` depth in every module.
pub fn check(program: &Program, res: &Resolved, typed: &Typed) -> Vec<Diagnostic> {
    let mut found = check_modules(program, res, typed);
    found.extend(shared::check(program, res, typed));
    found
}

fn check_modules(program: &Program, res: &Resolved, typed: &Typed) -> Vec<Diagnostic> {
    let effects = modvars::Effects::new(program, res, typed);
    let module = |i: usize| {
        let m = &program.modules[i];
        // A `str` found stale is given its own copy of the text and the module is checked again, as the
        // copy is then an owner like any other.
        let mut owned = HashSet::new();
        loop {
            let mut w = Walker::new(program, res, typed, m.id, &effects);
            w.owned = owned.clone();
            w.top(&m.file.stmts);
            if w.wants_copy.is_empty() {
                typed
                    .owned_views
                    .lock()
                    .expect("no checker panicked")
                    .extend(owned);
                typed
                    .kept_alive
                    .lock()
                    .expect("no thread panicked holding the lock")
                    .extend(w.kept_alive);
                return w.diags;
            }
            owned.extend(w.wants_copy);
        }
    };
    // Each module is checked on its own, so several threads may take them; the results keep module order.
    let count = program.modules.len();
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(count)
        .min(8);
    if threads < 2 || program.modules.iter().map(|m| m.src.len()).sum::<usize>() < 64 << 10 {
        return (0..count).flat_map(module).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let found: Vec<std::sync::Mutex<Vec<Diagnostic>>> =
        (0..count).map(|_| Default::default()).collect();
    let work = || loop {
        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        if i >= count {
            break;
        }
        let diags = module(i);
        *found[i].lock().expect("no checker panicked") = diags;
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            // As deep a stack as the compiler's own thread has: nesting is bounded by the source.
            let started = std::thread::Builder::new()
                .stack_size(256 << 20)
                .spawn_scoped(scope, work);
            if started.is_err() {
                break;
            }
        }
        work();
    });
    found
        .into_iter()
        .flat_map(|d| d.into_inner().expect("no checker panicked"))
        .collect()
}

/// How a name was introduced, which decides what may be done with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Bind {
    Var,
    Const,
    /// A read-only parameter (the default), or `self` of a method that does not change it.
    Let,
    Inout,
    Sink,
    /// A parameter of `init`: the new value takes what it is given.
    Owned,
    /// A name bound by a pattern: a view into another value.
    View,
    /// A name bound by a pattern over a variable or a part of one (`switch r { case some(x): ... }`): a view of
    /// something that stays where it is, so an owning `x` cannot be taken out without `copy` (VS3).
    Part,
    /// `inout x` in a pattern.
    ViewInout,
}

impl Bind {
    fn can_change(self) -> bool {
        matches!(
            self,
            Bind::Var | Bind::Inout | Bind::Sink | Bind::Owned | Bind::ViewInout
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// The value is looked at.
    Read,
    /// The value flows into an owner: it moves when it owns something.
    Consume,
}

#[derive(Clone, Default)]
struct State {
    /// Variables that may have been moved, and where.
    moved: HashMap<DefId, Span>,
    /// `linear` variables that may still hold their value (not consumed on some path).
    held: HashSet<DefId>,
    /// `str` views whose source was changed or moved since the view was made, and where. Using one is an
    /// error: the text it points into may be gone.
    stale: HashMap<DefId, Span>,
    /// After `return`, `break`, `continue` or a call that never returns.
    dead: bool,
}

fn merge(a: State, b: State) -> State {
    if a.dead {
        return b;
    }
    if b.dead {
        return a;
    }
    let mut out = a;
    for (d, s) in b.moved {
        out.moved.entry(d).or_insert(s);
    }
    out.held.extend(b.held);
    for (d, s) in b.stale {
        out.stale.entry(d).or_insert(s);
    }
    out
}

struct LoopFrame {
    /// How many scopes were open outside the loop.
    scope_depth: usize,
    label: Option<String>,
    breaks: Vec<State>,
    continues: Vec<State>,
}

struct ClosureFrame {
    /// How many scopes were open outside the closure.
    scope_base: usize,
    span: Span,
    caps: Vec<(DefId, Option<Mode>)>,
    /// Every outer variable the body mentions: a closure only points at what it did not take.
    uses: Vec<DefId>,
}

#[derive(Clone, PartialEq, Eq, Debug)]
enum Seg {
    Field(String),
    Index,
}

#[derive(Clone, Debug)]
struct PlaceKey {
    root: DefId,
    segs: Vec<Seg>,
}

fn overlap(a: &PlaceKey, b: &PlaceKey) -> bool {
    if a.root != b.root {
        return false;
    }
    for (x, y) in a.segs.iter().zip(b.segs.iter()) {
        if x != y {
            return false;
        }
    }
    true
}

struct Access {
    place: PlaceKey,
    changes: bool,
    span: Span,
}

/// A `scope s { ... }` whose body is being checked.
struct TaskScope {
    handle: DefId,
    /// Variables some task changes or has consumed.
    taken: Vec<DefId>,
    body: Span,
    /// Variables a running task still reads (`false`) or changes (`true`), until the scope ends.
    lent: Vec<(DefId, bool)>,
    /// The patterns of the variables declared directly in the body.
    direct: Vec<Span>,
}

struct Walker<'a> {
    program: &'a Program,
    res: &'a Resolved,
    typed: &'a Typed,
    file: ModuleId,
    effects: &'a modvars::Effects,
    diags: Vec<Diagnostic>,
    seen: HashSet<(u32, &'static str)>,
    binds: HashMap<DefId, Bind>,
    /// Names that hold views (a `str`, a window, a container of them), with the places they point into.
    views: HashMap<DefId, Vec<PlaceKey>>,
    /// Closures, and the names holding them, that point at a variable or a parameter they did not take.
    /// For each stale name, the variable whose change left it behind.
    stale_roots: HashMap<DefId, DefId>,
    /// Where each view was taken.
    viewed_at: HashMap<DefId, Span>,
    lending: HashSet<DefId>,
    /// Names whose `strand_mut` went stale because the braid it changes was used, not changed.
    braid_reused: HashSet<DefId>,
    /// The braid whose strand is being taken: that use does not end the strands already out.
    taking_strand: Option<DefId>,
    /// Closures that captured a `strand_mut` (by where they start), and the names that hold one of them.
    strand_closures: HashSet<u32>,
    strand_fns: HashSet<DefId>,
    /// Set while gathering what is looked at when one of those names is met.
    met_strand_fn: std::cell::Cell<bool>,
    /// The `const` texts that keep a copy of their own, and those this pass found that need one.
    owned: HashSet<DefId>,
    wants_copy: HashSet<DefId>,
    /// Variables declared by one name with a value.
    simple_decls: HashSet<DefId>,
    /// See `Typed::kept_alive`.
    kept_alive: std::collections::HashMap<DefId, DefId>,
    /// Braids a `for` loop is changing through a `strand_mut`; the body may not use them.
    lent_braids: Vec<DefId>,
    lending_closures: HashSet<u32>,
    /// What the current function returns, or what the current generator yields.
    ret: Option<Ty>,
    /// The views that are strands of a braid. A strand reads the braid's own slots, so writing them is
    /// fine; only moving the braid away leaves it behind.
    strand_views: HashSet<DefId>,
    /// What each variable points into: the locals that must live at least as long as it does.
    looks_at: HashMap<DefId, HashSet<DefId>>,
    /// The same for each closure expression, by where it starts.
    closure_looks_at: HashMap<u32, HashSet<DefId>>,
    /// How many scopes were open where each variable was introduced.
    depths: HashMap<DefId, usize>,
    /// Loop names that are elements of a container, which cannot be moved out.
    elements: HashSet<DefId>,
    /// The places the open `for` loops are walking. They must stay as they are until the loop ends.
    walked: Vec<PlaceKey>,
    /// What a variable that holds a closure changes each time it is called.
    changers: HashMap<DefId, Vec<DefId>>,
    /// The same for each closure expression, by where it starts.
    closure_changes: HashMap<u32, Vec<DefId>>,
    /// Names of a `const` / `var` pattern that view a part of a value which is dropped as a whole (under a
    /// list, a case, an `obj` or a type with `deinit`), so they cannot be moved out.
    viewed_parts: HashSet<DefId>,
    state: State,
    loops: Vec<LoopFrame>,
    closures: Vec<ClosureFrame>,
    /// The open `scope` handles, with the variables their tasks have captured to change or consume.
    task_scopes: Vec<TaskScope>,
    /// Variables a task of a `scope` took with `sink`. Declaring one again (the next round of a loop)
    /// makes a new value, which another task may take.
    sunk_into_task: HashSet<DefId>,
    pending_label: Option<String>,
    /// Variables introduced in each open block, to check `linear` values at its end.
    scopes: Vec<Vec<DefId>>,
    /// `defer`s seen in the current function.
    defers: u32,
}

impl<'a> Walker<'a> {
    fn new(
        program: &'a Program,
        res: &'a Resolved,
        typed: &'a Typed,
        file: ModuleId,
        effects: &'a modvars::Effects,
    ) -> Self {
        Walker {
            program,
            res,
            typed,
            file,
            effects,
            diags: Vec::new(),
            seen: HashSet::new(),
            binds: HashMap::new(),
            views: HashMap::new(),
            stale_roots: HashMap::new(),
            viewed_at: HashMap::new(),
            lending: HashSet::new(),
            braid_reused: HashSet::new(),
            taking_strand: None,
            lent_braids: Vec::new(),
            strand_closures: HashSet::new(),
            strand_fns: HashSet::new(),
            met_strand_fn: Default::default(),
            owned: HashSet::new(),
            wants_copy: HashSet::new(),
            simple_decls: HashSet::new(),
            kept_alive: Default::default(),
            lending_closures: HashSet::new(),
            ret: None,
            strand_views: HashSet::new(),
            looks_at: HashMap::new(),
            closure_looks_at: HashMap::new(),
            walked: Vec::new(),
            changers: HashMap::new(),
            closure_changes: HashMap::new(),
            depths: HashMap::new(),
            elements: HashSet::new(),
            viewed_parts: HashSet::new(),
            state: State::default(),
            loops: Vec::new(),
            closures: Vec::new(),
            task_scopes: Vec::new(),
            sunk_into_task: HashSet::new(),
            pending_label: None,
            scopes: Vec::new(),
            defers: 0,
        }
    }

    // ---- Small helpers --------------------------------------------------------------------------

    fn report(&mut self, code: Code, span: Span, key: &'static str, message: String) {
        if self.state.dead || !self.seen.insert((span.start, key)) {
            return;
        }
        self.diags
            .push(Diagnostic::error(code, self.file, span, message));
    }

    /// Shows where `name` was moved, and offers to copy it there instead.
    fn explain_move(&mut self, from: usize, name: &str, at: Span) {
        let file = self.file;
        let src = self.src();
        // Only a plain name can take `copy`: `sink name` and `name!!` hand the value over by design.
        let plain = src.get(at.start as usize..at.end as usize) == Some(name)
            && !src[at.end as usize..].starts_with('!')
            && !src[..at.start as usize].trim_end().ends_with("sink");
        let edit = Edit {
            module: file,
            span: Span::new(at.start, at.start),
            text: "copy ".to_string(),
        };
        let title = format!("Copy `{name}` where it was moved");
        Diagnostic::amend(&mut self.diags, from, |found| {
            let found = found.label(file, at, format!("`{name}` is moved here"));
            if plain {
                found.fix(title.clone(), vec![edit.clone()])
            } else {
                found
            }
        });
    }

    fn src(&self) -> &'a str {
        &self.program.module(self.file).src
    }

    fn text(&self, span: Span) -> &'a str {
        &self.src()[span.start as usize..span.end as usize]
    }

    fn line_of(&self, span: Span) -> usize {
        self.src()[..span.start as usize].matches('\n').count() + 1
    }

    fn def_at_use(&self, start: u32) -> Option<DefId> {
        self.res.use_at(self.file, start)
    }

    fn name_of(&self, d: DefId) -> &'a str {
        &self.res.def(d).name
    }

    fn ty_owning(&self, e: &Expr) -> bool {
        self.typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .is_some_and(|t| self.typed.may_own(*t))
    }

    fn expr_never(&self, e: &Expr) -> bool {
        self.typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Never))
    }

    fn strip(e: &Expr) -> &Expr {
        match &e.kind {
            ExprKind::Paren(i) => Self::strip(i),
            _ => e,
        }
    }

    /// `b.get()` on a box: the base `b`. It is a place inside the box, like a field.
    fn box_get_base<'e>(&self, e: &'e Expr) -> Option<&'e Expr> {
        let ExprKind::Call { callee, args, .. } = &Self::strip(e).kind else {
            return None;
        };
        let ExprKind::Field {
            base,
            name,
            optional: false,
        } = &Self::strip(callee).kind
        else {
            return None;
        };
        if !args.is_empty() || self.text(name.span) != "get" {
            return None;
        }
        let t = self
            .typed
            .tys
            .get(&(self.file, base.span.start, base.span.end))?;
        matches!(self.typed.types.kind_of(*t), TyKind::Box(_)).then_some(&**base)
    }

    /// The variable at the root of a chain of fields and indexes, and the path from it.
    fn place_of(&self, e: &Expr) -> Option<PlaceKey> {
        match &Self::strip(e).kind {
            ExprKind::Name(id) => {
                let d = self.def_at_use(id.span.start)?;
                self.binds.contains_key(&d).then(|| PlaceKey {
                    root: d,
                    segs: Vec::new(),
                })
            }
            ExprKind::SelfValue => {
                let d = self.def_at_use(Self::strip(e).span.start)?;
                self.binds.contains_key(&d).then(|| PlaceKey {
                    root: d,
                    segs: Vec::new(),
                })
            }
            ExprKind::Field { base, name, .. } => {
                if self.def_at_use(name.span.start).is_some() {
                    return None; // a path through a module or a type
                }
                let mut p = self.place_of(base)?;
                p.segs.push(Seg::Field(self.text(name.span).to_string()));
                Some(p)
            }
            ExprKind::TupleIndex { base, index } => {
                let mut p = self.place_of(base)?;
                p.segs.push(Seg::Field(self.text(*index).to_string()));
                Some(p)
            }
            ExprKind::Index { base, .. } => {
                let mut p = self.place_of(base)?;
                p.segs.push(Seg::Index);
                Some(p)
            }
            ExprKind::Call { .. } => {
                let mut p = self.place_of(self.box_get_base(e)?)?;
                p.segs.push(Seg::Field("*".to_string()));
                Some(p)
            }
            _ => None,
        }
    }

    // ---- Units -------------------------------------------------------------------------------------------

    fn top(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            self.stmt(s);
        }
    }

    /// A function body, test or other piece of code that starts fresh.
    fn unit(&mut self, f: impl FnOnce(&mut Self)) {
        let saved_state = std::mem::take(&mut self.state);
        let saved_loops = std::mem::take(&mut self.loops);
        let saved_closures = std::mem::take(&mut self.closures);
        let saved_scopes = std::mem::take(&mut self.scopes);
        let saved_defers = std::mem::take(&mut self.defers);
        let saved_ret = std::mem::take(&mut self.ret);
        f(self);
        self.ret = saved_ret;
        self.scopes = saved_scopes;
        self.defers = saved_defers;
        self.state = saved_state;
        self.loops = saved_loops;
        self.closures = saved_closures;
    }

    fn item(&mut self, it: &Item) {
        match &it.kind {
            ItemKind::Fn(f) => self.unit(|w| w.fn_decl(f)),
            ItemKind::Struct(d) | ItemKind::Obj(d) | ItemKind::Interface(d) => {
                for m in &d.members {
                    match m {
                        Member::Field(f) => {
                            if let Some(v) = &f.default {
                                self.unit(|w| w.expr(v, Ctx::Consume));
                            }
                        }
                        Member::Item(i) => self.item(i),
                    }
                }
            }
            ItemKind::Enum(e) => {
                for i in &e.items {
                    self.item(i);
                }
            }
            ItemKind::Impl(im) => {
                for m in &im.members {
                    if let Member::Item(i) = m {
                        self.item(i);
                    }
                }
            }
            ItemKind::Mod {
                body: Some(body), ..
            } => self.unit(|w| w.top(body)),
            ItemKind::Test { body, .. } => self.unit(|w| w.block(body, Ctx::Read)),
            ItemKind::Decl(d) => self.unit(|w| w.decl(d)),
            _ => {}
        }
    }

    fn fn_decl(&mut self, f: &FnDecl) {
        let is_init = f.kind != FnKind::Fn;
        self.scopes.push(Vec::new());
        if is_init {
            if let Some(&d) = self.res.decls.get(&(self.file, f.name.span.start)) {
                self.binds.insert(d, Bind::Inout);
            }
        }
        for p in &f.params {
            if let Some(&d) = self.res.decls.get(&(self.file, p.name.span.start)) {
                let b = match (p.mode, is_init) {
                    (Some(Mode::Inout), _) => Bind::Inout,
                    (Some(Mode::Sink), _) => Bind::Sink,
                    (_, true) => Bind::Owned,
                    _ => Bind::Let,
                };
                self.binds.insert(d, b);
                self.depths.insert(d, self.scopes.len());
                if matches!(b, Bind::Sink | Bind::Owned) {
                    self.track_linear(d);
                }
            }
            if let Some(v) = &p.default {
                self.expr(v, Ctx::Consume);
            }
        }
        let def = self.res.decls.get(&(self.file, f.name.span.start)).copied();
        self.ret = def.and_then(|d| {
            let t = self
                .typed
                .generators
                .get(&d)
                .or_else(|| self.typed.fn_rets.get(&d));
            t.copied()
        });
        match &f.body {
            FnBody::Block(b) => {
                self.block(b, Ctx::Consume);
                if let Some(t) = &b.tail {
                    self.check_escape(t);
                }
            }
            FnBody::Expr(e) => {
                self.expr(e, Ctx::Consume);
                self.check_escape(e);
            }
            FnBody::None => {}
        }
        let end = f.name.span;
        self.leave_scope(end, "the function ends");
    }

    // ---- `linear` values -----------------------------------------------------------------------------

    fn is_linear_def(&self, d: DefId) -> bool {
        self.typed
            .local_tys
            .get(&d)
            .is_some_and(|t| self.typed.is_linear(*t))
    }

    /// A new variable that owns a `linear` value must be consumed before it goes away.
    fn track_linear(&mut self, d: DefId) {
        if self.is_linear_def(d) {
            self.state.held.insert(d);
            if let Some(s) = self.scopes.last_mut() {
                s.push(d);
            }
        }
    }

    /// Reports the `linear` variables of the innermost scope that still hold their value.
    fn leave_scope(&mut self, at: Span, why: &str) {
        let Some(vars) = self.scopes.pop() else {
            return;
        };
        self.report_held(&vars, at, why);
    }

    fn report_held(&mut self, vars: &[DefId], at: Span, why: &str) {
        for d in vars {
            if self.state.held.contains(d) && !self.state.dead {
                let n = self.name_of(*d);
                self.report(Code::LinearNotConsumed,
                    at,
                    "linear",
                    format!("`{n}` is a `linear` value and must be consumed before {why}; consume it with a `!!` call or pass it with `sink`"),
                );
            }
        }
    }

    /// An early exit (`return`, `?`, `break`, `continue`) leaves every scope above `depth`.
    fn exit_scopes(&mut self, depth: usize, at: Span, why: &str) {
        let base = self.closures.last().map_or(0, |c| c.scope_base);
        let from = depth.max(base);
        let vars: Vec<DefId> = self.scopes.iter().skip(from).flatten().copied().collect();
        self.report_held(&vars, at, why);
    }

    // ---- Views that outlive their source ----------------------------------------------------------------

    /// A `str` returned from a function must not point into a local that is about to go away.
    fn check_escape(&mut self, e: &Expr) {
        if !self.closures.is_empty() {
            self.check_view_escape(e);
            return;
        }
        let mut into: Vec<DefId> = self.looked_at(e).into_iter().collect();
        into.sort_by_key(|d| self.res.def(*d).span.start);
        // A view written here is reported below, in its own words.
        let gone = into.into_iter().find(|d| {
            matches!(
                self.binds.get(d),
                Some(Bind::Var | Bind::Const | Bind::Sink | Bind::Owned)
            )
        });
        if let Some(d) = gone {
            if self.holds_closure(e) {
                let n = self.name_of(d);
                self.report(Code::EscapingView,
                    e.span,
                    "escape",
                    format!("this holds a closure that uses `{n}`, which is gone when the function ends; move it in with `[sink {n}]`"),
                );
                return;
            }
        }
        match &Self::strip(e).kind {
            ExprKind::Block(b) | ExprKind::Unsafe(b) => {
                if let Some(t) = &b.tail {
                    self.check_escape(t);
                }
            }
            ExprKind::If(i) | ExprKind::Unless(i) => {
                if let Some(t) = &i.then.tail {
                    self.check_escape(t);
                }
                if let Some(el) = &i.else_ {
                    self.check_escape(el);
                }
            }
            ExprKind::Ternary { then, else_, .. } => {
                self.check_escape(then);
                self.check_escape(else_);
            }
            ExprKind::Switch(s) => {
                for arm in &s.arms {
                    if let Some(t) = &arm.body.tail {
                        self.check_escape(t);
                    }
                }
            }
            _ => self.check_view_escape(e),
        }
    }

    /// A window, or an `option` of one.
    fn only_windows(&self, t: Ty) -> bool {
        matches!(self.typed.types.kind_of(t), TyKind::Slice(_))
    }

    /// A view that leaves the function may not point into anything the function owns.
    fn check_view_escape(&mut self, e: &Expr) {
        let Some(want) = self.ret else { return };
        // A returned window was already held to static data by the type checker (`typecheck/statics.rs`).
        if self.only_windows(want) {
            return;
        }
        let found = self.sources(e, want);
        // Inside a closure only what its body owns is gone when it returns.
        let own = |d: DefId| {
            self.closures.last().is_none_or(|c| {
                let at = self.res.def(d).span.start;
                at >= c.span.start && at < c.span.end
                    || c.caps
                        .iter()
                        .any(|(x, m)| *x == d && *m == Some(Mode::Sink))
            })
        };
        let local = found.places.iter().find(|p| {
            self.is_local(p.root) && own(p.root) && !self.typed.static_consts.contains(&p.root)
        });
        let strand = |t: Ty| matches!(self.typed.types.kind_of(t), TyKind::Adt(d, _) if matches!(self.res.def(*d).name.as_str(), "strand" | "strand_mut"));
        let is_strand = strand(want);
        let what = if is_strand { "strand" } else { "str" };
        let fix = if is_strand {
            "return a copy (`.toList()`) instead"
        } else {
            "return a `string` instead (`... to string`)"
        };
        if let Some(p) = local {
            let n = self.name_of(p.root);
            let text = match self.typed.types.kind_of(want) {
                TyKind::Str | TyKind::Adt(..) => format!("this `{what}` points into `{n}`, which is gone when the function ends; {fix}"),
                _ => format!("this value points into `{n}`, which is gone when the function ends; give it its own copy"),
            };
            self.report(Code::EscapingView, e.span, "escape", text);
        } else if let Some(t) = found.temp {
            self.report(Code::EscapingView, t, "escape", "this view points into a temporary value, which is gone at once; keep a `string` of your own".to_string());
        }
    }

    fn is_local(&self, d: DefId) -> bool {
        matches!(
            self.binds.get(&d),
            Some(Bind::Var | Bind::Const | Bind::Sink | Bind::Owned)
        )
    }

    /// A `const` text declared inside a function: it can be given a copy of its own.
    fn can_copy(&self, d: DefId) -> bool {
        self.binds.get(&d) == Some(&Bind::Const)
            && self.depths.get(&d).is_some_and(|x| *x > 1)
            && !self.strand_views.contains(&d)
            && self
                .typed
                .local_tys
                .get(&d)
                .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Str))
    }

    fn local_owns(&self, d: DefId) -> bool {
        self.owned.contains(&d)
            || self
                .typed
                .local_tys
                .get(&d)
                .is_some_and(|t| self.typed.may_own(*t))
    }

    fn holds_closure(&self, e: &Expr) -> bool {
        self.typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .is_some_and(|t| self.has_fn(*t, 0))
    }

    fn has_fn(&self, t: Ty, depth: u32) -> bool {
        match self.typed.types.kind_of(t) {
            TyKind::Fn(..) => true,
            TyKind::Array(x, _) => depth < 4 && self.has_fn(*x, depth + 1),
            TyKind::Option(x) => depth < 4 && self.has_fn(*x, depth + 1),
            TyKind::List(x) | TyKind::Set(x) | TyKind::Box(x) => {
                depth < 4 && self.has_fn(*x, depth + 1)
            }
            TyKind::Map(_, x) | TyKind::Result(x, _) => depth < 4 && self.has_fn(*x, depth + 1),
            TyKind::Tuple(xs) => depth < 4 && xs.iter().any(|x| self.has_fn(*x, depth + 1)),
            TyKind::Adt(_, xs) => depth < 4 && xs.iter().any(|x| self.has_fn(*x, depth + 1)),
            _ => false,
        }
    }

    /// The locals the value of `e` points into: through closures, `str` views, and literals that hold them.
    fn looked_at(&self, e: &Expr) -> HashSet<DefId> {
        let mut out = HashSet::new();
        self.gather(e, &mut out);
        out
    }

    fn gather(&self, e: &Expr, out: &mut HashSet<DefId>) {
        let e = Self::strip(e);
        match &e.kind {
            ExprKind::Closure(_) => {
                out.extend(
                    self.closure_looks_at
                        .get(&e.span.start)
                        .into_iter()
                        .flatten()
                        .copied(),
                );
            }
            ExprKind::List(items) | ExprKind::Set(items) => {
                for i in items {
                    self.gather(&i.value, out);
                }
            }
            ExprKind::Tuple(items) => {
                for i in items {
                    self.gather(i, out);
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for f in fields {
                    match f {
                        StructInit::Field(FieldInit { value: Some(v), .. }) => self.gather(v, out),
                        StructInit::Field(FieldInit { name, value: None }) => {
                            if let Some(d) = self.def_at_use(name.span.start) {
                                out.extend(self.looks_at.get(&d).into_iter().flatten().copied());
                            }
                        }
                        StructInit::Spread(s) => self.gather(s, out),
                    }
                }
            }
            ExprKind::Call { callee, args, .. } if self.is_constructor(callee) => {
                for a in args {
                    self.gather(&a.value, out);
                }
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => {
                if let Some(t) = &b.tail {
                    self.gather(t, out);
                }
            }
            ExprKind::If(i) | ExprKind::Unless(i) => {
                if let Some(t) = &i.then.tail {
                    self.gather(t, out);
                }
                if let Some(el) = &i.else_ {
                    self.gather(el, out);
                }
            }
            ExprKind::Ternary { then, else_, .. } => {
                self.gather(then, out);
                self.gather(else_, out);
            }
            ExprKind::Switch(s) => {
                for arm in &s.arms {
                    if let Some(t) = &arm.body.tail {
                        self.gather(t, out);
                    }
                }
            }
            ExprKind::Name(id) => {
                if let Some(d) = self.def_at_use(id.span.start) {
                    out.extend(self.looks_at.get(&d).into_iter().flatten().copied());
                    if self.owned.contains(&d) {
                        out.insert(d);
                    }
                    if self.strand_fns.contains(&d) {
                        self.met_strand_fn.set(true);
                    }
                }
            }
            _ => {
                let is_str = self
                    .typed
                    .tys
                    .get(&(self.file, e.span.start, e.span.end))
                    .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Str));
                if let Some(root) = is_str.then(|| self.origin_root(e)).flatten() {
                    if self.is_local(root) && self.local_owns(root) {
                        out.insert(root);
                    }
                    out.extend(self.looks_at.get(&root).into_iter().flatten().copied());
                }
            }
        }
    }

    /// `value` goes into the variable `root` (or a part of it): nothing it points at may be gone before `root` is.
    fn store(&mut self, root: DefId, value: &Expr, want: Option<Ty>) {
        self.met_strand_fn.set(false);
        let mut into = self.looked_at(value);
        self.mark_strand_fn(root, value);
        let found = want.map(|t| self.sources(value, t)).unwrap_or_default();
        into.extend(
            found
                .places
                .iter()
                .map(|p| p.root)
                .filter(|d| self.is_local(*d)),
        );
        let home = self.depths.get(&root).copied().unwrap_or(usize::MAX);
        let outside = self.binds.get(&root) == Some(&Bind::Inout);
        let mut inner: Vec<DefId> = into
            .iter()
            .copied()
            .filter(|d| {
                outside && self.is_local(*d) || self.depths.get(d).is_some_and(|x| *x > home)
            })
            .collect();
        inner.sort_by_key(|d| self.res.def(*d).span.start);
        if !outside && inner.iter().all(|&d| self.can_keep_alive(d, home)) {
            for &d in &inner {
                self.keep_alive(d, root);
            }
        } else if let Some(&d) = inner.first() {
            let (n, r) = (self.name_of(d), self.name_of(root));
            self.report(Code::EscapingView,
                value.span,
                "escape",
                format!("this points into `{n}`, which is gone before `{r}` is; give `{r}` its own copy (`[sink {n}]` for a closure, `to string` for text), or declare `{n}` further out"),
            );
        }
        self.report_temp(&found);
        self.keep(root, found.places);
        self.looks_at.entry(root).or_default().extend(into);
        if self.lends(value) {
            self.lending.insert(root);
        }
    }

    /// Whether `d` can be dropped with an outer scope (`home`) rather than its own: a plain `string` or
    /// list, declared by name, with no loop between the two (each pass would need its own).
    fn can_keep_alive(&self, d: DefId, home: usize) -> bool {
        let Some(&depth) = self.depths.get(&d) else {
            return false;
        };
        let plain =
            self.typed
                .local_tys
                .get(&d)
                .is_some_and(|t| match self.typed.types.kind_of(*t) {
                    TyKind::String => true,
                    TyKind::List(e) => matches!(
                        self.typed.types.kind_of(*e),
                        TyKind::String
                            | TyKind::Int(_)
                            | TyKind::Float(_)
                            | TyKind::Bool
                            | TyKind::Char
                    ),
                    _ => false,
                });
        plain
            && home > 1
            && self.simple_decls.contains(&d)
            && !self
                .loops
                .iter()
                .any(|l| l.scope_depth >= home && l.scope_depth < depth)
    }

    fn keep_alive(&mut self, d: DefId, holder: DefId) {
        let depth = |w: &Self, x: DefId| w.depths.get(&x).copied().unwrap_or(usize::MAX);
        let wider = self
            .kept_alive
            .get(&d)
            .is_none_or(|&old| depth(self, holder) < depth(self, old));
        if wider {
            self.kept_alive.insert(d, holder);
        }
    }

    /// The type the `n`th argument of `push!`, `insert!` and the like on `base` is kept as.
    fn element_ty(&self, base: &Expr, n: usize) -> Option<Ty> {
        let mut t = *self
            .typed
            .tys
            .get(&(self.file, base.span.start, base.span.end))?;
        while let TyKind::Box(x) = self.typed.types.kind_of(t) {
            t = *x;
        }
        match self.typed.types.kind_of(t) {
            TyKind::List(x) | TyKind::Set(x) | TyKind::Array(x, _) => Some(*x),
            TyKind::Map(k, v) => Some(if n == 0 { *k } else { *v }),
            _ => None,
        }
    }

    fn expr_ty(&self, e: &Expr) -> Option<Ty> {
        self.typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .copied()
    }

    fn report_temp(&mut self, found: &views::Sources) {
        if let Some(t) = found.temp {
            self.report(Code::EscapingView,
                t,
                "escape",
                "this view points into a temporary value, which is gone at the end of the statement; keep the value in a variable first, or keep a `string`".to_string(),
            );
        }
    }

    /// `name` now also points into `places`.
    fn keep(&mut self, name: DefId, places: Vec<PlaceKey>) {
        for p in places {
            if p.root == name {
                continue;
            }
            let held = self.views.entry(name).or_default();
            if !held.iter().any(|q| q.root == p.root && q.segs == p.segs) {
                held.push(p);
            }
        }
    }

    /// Does the value point at a variable through a closure?
    fn lends(&self, e: &Expr) -> bool {
        let e = Self::strip(e);
        match &e.kind {
            ExprKind::Closure(_) => self.lending_closures.contains(&e.span.start),
            ExprKind::Name(id) => self
                .def_at_use(id.span.start)
                .is_some_and(|d| self.lending.contains(&d)),
            _ => !self.looked_at(e).is_empty() && self.holds_closure(e),
        }
    }

    /// The variable a view was taken from: `s` in `s`, `s[1..]`, `s.trim()`, `p.name`.
    fn origin_root(&self, e: &Expr) -> Option<DefId> {
        match &Self::strip(e).kind {
            ExprKind::Name(id) => self.def_at_use(id.span.start),
            ExprKind::SelfValue => self.def_at_use(Self::strip(e).span.start),
            ExprKind::Field { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => self.origin_root(base),
            ExprKind::Call { callee, .. } => match &Self::strip(callee).kind {
                ExprKind::Field { base, .. } => self.origin_root(base),
                _ => None,
            },
            _ => None,
        }
    }

    // ---- Statements and patterns ------------------------------------------------------------------------

    fn stmt(&mut self, s: &Stmt) {
        match &s.kind {
            StmtKind::Decl(d) => self.decl(d),
            StmtKind::Expr(e) => {
                self.expr(e, Ctx::Read);
                let linear = self
                    .typed
                    .tys
                    .get(&(self.file, e.span.start, e.span.end))
                    .is_some_and(|t| self.typed.is_linear(*t));
                if linear && !matches!(Self::strip(e).kind, ExprKind::Name(_)) {
                    self.report(
                        Code::LinearNotConsumed,
                        e.span,
                        "linear",
                        "this produces a `linear` value that is thrown away; it must be consumed"
                            .to_string(),
                    );
                }
            }
            StmtKind::Item(i) => self.item(i),
        }
    }

    fn decl(&mut self, d: &Decl) {
        if let Some(init) = &d.init {
            self.expr(init, Ctx::Consume);
        }
        let kind = match d.kind {
            DeclKind::Var => Bind::Var,
            DeclKind::Const => Bind::Const,
        };
        self.bind_pattern(&d.pattern, kind);
        let whole = d
            .init
            .as_ref()
            .and_then(|i| self.typed.tys.get(&(self.file, i.span.start, i.span.end)))
            .copied();
        self.note_viewed_parts(&d.pattern, whole);
        if !matches!(d.pattern.kind, PatternKind::Binding { .. }) {
            if let (Some(init), Some(t)) = (&d.init, whole) {
                // Every name of the pattern that can hold a view may point where the whole value does.
                let found = self.sources(init, t);
                let mut names = Vec::new();
                self.pattern_defs(&d.pattern, &mut names);
                for n in names {
                    if self
                        .typed
                        .local_tys
                        .get(&n)
                        .is_some_and(|t| self.holds_view(*t))
                    {
                        self.keep(n, found.places.clone());
                    }
                }
            }
        }
        if let (PatternKind::Binding { name, .. }, Some(init)) = (&d.pattern.kind, &d.init) {
            if let Some(&def) = self.res.decls.get(&(self.file, name.span.start)) {
                self.simple_decls.insert(def);
                self.track_view(def, init);
                self.met_strand_fn.set(false);
                let mut into = self.looked_at(init);
                self.mark_strand_fn(def, init);
                into.extend(
                    self.views
                        .get(&def)
                        .into_iter()
                        .flatten()
                        .map(|p| p.root)
                        .filter(|d| self.is_local(*d)),
                );
                // A written `copy` of a `str` is the constant's own text.
                if matches!(Self::strip(init).kind, ExprKind::Copy(_))
                    && self.can_copy(def)
                    && !self.owned.contains(&def)
                {
                    self.wants_copy.insert(def);
                }
                if self.owned.contains(&def) {
                    into.clear();
                }
                self.looks_at.insert(def, into);
                if self.lends(init) {
                    self.lending.insert(def);
                }
                if let Some(c) = self.closure_changes.get(&Self::strip(init).span.start) {
                    self.changers.insert(def, c.clone());
                }
            }
        }
    }

    /// A tuple or a plain struct is taken apart, so each name owns its part (`lower`'s `take_apart` does
    /// the same split). Anything else is dropped as one value and its names only view it.
    fn note_viewed_parts(&mut self, p: &Pattern, t: Option<Ty>) {
        let kind = t.map(|t| self.typed.types.kind_of(t).clone());
        match (&p.kind, kind) {
            (PatternKind::Binding { .. } | PatternKind::Wildcard, _) => {}
            (PatternKind::Tuple(ps), Some(TyKind::Tuple(ts))) if ps.len() == ts.len() => {
                for (s, t) in ps.iter().zip(ts) {
                    self.note_viewed_parts(s, Some(t));
                }
            }
            (PatternKind::Struct { fields, .. }, Some(TyKind::Adt(d, _)))
                if self.res.def(d).kind == DefKind::Struct
                    && self.res.member(d, "deinit").is_none() =>
            {
                let typed = self.typed;
                for f in fields {
                    let Some(s) = &f.pattern else { continue };
                    let name = self.text(f.name.span);
                    let ft = typed.adts.get(&d).and_then(|a| {
                        a.fields
                            .iter()
                            .find(|(fd, _)| self.res.def(*fd).name == name)
                            .map(|(_, t)| *t)
                    });
                    self.note_viewed_parts(s, ft);
                }
            }
            _ => {
                let mut names = Vec::new();
                self.pattern_defs(p, &mut names);
                self.viewed_parts.extend(names);
            }
        }
    }

    /// Records how each name of a pattern was introduced. A new binding starts unmoved.
    fn bind_pattern(&mut self, p: &Pattern, default: Bind) {
        match &p.kind {
            PatternKind::Binding { mode, name } => self.bind_name(name, *mode, default),
            PatternKind::As { name, pattern } => {
                self.bind_name(name, None, default);
                self.bind_pattern(pattern, default);
            }
            PatternKind::Tuple(ps) => {
                for s in ps {
                    self.bind_pattern(s, default);
                }
            }
            PatternKind::List(items) => {
                for it in items {
                    match it {
                        ListPatItem::Pattern(s) => self.bind_pattern(s, default),
                        ListPatItem::Rest {
                            mode,
                            name: Some(n),
                            ..
                        } => self.bind_name(n, *mode, default),
                        ListPatItem::Rest { .. } => {}
                    }
                }
            }
            PatternKind::Variant { args, .. } => {
                for a in args.iter().flatten() {
                    self.bind_pattern(&a.pattern, default);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for f in fields {
                    match &f.pattern {
                        Some(s) => self.bind_pattern(s, default),
                        None => self.bind_name(&f.name, f.mode, default),
                    }
                }
            }
            _ => {}
        }
    }

    /// Binds a loop pattern, remembering which names are elements the container keeps.
    fn bind_element(&mut self, p: &Pattern, lends: bool) {
        let before: HashSet<DefId> = self.binds.keys().copied().collect();
        self.bind_pattern(p, Bind::View);
        if lends {
            let new: Vec<DefId> = self
                .binds
                .keys()
                .filter(|d| !before.contains(d))
                .copied()
                .collect();
            self.elements.extend(new);
        }
    }

    fn bind_name(&mut self, name: &Ident, mode: Option<Mode>, default: Bind) {
        let Some(&d) = self.res.decls.get(&(self.file, name.span.start)) else {
            return;
        };
        let b = match (mode, default) {
            (Some(Mode::Inout), Bind::View | Bind::ViewInout) => Bind::ViewInout,
            (Some(Mode::Inout), _) => Bind::ViewInout,
            _ => default,
        };
        if self.sunk_into_task.remove(&d) {
            for s in &mut self.task_scopes {
                s.taken.retain(|t| *t != d);
            }
        }
        self.binds.insert(d, b);
        self.depths.insert(d, self.scopes.len());
        self.state.moved.remove(&d);
        if matches!(b, Bind::Var | Bind::Const | Bind::Sink | Bind::Owned) {
            self.track_linear(d);
        }
    }

    fn block(&mut self, b: &Block, ctx: Ctx) {
        self.scopes.push(Vec::new());
        for s in &b.stmts {
            self.stmt(s);
        }
        if let Some(t) = &b.tail {
            self.expr(t, ctx);
        }
        let end = Span::new(b.span.end.saturating_sub(1), b.span.end);
        self.leave_scope(end, "this block ends");
    }

    // ---- Names, moves and permission --------------------------------------------------------------------

    /// A mention of a variable: it must be live, and an owning value flowing into an owner moves.
    fn touch(&mut self, d: DefId, span: Span, ctx: Ctx, owning: bool) {
        let Some(&bind) = self.binds.get(&d) else {
            return;
        };
        if owning && matches!(ctx, Ctx::Consume) {
            self.typed
                .moved_names
                .lock()
                .expect("no checker panicked")
                .insert((self.file, span.start, span.end));
        }
        let at = self.res.def(d).span;
        for f in &mut self.closures {
            if (at.start < f.span.start || at.start >= f.span.end) && !f.uses.contains(&d) {
                f.uses.push(d);
            }
        }
        self.check_lent(d, span, false);
        // Moving the braid away is reported by what it leaves behind, not as a use.
        if !(owning && ctx == Ctx::Consume) {
            self.braid_used(d, span);
        }
        // Using a closure that changes what a loop walks is a change.
        for root in self.changers.get(&d).cloned().unwrap_or_default() {
            let whole = PlaceKey {
                root,
                segs: Vec::new(),
            };
            self.check_walked(&whole, span, true);
            self.invalidate(&whole, span);
        }
        if let Some(&at) = self.state.moved.get(&d) {
            let (n, line) = (self.name_of(d), self.line_of(at));
            let from = self.diags.len();
            self.report(Code::UseAfterMove,
                span,
                "moved",
                format!("`{n}` was moved on line {line} and cannot be used again; write `copy {n}` there to keep it"),
            );
            self.explain_move(from, n, at);
            return;
        }
        if let Some(&at) = self.state.stale.get(&d) {
            if self.can_copy(d) && !self.owned.contains(&d) {
                self.wants_copy.insert(d);
                return;
            }
            let (n, line) = (self.name_of(d), self.line_of(at));
            let src = self
                .stale_roots
                .get(&d)
                .map(|r| self.name_of(*r))
                .unwrap_or("its source");
            let (file, viewed) = (self.file, self.viewed_at.get(&d).copied());
            let message = if self.braid_reused.contains(&d) {
                format!("`{n}` changes the slots of `{src}`, so `{src}` cannot be used while `{n}` is still needed, and it was used on line {line}; finish with `{n}` first, or take the strand again")
            } else {
                format!("`{n}` points into `{src}`, which was changed or moved on line {line}; use `{n}` before that, or keep a copy of your own (`to string` for text, `.toList()` for a strand)")
            };
            let from = self.diags.len();
            self.report(Code::StaleView, span, "stale", message);
            // A strand that changes its braid goes stale when the braid is merely used.
            let changed = if self.braid_reused.contains(&d) {
                format!("`{src}` is used here")
            } else {
                format!("`{src}` is changed or moved here")
            };
            let taken = format!("`{n}` starts viewing it here");
            Diagnostic::amend(&mut self.diags, from, |found| {
                let found = found.label(file, at, changed.clone());
                match viewed {
                    Some(v) => found.label(file, v, taken.clone()),
                    None => found,
                }
            });
            return;
        }
        if ctx == Ctx::Consume && owning {
            self.take(d, bind, span);
        }
    }

    /// The text a `str` expression points into: `s` in `s[1..3]`, `s.trim()`, `p.name`. A name that holds a view
    /// gives what that view points into.
    fn origin_place(&self, e: &Expr) -> Option<PlaceKey> {
        let e = Self::strip(e);
        match &e.kind {
            ExprKind::Name(_) | ExprKind::SelfValue => {
                let p = self.place_of(e)?;
                match self.views.get(&p.root).and_then(|v| v.first()) {
                    Some(o) if p.segs.is_empty() => Some(o.clone()),
                    _ => Some(p),
                }
            }
            ExprKind::Field { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => match self.place_of(e) {
                Some(p) => Some(
                    self.views
                        .get(&p.root)
                        .and_then(|v| v.first())
                        .cloned()
                        .unwrap_or(p),
                ),
                None => self.origin_place(base),
            },
            ExprKind::Call { callee, .. } => match &Self::strip(callee).kind {
                ExprKind::Field { base, .. } => self.origin_place(base),
                _ => None,
            },
            _ => None,
        }
    }

    /// `name` now holds the value of `init`: remember what it points into, so that changing or moving that
    /// makes it unusable. Returns whether it points into a temporary.
    fn track_view(&mut self, name: DefId, init: &Expr) {
        self.views.remove(&name);
        self.viewed_at.insert(name, init.span);
        self.lending.remove(&name);
        self.state.stale.remove(&name);
        self.strand_views.remove(&name);
        self.braid_reused.remove(&name);
        if self.owned.contains(&name) {
            return;
        }
        let Some(&ty) = self.typed.local_tys.get(&name) else {
            return;
        };
        let found = self.sources(init, ty);
        self.report_temp(&found);
        self.keep(name, found.places);
        if matches!(self.typed.types.kind_of(ty), TyKind::Adt(d, _) if matches!(self.res.def(*d).name.as_str(), "strand" | "strand_mut"))
        {
            self.strand_views.insert(name);
        }
    }

    /// `changed` is about to be changed or moved. A `for` loop holds its place in what it walks, so that
    /// may not grow, shrink or be replaced under it. An element may be written in place when it owns no
    /// memory (`owns` is false), since nothing the loop reads is freed.
    fn check_walked(&mut self, changed: &PlaceKey, span: Span, owns: bool) {
        let hit = self
            .walked
            .iter()
            .any(|w| overlap(w, changed) && (owns || changed.segs.len() <= w.segs.len()));
        if hit {
            let n = self.name_of(changed.root);
            self.report(Code::ChangedWhileLooping,
                span,
                "walked",
                format!("`{n}` cannot be changed while a `for` loop goes over it; collect the changes and make them after the loop, or loop over `copy {n}`"),
            );
        }
    }

    /// The place a `for` loop over `iter` reads from as it goes, if it does not work on a copy.
    /// Everything a loop over `iter` reads from as it goes: the place itself, and whatever an iterator or a
    /// view it walks points into.
    fn walked_places(&self, iter: &Expr, lends: bool) -> Vec<PlaceKey> {
        let mut out: Vec<PlaceKey> = self.walked_place(iter, lends).into_iter().collect();
        if let Some(&t) = self
            .typed
            .tys
            .get(&(self.file, iter.span.start, iter.span.end))
        {
            out.extend(self.sources(iter, t).places);
        }
        out
    }

    /// The names a loop binds point where the views in what it walks point.
    fn view_elements(&mut self, p: &Pattern, iter: &Expr) {
        let Some(&t) = self
            .typed
            .tys
            .get(&(self.file, iter.span.start, iter.span.end))
        else {
            return;
        };
        let found = self.sources(iter, t);
        let mut names = Vec::new();
        self.pattern_defs(p, &mut names);
        for n in names {
            if self
                .typed
                .local_tys
                .get(&n)
                .is_some_and(|t| self.holds_view(*t))
            {
                self.keep(n, found.places.clone());
            }
        }
    }

    fn walked_place(&self, iter: &Expr, lends: bool) -> Option<PlaceKey> {
        let mut e = Self::strip(iter);
        if let ExprKind::Index { base, index, .. } = &e.kind {
            if matches!(Self::strip(index).kind, ExprKind::Range { .. }) {
                e = Self::strip(base);
            }
        }
        if lends {
            return self.place_of(e);
        }
        let is_text = |e: &Expr| {
            self.typed
                .tys
                .get(&(self.file, e.span.start, e.span.end))
                .is_some_and(|t| {
                    matches!(self.typed.types.kind_of(*t), TyKind::String | TyKind::Str)
                })
        };
        // A walk over a text, or over a method of it (`s.chars()`, `s.split(",")`), reads the text itself.
        match &e.kind {
            ExprKind::Call { callee, .. } => match &Self::strip(callee).kind {
                ExprKind::Field { base, .. } if is_text(base) => self.origin_place(base),
                _ => None,
            },
            _ if is_text(e) => self.origin_place(e),
            _ => None,
        }
    }

    /// The names a pattern binds view `source`: replacing or changing it leaves them pointing at freed memory.
    fn view_pattern(&mut self, p: &Pattern, source: &Expr) {
        let Some(place) = self.place_of(source) else {
            // Names taken from a temporary point wherever its views do.
            if let Some(t) = self.expr_ty(source) {
                let found = self.sources(source, t);
                let mut names = Vec::new();
                self.pattern_defs(p, &mut names);
                for d in names {
                    if self
                        .typed
                        .local_tys
                        .get(&d)
                        .is_some_and(|t| self.holds_view(*t))
                    {
                        self.keep(d, found.places.clone());
                    }
                }
            }
            return;
        };
        let held = self.views.get(&place.root).cloned().unwrap_or_default();
        let mut names = Vec::new();
        self.pattern_defs(p, &mut names);
        for d in names {
            self.state.stale.remove(&d);
            self.viewed_at.insert(d, source.span);
            let views = self
                .typed
                .local_tys
                .get(&d)
                .is_some_and(|t| self.holds_view(*t));
            if views && !held.is_empty() {
                self.views.insert(d, held.clone());
            } else if self.local_owns(d) {
                self.views.insert(d, vec![place.clone()]);
            }
        }
    }

    fn pattern_defs(&self, p: &Pattern, out: &mut Vec<DefId>) {
        let mut name = |n: &Ident| {
            out.extend(self.res.decls.get(&(self.file, n.span.start)).copied());
        };
        match &p.kind {
            PatternKind::Binding { name: n, .. } => name(n),
            PatternKind::As { name: n, pattern } => {
                name(n);
                self.pattern_defs(pattern, out);
            }
            PatternKind::Tuple(ps) => {
                for s in ps {
                    self.pattern_defs(s, out);
                }
            }
            PatternKind::List(items) => {
                for it in items {
                    match it {
                        ListPatItem::Pattern(s) => self.pattern_defs(s, out),
                        ListPatItem::Rest { name: Some(n), .. } => {
                            out.extend(self.res.decls.get(&(self.file, n.span.start)).copied());
                        }
                        ListPatItem::Rest { .. } => {}
                    }
                }
            }
            PatternKind::Variant { args, .. } => {
                for a in args.iter().flatten() {
                    self.pattern_defs(&a.pattern, out);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for f in fields {
                    match &f.pattern {
                        Some(s) => self.pattern_defs(s, out),
                        None => {
                            out.extend(self.res.decls.get(&(self.file, f.name.span.start)).copied())
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The text at `changed` is being changed or moved: views of it are no longer safe to use.
    fn invalidate(&mut self, changed: &PlaceKey, span: Span) {
        self.invalidate_views(changed, span, false);
    }

    fn invalidate_views(&mut self, changed: &PlaceKey, span: Span, moved: bool) {
        let hit: Vec<DefId> = self
            .views
            .iter()
            .filter(|(v, o)| {
                **v != changed.root
                    && o.iter().any(|o| overlap(o, changed))
                    && (moved || !self.strand_views.contains(v))
            })
            .map(|(v, _)| *v)
            .collect();
        for v in hit {
            self.stale_roots.entry(v).or_insert(changed.root);
            self.state.stale.entry(v).or_insert(span);
        }
    }

    fn declared_outside_closure(&self, d: DefId) -> bool {
        match self.closures.last() {
            Some(c) => {
                let s = self.res.def(d).span;
                s.start < c.span.start || s.start >= c.span.end
            }
            None => false,
        }
    }

    /// A value whose copies are counted is copied wherever it goes, except where the code gives it away by name
    /// (`sink x`, `x.close!!()`): then the name is used up like any other.
    fn give_away_counted(&mut self, e: &Expr) {
        let e = Self::strip(e);
        let ExprKind::Name(id) = &e.kind else {
            return;
        };
        let hooked = self
            .typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .is_some_and(|t| self.typed.is_hooked(*t) && !self.typed.is_owning(*t));
        if !hooked {
            return;
        }
        if let Some(d) = self.def_at_use(id.span.start) {
            if let Some(&bind) = self.binds.get(&d) {
                if matches!(bind, Bind::Var | Bind::Const | Bind::Sink | Bind::Owned) {
                    self.take(d, bind, e.span);
                }
            }
        }
    }

    fn report_element(&mut self, d: DefId, span: Span) {
        let n = self.name_of(d);
        self.report(Code::MoveOfUnowned,
            span,
            "take",
            format!("`{n}` is an element of what the loop goes over, so it cannot be moved out; write `copy {n}`"),
        );
    }

    /// Does a loop over `iter` lend out elements that stay where they are? An iterator makes each value for the loop;
    /// a list, array, map or set keeps its own.
    fn lends_elements(&self, iter: &Expr) -> bool {
        self.typed
            .tys
            .get(&(self.file, iter.span.start, iter.span.end))
            .map(|t| self.typed.types.kind_of(*t))
            .is_some_and(|k| {
                matches!(
                    k,
                    TyKind::List(_)
                        | TyKind::Slice(_)
                        | TyKind::Array(..)
                        | TyKind::Soa(..)
                        | TyKind::Map(..)
                        | TyKind::Set(_)
                )
            })
    }

    /// `!!` uses its receiver up, so the receiver cannot be an element that its list still holds.
    fn check_consumed_element(&mut self, base: &Expr) {
        let b = Self::strip(base);
        match &b.kind {
            ExprKind::Index { index, .. }
                if !matches!(Self::strip(index).kind, ExprKind::Range { .. })
                    && !self.ty_owning(b) =>
            {
                let text = self.text(b.span).to_string();
                self.report(Code::MoveOfUnowned,
                    b.span,
                    "part",
                    format!("`{text}` stays where it is, so `!!` cannot use it up; take it out first (`pop!` or `remove!`)"),
                );
            }
            ExprKind::Name(id) if !self.ty_owning(b) => {
                if let Some(d) = self.def_at_use(id.span.start) {
                    if self.elements.contains(&d) {
                        self.report_element(d, b.span);
                    }
                }
            }
            _ => {}
        }
    }

    fn take(&mut self, d: DefId, bind: Bind, span: Span) {
        let n = self.name_of(d);
        if self.elements.contains(&d) {
            self.report_element(d, span);
            return;
        }
        if self.viewed_parts.contains(&d) {
            self.report(
                Code::MoveOfUnowned,
                span,
                "take",
                format!(
                    "`{n}` is part of another value, so it cannot be moved out; write `copy {n}`"
                ),
            );
            return;
        }
        match bind {
            Bind::Let => self.report(Code::MoveOfUnowned,
                span,
                "take",
                format!("`{n}` is read-only here, so it cannot be moved out; write `copy {n}`, or take the parameter with `sink`"),
            ),
            Bind::Inout => self.report(Code::MoveOfUnowned,
                span,
                "take",
                format!("`{n}` is `inout`, so it cannot be moved out; write `copy {n}`"),
            ),
            Bind::Part => self.report(Code::MoveOfUnowned,
                span,
                "take",
                format!("`{n}` is part of another value, so it cannot be moved out; write `copy {n}`"),
            ),
            Bind::View | Bind::ViewInout => {}
            Bind::Var | Bind::Const | Bind::Sink | Bind::Owned => {
                let captured_by_sink = self.closures.last().is_some_and(|c| {
                    c.caps.iter().any(|(cd, m)| *cd == d && *m == Some(Mode::Sink))
                });
                if self.declared_outside_closure(d) && self.is_linear_def(d) && !captured_by_sink {
                    self.report(Code::LinearNotConsumed,
                        span,
                        "linear",
                        format!("`{n}` is a `linear` value from outside this closure; capture it with `[sink {n}]` to consume it here"),
                    );
                }
                if !self.declared_outside_closure(d) || captured_by_sink {
                    let whole = PlaceKey {
                        root: d,
                        segs: Vec::new(),
                    };
                    self.check_walked(&whole, span, true);
                    self.check_lent(d, span, true);
                    self.invalidate_views(&whole, span, true);
                    self.state.moved.insert(d, span);
                    self.state.held.remove(&d);
                }
            }
        }
    }

    /// Checks that the root of a place may be changed.
    fn may_change(&mut self, d: DefId, span: Span) {
        let Some(&bind) = self.binds.get(&d) else {
            return;
        };
        let n = self.name_of(d);
        if !bind.can_change() {
            let is_self = n == "self";
            let msg = match bind {
                Bind::Const => {
                    format!("`{n}` is a `const`, so it cannot be changed; declare it with `var`")
                }
                Bind::Let if is_self => {
                    "this method takes `self` read-only; write `inout self` to change it"
                        .to_string()
                }
                Bind::Let => {
                    format!("`{n}` is a read-only parameter; write `inout {n}` to change it")
                }
                _ => format!(
                    "`{n}` only views part of another value; bind it with `inout {n}` to change it"
                ),
            };
            self.report(Code::ReadOnly, span, "change", msg);
            return;
        }
        if self.declared_outside_closure(d) {
            let ok = self.closures.last().is_some_and(|c| {
                c.caps
                    .iter()
                    .any(|(cd, m)| *cd == d && matches!(m, Some(Mode::Inout | Mode::Sink)))
            });
            if !ok {
                self.report(
                    Code::ClosureCapture,
                    span,
                    "capture",
                    format!("this closure changes `{n}`; capture it with `[inout {n}]`"),
                );
            }
        }
    }

    /// Reads along a place (checking liveness of the root and walking index expressions), without
    /// moving anything.
    fn place_read(&mut self, e: &Expr) {
        let e = Self::strip(e);
        match &e.kind {
            ExprKind::Name(id) => {
                if let Some(d) = self.def_at_use(id.span.start) {
                    self.touch(d, e.span, Ctx::Read, false);
                }
            }
            ExprKind::SelfValue => {
                if let Some(d) = self.def_at_use(e.span.start) {
                    self.touch(d, e.span, Ctx::Read, false);
                }
            }
            ExprKind::Field { base, name, .. } => {
                if self.def_at_use(name.span.start).is_none() {
                    self.place_read(base);
                }
            }
            ExprKind::TupleIndex { base, .. } => self.place_read(base),
            ExprKind::Index { base, index } => {
                self.place_read(base);
                self.expr(index, Ctx::Read);
            }
            ExprKind::Call { .. } if self.box_get_base(e).is_some() => {
                if let Some(b) = self.box_get_base(e) {
                    self.place_read(b);
                }
            }
            _ => self.expr(e, Ctx::Read),
        }
    }

    fn change_place(&mut self, e: &Expr) {
        if let Some(p) = self.place_of(e) {
            let owns = self.ty_owning(e);
            self.check_walked(&p, Self::strip(e).span, owns);
            self.may_change(p.root, Self::strip(e).span);
            self.check_lent(p.root, Self::strip(e).span, true);
            self.invalidate(&p, Self::strip(e).span);
        }
    }

    // ---- Expressions ---------------------------------------------------------------------------------

    fn expr(&mut self, e: &Expr, ctx: Ctx) {
        match &e.kind {
            ExprKind::Name(id) => {
                if let Some(d) = self.def_at_use(id.span.start) {
                    let owning = self.ty_owning(e);
                    self.touch(d, e.span, ctx, owning);
                }
            }
            ExprKind::SelfValue => {
                if let Some(d) = self.def_at_use(e.span.start) {
                    let owning = self.ty_owning(e);
                    self.touch(d, e.span, ctx, owning);
                }
            }
            ExprKind::Paren(i) => self.expr(i, ctx),
            // `x!` changes a variable, as an `inout` argument does.
            ExprKind::Asm(a) => {
                for o in &a.operands {
                    if o.changed {
                        self.change_place(&o.value);
                    } else {
                        self.expr(&o.value, Ctx::Read);
                    }
                }
            }
            ExprKind::Copy(i) => self.place_read(i),
            ExprKind::Try(i) => {
                self.expr(i, ctx);
                if self.closures.is_empty() {
                    self.exit_scopes(0, e.span, "`?` can return from here");
                }
            }
            ExprKind::Field { base, name, .. } => {
                if self.def_at_use(name.span.start).is_some() {
                    return;
                }
                self.chain(e, base, ctx);
            }
            ExprKind::TupleIndex { base, .. } => self.chain(e, base, ctx),
            ExprKind::Index { base, index } => {
                self.chain(e, base, ctx);
                self.expr(index, Ctx::Read);
            }
            ExprKind::Binary { op, lhs, rhs } => {
                use crate::token::Punct;
                match op {
                    Punct::AndAnd | Punct::OrOr => {
                        self.expr(lhs, Ctx::Read);
                        let s0 = self.state.clone();
                        self.expr(rhs, Ctx::Read);
                        self.state = merge(s0, std::mem::take(&mut self.state));
                    }
                    Punct::QuestionQuestion => {
                        self.expr(lhs, ctx);
                        let s0 = self.state.clone();
                        self.expr(rhs, ctx);
                        self.state = merge(s0, std::mem::take(&mut self.state));
                    }
                    _ => {
                        self.expr(lhs, Ctx::Read);
                        self.expr(rhs, Ctx::Read);
                    }
                }
            }
            ExprKind::IncDec { operand, .. } => {
                self.place_read(operand);
                self.change_place(operand);
            }
            ExprKind::Assign { op, lhs, rhs } => self.assign(*op, lhs, rhs),
            ExprKind::Tuple(es) => {
                for x in es {
                    self.expr(x, Ctx::Consume);
                }
            }
            ExprKind::List(items) | ExprKind::Set(items) | ExprKind::Soa(items) => {
                for i in items {
                    self.expr(&i.value, if i.spread { Ctx::Read } else { Ctx::Consume });
                }
            }
            ExprKind::Map(items) => {
                for i in items {
                    match i {
                        MapItem::Pair(k, v) => {
                            self.expr(k, Ctx::Consume);
                            self.expr(v, Ctx::Consume);
                        }
                        MapItem::Spread(s) => self.expr(s, Ctx::Read),
                    }
                }
            }
            ExprKind::StructLit { fields, .. } => {
                for f in fields {
                    match f {
                        StructInit::Field(FieldInit { value: Some(v), .. }) => {
                            self.expr(v, Ctx::Consume)
                        }
                        StructInit::Field(FieldInit { name, value: None }) => {
                            if let Some(d) = self.def_at_use(name.span.start) {
                                let owning = self
                                    .typed
                                    .local_tys
                                    .get(&d)
                                    .is_some_and(|t| self.typed.may_own(*t));
                                self.touch(d, name.span, Ctx::Consume, owning);
                            }
                        }
                        StructInit::Spread(s) => self.expr(s, Ctx::Read),
                    }
                }
            }
            ExprKind::Call { .. } if self.box_get_base(e).is_some() => {
                if let Some(b) = self.box_get_base(e) {
                    self.chain(e, b, ctx);
                }
            }
            ExprKind::Call { callee, args, mark } => self.call(e, callee, args, *mark),
            ExprKind::Ternary { cond, then, else_ } => {
                self.expr(cond, Ctx::Read);
                let s0 = self.state.clone();
                self.expr(then, ctx);
                let s1 = std::mem::replace(&mut self.state, s0);
                self.expr(else_, ctx);
                self.state = merge(s1, std::mem::take(&mut self.state));
            }
            ExprKind::Is { value, pattern } => {
                self.place_read(value);
                self.bind_pattern(pattern, Bind::View);
                self.view_pattern(pattern, value);
            }
            ExprKind::Closure(c) => self.closure(e, c),
            ExprKind::If(i) | ExprKind::Unless(i) => self.if_expr(i, ctx),
            ExprKind::Switch(s) => self.switch(s, ctx),
            ExprKind::Select(arms) => {
                let s0 = self.state.clone();
                let mut out: Option<State> = None;
                for arm in arms {
                    self.state = s0.clone();
                    if let Some(op) = &arm.op {
                        self.expr(op, Ctx::Read);
                    }
                    if let Some(b) = &arm.bind {
                        self.bind_name(b, None, Bind::View);
                    }
                    self.block(&arm.body, ctx);
                    let st = std::mem::take(&mut self.state);
                    out = Some(match out {
                        Some(o) => merge(o, st),
                        None => st,
                    });
                }
                if let Some(o) = out {
                    self.state = o;
                }
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => self.block(b, ctx),
            ExprKind::Scope { name, body } => {
                let handle = self.res.decls.get(&(self.file, name.span.start)).copied();
                if let Some(h) = handle {
                    let direct = body.stmts.iter().filter_map(|s| match &s.kind {
                        StmtKind::Decl(d) => Some(d.pattern.span),
                        _ => None,
                    });
                    self.task_scopes.push(TaskScope {
                        handle: h,
                        taken: Vec::new(),
                        lent: Vec::new(),
                        body: body.span,
                        direct: direct.collect(),
                    });
                }
                self.block(body, Ctx::Read);
                if handle.is_some() {
                    self.task_scopes.pop();
                }
            }
            ExprKind::Loop(b) => {
                let label = self.pending_label.take();
                self.run_loop(true, label, |w| w.block(b, Ctx::Read));
            }
            ExprKind::While { cond, body } => {
                let label = self.pending_label.take();
                self.run_loop(false, label, |w| {
                    w.expr(cond, Ctx::Read);
                    w.block(body, Ctx::Read);
                });
            }
            ExprKind::DoWhile { body, cond } => {
                let label = self.pending_label.take();
                self.run_loop(false, label, |w| {
                    w.block(body, Ctx::Read);
                    w.expr(cond, Ctx::Read);
                });
            }
            ExprKind::For(f) => self.for_expr(f),
            ExprKind::Labeled { label, body } => {
                self.pending_label = Some(self.text(label.span).to_string());
                self.expr(body, ctx);
                self.pending_label = None;
            }
            ExprKind::Guard { cond, else_ } => {
                self.expr(cond, Ctx::Read);
                let after = self.state.clone();
                self.block(else_, Ctx::Read);
                self.state = after;
            }
            ExprKind::Return(v) | ExprKind::Yield(v) => {
                if let Some(v) = v {
                    self.expr(v, Ctx::Consume);
                    // A collected generator keeps what it yields, so a view may not leave either way.
                    self.check_escape(v);
                    if matches!(e.kind, ExprKind::Return(_)) {}
                }
                if matches!(e.kind, ExprKind::Return(_)) {
                    self.exit_scopes(0, e.span, "this `return`");
                    self.state.dead = true;
                }
            }
            ExprKind::Become(v) => {
                self.expr(v, Ctx::Consume);
                self.check_become(v);
                self.exit_scopes(0, e.span, "this `become`");
                self.state.dead = true;
            }
            ExprKind::Defer(inner) => {
                // The deferred code runs when the scope ends: its uses are checked here, its moves
                // happen later.
                self.defers += 1;
                let saved = self.state.clone();
                self.expr(inner, Ctx::Read);
                self.state = saved;
            }
            ExprKind::Break { label, value } => {
                if let Some(v) = value {
                    self.expr(v, Ctx::Consume);
                }
                let name = label.as_ref().map(|l| self.text(l.span).to_string());
                let depth = self.find_loop(name.as_deref()).map(|f| f.scope_depth);
                if let Some(d) = depth {
                    self.exit_scopes(d, e.span, "this `break`");
                }
                let st = self.state.clone();
                if let Some(f) = self.find_loop(name.as_deref()) {
                    f.breaks.push(st);
                }
                self.state.dead = true;
            }
            ExprKind::Continue { label } => {
                let name = label.as_ref().map(|l| self.text(l.span).to_string());
                let depth = self.find_loop(name.as_deref()).map(|f| f.scope_depth);
                if let Some(d) = depth {
                    self.exit_scopes(d, e.span, "this `continue`");
                }
                let st = self.state.clone();
                if let Some(f) = self.find_loop(name.as_deref()) {
                    f.continues.push(st);
                }
                self.state.dead = true;
            }
            ExprKind::Meta(_) => {}
            ExprKind::MetaIf(i) => {
                let src = &self.program.module(self.file).src;
                if crate::meta::chooses_then(i, src, &self.program.target) {
                    self.block(&i.then, ctx);
                } else if let Some(el) = &i.else_ {
                    self.expr(el, ctx);
                }
            }
            _ => {
                let mut v = Generic { w: self };
                visit::walk_expr(&mut v, e);
            }
        }
        if !matches!(e.kind, ExprKind::Return(_) | ExprKind::Become(_)) && self.expr_never(e) {
            self.state.dead = true;
        }
    }

    /// `a.b`, `a[i]`: reading part of a variable. Taking an owning part out needs `copy`.
    fn chain(&mut self, e: &Expr, base: &Expr, ctx: Ctx) {
        self.place_read(base);
        if ctx == Ctx::Consume && self.ty_owning(e) {
            if let Some(p) = self.place_of(e) {
                if self.binds.contains_key(&p.root) {
                    let text = self.text(e.span).to_string();
                    let root = self.name_of(p.root);
                    self.report(
                        Code::MoveOfUnowned,
                        e.span,
                        "part",
                        format!("`{text}` cannot be taken out of `{root}`; write `copy {text}`"),
                    );
                }
            }
        }
    }

    fn find_loop(&mut self, label: Option<&str>) -> Option<&mut LoopFrame> {
        match label {
            Some(l) => self
                .loops
                .iter_mut()
                .rev()
                .find(|f| f.label.as_deref() == Some(l)),
            None => self.loops.last_mut(),
        }
    }

    fn assign(&mut self, op: crate::token::Punct, lhs: &Expr, rhs: &Expr) {
        use crate::token::Punct;
        if matches!(lhs.kind, ExprKind::Underscore) {
            self.expr(rhs, Ctx::Consume);
            return;
        }
        if op == Punct::Eq {
            self.expr(rhs, Ctx::Consume);
            let whole = self.place_of(lhs).filter(|p| p.segs.is_empty());
            if let Some(p) = whole {
                // A new value revives a moved variable.
                self.check_walked(&p, Self::strip(lhs).span, true);
                self.may_change(p.root, Self::strip(lhs).span);
                self.check_lent(p.root, Self::strip(lhs).span, true);
                self.invalidate(&p, Self::strip(lhs).span);
                self.track_view(p.root, rhs);
                let want = self.typed.local_tys.get(&p.root).copied();
                self.store(p.root, rhs, want);
                if self.state.held.contains(&p.root) {
                    let n = self.name_of(p.root);
                    self.report(
                        Code::LinearNotConsumed,
                        Self::strip(lhs).span,
                        "linear",
                        format!(
                            "`{n}` still holds a `linear` value; assigning over it would drop it"
                        ),
                    );
                }
                self.state.moved.remove(&p.root);
                self.track_linear(p.root);
                return;
            }
            // Writing a slot in place reads nothing, so a `strand_mut` of the braid lives on.
            let outer = self.taking_strand;
            self.taking_strand = self.place_of(lhs).map(|p| p.root);
            self.place_read(lhs);
            self.change_place(lhs);
            self.taking_strand = outer;
            if let Some(p) = self.place_of(lhs) {
                self.store(p.root, rhs, self.expr_ty(lhs));
            }
        } else {
            self.expr(rhs, Ctx::Read);
            self.place_read(lhs);
            self.change_place(lhs);
        }
    }

    fn if_expr(&mut self, i: &IfExpr, ctx: Ctx) {
        self.expr(&i.cond, Ctx::Read);
        let s0 = self.state.clone();
        self.block(&i.then, ctx);
        let s1 = std::mem::replace(&mut self.state, s0);
        if let Some(el) = &i.else_ {
            self.expr(el, ctx);
        }
        self.state = merge(s1, std::mem::take(&mut self.state));
    }

    fn switch(&mut self, s: &Switch, ctx: Ctx) {
        match s.mode {
            Some(Mode::Sink) => self.expr(&s.scrutinee, Ctx::Consume),
            Some(Mode::Inout) => {
                self.place_read(&s.scrutinee);
                self.change_place(&s.scrutinee);
            }
            _ => self.place_read(&s.scrutinee),
        }
        // Over a variable the names view part of it; over a temporary they own what they are given.
        let over_place = s.mode.is_none() && self.place_of(&s.scrutinee).is_some();
        let s0 = self.state.clone();
        let mut out: Option<State> = None;
        for arm in &s.arms {
            self.state = s0.clone();
            for p in &arm.patterns {
                let b = if s.mode == Some(Mode::Inout) {
                    Bind::ViewInout
                } else if over_place {
                    Bind::Part
                } else {
                    Bind::View
                };
                self.bind_pattern(p, b);
                if s.mode != Some(Mode::Sink) {
                    self.view_pattern(p, &s.scrutinee);
                }
            }
            if let Some(g) = &arm.guard {
                self.expr(g, Ctx::Read);
            }
            self.block(&arm.body, ctx);
            let st = std::mem::take(&mut self.state);
            out = Some(match out {
                Some(o) => merge(o, st),
                None => st,
            });
        }
        if let Some(o) = out {
            self.state = o;
        }
    }

    fn for_expr(&mut self, f: &ForExpr) {
        let label = self.pending_label.take();
        match &f.head {
            ForHead::Of { pats, iter } => {
                self.place_read(iter);
                let lends = self.lends_elements(iter);
                let walked = self.walked_places(iter, lends);
                let depth = self.walked.len();
                self.walked.extend(walked);
                let lent = self.lend_braids(iter);
                self.run_loop(false, label, |w| {
                    for p in pats {
                        w.bind_element(p, lends);
                        w.view_elements(p, iter);
                    }
                    w.block(&f.body, Ctx::Read);
                });
                self.walked.truncate(depth);
                self.lent_braids.truncate(lent);
            }
            ForHead::In { pat, iter } => {
                self.place_read(iter);
                let lends = self.lends_elements(iter);
                let walked = self.walked_places(iter, lends);
                let depth = self.walked.len();
                self.walked.extend(walked);
                let lent = self.lend_braids(iter);
                self.run_loop(false, label, |w| {
                    w.bind_element(pat, lends);
                    w.view_elements(pat, iter);
                    w.block(&f.body, Ctx::Read);
                });
                self.walked.truncate(depth);
                self.lent_braids.truncate(lent);
            }
            ForHead::C { init, cond, step } => {
                if let Some(s) = init {
                    self.stmt(s);
                }
                self.run_loop(false, label, |w| {
                    if let Some(c) = cond {
                        w.expr(c, Ctx::Read);
                    }
                    w.block(&f.body, Ctx::Read);
                    if let Some(st) = step {
                        w.expr(st, Ctx::Read);
                    }
                });
            }
        }
    }

    /// Walks a loop body twice, so a move in one pass is a use after a move in the next.
    /// `forever` is for `loop`, which only ends with `break`.
    fn run_loop(&mut self, forever: bool, label: Option<String>, mut one: impl FnMut(&mut Self)) {
        let s0 = self.state.clone();
        self.loops.push(LoopFrame {
            scope_depth: self.scopes.len(),
            label,
            breaks: Vec::new(),
            continues: Vec::new(),
        });
        one(self);
        let mut end = std::mem::take(&mut self.state);
        if let Some(f) = self.loops.last_mut() {
            for c in std::mem::take(&mut f.continues) {
                end = merge(end, c);
            }
        }
        let start2 = merge(s0, end);
        self.state = start2.clone();
        one(self);
        let mut end2 = std::mem::take(&mut self.state);
        let frame = self.loops.pop();
        let mut out = if forever {
            State {
                dead: true,
                ..State::default()
            }
        } else {
            merge(start2, std::mem::take(&mut end2))
        };
        if let Some(mut f) = frame {
            for c in f.continues.drain(..) {
                if !forever {
                    out = merge(out, c);
                }
            }
            for b in f.breaks.drain(..) {
                out = merge(out, b);
            }
        }
        self.state = out;
    }

    fn closure(&mut self, e: &Expr, c: &Closure) {
        let pre = self.state.clone();
        let mut caps = Vec::new();
        for cap in &c.captures {
            let Some(d) = self.def_at_use(cap.name.span.start) else {
                continue;
            };
            caps.push((d, cap.mode));
            match cap.mode {
                Some(Mode::Sink) => {
                    let owning = self
                        .typed
                        .local_tys
                        .get(&d)
                        .is_some_and(|t| self.typed.may_own(*t));
                    self.touch(d, cap.name.span, Ctx::Consume, owning);
                }
                Some(Mode::Inout) => {
                    self.touch(d, cap.name.span, Ctx::Read, false);
                    self.may_change(d, cap.name.span);
                    let whole = PlaceKey {
                        root: d,
                        segs: Vec::new(),
                    };
                    self.invalidate(&whole, cap.name.span);
                    self.closure_changes
                        .entry(e.span.start)
                        .or_default()
                        .push(d);
                }
                _ => self.touch(d, cap.name.span, Ctx::Read, false),
            }
        }
        // Inside the body the captured names are live; outside, the captures have taken effect.
        let after_captures = std::mem::replace(&mut self.state, pre);
        self.closures.push(ClosureFrame {
            scope_base: self.scopes.len(),
            span: e.span,
            caps,
            uses: Vec::new(),
        });
        // The modes the closure's type gives its parameters (`fn(inout int)`).
        let modes: Vec<Option<Mode>> = self
            .typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .map(|t| match self.typed.types.kind_of(*t) {
                TyKind::Fn(ps, ..) => ps.iter().map(|p| p.mode).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        for (i, p) in c.params.iter().enumerate() {
            // A closure's parameter is read-only unless its type says `inout` or `sink`, like a function's.
            let default = match modes.get(i).copied().flatten() {
                Some(Mode::Inout) => Bind::ViewInout,
                Some(Mode::Sink) => Bind::Sink,
                _ => Bind::Let,
            };
            self.bind_pattern(&p.pattern, default);
        }
        let ret = self
            .typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .and_then(|t| match self.typed.types.kind_of(*t) {
                TyKind::Fn(_, r, _) => Some(*r),
                _ => None,
            });
        let outer = std::mem::replace(&mut self.ret, ret);
        self.expr(&c.body, Ctx::Consume);
        self.check_escape(&c.body);
        self.ret = outer;
        let once = self
            .typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Fn(_, _, true)));
        if !once {
            let eaten = self.closures.last().and_then(|f| {
                f.caps
                    .iter()
                    .find(|(d, m)| *m == Some(Mode::Sink) && self.state.moved.contains_key(d))
                    .map(|(d, _)| *d)
            });
            if let Some(d) = eaten {
                let n = self.name_of(d);
                self.report(Code::CalledTwice,
                    e.span,
                    "once",
                    format!("this closure consumes `{n}`, so it can be called only once; use it where a `once fn` is expected, or consume `{n}` with `sink {n}`"),
                );
            }
        }
        let owned: Vec<DefId> = self
            .closures
            .last()
            .map(|f| {
                f.caps
                    .iter()
                    .filter(|(_, m)| *m == Some(Mode::Sink))
                    .map(|(d, _)| *d)
                    .collect()
            })
            .unwrap_or_default();
        self.report_held(&owned, e.span, "the closure ends");
        if let Some(f) = self.closures.pop() {
            let mut into = HashSet::new();
            let mut points = false;
            let holds_strand = f.uses.iter().any(|d| self.changes_slots(*d));
            for d in f.uses {
                if f.caps
                    .iter()
                    .any(|(c, m)| *c == d && *m == Some(Mode::Sink))
                {
                    continue;
                }
                // Plain data is copied into the closure; anything with memory of its own is pointed at.
                points |= self.local_owns(d) || self.lending.contains(&d);
                into.extend(
                    self.views
                        .get(&d)
                        .into_iter()
                        .flatten()
                        .map(|p| p.root)
                        .filter(|d| self.is_local(*d)),
                );
                if self.is_local(d) && self.local_owns(d) {
                    into.insert(d);
                }
                into.extend(self.looks_at.get(&d).into_iter().flatten().copied());
            }
            if points || !into.is_empty() {
                self.lending_closures.insert(e.span.start);
            }
            self.closure_looks_at.insert(e.span.start, into);
            if holds_strand {
                self.strand_closures.insert(e.span.start);
            }
        }
        self.state = after_captures;
    }

    /// `become f(args)` replaces this function's frame, so nothing local may be lent to the call.
    fn check_become(&mut self, call: &Expr) {
        if self.defers > 0 {
            self.report(Code::BecomeLocal,
                call.span,
                "become",
                "`become` cannot follow a `defer`: the deferred code would have to run after the call".to_string(),
            );
        }
        let ExprKind::Call { callee, args, .. } = &Self::strip(call).kind else {
            return;
        };
        let mut lent: Vec<(&Expr, bool)> = Vec::new();
        if let ExprKind::Field { base, name, .. } = &Self::strip(callee).kind {
            if self.def_at_use(name.span.start).is_none() {
                lent.push((base, false));
            }
        }
        for a in args {
            match a.mode {
                Some(Mode::Inout) => lent.push((&a.value, true)),
                Some(Mode::Sink) => {}
                _ => lent.push((&a.value, false)),
            }
        }
        for (x, changes) in lent {
            let Some(p) = self.place_of(x) else { continue };
            let local = matches!(
                self.binds.get(&p.root),
                Some(Bind::Var | Bind::Const | Bind::Sink | Bind::Owned)
            );
            if local && (changes || self.ty_owning(x)) {
                let n = self.name_of(p.root);
                self.report(Code::BecomeLocal,
                    Self::strip(x).span,
                    "become",
                    format!("`{n}` is a local variable and would be gone when `become` replaces this call; pass `sink {n}` or `copy {n}`"),
                );
            }
        }
    }

    // ---- Calls and exclusive access ---------------------------------------------------------------------

    fn is_constructor(&self, callee: &Expr) -> bool {
        match &Self::strip(callee).kind {
            ExprKind::DotName(_) => true,
            ExprKind::Name(id) => self.def_at_use(id.span.start).is_some_and(|d| {
                let def = self.res.def(d);
                matches!(def.kind, DefKind::Variant | DefKind::Struct | DefKind::Obj)
                    || (matches!(def.kind, DefKind::BuiltinFn | DefKind::BuiltinCase)
                        && matches!(def.name.as_str(), "ok" | "err" | "some" | "box"))
            }),
            ExprKind::Field { name, .. } => self
                .def_at_use(name.span.start)
                .is_some_and(|d| self.res.def(d).kind == DefKind::Variant),
            ExprKind::TypeApply { base, .. } => self.is_constructor(base),
            _ => false,
        }
    }

    fn is_spawn(&self, callee: &Expr) -> bool {
        match &Self::strip(callee).kind {
            ExprKind::Name(id) => self.def_at_use(id.span.start).is_some_and(|d| {
                let def = self.res.def(d);
                def.kind == DefKind::Fn && def.name == "spawn"
            }),
            _ => false,
        }
    }

    /// A thread may outlive the function that starts it, so what its closure uses must be copied
    /// or moved in; nothing changeable may be shared.
    fn check_spawn(&mut self, closure: &Expr, c: &Closure) {
        let mut found = Used { starts: Vec::new() };
        found.visit_expr(&c.body);
        let mut seen: Vec<DefId> = Vec::new();
        for start in found.starts {
            let Some(d) = self.def_at_use(start) else {
                continue;
            };
            if seen.contains(&d) || !self.binds.contains_key(&d) {
                continue;
            }
            let ds = self.res.def(d).span;
            if ds.start >= closure.span.start && ds.start < closure.span.end {
                continue; // declared inside the closure
            }
            seen.push(d);
            let n = self.name_of(d);
            let cap = c
                .captures
                .iter()
                .find(|cap| self.def_at_use(cap.name.span.start) == Some(d));
            match cap.map(|cp| cp.mode) {
                Some(Some(Mode::Inout)) => self.report(Code::SharedAcrossThreads,
                    closure.span,
                    "spawn",
                    format!("`{n}` is captured with `inout`, but another thread cannot change what this one can see; move it in with `sink {n}` or use `lock`"),
                ),
                Some(_) => {}
                None => {
                    let owning = self
                        .typed
                        .local_tys
                        .get(&d)
                        .is_some_and(|t| self.typed.may_own(*t));
                    if owning {
                        self.report(Code::SharedAcrossThreads,
                            closure.span,
                            "spawn",
                            format!("the new thread may outlive this function, so `{n}` must be moved in: capture it with `[sink {n}]` (`copy {n}` first to keep your own)"),
                        );
                    }
                }
            }
        }
    }

    fn is_par_for(&self, callee: &Expr) -> bool {
        let ExprKind::Name(id) = &Self::strip(callee).kind else {
            return false;
        };
        self.def_at_use(id.span.start).is_some_and(|d| {
            let def = self.res.def(d);
            def.kind == DefKind::Fn
                && def.name == "par_for"
                && def
                    .file
                    .is_some_and(|f| self.program.module(f).name == "tasks")
        })
    }

    /// `par_for` calls its body from several threads at once, so the body is written in the call (or is a
    /// named function) and what it uses from outside is only read: no `inout` or `sink` capture, and no
    /// closure from a variable, which may have one.
    fn check_par_for(&mut self, body: &Expr) {
        let c = match &Self::strip(body).kind {
            ExprKind::Closure(c) => c,
            kind => {
                let named_fn = matches!(kind, ExprKind::Name(id) if self
                    .def_at_use(id.span.start)
                    .is_some_and(|d| self.res.def(d).kind == DefKind::Fn));
                if !named_fn {
                    self.report(Code::SharedAcrossThreads,
                        body.span,
                        "par_for",
                        "`par_for` runs its body on several threads: write the closure in the call, or name a function".to_string(),
                    );
                }
                return;
            }
        };
        for cap in &c.captures {
            if matches!(cap.mode, Some(Mode::Inout | Mode::Sink)) {
                let n = self.text(cap.name.span).to_string();
                self.report(Code::SharedAcrossThreads,
                    body.span,
                    "par_for",
                    format!("`{n}` is captured to be changed, but `par_for` runs its body on several threads at once; use `atomic`, `lock` or a channel"),
                );
            }
        }
        let mut found = Used { starts: Vec::new() };
        found.visit_expr(&c.body);
        for start in found.starts {
            let Some(d) = self.def_at_use(start) else {
                continue;
            };
            let ds = self.res.def(d).span;
            if ds.start >= body.span.start && ds.start < body.span.end
                || !self.binds.contains_key(&d)
            {
                continue;
            }
            let is_closure = self
                .typed
                .local_tys
                .get(&d)
                .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Fn(..)));
            if is_closure {
                let n = self.name_of(d);
                self.report(Code::SharedAcrossThreads,
                    body.span,
                    "par_for",
                    format!("`{n}` is a closure, which may change what it uses, so `par_for`'s threads cannot share it"),
                );
                break;
            }
        }
    }

    /// `s.spawn(closure)` on a `scope` handle: no two tasks may change or consume the same variable.
    fn check_scope_task(&mut self, callee: &Expr, args: &[Arg]) {
        let ExprKind::Field { base, name, .. } = &Self::strip(callee).kind else {
            return;
        };
        if self.text(name.span) != "spawn" {
            return;
        }
        let ExprKind::Name(id) = &Self::strip(base).kind else {
            return;
        };
        let Some(h) = self.def_at_use(id.span.start) else {
            return;
        };
        let Some(idx) = self.task_scopes.iter().position(|s| s.handle == h) else {
            return;
        };
        for a in args {
            let ExprKind::Closure(c) = &Self::strip(&a.value).kind else {
                continue;
            };
            self.check_task_views(idx, a.value.span, c);
            for cap in &c.captures {
                if !matches!(cap.mode, Some(Mode::Inout | Mode::Sink)) {
                    continue;
                }
                let Some(d) = self.def_at_use(cap.name.span.start) else {
                    continue;
                };
                if self.task_scopes[idx].taken.contains(&d) {
                    let n = self.name_of(d);
                    self.report(Code::SharedAcrossThreads,
                        cap.name.span,
                        "spawn",
                        format!("`{n}` is captured by two tasks, and at least one of them changes or consumes it"),
                    );
                } else {
                    self.task_scopes[idx].taken.push(d);
                    if cap.mode == Some(Mode::Sink) {
                        self.sunk_into_task.insert(d);
                    }
                }
            }
        }
    }

    /// The end of a `scope` waits for its tasks before the scope's own variables go. A variable of
    /// a block inside it (a loop body, an `if`) is gone sooner, so a task may only have it by `sink`
    /// unless it is a plain number that is copied.
    fn check_task_views(&mut self, idx: usize, closure: Span, c: &Closure) {
        let mut found = Used { starts: Vec::new() };
        found.visit_expr(&c.body);
        let mut seen: Vec<DefId> = Vec::new();
        for start in found.starts {
            let Some(d) = self.def_at_use(start) else {
                continue;
            };
            if seen.contains(&d) || !self.binds.contains_key(&d) {
                continue;
            }
            seen.push(d);
            let at = self.res.def(d).span.start;
            let within = |s: Span| at >= s.start && at < s.end;
            let scope = &self.task_scopes[idx];
            if !within(scope.body) || within(closure) || scope.direct.iter().any(|s| within(*s)) {
                continue;
            }
            let mode = c
                .captures
                .iter()
                .find(|cap| self.def_at_use(cap.name.span.start) == Some(d))
                .and_then(|cap| cap.mode);
            if mode == Some(Mode::Sink) {
                continue;
            }
            let plain = self.typed.local_tys.get(&d).is_some_and(|t| {
                matches!(
                    self.typed.types.kind_of(*t),
                    TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
                )
            });
            if plain && mode != Some(Mode::Inout) {
                continue;
            }
            let n = self.name_of(d);
            self.report(Code::SharedAcrossThreads,
                closure,
                "spawn",
                format!("`{n}` is gone when its block ends, but the task may still be running: move it in with `[sink {n}]` (`copy` it first to keep your own), or declare it directly in the `scope` block"),
            );
        }
    }

    fn call(&mut self, e: &Expr, callee: &Expr, args: &[Arg], mark: CallMark) {
        self.check_scope_task(callee, args);
        if self.is_spawn(callee) {
            for a in args {
                if let ExprKind::Closure(c) = &Self::strip(&a.value).kind {
                    self.check_spawn(&a.value, c);
                }
            }
        }
        if self.is_par_for(callee) {
            if let Some(body) = args.get(1) {
                self.check_par_for(&body.value);
            }
        }
        let ctor = self.is_constructor(callee);
        let mut accesses: Vec<Access> = Vec::new();
        let mut stored: Vec<(DefId, &Expr, Option<Ty>)> = Vec::new();
        let receiver = match &Self::strip(callee).kind {
            ExprKind::Field { base, name, .. } if self.def_at_use(name.span.start).is_none() => {
                Some(&**base)
            }
            _ => None,
        };
        match receiver {
            Some(base) => match mark {
                CallMark::Changes => {
                    let outer = self.taking_strand;
                    if self.is_strand_mut(e) {
                        self.taking_strand = self.place_of(base).map(|p| p.root);
                    }
                    self.check_window_length(callee, base);
                    if let ExprKind::Field { name, .. } = &Self::strip(callee).kind {
                        let stores = ["push", "insert", "pushFront", "pushBack", "add", "append"];
                        if stores.contains(&self.text(name.span)) {
                            if let Some(p) = self.place_of(base) {
                                for (n, a) in args.iter().enumerate() {
                                    // The argument is walked below; what a closure looks at is known after that.
                                    let want = self.element_ty(base, n);
                                    stored.push((p.root, &a.value, want));
                                }
                            }
                        }
                    }
                    self.place_read(base);
                    self.change_place(base);
                    self.access(base, true, &mut accesses);
                    self.taking_strand = outer;
                }
                CallMark::Consumes => {
                    self.check_consumed_element(base);
                    self.expr(base, Ctx::Consume);
                    self.give_away_counted(base);
                    self.access(base, true, &mut accesses);
                }
                CallMark::None => {
                    self.expr(base, Ctx::Read);
                    self.access(base, false, &mut accesses);
                }
            },
            // `f!!()` on a `once fn` value: the call uses `f` up.
            None if mark == CallMark::Consumes => self.expr(callee, Ctx::Consume),
            None => self.expr(callee, Ctx::Read),
        }
        for a in args {
            match a.mode {
                Some(Mode::Inout) => {
                    self.place_read(&a.value);
                    self.change_place(&a.value);
                    self.access(&a.value, true, &mut accesses);
                }
                Some(Mode::Sink) => {
                    self.expr(&a.value, Ctx::Consume);
                    self.give_away_counted(&a.value);
                    self.access(&a.value, true, &mut accesses);
                }
                _ if ctor && !a.spread => self.expr(&a.value, Ctx::Consume),
                _ if self.typed.implicit_moves.contains(&(
                    self.file,
                    a.value.span.start,
                    a.value.span.end,
                )) =>
                {
                    self.expr(&a.value, Ctx::Consume);
                    self.access(&a.value, true, &mut accesses);
                }
                _ => {
                    self.expr(&a.value, Ctx::Read);
                    self.access(&a.value, false, &mut accesses);
                }
            }
        }
        for (root, value, want) in stored {
            let want = want.or_else(|| self.typed.local_tys.get(&root).copied());
            self.store(root, value, want);
        }
        // A shared handle (`lock<[str]>`) is filled through the closure it is given.
        let filled = receiver.filter(|r| {
            mark == CallMark::Changes
                || self
                    .expr_ty(r)
                    .is_some_and(|t| self.typed.holds_sync(self.res, self.program, t))
        });
        self.filled(filled, callee, args);
        let lent = args
            .iter()
            .filter(|a| !matches!(a.mode, Some(Mode::Inout | Mode::Sink)))
            .map(|a| &a.value);
        for e in receiver
            .filter(|_| mark == CallMark::None)
            .into_iter()
            .chain(lent)
        {
            self.access_views(e, &mut accesses);
        }
        self.copy_views(e, receiver, args, &mut accesses);
        self.exclusive(&accesses);
        self.closure_aliases(receiver, args);
        self.strand_aliases(receiver, args);
        self.kept_closures(e, callee, args);
        self.lend_to_task(callee, args);
        self.module_views(e, callee, receiver, args);
    }

    /// A call that changes a container of views (`l.fill!(s)`, `add(l!, s)`, a closure that fills a list it
    /// captured) may leave it pointing into anything else the call was lent.
    fn filled(&mut self, receiver: Option<&Expr>, callee: &Expr, args: &[Arg]) {
        let inout = args
            .iter()
            .filter(|a| a.mode == Some(Mode::Inout))
            .map(|a| &a.value);
        let mut targets: Vec<(DefId, Ty, Option<u32>)> = receiver
            .into_iter()
            .chain(inout)
            .filter_map(|e| {
                let t = self.expr_ty(e)?;
                let p = self.place_of(e)?;
                self.holds_views_inside(t)
                    .then_some((p.root, t, Some(e.span.start)))
            })
            .collect();
        let callee = Self::strip(callee);
        let changes = match &callee.kind {
            ExprKind::Name(id) => self
                .def_at_use(id.span.start)
                .and_then(|d| self.changers.get(&d)),
            _ => None,
        };
        for &d in changes.into_iter().flatten() {
            if let Some(&t) = self.typed.local_tys.get(&d) {
                if self.holds_views_inside(t) {
                    targets.push((d, t, None));
                }
            }
        }
        for (root, ty, at) in targets {
            for a in args {
                if at == Some(a.value.span.start) {
                    continue;
                }
                let mut found = views::Sources::default();
                if a.mode == Some(Mode::Sink) {
                    self.add_held(&a.value, &mut found);
                } else {
                    self.add_lent(&a.value, ty, true, &mut found);
                }
                self.add_captured(&a.value, &mut found);
                // The same rules as storing it here: nothing shorter-lived than the container may go in.
                let home = self.depths.get(&root).copied().unwrap_or(usize::MAX);
                let outside = self.binds.get(&root) == Some(&Bind::Inout);
                let mut short: Vec<DefId> = found
                    .places
                    .iter()
                    .map(|p| p.root)
                    .filter(|d| {
                        *d != root
                            && (outside && self.is_local(*d)
                                || self.depths.get(d).is_some_and(|x| *x > home))
                    })
                    .collect();
                if !outside && short.iter().all(|&d| self.can_keep_alive(d, home)) {
                    for d in short.drain(..) {
                        self.keep_alive(d, root);
                    }
                }
                let short = short.first().copied();
                if let Some(d) = short {
                    let (n, r) = (self.name_of(d), self.name_of(root));
                    self.report(
                        Code::EscapingView,
                        a.value.span,
                        "escape",
                        format!("this call may keep in `{r}` what points into `{n}`, which is gone before `{r}` is; give it a value that lives as long as `{r}`"),
                    );
                }
                self.report_temp(&found);
                let locals: Vec<DefId> = found
                    .places
                    .iter()
                    .map(|p| p.root)
                    .filter(|d| *d != root && self.is_local(*d))
                    .collect();
                self.looks_at.entry(root).or_default().extend(locals);
                self.keep(root, found.places);
            }
        }
    }

    /// Does this name hold a `strand_mut`?
    fn changes_slots(&self, name: DefId) -> bool {
        self.strand_fns.contains(&name)
            || self
                .typed
                .local_tys
                .get(&name)
                .is_some_and(|t| self.holds_strand_mut(*t))
    }

    /// `name` holds `value`: remember it if that is, or contains, a closure with a `strand_mut`.
    fn mark_strand_fn(&mut self, name: DefId, value: &Expr) {
        let span = value.span;
        if self.met_strand_fn.get()
            || self
                .strand_closures
                .iter()
                .any(|at| (span.start..span.end).contains(at))
        {
            self.strand_fns.insert(name);
        }
    }

    fn is_strand_mut(&self, e: &Expr) -> bool {
        self.typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .is_some_and(|t| self.holds_strand_mut(*t))
    }

    /// The variables whose slots `e` can change: a `strand_mut`, or a closure that has one.
    fn strand_sources(&self, e: &Expr) -> Vec<DefId> {
        let inner = Self::strip(e);
        let held = match &inner.kind {
            ExprKind::Closure(_) if self.strand_closures.contains(&inner.span.start) => {
                self.closure_looks_at.get(&inner.span.start)
            }
            ExprKind::Name(id) => self
                .def_at_use(id.span.start)
                .filter(|d| self.strand_fns.contains(d))
                .and_then(|d| self.looks_at.get(&d)),
            _ => None,
        };
        if let Some(found) = held {
            return found.iter().copied().collect();
        }
        match self.typed.tys.get(&(self.file, e.span.start, e.span.end)) {
            Some(&t) if self.holds_strand_mut(t) => {
                self.sources(e, t).places.iter().map(|p| p.root).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The variables a view argument (a `str`, a window, an iterator) points into. A strand is left out: it
    /// reads its slots by copy.
    fn view_sources(&self, e: &Expr) -> Vec<DefId> {
        match self.typed.tys.get(&(self.file, e.span.start, e.span.end)) {
            Some(&t)
                if self.holds_view(t)
                    && !self.holds_strand_mut(t)
                    && !matches!(self.typed.types.kind_of(t), TyKind::Adt(d, _) if self.res.def(*d).name == "strand") =>
            {
                self.sources(e, t).places.iter().map(|p| p.root).collect()
            }
            _ => Vec::new(),
        }
    }

    /// The variable `d` is used: a `strand_mut` into it that is used again after this is an error, and so is
    /// this use inside a loop that goes over one.
    fn braid_used(&mut self, d: DefId, span: Span) {
        if self.taking_strand == Some(d) {
            return;
        }
        if self.lent_braids.contains(&d) {
            let n = self.name_of(d);
            self.report(Code::ExclusiveAccess, span, "exclusive",
                format!("`{n}` cannot be used inside a `for` loop over its `strand_mut`; use it before or after the loop, or take what you need first"),
            );
        }
        let holders: Vec<DefId> = self
            .views
            .iter()
            .filter(|(v, o)| **v != d && o.iter().any(|p| p.root == d) && self.changes_slots(**v))
            .map(|(v, _)| *v)
            .chain(
                self.strand_fns
                    .iter()
                    .filter(|f| self.looks_at.get(*f).is_some_and(|b| b.contains(&d)))
                    .copied(),
            )
            .collect();
        for v in holders {
            if let std::collections::hash_map::Entry::Vacant(slot) = self.state.stale.entry(v) {
                slot.insert(span);
                self.stale_roots.insert(v, d);
                self.braid_reused.insert(v);
            }
        }
    }

    /// A `for` loop over a `strand_mut` lends its braid to the loop. Returns how many were lent before.
    fn lend_braids(&mut self, iter: &Expr) -> usize {
        let before = self.lent_braids.len();
        let found = self.strand_sources(iter);
        self.lent_braids.extend(found);
        before
    }

    /// A `strand_mut` handed to the same call as its braid: the callee could read the braid while it
    /// changes its slots.
    fn strand_aliases(&mut self, receiver: Option<&Expr>, args: &[Arg]) {
        let operands: Vec<&Expr> = receiver
            .into_iter()
            .chain(args.iter().map(|a| &a.value))
            .collect();
        for (i, strand) in operands.iter().enumerate() {
            let braids = self.strand_sources(strand);
            if braids.is_empty() {
                continue;
            }
            for (j, other) in operands.iter().enumerate() {
                if i == j {
                    continue;
                }
                let closure = Self::strip(other).span.start;
                let captured = matches!(Self::strip(other).kind, ExprKind::Closure(_))
                    .then(|| {
                        let read = self.closure_looks_at.get(&closure).into_iter().flatten();
                        let changed = self.closure_changes.get(&closure).into_iter().flatten();
                        read.copied()
                            .chain(changed.copied())
                            .find(|d| braids.contains(d))
                    })
                    .flatten();
                let place = self
                    .place_of(other)
                    .filter(|p| braids.contains(&p.root))
                    .filter(|p| p.segs.is_empty() || self.ty_owning(other))
                    .map(|p| p.root);
                let viewed = self
                    .view_sources(other)
                    .into_iter()
                    .find(|d| braids.contains(d));
                if let Some(d) = place.or(captured).or(viewed) {
                    let n = self.name_of(d);
                    self.report(Code::ExclusiveAccess, other.span, "exclusive",
                        format!("`{n}` cannot be passed to a call that is also given its `strand_mut`; pass `copy {n}`"),
                    );
                }
            }
        }
    }

    /// A closure that changes or points at a local, handed to the same call as that local.
    fn closure_aliases(&mut self, receiver: Option<&Expr>, args: &[Arg]) {
        let mut changed: Vec<DefId> = Vec::new();
        let mut read: Vec<DefId> = Vec::new();
        for a in args {
            let v = Self::strip(&a.value);
            let (writes, points) = match &v.kind {
                ExprKind::Closure(_) => (
                    self.closure_changes.get(&v.span.start),
                    self.closure_looks_at.get(&v.span.start),
                ),
                ExprKind::Name(id) => {
                    let d = self.def_at_use(id.span.start);
                    let fun = d.filter(|d| {
                        self.typed
                            .local_tys
                            .get(d)
                            .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Fn(..)))
                    });
                    (
                        fun.and_then(|d| self.changers.get(&d)),
                        fun.and_then(|d| self.looks_at.get(&d)),
                    )
                }
                _ => (None, None),
            };
            changed.extend(writes.into_iter().flatten().copied());
            read.extend(points.into_iter().flatten().copied());
        }
        if changed.is_empty() && read.is_empty() {
            return;
        }
        let others = receiver
            .into_iter()
            .map(|e| (e, None))
            .chain(args.iter().map(|a| (&a.value, a.mode)));
        for (e, mode) in others {
            let mut views = Vec::new();
            self.access_views(e, &mut views);
            if let Some(a) = views.iter().find(|a| changed.contains(&a.place.root)) {
                let n = self.name_of(a.place.root);
                self.report(
                    Code::ExclusiveAccess,
                    e.span,
                    "exclusive",
                    format!("`{n}` is used by this call and changed by the closure it is given; pass `copy {n}`"),
                );
            }
            let Some(p) = self.place_of(e) else {
                continue;
            };
            if !self.ty_owning(e) {
                continue;
            }
            let n = self.name_of(p.root);
            if changed.contains(&p.root) {
                self.report(Code::ExclusiveAccess,
                    e.span,
                    "exclusive",
                    format!("`{n}` is used by this call and changed by the closure it is given; pass `copy {n}`"),
                );
            } else if mode.is_some() && read.contains(&p.root) {
                self.report(Code::ExclusiveAccess,
                    e.span,
                    "exclusive",
                    format!("`{n}` is changed or given away by this call and also used by the closure it is given; give the closure a copy"),
                );
            }
        }
    }

    /// A `sink` parameter may keep what it is given for as long as it likes (`spawn` runs it on a task that
    /// can outlive this function), so a closure that points at this function's variables cannot go there.
    fn kept_closures(&mut self, call: &Expr, callee: &Expr, args: &[Arg]) {
        if self.scope_of(callee).is_some() {
            return;
        }
        let def = self
            .typed
            .calls
            .get(&(self.file, call.span.start, call.span.end))
            .map(|c| c.def)
            .or_else(|| match &Self::strip(callee).kind {
                ExprKind::Name(id) => self.def_at_use(id.span.start),
                _ => None,
            });
        let Some(info) = def.and_then(|d| self.typed.fn_infos.get(&d)) else {
            return;
        };
        let params = &info.params;
        let spawn = self.is_spawn(callee);
        for (p, a) in params.iter().zip(args) {
            if p.mode != Some(Mode::Sink)
                || !matches!(self.typed.types.kind_of(p.ty), TyKind::Fn(..))
            {
                continue;
            }
            let v = Self::strip(&a.value);
            // A closure written in a `spawn` call has its own rule.
            if spawn && matches!(v.kind, ExprKind::Closure(_)) {
                continue;
            }
            let param = matches!(&v.kind, ExprKind::Name(id) if self
                .def_at_use(id.span.start)
                .is_some_and(|d| self.binds.get(&d) == Some(&Bind::Let)
                    && self.res.def(d).kind == DefKind::Param));
            if self.lends(v) || param {
                self.report(Code::SharedAcrossThreads,
                    v.span,
                    "spawn",
                    "this closure may point at variables that are gone before the call is done with it; capture them with `[sink x]`, or take it as a `sink` parameter".to_string(),
                );
            }
        }
    }

    fn scope_of(&self, callee: &Expr) -> Option<usize> {
        let ExprKind::Field { base, name, .. } = &Self::strip(callee).kind else {
            return None;
        };
        if self.text(name.span) != "spawn" {
            return None;
        }
        let ExprKind::Name(id) = &Self::strip(base).kind else {
            return None;
        };
        let h = self.def_at_use(id.span.start)?;
        self.task_scopes.iter().position(|s| s.handle == h)
    }

    /// A task runs until its `scope` ends, so what it did not take stays lent to it until then.
    fn lend_to_task(&mut self, callee: &Expr, args: &[Arg]) {
        let Some(idx) = self.scope_of(callee) else {
            return;
        };
        for a in args {
            let ExprKind::Closure(c) = &Self::strip(&a.value).kind else {
                continue;
            };
            let mut found = Used { starts: Vec::new() };
            found.visit_expr(&c.body);
            for start in found.starts {
                let Some(d) = self.def_at_use(start) else {
                    continue;
                };
                let at = self.res.def(d).span.start;
                let inside = at >= a.value.span.start && at < a.value.span.end;
                if inside || !self.binds.contains_key(&d) || d == self.task_scopes[idx].handle {
                    continue;
                }
                let mode = c
                    .captures
                    .iter()
                    .find(|cap| self.def_at_use(cap.name.span.start) == Some(d))
                    .and_then(|cap| cap.mode);
                let shared = self
                    .typed
                    .local_tys
                    .get(&d)
                    .is_some_and(|t| self.typed.holds_sync(self.res, self.program, *t));
                if mode == Some(Mode::Sink) || shared {
                    continue;
                }
                let writes = mode == Some(Mode::Inout);
                if writes || self.local_owns(d) {
                    self.task_scopes[idx].lent.push((d, writes));
                }
            }
        }
    }

    /// The parent may not change (or, when a task writes it, even read) what a task still has.
    fn check_lent(&mut self, d: DefId, span: Span, changing: bool) {
        if !self.closures.is_empty() {
            return;
        }
        let lent = self
            .task_scopes
            .iter()
            .flat_map(|s| &s.lent)
            .any(|(l, writes)| *l == d && (changing || *writes));
        if lent {
            let n = self.name_of(d);
            self.report(Code::SharedAcrossThreads,
                span,
                "spawn",
                format!("`{n}` is still used by a task of this `scope`; wait for the scope to end, or give the task its own copy (`[sink {n}]`)"),
            );
        }
    }

    /// The callee can reach module variables. One it can change must not be lent to it, looped over or
    /// viewed while it runs.
    fn module_views(&mut self, e: &Expr, callee: &Expr, receiver: Option<&Expr>, args: &[Arg]) {
        let written = self.effects.call(self.res, self.typed, self.file, e);
        for v in written {
            let lent = args
                .iter()
                .filter(|a| a.mode != Some(Mode::Sink))
                .map(|a| &a.value);
            for a in receiver.into_iter().chain(lent) {
                let direct = modvars::root(self.res, self.file, Self::strip(a)) == Some(v)
                    && self.ty_owning(a);
                let view = self
                    .origin_place(a)
                    .is_some_and(|p| p.root == v && self.is_view(a));
                if direct || view {
                    let n = self.name_of(v);
                    let f = self.text(callee.span).to_string();
                    self.report(
                        Code::ModuleValueMoved,
                        a.span,
                        "module",
                        format!(
                            "`{f}` can change `{n}` while this call still uses it; pass `copy {n}`"
                        ),
                    );
                }
            }
            let whole = PlaceKey {
                root: v,
                segs: Vec::new(),
            };
            self.invalidate(&whole, e.span);
            self.check_walked(&whole, e.span, true);
        }
    }

    fn is_view(&self, e: &Expr) -> bool {
        self.typed
            .tys
            .get(&(self.file, e.span.start, e.span.end))
            .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Str | TyKind::Slice(_)))
    }

    /// Records the place an argument names. Reads of plain values are copies and do not count.
    /// A window of a list (`xs[1..3]`) can change its elements but not its length: it does not own the buffer.
    fn check_window_length(&mut self, callee: &Expr, base: &Expr) {
        let b = Self::strip(base);
        let is_range = matches!(&b.kind, ExprKind::Index { index, .. }
            if matches!(Self::strip(index).kind, ExprKind::Range { .. }));
        let is_slice = self
            .typed
            .tys
            .get(&(self.file, b.span.start, b.span.end))
            .is_some_and(|t| matches!(self.typed.types.kind_of(*t), TyKind::Slice(_)));
        if !is_range && !is_slice {
            self.check_array_length(callee, b);
            return;
        }
        let ExprKind::Field { name, .. } = &Self::strip(callee).kind else {
            return;
        };
        let m = self.text(name.span);
        if matches!(
            m,
            "push"
                | "pop"
                | "insert"
                | "remove"
                | "clear"
                | "extend"
                | "retain"
                | "truncate"
                | "dedup"
                | "reserve"
        ) {
            let m = m.to_string();
            self.report(Code::WindowResize,
                Self::strip(base).span,
                "window",
                format!("`{m}!` changes the length, but a window (`xs[a..b]` or a `[T..]` parameter) is only a view of part of a list; call it on the list itself"),
            );
        }
    }

    /// A fixed array shares the methods of `list`, but it has no length to change: only the ones that move elements
    /// around in place may change one.
    fn check_array_length(&mut self, callee: &Expr, base: &Expr) {
        let mut ty = match self
            .typed
            .tys
            .get(&(self.file, base.span.start, base.span.end))
        {
            Some(t) => *t,
            None => return,
        };
        while let TyKind::Box(inner) = self.typed.types.kind_of(ty) {
            ty = *inner;
        }
        if !matches!(self.typed.types.kind_of(ty), TyKind::Array(..)) {
            return;
        }
        let ExprKind::Field { name, .. } = &Self::strip(callee).kind else {
            return;
        };
        let m = self.text(name.span);
        if matches!(m, "sort" | "sortBy" | "sort_by" | "reverse" | "swap") {
            return;
        }
        let m = m.to_string();
        self.report(Code::WindowResize,
            base.span,
            "window",
            format!("`{m}!` may change the length, but a fixed array has a fixed size: only `sort!`, `sortBy!`, `reverse!`, `swap!` and `a[i] = v` change one; copy it into a list first with `a.toList()`"),
        );
    }

    fn access(&self, e: &Expr, changes: bool, out: &mut Vec<Access>) {
        let Some(place) = self.place_of(e) else {
            return;
        };
        if !changes && !self.ty_owning(e) {
            return;
        }
        out.push(Access {
            place,
            changes,
            span: Self::strip(e).span,
        });
    }

    /// What a view handed to a call points into is read by that call, as much as a place named in it.
    fn access_views(&self, e: &Expr, out: &mut Vec<Access>) {
        if !self.expr_ty(e).is_some_and(|t| self.holds_view(t)) {
            return;
        }
        let mut found = views::Sources::default();
        if let Some(t) = self.expr_ty(e) {
            self.add_lent(e, t, false, &mut found);
        }
        out.extend(found.places.into_iter().map(|place| Access {
            place,
            changes: false,
            span: Self::strip(e).span,
        }));
    }

    /// A `str` argument pointing into what the same call changes or gives away gets its own copy, when the
    /// callee has nowhere to keep it: nothing it returns holds a view, and what it may change is plain text
    /// or a list of plain values.
    fn copy_views(
        &mut self,
        call: &Expr,
        receiver: Option<&Expr>,
        args: &[Arg],
        accesses: &mut Vec<Access>,
    ) {
        let key = (self.file, call.span.start, call.span.end);
        let Some(info) = self
            .typed
            .calls
            .get(&key)
            .and_then(|c| self.typed.fn_infos.get(&c.def))
        else {
            return;
        };
        if self
            .expr_ty(call)
            .is_some_and(|t| self.holds_view(t) || self.typed.holds_sync(self.res, self.program, t))
        {
            return;
        }
        let plain = |t: Ty| match self.typed.types.kind_of(t) {
            TyKind::String => true,
            TyKind::List(e) => matches!(
                self.typed.types.kind_of(*e),
                TyKind::String | TyKind::Int(_) | TyKind::Float(_) | TyKind::Bool | TyKind::Char
            ),
            _ => false,
        };
        let changed = receiver.into_iter().chain(
            args.iter()
                .filter(|a| matches!(a.mode, Some(Mode::Inout | Mode::Sink)))
                .map(|a| &a.value),
        );
        for e in changed {
            if !self.expr_ty(e).is_some_and(plain) {
                return;
            }
        }
        // A callee can also keep its argument in a module value.
        let module_keeps = self.res.defs.iter().enumerate().any(|(i, d)| {
            d.module.is_some()
                && matches!(d.kind, DefKind::Var | DefKind::Const)
                && self.typed.local_tys.get(&DefId(i as u32)).is_some_and(|t| {
                    self.typed.holds_sync(self.res, self.program, *t)
                        || (d.kind == DefKind::Var && self.holds_view(*t))
                })
        });
        if module_keeps {
            return;
        }
        for a in args {
            if self.expr_ty(&a.value).is_some_and(|t| {
                self.typed.holds_sync(self.res, self.program, t)
                    || matches!(self.typed.types.kind_of(t), TyKind::Fn(..))
            }) {
                return;
            }
        }
        for (p, a) in info.params.iter().zip(args) {
            if a.mode.is_some()
                || a.label.is_some()
                || a.spread
                || p.variadic
                || !matches!(self.typed.types.kind_of(p.ty), TyKind::Str)
            {
                continue;
            }
            let span = Self::strip(&a.value).span;
            let clashes = accesses.iter().any(|x| {
                x.span == span
                    && accesses
                        .iter()
                        .any(|y| y.changes && overlap(&x.place, &y.place))
            });
            if clashes {
                accesses.retain(|x| x.span != span);
                if let Ok(mut copied) = self.typed.copied_args.lock() {
                    copied.insert((self.file, a.value.span.start, a.value.span.end));
                }
            }
        }
    }

    fn exclusive(&mut self, accesses: &[Access]) {
        for (j, b) in accesses.iter().enumerate() {
            for a in &accesses[..j] {
                if (a.changes || b.changes) && overlap(&a.place, &b.place) {
                    let n = self.name_of(b.place.root);
                    self.report(Code::ExclusiveAccess,
                        b.span,
                        "exclusive",
                        format!("`{n}` is changed or given away by this call and also used by another argument of it; copy one of them first"),
                    );
                    break;
                }
            }
        }
    }
}

/// Falls back to the generic tree walk for expressions without special rules.
struct Generic<'w, 'a> {
    w: &'w mut Walker<'a>,
}

impl<'w, 'a> Visitor for Generic<'w, 'a> {
    fn visit_expr(&mut self, e: &Expr) {
        // The tree outlives the walk; the visitor trait just cannot say so.
        let e: &Expr = unsafe { &*(e as *const Expr) };
        self.w.expr(e, Ctx::Read);
    }
    fn visit_pattern(&mut self, p: &Pattern) {
        let p: &Pattern = unsafe { &*(p as *const Pattern) };
        self.w.bind_pattern(p, Bind::View);
    }
    fn visit_stmt(&mut self, s: &Stmt) {
        let s: &Stmt = unsafe { &*(s as *const Stmt) };
        self.w.stmt(s);
    }
    fn visit_block(&mut self, b: &Block) {
        let b: &Block = unsafe { &*(b as *const Block) };
        self.w.block(b, Ctx::Read);
    }
    fn visit_type(&mut self, _t: &Type) {}
}

/// Collects where names (and `self`) are used.
struct Used {
    starts: Vec<u32>,
}

impl Visitor for Used {
    fn visit_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Name(id) => self.starts.push(id.span.start),
            ExprKind::SelfValue => self.starts.push(e.span.start),
            _ => {}
        }
        visit::walk_expr(self, e);
    }
}
