//! The state of the function being lowered, and the small operations on it: blocks, memory access,
//! scopes with their drops, and early exits.

use super::*;

/// Where a name's value is.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Local {
    /// A scalar kept in an SSA value (a parameter, a `const`).
    Val(Value),
    /// Storage at an address. `flag` is a one-byte slot that is 1 while the variable still owns its
    /// value (cleared when it is moved), for values that need dropping.
    Slot {
        ptr: Value,
        ty: Ty,
        flag: Option<Value>,
    },
}

/// What lowering an expression gave.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Res {
    Val(Value),
    /// Nothing to use (the expression has no value).
    Unit,
    /// Control never gets past this expression.
    Never,
}

pub(crate) struct LoopCtx {
    pub label: Option<String>,
    pub cont: BlockId,
    pub exit: BlockId,
    /// Type of the value `break` carries, for `loop`.
    pub break_ty: Option<IrTy>,
    /// Where a Mem-typed `break` value is written.
    pub break_dst: Option<Value>,
    /// How many scopes were open outside the loop.
    pub scope_depth: usize,
    /// For `break`, when it leaves more scopes than `continue` (a loop over a generator).
    pub break_depth: Option<usize>,
}

pub(crate) type Fail = (Span, String);

pub(crate) enum ScopeItem<'a> {
    /// A value to destroy when the scope ends.
    Drop {
        ptr: Value,
        ty: Ty,
        flag: Option<Value>,
    },
    /// A part of a value still being built (ty), or with no type its raw allocation. The item is taken
    /// back once the value is whole, so it only runs when `?`, `return`, `break` or `continue` leaves first.
    Partial {
        /// Which holding it is: an address alone does not say, as a whole and its first part share one.
        id: usize,
        ptr: Value,
        ty: Option<Ty>,
    },
    /// Code to run when the scope ends.
    Defer(&'a Expr),
    /// A library function to call when the scope ends (`rtRunPending` at the end of `main`).
    CoreCall(&'static str),
    /// The end of a `scope` block: wait for its tasks. Runs before anything else of the scopes
    /// being left is destroyed, since the tasks may still use it.
    Join(Value),
}

pub(crate) struct FnState<'a> {
    /// The branch whose error is being passed on, while its own value is lowered.
    pub passing: Option<(ModuleId, u32, u32)>,
    /// How many parts of values being built have been held.
    pub held_ids: usize,
    /// The handle of the `scope` whose body is the next block to be lowered.
    pub join_next: Option<Value>,
    /// Printing in the `#(x:?)` form.
    pub debug: bool,
    /// Names of the `scope s { ... }` blocks being lowered.
    /// A closure written right at a call that only reads its function parameter: it cannot outlive the call, so its environment may live on the stack.
    pub stack_env: Option<(u32, u32)>,
    /// The element of the loop being entered, for the body of an iterator ending.
    pub item: Option<super::consume::LoopItem>,
    /// Where the `xs` of an `xs.iter()` is that the next loop reads in place.
    pub in_place_source: Option<(u32, u32)>,
    /// Lowering the closure of an `async fn` body: everything it captures moves in.
    pub async_wrap: bool,
    /// Fresh owning scalars (an object, a box) nobody has taken yet, with the flag that says whether this scope still owes their drop.
    pub owed: HashMap<Value, (Vec<Value>, Ty)>,
    /// Owed values that a jump passes to a block parameter: the parameter owns their flags once the block starts.
    pub joins: HashMap<(BlockId, usize), (Vec<Value>, Ty)>,
    /// The function being lowered, and the block a tail call to it jumps to (when it can).
    pub cur_def: Option<DefId>,
    /// In a struct's `init`: `self`, and for each field that owns something the flag that says whether
    /// it holds a value yet, so that the first assignment drops nothing.
    pub init_fields: Option<(DefId, HashMap<String, Value>)>,
    /// The last bit field whose place was taken: the temporary, the struct and the bits.
    pub last_bit: Option<(Value, Value, super::bits::Bits)>,
    pub tail_head: Option<BlockId>,
    pub func: Func,
    pub file: ModuleId,
    pub cur: Option<BlockId>,
    /// The type arguments of this instance.
    pub subst: HashMap<DefId, Ty>,
    pub locals: HashMap<DefId, Local>,
    /// The scope each variable was declared in.
    pub decl_scopes: HashMap<DefId, usize>,
    pub scopes: Vec<Vec<ScopeItem<'a>>>,
    /// Index of the scope that must own a `string` made for a `str` view inside a conditional arm:
    /// the view outlives the arm, so the temporary has to as well.
    pub hoist: Option<usize>,
    /// The closure argument being lowered for a `sink` parameter of a free function: it outlives the
    /// caller's frame, so it may not point into it (`spawn`).
    pub no_ref: Option<(u32, u32)>,
    /// The call being lowered is of a function without a receiver.
    pub free_call: bool,
    pub loops: Vec<LoopCtx>,
    /// In a generator, what `yield` does.
    pub sink: Option<generator::Sink<'a>>,
    /// The generators whose loop bodies are being lowered, innermost last.
    pub parked: Vec<generator::Parked<'a>>,
    /// The generators being walked in place, so one that walks itself is called instead.
    pub inlining: Vec<DefId>,
    /// One block per message and place, so a stop says where it was (the place is the line of the expression).
    pub stops: HashMap<(String, Span), BlockId>,
    /// The place (a location, `Span::at`) of the expression being lowered; no location is the default span.
    pub loc: Span,
    pub pending_label: Option<String>,
    /// The (concrete) return type and where a memory result is written.
    pub ret_ty: Ty,
    pub sret: Option<Value>,
    /// The local that every `return` names: it is built where the result goes, so returning it copies nothing.
    pub ret_local: Option<DefId>,
    pub fail: Option<Fail>,
    /// The drop flag of a temporary a pattern is being tested against: names the pattern binds point into it, and moving one out moves the whole temporary.
    pub bind_flag: Option<Value>,
    /// What `scrutinee` found for the temporary it just built.
    pub scrut_flag: Option<Value>,
}

