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
//! - **Views follow their text.** A name that holds a `str` view (`const w = s[0..3]`, `s.trim()`) is unusable
//!   once the text it points into is reassigned, changed in place or moved: `s = ...`, `s.clear!()`, `take(sink s)`.
//!   Use the view before that, or keep a `string`. Views returned by ordinary calls are not tracked yet.
//!   A `strand` follows its braid the same way, but only a move leaves it behind: writing the braid's slots
//!   is writing what the strand reads.
//! - **Closures** change outer variables only when they capture them with `inout`.
//!
//! Moves are tracked through branches and loops: after an `if`, a variable is moved when either
//! side moved it; a loop body is walked twice so a move in one pass shows up as a use after a move
//! in the next. Code after `return`, `break` and `continue` is not checked.

use crate::ast::*;
use crate::package::{Diagnostic, ModuleId, Program};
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
        let mut w = Walker::new(program, res, typed, m.id, &effects);
        w.top(&m.file.stmts);
        w.diags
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
    /// Names that hold a `str` view, with the place the text belongs to.
    views: HashMap<DefId, PlaceKey>,
    /// The views that are strands of a braid. A strand reads the braid's own slots, so writing them is
    /// fine; only moving the braid away leaves it behind.
    strand_views: HashSet<DefId>,
    /// What each variable points into: the locals that must live at least as long as it does.
    borrows: HashMap<DefId, HashSet<DefId>>,
    /// The same for each closure expression, by where it starts.
    closure_borrows: HashMap<u32, HashSet<DefId>>,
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
            strand_views: HashSet::new(),
            borrows: HashMap::new(),
            closure_borrows: HashMap::new(),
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

    fn report(&mut self, span: Span, key: &'static str, message: String) {
        if self.state.dead || !self.seen.insert((span.start, key)) {
            return;
        }
        self.diags.push(Diagnostic {
            module: self.file,
            span,
            message,
            warning: false,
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
        f(self);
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
                self.report(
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
            return;
        }
        let mut into: Vec<DefId> = self.borrowed(e).into_iter().collect();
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
                self.report(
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
            _ => {
                let ty = self
                    .typed
                    .tys
                    .get(&(self.file, e.span.start, e.span.end))
                    .map(|t| self.typed.types.kind_of(*t));
                let is_str = matches!(ty, Some(TyKind::Str));
                // A `strand` (a view of every other slot of a braid) points into the braid's own memory.
                let is_strand = matches!(ty, Some(TyKind::Adt(d, _)) if matches!(self.res.def(*d).name.as_str(), "strand" | "strand_mut"));
                if !is_str && !is_strand {
                    return;
                }
                let Some(root) = self.origin_root(e) else {
                    return;
                };
                let local = matches!(
                    self.binds.get(&root),
                    Some(Bind::Var | Bind::Const | Bind::Sink | Bind::Owned)
                );
                let owns = is_strand
                    || self
                        .typed
                        .local_tys
                        .get(&root)
                        .is_some_and(|t| self.typed.may_own(*t));
                if local && owns {
                    let n = self.name_of(root);
                    let what = if is_strand { "strand" } else { "str" };
                    let fix = if is_strand {
                        "return a copy (`.toList()`) instead"
                    } else {
                        "return a `string` instead (`... to string`)"
                    };
                    self.report(
                        e.span,
                        "escape",
                        format!("this `{what}` points into `{n}`, which is gone when the function ends; {fix}"),
                    );
                }
            }
        }
    }

    fn is_local(&self, d: DefId) -> bool {
        matches!(
            self.binds.get(&d),
            Some(Bind::Var | Bind::Const | Bind::Sink | Bind::Owned)
        )
    }

    fn local_owns(&self, d: DefId) -> bool {
        self.typed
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
    fn borrowed(&self, e: &Expr) -> HashSet<DefId> {
        let mut out = HashSet::new();
        self.gather(e, &mut out);
        out
    }

    fn gather(&self, e: &Expr, out: &mut HashSet<DefId>) {
        let e = Self::strip(e);
        match &e.kind {
            ExprKind::Closure(_) => {
                out.extend(
                    self.closure_borrows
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
                                out.extend(self.borrows.get(&d).into_iter().flatten().copied());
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
                    out.extend(self.borrows.get(&d).into_iter().flatten().copied());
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
                    out.extend(self.borrows.get(&root).into_iter().flatten().copied());
                }
            }
        }
    }

    /// `value` goes into the variable `root`: nothing it points at may be declared further in than `root`.
    fn store(&mut self, root: DefId, value: &Expr) {
        let into = self.borrowed(value);
        let home = self.depths.get(&root).copied().unwrap_or(usize::MAX);
        let mut inner: Vec<DefId> = into
            .iter()
            .copied()
            .filter(|d| self.depths.get(d).is_some_and(|x| *x > home))
            .collect();
        inner.sort_by_key(|d| self.res.def(*d).span.start);
        if let Some(&d) = inner.first() {
            let (n, r) = (self.name_of(d), self.name_of(root));
            self.report(
                value.span,
                "escape",
                format!("this points into `{n}`, which is gone before `{r}` is; give `{r}` its own copy (`[sink {n}]` for a closure, `to string` for text), or declare `{n}` further out"),
            );
        }
        self.borrows.entry(root).or_default().extend(into);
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
        if let (PatternKind::Binding { name, .. }, Some(init)) = (&d.pattern.kind, &d.init) {
            if let Some(&def) = self.res.decls.get(&(self.file, name.span.start)) {
                self.track_view(def, init);
                let into = self.borrowed(init);
                self.borrows.insert(def, into);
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
        // Using a closure that changes what a loop walks is a change.
        for root in self.changers.get(&d).cloned().unwrap_or_default() {
            let whole = PlaceKey {
                root,
                segs: Vec::new(),
            };
            self.check_walked(&whole, span, true);
        }
        if let Some(&at) = self.state.moved.get(&d) {
            let (n, line) = (self.name_of(d), self.line_of(at));
            self.report(
                span,
                "moved",
                format!("`{n}` was moved on line {line} and cannot be used again; write `copy {n}` there to keep it"),
            );
            return;
        }
        if let Some(&at) = self.state.stale.get(&d) {
            let (n, line) = (self.name_of(d), self.line_of(at));
            let src = self
                .views
                .get(&d)
                .map(|p| self.name_of(p.root))
                .unwrap_or("its source");
            self.report(
                span,
                "stale",
                format!("`{n}` points into `{src}`, which was changed or moved on line {line}; use `{n}` before that, or keep a copy of your own (`to string` for text, `.toList()` for a strand)"),
            );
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
                match self.views.get(&p.root) {
                    Some(o) if p.segs.is_empty() => Some(o.clone()),
                    _ => Some(p),
                }
            }
            ExprKind::Field { base, .. }
            | ExprKind::TupleIndex { base, .. }
            | ExprKind::Index { base, .. } => match self.place_of(e) {
                Some(p) => Some(self.views.get(&p.root).cloned().unwrap_or(p)),
                None => self.origin_place(base),
            },
            ExprKind::Call { callee, .. } => match &Self::strip(callee).kind {
                ExprKind::Field { base, .. } => self.origin_place(base),
                _ => None,
            },
            _ => None,
        }
    }

    /// `name` now holds the `str` value of `init`: remember what it points into, so that changing that text
    /// makes the view unusable.
    fn track_view(&mut self, name: DefId, init: &Expr) {
        self.views.remove(&name);
        self.state.stale.remove(&name);
        self.strand_views.remove(&name);
        let ty = self
            .typed
            .tys
            .get(&(self.file, init.span.start, init.span.end))
            .map(|t| self.typed.types.kind_of(*t));
        let is_str = matches!(ty, Some(TyKind::Str));
        let is_strand = matches!(ty, Some(TyKind::Adt(d, _)) if matches!(self.res.def(*d).name.as_str(), "strand" | "strand_mut"));
        if !is_str && !is_strand {
            return;
        }
        let Some(origin) = self.origin_place(init) else {
            return;
        };
        // Read-only parameters and pattern names cannot change while the function runs.
        if !matches!(
            self.binds.get(&origin.root),
            Some(
                Bind::Var | Bind::Const | Bind::Sink | Bind::Owned | Bind::Inout | Bind::ViewInout
            )
        ) {
            return;
        }
        self.views.insert(name, origin);
        if is_strand {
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
            self.report(
                span,
                "walked",
                format!("`{n}` cannot be changed while a `for` loop goes over it; collect the changes and make them after the loop, or loop over `copy {n}`"),
            );
        }
    }

    /// The place a `for` loop over `iter` reads from as it goes, if it does not work on a copy.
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
            return;
        };
        let mut names = Vec::new();
        self.pattern_defs(p, &mut names);
        for d in names {
            self.state.stale.remove(&d);
            if self.local_owns(d) {
                self.views.insert(d, place.clone());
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
                    && overlap(o, changed)
                    && (moved || !self.strand_views.contains(v))
            })
            .map(|(v, _)| *v)
            .collect();
        for v in hit {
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
        self.report(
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
                self.report(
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
                span,
                "take",
                format!(
                    "`{n}` is part of another value, so it cannot be moved out; write `copy {n}`"
                ),
            );
            return;
        }
        match bind {
            Bind::Let => self.report(
                span,
                "take",
                format!("`{n}` is read-only here, so it cannot be moved out; write `copy {n}`, or take the parameter with `sink`"),
            ),
            Bind::Inout => self.report(
                span,
                "take",
                format!("`{n}` is `inout`, so it cannot be moved out; write `copy {n}`"),
            ),
            Bind::Part => self.report(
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
                    self.report(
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
            self.report(span, "change", msg);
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
                self.invalidate(&p, Self::strip(lhs).span);
                self.track_view(p.root, rhs);
                self.store(p.root, rhs);
                if self.state.held.contains(&p.root) {
                    let n = self.name_of(p.root);
                    self.report(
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
            self.place_read(lhs);
            self.change_place(lhs);
            if let Some(p) = self.place_of(lhs) {
                self.store(p.root, rhs);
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
                let walked = self.walked_place(iter, lends);
                let depth = self.walked.len();
                self.walked.extend(walked);
                self.run_loop(false, label, |w| {
                    for p in pats {
                        w.bind_element(p, lends);
                    }
                    w.block(&f.body, Ctx::Read);
                });
                self.walked.truncate(depth);
            }
            ForHead::In { pat, iter } => {
                self.place_read(iter);
                let lends = self.lends_elements(iter);
                let walked = self.walked_place(iter, lends);
                let depth = self.walked.len();
                self.walked.extend(walked);
                self.run_loop(false, label, |w| {
                    w.bind_element(pat, lends);
                    w.block(&f.body, Ctx::Read);
                });
                self.walked.truncate(depth);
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
        self.expr(&c.body, Ctx::Consume);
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
                self.report(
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
            for d in f.uses {
                if f.caps
                    .iter()
                    .any(|(c, m)| *c == d && *m == Some(Mode::Sink))
                {
                    continue;
                }
                // Plain data is copied into the closure; anything with memory of its own is pointed at.
                if self.is_local(d) && self.local_owns(d) {
                    into.insert(d);
                }
                into.extend(self.borrows.get(&d).into_iter().flatten().copied());
            }
            self.closure_borrows.insert(e.span.start, into);
        }
        self.state = after_captures;
    }

    /// `become f(args)` replaces this function's frame, so nothing local may be lent to the call.
    fn check_become(&mut self, call: &Expr) {
        if self.defers > 0 {
            self.report(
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
                self.report(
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
                Some(Some(Mode::Inout)) => self.report(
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
                        self.report(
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
                    self.report(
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
                self.report(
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
                self.report(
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
            self.check_task_borrows(idx, a.value.span, c);
            for cap in &c.captures {
                if !matches!(cap.mode, Some(Mode::Inout | Mode::Sink)) {
                    continue;
                }
                let Some(d) = self.def_at_use(cap.name.span.start) else {
                    continue;
                };
                if self.task_scopes[idx].taken.contains(&d) {
                    let n = self.name_of(d);
                    self.report(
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
    fn check_task_borrows(&mut self, idx: usize, closure: Span, c: &Closure) {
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
            self.report(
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
        let mut stored: Vec<(DefId, &Expr)> = Vec::new();
        let receiver = match &Self::strip(callee).kind {
            ExprKind::Field { base, name, .. } if self.def_at_use(name.span.start).is_none() => {
                Some(&**base)
            }
            _ => None,
        };
        match receiver {
            Some(base) => match mark {
                CallMark::Changes => {
                    self.check_window_length(callee, base);
                    if let ExprKind::Field { name, .. } = &Self::strip(callee).kind {
                        let stores = ["push", "insert", "pushFront", "pushBack", "add", "append"];
                        if stores.contains(&self.text(name.span)) {
                            if let Some(p) = self.place_of(base) {
                                for a in args {
                                    // The argument is walked below; a closure's borrows are known after that.
                                    stored.push((p.root, &a.value));
                                }
                            }
                        }
                    }
                    self.place_read(base);
                    self.change_place(base);
                    self.access(base, true, &mut accesses);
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
        for (root, value) in stored {
            self.store(root, value);
        }
        self.exclusive(&accesses);
        self.closure_aliases(receiver, args);
        self.module_borrows(e, callee, receiver, args);
    }

    /// A closure that changes a local, handed to the same call as that local.
    fn closure_aliases(&mut self, receiver: Option<&Expr>, args: &[Arg]) {
        let mut changed: Vec<DefId> = Vec::new();
        for a in args {
            let v = Self::strip(&a.value);
            let of = match &v.kind {
                ExprKind::Closure(_) => self.closure_changes.get(&v.span.start),
                ExprKind::Name(id) => self
                    .def_at_use(id.span.start)
                    .and_then(|d| self.changers.get(&d)),
                _ => None,
            };
            changed.extend(of.into_iter().flatten().copied());
        }
        if changed.is_empty() {
            return;
        }
        let lent = args.iter().filter(|a| a.mode.is_none()).map(|a| &a.value);
        for e in receiver.into_iter().chain(lent) {
            let Some(p) = self.place_of(e) else {
                continue;
            };
            if changed.contains(&p.root) && self.ty_owning(e) {
                let n = self.name_of(p.root);
                self.report(
                    e.span,
                    "exclusive",
                    format!("`{n}` is used by this call and changed by the closure it is given; pass `copy {n}`"),
                );
            }
        }
    }

    /// The callee can reach module variables. One it can change must not be lent to it, looped over or
    /// viewed while it runs.
    fn module_borrows(&mut self, e: &Expr, callee: &Expr, receiver: Option<&Expr>, args: &[Arg]) {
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
            self.report(
                Self::strip(base).span,
                "window",
                format!("`{m}!` changes the length, but a window (`xs[a..b]` or a `[T..]` parameter) only borrows part of a list; call it on the list itself"),
            );
        }
    }

    /// A fixed array borrows the methods of `list`, but it has no length to change: only the ones that move elements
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
        self.report(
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

    fn exclusive(&mut self, accesses: &[Access]) {
        for (j, b) in accesses.iter().enumerate() {
            for a in &accesses[..j] {
                if (a.changes || b.changes) && overlap(&a.place, &b.place) {
                    let n = self.name_of(b.place.root);
                    self.report(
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