impl<'a> FnState<'a> {
    pub fn empty(void: Ty) -> FnState<'a> {
        FnState {
            debug: false,
            sink: None,
            parked: Vec::new(),
            inlining: Vec::new(),
            join_next: None,
            passing: None,
            held_ids: 0,
            stack_env: None,
            item: None,
            in_place_source: None,
            async_wrap: false,
            owed: HashMap::new(),
            joins: HashMap::new(),
            cur_def: None,
            init_fields: None,
            last_bit: None,
            tail_head: None,
            func: Func::new("", &[], IrTy::Void),
            file: ModuleId(0),
            cur: None,
            subst: HashMap::new(),
            locals: HashMap::new(),
            decl_scopes: HashMap::new(),
            scopes: Vec::new(),
            hoist: None,
            no_ref: None,
            free_call: false,
            loops: Vec::new(),
            stops: HashMap::new(),
            loc: Span::default(),
            pending_label: None,
            ret_ty: void,
            sret: None,
            ret_local: None,
            fail: None,
            bind_flag: None,
            scrut_flag: None,
        }
    }
}

impl<'a> Lowerer<'a> {
    // ---- Failure ------------------------------------------------------------------------------------

    pub(crate) fn unsupported(&mut self, span: Span, what: &str) -> Res {
        if self.f.fail.is_none() {
            self.f.fail = Some((span, what.to_string()));
        }
        Res::Never
    }

    pub(crate) fn failed(&self) -> bool {
        self.f.fail.is_some()
    }

    // ---- Emitting -----------------------------------------------------------------------------------

    pub(crate) fn emit(&mut self, op: Op, ty: Option<IrTy>, span: Span) -> Option<Value> {
        let b = self.f.cur?;
        let loc = self.loc_of(span);
        self.f.func.emit_at(b, op, ty, loc)
    }

    /// The location of a source span of the function being lowered: its file's number and its line. A span that
    /// says nowhere (`0..0`) has no location.
    pub(crate) fn loc_of(&mut self, span: Span) -> Span {
        if span == Span::default() {
            return Span::default();
        }
        let file = self.f.file;
        let n = match self.file_nums.get(&file) {
            Some(n) => *n,
            None => {
                let m = self.program.module(file);
                self.module.files.push(m.path.clone());
                let n = self.module.files.len() as u32;
                self.file_nums.insert(file, n);
                self.line_idx
                    .insert(file, crate::span::LineIndex::new(&m.src));
                n
            }
        };
        let m = self.program.module(file);
        let (line, _) = self.line_idx[&file].line_col(&m.src, span.start);
        let at = Span::at(n, line as u32);
        if !self.columns {
            return at;
        }
        let before = &m.src[..span.start as usize];
        let col = before.len() - before.rfind('\n').map_or(0, |i| i + 1);
        at.within(col as u32, span.len())
    }

    /// Makes `local` the home of the definition `def`, and tells a debugger about it.
    pub(crate) fn bind_local(&mut self, def: DefId, local: Local) {
        self.note_debug_var(def, &local);
        self.f.locals.insert(def, local);
    }

    fn note_debug_var(&mut self, def: DefId, local: &Local) {
        use crate::ir::{DebugKind, DebugLoc, DebugVar};
        if !self.debug {
            return;
        }
        let d = self.res.def(def);
        // Names the compiler makes up have no source to show.
        if d.name.is_empty() || d.name.starts_with('$') || d.span == Span::default() {
            return;
        }
        let Some(&ty) = self.typed.local_tys.get(&def) else {
            return;
        };
        let (name, span) = (d.name.clone(), d.span);
        let loc = match local {
            Local::Val(v) => DebugLoc::Val(*v),
            Local::Slot { ptr, .. } => DebugLoc::Mem(*ptr),
        };
        let shown = self.typed.show(ty);
        let kind = match self.typed.types.kind(self.typed.types.shallow(ty)) {
            TyKind::Int(k) if k.bits() <= 64 => DebugKind::Int {
                bytes: (k.bits() / 8) as u8,
                signed: k.signed(),
            },
            TyKind::Float(crate::types::FloatKind::F32) => DebugKind::Float { bytes: 4 },
            TyKind::Float(crate::types::FloatKind::F64) => DebugKind::Float { bytes: 8 },
            TyKind::Bool => DebugKind::Bool,
            TyKind::Char => DebugKind::Char,
            TyKind::String | TyKind::Str => DebugKind::Text,
            _ => DebugKind::Other,
        };
        let from = self.loc_of(span);
        self.f.func.vars.push(DebugVar {
            name,
            ty: shown,
            kind,
            loc,
            from,
        });
    }

    pub(crate) fn konst(&mut self, ty: IrTy, c: Const, span: Span) -> Value {
        self.emit(Op::Const(ty, c), Some(ty), span)
            .unwrap_or(Value(0))
    }

    pub(crate) fn i64c(&mut self, n: i64) -> Value {
        self.konst(IrTy::I64, Const::Int(n as i128), Span::new(0, 0))
    }

    pub(crate) fn terminate(&mut self, t: Term) {
        if let Some(b) = self.f.cur.take() {
            self.f.func.terminate(b, t);
        }
    }

    pub(crate) fn jump(&mut self, to: BlockId, args: Vec<Value>) {
        for (i, a) in args.iter().enumerate() {
            if let Some((flags, ty)) = self.f.owed.get(a).cloned() {
                self.f
                    .joins
                    .entry((to, i))
                    .or_insert_with(|| (Vec::new(), ty))
                    .0
                    .extend(flags);
            }
        }
        self.terminate(Term::Jump(Target { block: to, args }));
    }

    pub(crate) fn branch(&mut self, c: Value, yes: BlockId, no: BlockId) {
        self.terminate(Term::Branch(
            c,
            Target {
                block: yes,
                args: vec![],
            },
            Target {
                block: no,
                args: vec![],
            },
        ));
    }

    pub(crate) fn start(&mut self, b: BlockId) {
        self.f.cur = Some(b);
        let params = self.f.func.block_params(b).to_vec();
        for (i, p) in params.into_iter().enumerate() {
            if let Some(entry) = self.f.joins.remove(&(b, i)) {
                self.f.owed.insert(p, entry);
            }
        }
    }

    pub(crate) fn new_block(&mut self, params: &[IrTy]) -> BlockId {
        self.f.func.new_block(params)
    }

    pub(crate) fn vty(&self, v: Value) -> IrTy {
        self.f.func.ty(v)
    }

    /// The block that stops the program with this message (one per message and function).
    pub(crate) fn stop_block(&mut self, msg: &str) -> BlockId {
        let key = (msg.to_string(), self.f.loc);
        if let Some(b) = self.f.stops.get(&key) {
            return *b;
        }
        let b = self.new_block(&[]);
        self.f
            .func
            .terminate(b, Term::Stop(msg.to_string(), self.f.loc));
        self.f.stops.insert(key, b);
        b
    }

    /// Stops with `msg` when `cond` holds; otherwise goes on in a new block.
    pub(crate) fn stop_if(&mut self, cond: Value, msg: &str) {
        let stop = self.stop_block(msg);
        let go = self.new_block(&[]);
        self.branch(cond, stop, go);
        self.start(go);
    }

    // ---- Memory ---------------------------------------------------------------------------------------

    /// Stack space in the entry block, so a loop does not grow the stack.
    pub(crate) fn slot_bytes(&mut self, size: u32, align: u32) -> Value {
        let entry = self.f.func.entry();
        self.f
            .func
            .emit(entry, Op::Slot(size, align.max(1)), Some(IrTy::Ptr))
            .unwrap_or(Value(0))
    }

    pub(crate) fn slot_for(&mut self, t: Ty) -> Value {
        let l = self.layout(t);
        self.slot_bytes(l.size.max(1), l.align)
    }

    pub(crate) fn addr(&mut self, base: Value, off: u32) -> Value {
        if off == 0 {
            return base;
        }
        let n = self.i64c(off as i64);
        self.emit(Op::PtrAdd(base, n), Some(IrTy::Ptr), Span::new(0, 0))
            .unwrap_or(base)
    }

    pub(crate) fn load_at(&mut self, base: Value, off: u32, ty: IrTy) -> Value {
        let p = self.addr(base, off);
        self.emit(Op::Load(ty, p), Some(ty), Span::new(0, 0))
            .unwrap_or(Value(0))
    }

    pub(crate) fn store_at(&mut self, base: Value, off: u32, v: Value) {
        let p = self.addr(base, off);
        self.emit(Op::Store(p, v), None, Span::new(0, 0));
    }

    /// Copies `size` bytes (a constant) between two addresses.
    pub(crate) fn copy_bytes(&mut self, dst: Value, src: Value, size: u32) {
        if size == 0 {
            return;
        }
        let n = self.i64c(size as i64);
        self.emit(Op::MemCopy(dst, src, n), None, Span::new(0, 0));
    }

    /// Copies a value of a memory type.
    pub(crate) fn copy_mem(&mut self, dst: Value, src: Value, t: Ty) {
        let l = self.layout(t);
        self.copy_bytes(dst, src, l.size);
    }

    /// Stores a scalar value of type `t` at `dst`, or copies memory from a source address.
    pub(crate) fn store_scalar_ty(&mut self, dst: Value, v: Value) {
        self.emit(Op::Store(dst, v), None, Span::new(0, 0));
    }

    // ---- Scopes, drops and flags ---------------------------------------------------------------------------

    pub(crate) fn push_scope(&mut self) {
        self.f.scopes.push(Vec::new());
    }

    /// Ends a scope, running its drops and deferred code when control reaches the end.
    pub(crate) fn pop_scope(&mut self) {
        let Some(items) = self.f.scopes.pop() else {
            return;
        };
        if self.f.cur.is_some() {
            for item in items.iter().rev() {
                if let ScopeItem::Join(ptr) = item {
                    self.join_scope(*ptr);
                }
            }
            self.run_scope_items(&items);
        }
    }

    pub(crate) fn run_scope_items(&mut self, items: &[ScopeItem<'a>]) {
        for item in items.iter().rev() {
            match item {
                ScopeItem::Drop { ptr, ty, flag } => self.emit_drop(*ptr, *ty, *flag),
                ScopeItem::Partial { ptr, ty, .. } => match ty {
                    Some(ty) => self.emit_drop(*ptr, *ty, None),
                    None => {
                        self.emit(Op::Free(*ptr, 0), None, Span::new(0, 0));
                    }
                },
                ScopeItem::Defer(e) => {
                    let e: &'a Expr = e;
                    // Its temporaries end with it, not with whichever scope was open at the exit.
                    self.push_scope();
                    self.expr(e);
                    self.pop_scope();
                }
                ScopeItem::CoreCall(name) => {
                    self.call_core(name, vec![]);
                }
                // Already run, ahead of the others.
                ScopeItem::Join(_) => {}
            }
        }
    }

    /// Runs the drops of every scope above `depth` without ending them (for `return`, `break`, `?`).
    pub(crate) fn exit_scopes(&mut self, depth: usize) {
        let n = self.f.scopes.len();
        for i in (depth..n).rev() {
            let joins: Vec<Value> = self.f.scopes[i]
                .iter()
                .rev()
                .filter_map(|it| match it {
                    ScopeItem::Join(ptr) => Some(*ptr),
                    _ => None,
                })
                .collect();
            for ptr in joins {
                if self.f.cur.is_some() {
                    self.join_scope(ptr);
                }
            }
        }
        for i in (depth..n).rev() {
            if self.f.cur.is_none() {
                break;
            }
            let items: Vec<ScopeItem<'a>> = self.f.scopes[i]
                .iter()
                .map(|it| match it {
                    ScopeItem::Drop { ptr, ty, flag } => ScopeItem::Drop {
                        ptr: *ptr,
                        ty: *ty,
                        flag: *flag,
                    },
                    ScopeItem::Partial { id, ptr, ty } => ScopeItem::Partial {
                        id: *id,
                        ptr: *ptr,
                        ty: *ty,
                    },
                    ScopeItem::Defer(e) => ScopeItem::Defer(e),
                    ScopeItem::CoreCall(n) => ScopeItem::CoreCall(n),
                    ScopeItem::Join(p) => ScopeItem::Join(*p),
                })
                .collect();
            // A scope of a generator whose loop body is being lowered: its `defer`s read its names.
            let owner = self.f.parked.iter().rposition(|p| p.from <= i && i < p.to);
            let swapped = owner.filter(|k| self.swap_parked(*k));
            self.run_scope_items(&items);
            if let Some(k) = swapped {
                self.swap_parked(k);
            }
        }
    }

    fn join_scope(&mut self, handle: Value) {
        let id = self.load_at(handle, 0, IrTy::Int(64));
        self.call_core("rtScopeLeave", vec![id]);
    }

    /// Registers a value to be dropped at the end of the current scope. Gives its flag: a byte that
    /// is 1 while the value is alive (set here, cleared when it is moved out or after it is dropped).
    /// The flag starts at 0 in the entry block, so code that never reached this point drops nothing.
    pub(crate) fn own(&mut self, ptr: Value, ty: Ty, _with_flag: bool) -> Option<Value> {
        if !self.needs_drop(ty) {
            return None;
        }
        let f = self.slot_bytes(1, 1);
        let entry = self.f.func.entry();
        let no = self.f.func.emit(
            entry,
            Op::Const(IrTy::Bool, Const::Bool(false)),
            Some(IrTy::Bool),
        );
        if let Some(no) = no {
            self.f.func.emit(entry, Op::Store(f, no), None);
        }
        let one = self.konst(IrTy::Bool, Const::Bool(true), Span::new(0, 0));
        self.emit(Op::Store(f, one), None, Span::new(0, 0));
        if let Some(s) = self.f.scopes.last_mut() {
            s.push(ScopeItem::Drop {
                ptr,
                ty,
                flag: Some(f),
            });
        }
        Some(f)
    }

    /// Notes a finished part of a value being built, so that leaving early drops it.
    pub(crate) fn hold(&mut self, held: &mut Vec<usize>, ptr: Value, ty: Ty) {
        if self.needs_drop(ty) {
            self.hold_item(held, ptr, Some(ty));
        }
    }

    pub(crate) fn hold_item(&mut self, held: &mut Vec<usize>, ptr: Value, ty: Option<Ty>) {
        self.f.held_ids += 1;
        let id = self.f.held_ids;
        if let Some(s) = self.f.scopes.last_mut() {
            s.push(ScopeItem::Partial { id, ptr, ty });
            held.push(id);
        }
    }

    /// Runs `build`, then takes back what it held: the value is whole, or nothing runs on.
    pub(crate) fn building<R>(&mut self, build: impl FnOnce(&mut Self, &mut Vec<usize>) -> R) -> R {
        let mut held = Vec::new();
        let r = build(self, &mut held);
        self.release(&held);
        r
    }

    pub(crate) fn release(&mut self, held: &[usize]) {
        if !held.is_empty() {
            for s in &mut self.f.scopes {
                s.retain(|it| !matches!(it, ScopeItem::Partial { id, .. } if held.contains(id)));
            }
        }
    }

    /// A fresh owning scalar (an object or a box that a call or a literal just made): it is owed a
    /// drop at the end of the current scope unless a consumer settles it first.
    pub(crate) fn fresh_scalar(&mut self, v: Value, ty: Ty) {
        if !self.needs_drop(ty) {
            return;
        }
        let slot = self.slot_for(ty);
        self.store_scalar_ty(slot, v);
        if let Some(flag) = self.own(slot, ty, true) {
            self.f.owed.insert(v, (vec![flag], ty));
        }
    }

    /// A consumer took ownership of `v`: nothing is owed for it any more.
    pub(crate) fn settle(&mut self, v: Value) {
        if let Some((flags, _)) = self.f.owed.remove(&v) {
            for flag in flags {
                self.clear_flag(flag);
            }
        }
    }

    /// Ends a scope whose result is `r`: a fresh owning scalar that is the result moves out to the
    /// enclosing scope instead of being dropped here.
    pub(crate) fn pop_scope_carrying(&mut self, r: &Res) {
        let carried = match r {
            Res::Val(v) => self.f.owed.get(v).map(|(_, ty)| (*v, *ty)),
            _ => None,
        };
        if let Some((v, _)) = carried {
            self.settle(v);
        }
        self.pop_scope();
        if let (Some((v, ty)), Some(_)) = (carried, self.f.cur) {
            self.fresh_scalar(v, ty);
        }
    }

    pub(crate) fn clear_flag(&mut self, flag: Value) {
        let zero = self.konst(IrTy::Bool, Const::Bool(false), Span::new(0, 0));
        self.emit(Op::Store(flag, zero), None, Span::new(0, 0));
    }

    pub(crate) fn emit_drop(&mut self, ptr: Value, ty: Ty, flag: Option<Value>) {
        let Some(glue) = self.glue_fn(GlueKind::Drop, ty) else {
            return;
        };
        match flag {
            None => {
                self.emit(Op::Call(glue, vec![ptr]), None, Span::new(0, 0));
            }
            Some(fl) => {
                let live = self.emit(Op::Load(IrTy::Bool, fl), Some(IrTy::Bool), Span::new(0, 0));
                let Some(live) = live else { return };
                let do_it = self.new_block(&[]);
                let after = self.new_block(&[]);
                self.branch(live, do_it, after);
                self.start(do_it);
                self.emit(Op::Call(glue, vec![ptr]), None, Span::new(0, 0));
                self.clear_flag(fl);
                self.jump(after, vec![]);
                self.start(after);
            }
        }
    }
}
