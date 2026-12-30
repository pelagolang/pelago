//! Lowering the checked program to the IR.
//!
//! The lowering works function by function, starting from the functions that have no type parameters
//! and from `main`; every call to a generic function (or a method of a generic type) asks for an
//! **instance** with concrete type arguments, which is lowered in turn (monomorphisation). Library code
//! is lowered the same way, on demand.
//!
//! Values: scalars (numbers, `bool`, `char`, addresses) live in SSA values; everything else lives in
//! memory and is handled by address (see `ty.rs`). A function that returns a memory value is given the
//! address to write it to as a hidden first parameter. Owning values are dropped at the end of their
//! scope, with a one-byte flag per variable that records whether it still owns its value.
//!
//! Anything not handled yet is reported as a note ("not lowered yet") and its function becomes a stub
//! that stops, so the module still verifies and runs.

mod abi;
mod agg;
mod any;
mod asm;
mod bits;
mod builder;
mod call;
mod closure;
mod cmp;
mod coll;
mod consume;
mod ctl;
mod export;
mod expr;
mod fit;
mod foreign;
mod func;
mod generator;
mod glue;
mod intr;
mod memnum;
mod meta;
mod obj;
mod ops;
mod pat;
mod pow5;
mod select;
mod seq;
mod soa;
mod softf;
mod ty;
mod wide;

use crate::ast::*;
use crate::codes::Code;
use crate::ir::{
    BinOp, BlockId, CastKind, CmpOp, Const, FUn, Func, FuncId, IrTy, Module, Op, Target, Term,
    Value,
};
use crate::package::{Diagnostic, ModuleId, Program};
use crate::resolve::{DefId, DefKind, Resolved};
use crate::span::Span;
use crate::token::Punct;
use crate::typecheck::{FnInfo, Typed};
use crate::types::{FloatKind, Ty, TyKind, TypeTable};
use std::collections::HashMap;
use std::rc::Rc;

pub(crate) use expr::LoopBody;
pub(crate) use func::*;
pub(crate) use ty::*;

#[cfg(test)]
mod tests;

pub struct Lowered {
    pub module: Module,
    /// Functions that could not be lowered yet, and why.
    pub diagnostics: Vec<Diagnostic>,
    /// The module of each file number of `module.files`, in the same order.
    pub files: Vec<ModuleId>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum GlueKind {
    Drop,
    Clone,
    Eq,
    Cmp,
    Hash,
    Show,
    /// Like `Show`, in the form `#(x:?)` asks for.
    Debug,
    /// The function in an object's table that drops it: takes the object's address.
    ObjDrop,
    /// The function in an object's table that copies it: the object's address, then where to put the copy.
    ObjClone,
    /// Drops a heap copy of a value and frees it (the first slot of an `any` table).
    BoxDrop,
}

pub(crate) enum Job<'a> {
    Fn {
        id: FuncId,
        def: DefId,
        subst: HashMap<DefId, Ty>,
    },
    Glue {
        id: FuncId,
        kind: GlueKind,
        ty: Ty,
    },
    Closure(closure::ClosureJob<'a>),
    Meta(meta::MetaJob<'a>),
    EnvDrop {
        id: FuncId,
        owned: Vec<(u32, Ty)>,
    },
}

/// How a parameter is passed in the IR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pass {
    /// Nothing is passed (the type has no value).
    Skip,
    Val(IrTy),
    /// The address of the value.
    Ptr,
    /// A 16-byte `lanes` value: it lives in memory on both sides and travels in a vector register.
    Vec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RetPass {
    Void,
    Val(IrTy),
    /// The caller passes the address to write the result to.
    Sret,
    /// A 16-byte `lanes` result, in a vector register. The body writes it to memory as with `Sret` and
    /// loads it on the way out; a call site passes the address too, and the call is rewritten to store.
    Vec,
}

#[derive(Clone, Debug)]
pub(crate) struct Sig {
    /// Per source parameter (the receiver first): how it is passed, its type and mode.
    pub params: Vec<(Pass, Ty, Option<Mode>)>,
    pub ret: Ty,
    pub ret_pass: RetPass,
    pub ir_params: Vec<IrTy>,
    pub ir_ret: IrTy,
}

pub(crate) struct FnEntry<'a> {
    pub file: ModuleId,
    pub decl: &'a FnDecl,
    pub mods: &'a Modifiers,
    pub attrs: &'a [Attr],
}

/// A module-level constant or variable: its initializer is evaluated where it is used.
pub(crate) struct GlobalEntry<'a> {
    pub file: ModuleId,
    pub init: &'a Expr,
}

pub(crate) struct Lowerer<'a> {
    pub program: &'a Program,
    pub res: &'a Resolved,
    pub typed: &'a Typed,
    pub types: TypeTable,
    pub module: Module,
    pub diags: Vec<Diagnostic>,
    /// The program's `main` was written `fn main(args: [string])`. (Its IR shape alone does not say: a
    /// `main` that returns a `T ! E` also has one pointer parameter, the place for the result.)
    pub main_takes_args: bool,
    /// The program's `main` returns a `T ! E`: the type, for the entry that checks it.
    pub main_result: Option<Ty>,
    /// Set while the end of a function with an expression body is lowered: the body's value is in place.
    pub body_placed: bool,
    pub fns: HashMap<DefId, FnEntry<'a>>,
    pub globals: HashMap<DefId, GlobalEntry<'a>>,
    /// The `ext "C" var`s: the file and attributes of each.
    pub foreign_vars: HashMap<DefId, (ModuleId, &'a [Attr])>,
    pub core_fns: HashMap<String, DefId>,
    pub field_defaults: HashMap<DefId, (ModuleId, &'a Expr)>,
    pub instances: HashMap<(DefId, Vec<(DefId, Ty)>), FuncId>,
    pub jobs: Vec<Job<'a>>,
    pub global_data: HashMap<DefId, u32>,
    /// While a literal constant is lowered: the float literal and the type its use asks for.
    pub lit_override: Option<(ModuleId, u32, u32, Ty)>,
    pub thunks: Vec<closure::ThunkJob>,
    pub names: HashMap<String, u32>,
    pub layouts: HashMap<Ty, Layout>,
    pub fields_cache: HashMap<Ty, Vec<Field>>,
    pub enums: HashMap<Ty, Rc<EnumInfo>>,
    pub drop_cache: HashMap<Ty, bool>,
    /// Places that are the value of a branch (`c ? a : b`, a `switch` arm, a side of `??`).
    pub branch_places: std::collections::HashSet<(ModuleId, u32, u32)>,
    pub glue: HashMap<(GlueKind, Ty), Option<FuncId>>,
    pub obj_ids: HashMap<Ty, i64>,
    pub vtables: HashMap<Ty, u32>,
    pub any_tables: HashMap<(Ty, DefId), u32>,
    pub any_thunks: Vec<any::AnyThunkJob>,
    pub f: FnState<'a>,
    /// Compile-time results already computed, and the constants being computed now.
    pub meta_cache: HashMap<(ModuleId, u32, u32), Rc<meta::Cv>>,
    pub meta_stack: Vec<(ModuleId, u32, u32)>,
    /// `@meta_limit(n)`: the item it is written on, and the step budget.
    pub meta_limits: Vec<(ModuleId, Span, u64)>,
    /// The number each source file has in `Module::files` (locations name files by it), and each file's lines.
    pub file_nums: HashMap<ModuleId, u32>,
    /// Locations say where in their line they are, for the notes of a broken promise.
    pub columns: bool,
    pub line_idx: HashMap<ModuleId, crate::span::LineIndex>,
    /// Keep the source variables of each function (`Func::vars`).
    pub debug: bool,
}

pub fn lower(program: &Program, res: &Resolved, typed: &Typed) -> Lowered {
    lower_with(program, res, typed, false, false)
}

/// Like `lower`; with `language_heap` the library's `heap_alloc`, `heap_free` and `heap_realloc` are lowered too, for
/// `opt::expand_heap` to call.
/// The `core` function a concurrent library runs when it is loaded.
pub const LIBRARY_START: &str = "rtLibraryStart";

pub fn lower_with(
    program: &Program,
    res: &Resolved,
    typed: &Typed,
    language_heap: bool,
    concurrent: bool,
) -> Lowered {
    lower_inner(program, res, typed, language_heap, concurrent, false)
}

/// Like `lower`, and every function lists its source variables (`Func::vars`) for a debugger.
pub fn lower_debug(program: &Program, res: &Resolved, typed: &Typed) -> Lowered {
    lower_inner(program, res, typed, false, false, true)
}

fn lower_inner(
    program: &Program,
    res: &Resolved,
    typed: &Typed,
    language_heap: bool,
    concurrent: bool,
    debug: bool,
) -> Lowered {
    let types = typed.types.clone();
    let void = types.void;
    let mut lw = Lowerer {
        program,
        res,
        typed,
        types,
        module: Module {
            concurrent,
            ..Module::default()
        },
        diags: Vec::new(),
        main_takes_args: false,
        main_result: None,
        body_placed: false,
        fns: HashMap::new(),
        globals: HashMap::new(),
        foreign_vars: HashMap::new(),
        core_fns: HashMap::new(),
        field_defaults: HashMap::new(),
        instances: HashMap::new(),
        jobs: Vec::new(),
        global_data: HashMap::new(),
        lit_override: None,
        thunks: Vec::new(),
        names: HashMap::new(),
        layouts: HashMap::new(),
        fields_cache: HashMap::new(),
        enums: HashMap::new(),
        drop_cache: HashMap::new(),
        branch_places: Default::default(),
        glue: HashMap::new(),
        obj_ids: HashMap::new(),
        vtables: HashMap::new(),
        any_tables: HashMap::new(),
        any_thunks: Vec::new(),
        f: FnState::empty(void),
        meta_cache: HashMap::new(),
        meta_stack: Vec::new(),
        meta_limits: Vec::new(),
        file_nums: HashMap::new(),
        line_idx: HashMap::new(),
        columns: crate::promises::promised(program),
        debug,
    };
    lw.index();
    // Roots: every function of the program that needs no type arguments.
    let mut roots: Vec<DefId> = lw
        .fns
        .iter()
        .filter(|(d, e)| {
            // The libraries (`core`, `std`) are lowered where the program uses them, not all at once:
            // a program that imports `std.big` must not carry `std.io` along.
            let name = &program.package(program.module(e.file).package).name;
            let in_library = name == "core" || name == "std";
            !in_library
                && !e.mods.is_meta
                && !matches!(e.decl.body, FnBody::None)
                && lw.is_plain_fn(**d)
        })
        .map(|(d, _)| *d)
        .collect();
    roots.sort();
    for d in roots {
        lw.request_fn(d, &HashMap::new());
    }
    lw.run_jobs();
    lw.exports();
    lw.run_jobs();
    if concurrent {
        // Run when the library is loaded (see `native::gen`).
        if let Some(def) = lw.core_fn(LIBRARY_START) {
            lw.request_fn(def, &HashMap::new());
            lw.run_jobs();
        }
    }
    if language_heap {
        for name in crate::ir::opt::HEAP_FNS.into_iter().chain([
            "heap_threads_on",
            "heap_alloc_dirty",
            "heap_alloc_dirty_raw",
            "heap_free_lane_raw",
        ]) {
            if let Some(def) = lw.core_fn(name) {
                lw.request_fn(def, &HashMap::new());
            }
        }
        lw.run_jobs();
    }
    lw.add_entry();
    let mut files: Vec<(u32, ModuleId)> = lw.file_nums.iter().map(|(m, n)| (*n, *m)).collect();
    files.sort_by_key(|(n, _)| *n);
    Lowered {
        files: files.into_iter().map(|(_, m)| m).collect(),
        module: lw.module,
        diagnostics: lw.diags,
    }
}

impl Lowerer<'_> {
    /// `fn main(args: [string])` takes the argument list; the process starts `main` with nothing. So the
    /// function gets another name and a new `main` builds the list from the start-up block
    /// (`core`'s `rtArgsInto`), calls it and frees the list's buffer (the texts are not owned).
    fn add_entry(&mut self) {
        if !self.main_takes_args && self.main_result.is_none() {
            return;
        }
        // The user's `main`: the result place comes first when there is one, then the argument list.
        let params: Vec<IrTy> = [
            self.main_result.map(|_| IrTy::Ptr),
            self.main_takes_args.then_some(IrTy::Ptr),
        ]
        .into_iter()
        .flatten()
        .collect();
        let Some(idx) = self
            .module
            .funcs
            .iter()
            .position(|f| f.name == "main" && f.params == params && f.ret == IrTy::Void)
        else {
            return;
        };
        self.module.funcs[idx].name = "main$user".to_string();
        let user = FuncId(idx as u32);
        let void = self.types.void;
        let mut state = FnState::empty(void);
        state.func = Func::new("main", &[], IrTy::Void);
        state.cur = Some(state.func.entry());
        self.f = state;
        let sp = Span::new(0, 0);
        let mut call_args = Vec::new();
        // `main` returns a `T ! E`: it writes the result into a place the entry provides.
        let mut result = None;
        if let Some(rt) = self.main_result {
            let Some(info) = self.enum_info(rt) else {
                return;
            };
            let (size, align) = (info.layout.size, info.layout.align.max(8));
            let err_off = info.variants[1].first().map(|f| f.off);
            let err_is_string = match self.types.kind_of(rt) {
                TyKind::Result(_, e) => self.types.shallow(*e) == self.types.string,
                _ => false,
            };
            let off = if err_is_string {
                err_off.unwrap_or(0) as i128
            } else {
                -1
            };
            let Some(slot) = self.emit(Op::Slot(size, align), Some(IrTy::Ptr), sp) else {
                return;
            };
            call_args.push(slot);
            result = Some((slot, off));
        }
        let mut args_slot = None;
        if self.main_takes_args {
            let Some(slot) = self.emit(Op::Slot(24, 8), Some(IrTy::Ptr), sp) else {
                return;
            };
            self.call_core("rtArgsInto", vec![slot]);
            call_args.push(slot);
            args_slot = Some(slot);
        }
        self.emit(Op::Call(user, call_args), None, sp);
        if let Some(slot) = args_slot {
            if let Some(buf) = self.emit(Op::Load(IrTy::Ptr, slot), Some(IrTy::Ptr), sp) {
                self.emit(Op::Free(buf, 0), None, sp);
            }
        }
        if let Some((slot, off)) = result {
            // An error goes to standard error (its text, when it is a string) and the exit code is 1.
            let off = self.emit(
                Op::Const(IrTy::Int(64), Const::Int(off)),
                Some(IrTy::Int(64)),
                sp,
            );
            let Some(off) = off else { return };
            self.call_core("rtMainDone", vec![slot, off]);
        }
        self.terminate(Term::Return(None));
        let st = std::mem::replace(&mut self.f, FnState::empty(void));
        if st.fail.is_none() {
            let mut func = st.func;
            func.compact();
            self.module.add(func);
        }
        // `rtArgsInto` and `rtMainDone` were asked for just now.
        self.run_jobs();
    }
}

/// Does the body use `become`?
fn has_become(decl: &FnDecl) -> bool {
    struct Find(bool);
    impl crate::visit::Visitor for Find {
        fn visit_expr(&mut self, e: &Expr) {
            if matches!(e.kind, ExprKind::Become(_)) {
                self.0 = true;
            }
            crate::visit::walk_expr(self, e);
        }
    }
    let mut f = Find(false);
    match &decl.body {
        FnBody::Block(b) => crate::visit::walk_block(&mut f, b),
        FnBody::Expr(e) => crate::visit::Visitor::visit_expr(&mut f, e),
        FnBody::None => {}
    }
    f.0
}

/// Where the name stands in every way out of `b`, when each is a plain name: every `return` and the tail, with nothing
/// that can leave or run late (`?`, `defer`, `yield`, `become`).
fn returned_names(b: &Block) -> Option<Vec<u32>> {
    struct Exits {
        names: Vec<u32>,
        ok: bool,
    }
    impl Exits {
        fn give(&mut self, e: &Expr) {
            match &crate::lower::expr::strip_parens(e).kind {
                ExprKind::Name(id) => self.names.push(id.span.start),
                ExprKind::Return(_) => {}
                _ => self.ok = false,
            }
        }
    }
    impl crate::visit::Visitor for Exits {
        fn visit_expr(&mut self, e: &Expr) {
            match &e.kind {
                ExprKind::Return(Some(v)) => self.give(v),
                ExprKind::Return(None)
                | ExprKind::Try(_)
                | ExprKind::Defer(_)
                | ExprKind::Yield(_)
                | ExprKind::Become(_) => self.ok = false,
                _ => {}
            }
            crate::visit::walk_expr(self, e);
        }
    }
    let mut out = Exits {
        names: Vec::new(),
        ok: true,
    };
    crate::visit::walk_block(&mut out, b);
    if let Some(t) = &b.tail {
        out.give(t);
    }
    (out.ok && !out.names.is_empty()).then_some(out.names)
}

impl<'a> Lowerer<'a> {
    /// The local of the return type, declared at the top of the body, that the function always returns. Only for plain
    /// values: nothing is owned, so writing it early changes no drop.
    fn returned_local(&mut self, decl: &'a FnDecl, sig: &Sig) -> Option<DefId> {
        let FnBody::Block(b) = &decl.body else {
            return None;
        };
        if decl.kind != FnKind::Fn
            || sig.ret_pass != RetPass::Sret
            || self.needs_drop(sig.ret)
            || matches!(self.kind(sig.ret), TyKind::Result(..))
        {
            return None;
        }
        let file = self.f.file;
        let mut def = None;
        for at in returned_names(b)? {
            let d = self.res.use_at(file, at)?;
            if def.is_some_and(|x| x != d) {
                return None;
            }
            def = Some(d);
        }
        let def = def?;
        let at_top = b.stmts.iter().any(|s| {
            let StmtKind::Decl(d) = &s.kind else {
                return false;
            };
            let PatternKind::Binding { name, mode: None } = &d.pattern.kind else {
                return false;
            };
            self.res.decls.get(&(file, name.span.start)) == Some(&def)
        });
        let ty = self.typed.local_tys.get(&def).copied()?;
        (at_top && self.conc(ty) == sig.ret).then_some(def)
    }

    // ---- Index --------------------------------------------------------------------------------------

    fn index(&mut self) {
        let program = self.program;
        for m in &program.modules {
            self.index_stmts(m.id, &m.file.stmts);
        }
    }

    pub(crate) fn index_stmts(&mut self, file: ModuleId, stmts: &'a [Stmt]) {
        for s in stmts {
            match &s.kind {
                StmtKind::Item(it) => self.index_item(file, it),
                StmtKind::Decl(d) => {
                    if let (PatternKind::Binding { name, .. }, Some(init)) =
                        (&d.pattern.kind, &d.init)
                    {
                        if let Some(&def) = self.res.decls.get(&(file, name.span.start)) {
                            self.globals.insert(def, GlobalEntry { file, init });
                        }
                    }
                }
                StmtKind::Expr(e) => self.index_meta_expr(file, e),
            }
        }
    }

    /// Declarations inside a module-level `meta if`: only the branch the target selects.
    fn index_meta_expr(&mut self, file: ModuleId, e: &'a Expr) {
        match &e.kind {
            ExprKind::MetaIf(i) => {
                let src = &self.program.module(file).src;
                if crate::meta::chooses_then(i, src, &self.program.target) {
                    self.index_stmts(file, &i.then.stmts);
                } else if let Some(el) = &i.else_ {
                    self.index_meta_expr(file, el);
                }
            }
            ExprKind::Block(b) => self.index_stmts(file, &b.stmts),
            _ => {}
        }
    }

    pub(crate) fn index_item(&mut self, file: ModuleId, item: &'a Item) {
        for a in &item.attrs {
            let src = &self.program.module(file).src;
            if a.name.text(src) == "meta_limit" {
                if let Some(arg) = a.args.first() {
                    let text = src[arg.span.start as usize..arg.span.end as usize].replace('_', "");
                    if let Ok(n) = text.parse::<u64>() {
                        self.meta_limits.push((file, item.span, n));
                    }
                }
            }
        }
        match &item.kind {
            ItemKind::Fn(f) => {
                if let Some(&d) = self.res.item_defs.get(&(file, item.span.start)) {
                    self.fns.insert(
                        d,
                        FnEntry {
                            file,
                            decl: f,
                            mods: &item.mods,
                            attrs: &item.attrs,
                        },
                    );
                }
            }
            ItemKind::Struct(d) | ItemKind::Obj(d) | ItemKind::Interface(d) => {
                let owner = self.res.item_defs.get(&(file, item.span.start)).copied();
                for m in &d.members {
                    match m {
                        Member::Item(i) => self.index_item(file, i),
                        Member::Field(f) => {
                            if let (Some(owner), Some(default)) = (owner, &f.default) {
                                let name = &self.program.module(file).src
                                    [f.name.span.start as usize..f.name.span.end as usize];
                                if let Some(fd) = self.res.member(owner, name) {
                                    self.field_defaults.insert(fd, (file, default));
                                }
                            }
                        }
                    }
                }
            }
            ItemKind::Decl(d) if item.mods.is_ext && item.mods.ext_abi.is_some() => {
                if let PatternKind::Binding { name, .. } = &d.pattern.kind {
                    if let Some(&def) = self.res.decls.get(&(file, name.span.start)) {
                        self.foreign_vars.insert(def, (file, &item.attrs));
                    }
                }
            }
            ItemKind::Decl(d) => {
                if let (PatternKind::Binding { name, .. }, Some(init)) = (&d.pattern.kind, &d.init)
                {
                    if let Some(&def) = self.res.decls.get(&(file, name.span.start)) {
                        self.globals.insert(def, GlobalEntry { file, init });
                    }
                }
            }
            ItemKind::Enum(e) => {
                for i in &e.items {
                    self.index_item(file, i);
                }
            }
            ItemKind::Impl(im) => {
                for m in &im.members {
                    if let Member::Item(i) = m {
                        self.index_item(file, i);
                    }
                }
            }
            ItemKind::Mod { body: Some(b), .. } => self.index_stmts(file, b),
            _ => {}
        }
    }

    /// A function that can be lowered without being told type arguments.
    fn is_plain_fn(&self, def: DefId) -> bool {
        let Some(info) = self.typed.fn_infos.get(&def) else {
            return false;
        };
        if !info.generics.is_empty() {
            return false;
        }
        match info.self_ty {
            Some(t) => !self.has_params(t),
            None => true,
        }
    }

    fn has_params(&self, t: Ty) -> bool {
        match self.types.kind_of(t) {
            TyKind::Param(_) => true,
            TyKind::Adt(_, args) | TyKind::Tuple(args) => args.iter().any(|a| self.has_params(*a)),
            TyKind::List(e)
            | TyKind::Option(e)
            | TyKind::Set(e)
            | TyKind::Box(e)
            | TyKind::Range(e)
            | TyKind::Iter(e) => self.has_params(*e),
            TyKind::Result(a, b) | TyKind::Map(a, b) => self.has_params(*a) || self.has_params(*b),
            TyKind::Array(e, _) => self.has_params(*e),
            TyKind::Fn(ps, r, _) => ps.iter().any(|p| self.has_params(p.ty)) || self.has_params(*r),
            _ => false,
        }
    }

    // ---- Instances --------------------------------------------------------------------------------------

    fn unique_name(&mut self, base: String) -> String {
        let n = self.names.entry(base.clone()).or_insert(0);
        let name = if *n == 0 {
            base.clone()
        } else {
            format!("{base}#{n}")
        };
        *n += 1;
        name
    }

    /// The type with these type arguments substituted.
    pub(crate) fn conc_with(&mut self, t: Ty, map: &HashMap<DefId, Ty>) -> Ty {
        let t = if map.is_empty() {
            t
        } else {
            self.types.subst(t, map)
        };
        self.types.zonk(t)
    }

    /// The IR signature of a function for these type arguments.
    /// The signature `init` and `deinit` really have: they work on an implicit `self`.
    pub(crate) fn fn_info_for(&mut self, def: DefId, info: &FnInfo) -> FnInfo {
        let kind = self
            .fns
            .get(&def)
            .map(|e| e.decl.kind)
            .unwrap_or(FnKind::Fn);
        let mut i = info.clone();
        if kind == FnKind::Fn {
            return i;
        }
        let is_obj = info.self_ty.is_some_and(|t| self.obj_def_raw(t).is_some());
        match kind {
            FnKind::Deinit => {
                i.has_self = true;
                i.self_mode = if is_obj { None } else { Some(Mode::Inout) };
            }
            FnKind::Init => {
                if is_obj {
                    i.has_self = true;
                    i.self_mode = None;
                } else if matches!(self.types.kind_of(info.ret), TyKind::Void) {
                    if let Some(t) = info.self_ty {
                        i.ret = t;
                    }
                }
            }
            FnKind::Fn => {}
        }
        i
    }

    pub(crate) fn obj_def_raw(&self, t: Ty) -> Option<DefId> {
        match self.types.kind_of(t) {
            TyKind::Adt(d, _) if self.res.def(*d).kind == DefKind::Obj => Some(*d),
            _ => None,
        }
    }

    pub(crate) fn sig_of(&mut self, info: &FnInfo, map: &HashMap<DefId, Ty>) -> Sig {
        let mut params: Vec<(Pass, Ty, Option<Mode>)> = Vec::new();
        let mut srcs: Vec<(Ty, Option<Mode>)> = Vec::new();
        if info.has_self {
            if let Some(st) = info.self_ty {
                srcs.push((st, info.self_mode));
            }
        }
        for p in &info.params {
            let t = if p.variadic {
                self.types.list(p.ty)
            } else {
                p.ty
            };
            srcs.push((t, p.mode));
        }
        let mut ir_params = Vec::new();
        let ret = self.conc_with(info.ret, map);
        let ret_pass = match self.repr(ret) {
            Repr::Zst => RetPass::Void,
            Repr::Scalar(t) => RetPass::Val(t),
            Repr::Mem(l) => self.memory_return(ret, l.size),
        };
        if ret_pass == RetPass::Sret {
            ir_params.push(IrTy::Ptr);
        }
        for (t, mode) in srcs {
            let t = self.conc_with(t, map);
            let pass = self.pass_of(t, mode);
            match pass {
                Pass::Skip => {}
                Pass::Val(x) => ir_params.push(x),
                Pass::Ptr => ir_params.push(IrTy::Ptr),
                Pass::Vec => ir_params.push(IrTy::V2I64),
            }
            params.push((pass, t, mode));
        }
        let ir_ret = match ret_pass {
            RetPass::Val(t) => t,
            RetPass::Vec => IrTy::V2I64,
            _ => IrTy::Void,
        };
        Sig {
            params,
            ret,
            ret_pass,
            ir_params,
            ir_ret,
        }
    }

    pub(crate) fn memory_return(&mut self, ret: Ty, size: u32) -> RetPass {
        if size == 16 && self.through_lanes(ret) != ret {
            RetPass::Vec
        } else {
            RetPass::Sret
        }
    }

    /// What a body sees: a result in a register is written to memory first, like any other.
    pub(crate) fn body_sig(sig: &Sig) -> Sig {
        let mut body = sig.clone();
        if body.ret_pass == RetPass::Vec {
            body.ret_pass = RetPass::Sret;
        }
        body
    }

    /// Sets the place the body writes its result to; says how many IR parameters that took.
    pub(crate) fn result_place(&mut self, sig: &Sig, params: &[Value]) -> usize {
        if sig.ret_pass != RetPass::Sret {
            return 0;
        }
        if sig.ir_ret == IrTy::V2I64 {
            self.f.sret = Some(self.slot_for(sig.ret));
            0
        } else {
            self.f.sret = Some(params[0]);
            1
        }
    }

    /// Makes every return of a function with a result in a register load it from the body's place.
    pub(crate) fn return_in_register(func: &mut Func, place: Option<Value>) {
        let Some(place) = place else {
            return;
        };
        for b in 0..func.blocks.len() {
            if matches!(func.blocks[b].term, Some(Term::Return(None))) {
                let id = BlockId(b as u32);
                let v = func.emit(id, Op::Load(IrTy::V2I64, place), Some(IrTy::V2I64));
                func.terminate(id, Term::Return(v));
            }
        }
    }

    pub(crate) fn pass_of(&mut self, t: Ty, mode: Option<Mode>) -> Pass {
        match self.repr(t) {
            Repr::Zst => Pass::Skip,
            Repr::Scalar(s) => {
                if mode == Some(Mode::Inout) {
                    Pass::Ptr
                } else {
                    Pass::Val(s)
                }
            }
            Repr::Mem(l) => {
                let lanes = l.size == 16 && self.through_lanes(t) != t;
                if lanes && mode != Some(Mode::Inout) {
                    Pass::Vec
                } else {
                    Pass::Ptr
                }
            }
        }
    }

    fn fn_display_name(&mut self, def: DefId, map: &HashMap<DefId, Ty>) -> String {
        let name = self.res.def(def).name.clone();
        let mut base = match self.typed.fn_infos.get(&def).and_then(|i| i.self_ty) {
            Some(st) => {
                let st = self.conc_with(st, map);
                format!("{}.{name}", self.show_ty(st))
            }
            None => name,
        };
        let gens = self
            .typed
            .fn_infos
            .get(&def)
            .map(|i| i.generics.clone())
            .unwrap_or_default();
        if !gens.is_empty() {
            let args: Vec<String> = gens
                .iter()
                .map(|g| match map.get(g) {
                    Some(t) => {
                        let t = self.conc_with(*t, &HashMap::new());
                        self.show_ty(t)
                    }
                    None => "?".to_string(),
                })
                .collect();
            base = format!("{base}<{}>", args.join(","));
        }
        base
    }

    pub(crate) fn show_ty(&self, t: Ty) -> String {
        self.types.display(t, &|d| self.res.def(d).name.clone())
    }

    /// The function for `def` with these type arguments; lowered later from the job list.
    pub(crate) fn request_fn(&mut self, def: DefId, map: &HashMap<DefId, Ty>) -> Option<FuncId> {
        let mut key_subst: Vec<(DefId, Ty)> = Vec::new();
        for (k, v) in map {
            let v = self.types.zonk(*v);
            key_subst.push((*k, v));
        }
        key_subst.sort_by_key(|(k, _)| *k);
        let key = (def, key_subst.clone());
        if let Some(id) = self.instances.get(&key) {
            return Some(*id);
        }
        let info = self.typed.fn_infos.get(&def)?.clone();
        let info = self.fn_info_for(def, &info);
        let concrete: HashMap<DefId, Ty> = key_subst.into_iter().collect();
        let sig = self.sig_of(&info, &concrete);
        let base = self.fn_display_name(def, &concrete);
        let name = self.unique_name(base);
        let mut func = Func::new(&name, &sig.ir_params, sig.ir_ret);
        let e = func.entry();
        func.terminate(
            e,
            Term::Stop("not lowered yet".to_string(), Span::default()),
        );
        let id = self.module.add(func);
        self.instances.insert(key, id);
        self.jobs.push(Job::Fn {
            id,
            def,
            subst: concrete,
        });
        Some(id)
    }

    // ---- Running the jobs ------------------------------------------------------------------------------------

    fn run_jobs(&mut self) {
        while let Some(job) = self.jobs.pop() {
            match job {
                Job::Fn { id, def, subst } => self.lower_fn_job(id, def, subst),
                Job::Glue { id, kind, ty } => self.lower_glue_job(id, kind, ty),
                Job::Closure(j) => self.lower_closure_job(j),
                Job::Meta(j) => self.lower_meta_job(j),
                Job::EnvDrop { id, owned } => self.lower_env_drop(id, owned),
            }
            while let Some(t) = self.thunks.pop() {
                self.lower_thunk(t);
            }
            while let Some(t) = self.any_thunks.pop() {
                self.lower_any_thunk(t);
            }
        }
        // Results first: the address of one must not be taken for an argument.
        self.store_vector_results();
        self.load_vector_arguments();
    }

    /// A call whose callee returns in a vector register was made with the address of the result, as for
    /// any value in memory: take the address out and store the register there after the call. An indirect call
    /// of this kind says so by returning `V2I64` with no value for it.
    fn store_vector_results(&mut self) {
        let shapes: Vec<(usize, IrTy)> = self
            .module
            .funcs
            .iter()
            .map(|f| (f.params.len(), f.ret))
            .collect();
        for f in &mut self.module.funcs {
            for b in 0..f.blocks.len() {
                let old = f.blocks[b].insts.clone();
                let mut new = Vec::with_capacity(old.len());
                for i in old {
                    new.push(i);
                    if f.insts[i].result.is_some() {
                        continue;
                    }
                    let (op, place) = match &f.insts[i].op {
                        Op::Call(callee, args) => {
                            let (params, ret) = shapes[callee.0 as usize];
                            if ret != IrTy::V2I64 || args.len() != params + 1 {
                                continue;
                            }
                            (Op::Call(*callee, args[1..].to_vec()), args[0])
                        }
                        Op::CallPtr(tys, IrTy::V2I64, code, args) => (
                            Op::CallPtr(tys[1..].to_vec(), IrTy::V2I64, *code, args[1..].to_vec()),
                            args[0],
                        ),
                        _ => continue,
                    };
                    let span = f.insts[i].span;
                    let v = f.new_value(IrTy::V2I64);
                    f.insts[i].op = op;
                    f.insts[i].result = Some(v);
                    f.emit_at(BlockId(b as u32), Op::Store(place, v), None, span);
                    new.extend(f.blocks[b].insts.pop());
                }
                f.blocks[b].insts = new;
            }
        }
    }

    /// The code the compiler writes itself (glue for `show`, `==` and the like) hands a value in memory to a
    /// method by address; where the method takes it in a vector register, load it in front of the call.
    fn load_vector_arguments(&mut self) {
        let takes: Vec<Vec<IrTy>> = self.module.funcs.iter().map(|f| f.params.clone()).collect();
        for f in &mut self.module.funcs {
            for b in 0..f.blocks.len() {
                let old = f.blocks[b].insts.clone();
                let mut new = Vec::with_capacity(old.len());
                for i in old {
                    if let Op::Call(callee, args) = &f.insts[i].op {
                        let want = &takes[callee.0 as usize];
                        let by_address = |(n, a): (usize, &Value)| {
                            want.get(n) == Some(&IrTy::V2I64) && f.values[a.0 as usize] == IrTy::Ptr
                        };
                        if args.iter().enumerate().any(by_address) {
                            let mut args = args.clone();
                            let (callee, span) = (*callee, f.insts[i].span);
                            for (n, a) in args.iter_mut().enumerate() {
                                if want.get(n) == Some(&IrTy::V2I64)
                                    && f.values[a.0 as usize] == IrTy::Ptr
                                {
                                    let load = Op::Load(IrTy::V2I64, *a);
                                    if let Some(v) =
                                        f.emit_at(BlockId(b as u32), load, Some(IrTy::V2I64), span)
                                    {
                                        *a = v;
                                    }
                                    new.extend(f.blocks[b].insts.pop());
                                }
                            }
                            f.insts[i].op = Op::Call(callee, args);
                        }
                    }
                    new.push(i);
                }
                f.blocks[b].insts = new;
            }
        }
    }

    /// The promises (bits) a function makes: written on it, or on a method it stands for (one of an
    /// interface its type provides, or one it overrides).
    pub(crate) fn promised_bits(&mut self, def: DefId) -> u8 {
        // Nothing to look for in a program that makes no promise.
        if !self.columns {
            return 0;
        }
        let mut bits = self.written_bits(def);
        let from_iface: Vec<DefId> = self
            .typed
            .implements
            .iter()
            .filter(|(own, _)| *own == def)
            .map(|(_, m)| *m)
            .collect();
        for m in from_iface {
            bits |= self.written_bits(m);
        }
        let Some(owner) = self.res.def(def).parent else {
            return bits;
        };
        if self.res.def(owner).kind != DefKind::Obj {
            return bits;
        }
        let ty = self.types.mk(TyKind::Adt(owner, vec![]));
        let name = self.res.def(def).name.clone();
        for base in self.obj_chain(ty) {
            if let Some(m) = self.obj_def(base).and_then(|d| self.res.member(d, &name)) {
                bits |= self.written_bits(m);
            }
        }
        bits
    }

    fn written_bits(&self, def: DefId) -> u8 {
        let Some(e) = self.fns.get(&def) else {
            return 0;
        };
        let src = &self.program.module(e.file).src;
        crate::ir::Promise::ALL
            .iter()
            .filter(|p| e.attrs.iter().any(|a| a.name.text(src) == p.word()))
            .fold(0, |bits, p| bits | p.bit())
    }

    /// The promises (bits) a C function is taken to keep: `@assume(noalloc, nowait)`.
    pub(crate) fn assumed_bits(&self, def: DefId) -> u8 {
        let Some(e) = self.fns.get(&def) else {
            return 0;
        };
        let src = &self.program.module(e.file).src;
        let said = |word: &str| {
            e.attrs.iter().any(|a| {
                a.name.text(src) == "assume"
                    && a.args
                        .iter()
                        .any(|w| src[w.span.start as usize..w.span.end as usize].trim() == word)
            })
        };
        crate::ir::Promise::ALL
            .iter()
            .filter(|p| said(p.word()))
            .fold(0, |bits, p| bits | p.bit())
    }

    /// Marks the call just emitted as one through a method table.
    pub(crate) fn mark_dyn(&mut self, call: crate::ir::DynCall) {
        if let Some(last) = self.f.func.insts.len().checked_sub(1) {
            self.f.func.dyn_calls.insert(last, call);
        }
    }

    fn lower_fn_job(&mut self, id: FuncId, def: DefId, subst: HashMap<DefId, Ty>) {
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            return;
        };
        let info = self.fn_info_for(def, &info);
        let Some(entry) = self.fns.get(&def) else {
            return;
        };
        let (file, decl, attrs) = (entry.file, entry.decl, entry.attrs);
        if matches!(decl.body, FnBody::None) {
            // An `ext` function: the compiler supplies it.
            self.lower_intrinsic_job(id, def, &subst);
            return;
        }
        let sig = self.sig_of(&info, &subst);
        let name = self.module.funcs[id.0 as usize].name.clone();
        let void = self.types.void;
        let mut state = FnState::empty(void);
        state.func = Func::new(&name, &sig.ir_params, sig.ir_ret);
        state.file = file;
        state.cur = Some(state.func.entry());
        state.subst = subst;
        state.ret_ty = sig.ret;
        state.cur_def = Some(def);
        self.f = state;
        let r = self.lower_body(decl, &info, &Self::body_sig(&sig));
        let mut st = std::mem::replace(&mut self.f, FnState::empty(void));
        if sig.ret_pass == RetPass::Vec {
            Self::return_in_register(&mut st.func, st.sret);
        }
        match (r, st.fail) {
            (Ok(()), None) => {
                let mut func = st.func;
                func.compact();
                let src = &self.program.module(file).src;
                if attrs.iter().any(|a| a.name.text(src) == "checkfree") {
                    func.checkfree = Some((file.0, decl.name.span));
                }
                if attrs.iter().any(|a| a.name.text(src) == "inline_always") {
                    func.inline_always = Some((file.0, decl.name.span));
                }
                if attrs.iter().any(|a| a.name.text(src) == "leaf") {
                    func.leaf = Some((file.0, decl.name.span));
                }
                let bits = self.promised_bits(def);
                for (i, p) in crate::ir::Promise::ALL.iter().enumerate() {
                    if bits & p.bit() != 0 {
                        func.promises[i] = Some((file.0, decl.name.span));
                    }
                }
                let package = &self.program.package(self.program.module(file).package).name;
                let name = &self.res.def(def).name;
                func.boundary = package == "core"
                    && matches!(
                        name.as_str(),
                        "rtGlobalClaim" | "rtGlobalReady" | "rtNextEpoch"
                    );
                self.module.funcs[id.0 as usize] = func;
            }
            (_, fail) => {
                let (span, msg) =
                    fail.unwrap_or((decl.name.span, "an internal problem".to_string()));
                self.diags.push(fail_diag(file, span, &msg, &name));
            }
        }
    }

    fn lower_body(&mut self, decl: &'a FnDecl, info: &FnInfo, sig: &Sig) -> Result<(), ()> {
        let entry = self.f.func.entry();
        let ir_params = self.f.func.block_params(entry).to_vec();
        let mut next = self.result_place(sig, &ir_params);
        // A function that ends in `become` on itself, with plain number parameters, loops instead.
        let mut head_params: Option<Vec<Value>> = None;
        if has_become(decl)
            && sig.params.iter().all(|(p, t, m)| {
                matches!(p, Pass::Val(_)) && *m != Some(Mode::Sink) && !self.needs_drop(*t)
            })
        {
            let tys: Vec<IrTy> = sig.ir_params[next..].to_vec();
            let head = self.new_block(&tys);
            let args: Vec<Value> = ir_params[next..].to_vec();
            self.jump(head, args);
            self.start(head);
            self.f.tail_head = Some(head);
            head_params = Some(self.f.func.block_params(head).to_vec());
        }
        let ir_params: Vec<Value> = match head_params {
            Some(hp) => {
                let mut v = ir_params[..next].to_vec();
                v.extend(hp);
                v
            }
            None => ir_params,
        };
        self.push_scope();
        // The program's `main`: tasks nobody waited for run before it ends.
        let in_core = self
            .program
            .package(self.program.module(self.f.file).package)
            .name
            == "core";
        if !in_core
            && decl.kind == FnKind::Fn
            && info.self_ty.is_none()
            && decl.params.len() <= 1
            && self.src_text(decl.name.span) == "main"
        {
            if let Some(s) = self.f.scopes.last_mut() {
                s.push(ScopeItem::CoreCall("rtRunPending"));
            }
            if matches!(self.types.kind_of(self.f.ret_ty), TyKind::Result(..)) {
                self.main_result = Some(self.f.ret_ty);
            }
            if decl.params.len() == 1 {
                self.main_takes_args = true;
            }
        }
        let mut values = Vec::new();
        for (pass, _, _) in &sig.params {
            values.push(match pass {
                Pass::Skip => None,
                _ => {
                    next += 1;
                    Some(ir_params[next - 1])
                }
            });
        }
        let file = self.f.file;
        let decl_params = self.bind_params(decl, info, sig, &values);
        // A struct's `init` builds its value in place (or in a temporary, when it can fail).
        let mut init_tmp: Option<(Value, Ty)> = None;
        if decl.kind == FnKind::Init && !info.has_self {
            if let Some(st) = info.self_ty {
                let st = self.conc(st);
                let sd = self.res.decls.get(&(file, decl.name.span.start)).copied();
                let ptr = if st == sig.ret {
                    self.f.sret.unwrap_or_else(|| self.slot_for(st))
                } else {
                    let t = self.slot_for(st);
                    init_tmp = Some((t, st));
                    t
                };
                self.begin_init(ptr, st, sd);
                if let Some(sd) = sd {
                    self.bind_local(
                        sd,
                        Local::Slot {
                            ptr,
                            ty: st,
                            flag: None,
                        },
                    );
                }
            }
        }
        self.f.ret_local = self.returned_local(decl, sig);
        // The body.
        let ret = sig.ret;
        let async_inner = self
            .res
            .decls
            .get(&(file, decl.name.span.start))
            .and_then(|d| self.typed.async_fns.get(d))
            .copied();
        let generated = self
            .f
            .cur_def
            .and_then(|d| self.typed.generators.get(&d))
            .copied();
        let body_res = if let Some(inner) = async_inner {
            self.async_fn_body(decl, sig, inner, &decl_params)
        } else if let Some(elem) = generated {
            self.collect_body(decl, sig, elem)
        } else {
            match &decl.body {
                FnBody::Block(b) => self.block_value(b, sig.ret_pass, ret),
                FnBody::Expr(e) => self.body_expr(e, sig.ret_pass, ret),
                FnBody::None => Res::Unit,
            }
        };
        if self.f.fail.is_some() {
            return Err(());
        }
        if let Some((tmp, st)) = init_tmp {
            if self.f.cur.is_some() {
                self.write_ok_value(sig.ret, tmp, st);
            }
        }
        // A body that is itself a `void ! E` value writes it straight into the place of the result. One of
        // plain `void` (an `if` or `switch` whose calls pass their errors on) leaves success to be written
        // here. A generator's list is already in place.
        self.body_placed = generated.is_some()
            || (sig.ret_pass == RetPass::Sret
                && match &decl.body {
                    FnBody::Expr(e) => self.is_result(e),
                    FnBody::Block(b) => b.tail.as_ref().is_some_and(|t| self.is_result(t)),
                    FnBody::None => false,
                });
        self.finish_return(body_res, sig, decl.name.span);
        self.body_placed = false;
        if self.f.fail.is_some() {
            return Err(());
        }
        Ok(())
    }

    /// Binds the parameters of `decl` to `values` (one for each of `sig.params`, the receiver first).
    pub(crate) fn bind_params(
        &mut self,
        decl: &'a FnDecl,
        info: &FnInfo,
        sig: &Sig,
        values: &[Option<Value>],
    ) -> Vec<Option<DefId>> {
        // The parameters: the receiver, then the declared ones.
        let file = self.f.file;
        let mut decl_params: Vec<Option<DefId>> = Vec::new();
        if info.has_self {
            let mut sd = None;
            for p in &decl.params {
                if p.is_self {
                    sd = self.res.decls.get(&(file, p.name.span.start)).copied();
                }
            }
            if decl.kind != FnKind::Fn {
                sd = self.res.decls.get(&(file, decl.name.span.start)).copied();
            }
            decl_params.push(sd);
        }
        for p in decl.params.iter().filter(|p| !p.is_self) {
            decl_params.push(self.res.decls.get(&(file, p.name.span.start)).copied());
        }
        for (i, (pass, ty, mode)) in sig.params.iter().enumerate() {
            let (pass, ty, mode) = (*pass, *ty, *mode);
            let def = decl_params.get(i).copied().flatten();
            match pass {
                Pass::Skip => {}
                Pass::Vec => {
                    let (Some(v), Some(def)) = (values[i], def) else {
                        continue;
                    };
                    let ptr = self.vector_param(ty, v);
                    self.bind_local(
                        def,
                        Local::Slot {
                            ptr,
                            ty,
                            flag: None,
                        },
                    );
                }
                Pass::Val(_) => {
                    let Some(v) = values[i] else { continue };
                    let Some(def) = def else { continue };
                    if mode == Some(Mode::Sink) && self.needs_drop(ty) {
                        let slot = self.slot_for(ty);
                        self.store_scalar_ty(slot, v);
                        let flag = self.own(slot, ty, true);
                        self.bind_local(
                            def,
                            Local::Slot {
                                ptr: slot,
                                ty,
                                flag,
                            },
                        );
                    } else {
                        self.bind_local(def, Local::Val(v));
                    }
                }
                Pass::Ptr => {
                    let Some(p) = values[i] else { continue };
                    let Some(def) = def else { continue };
                    let flag = if mode == Some(Mode::Sink) {
                        self.own(p, ty, true)
                    } else {
                        None
                    };
                    // A `let` value in memory is not written while the call runs.
                    if !matches!(mode, Some(Mode::Inout | Mode::Sink)) {
                        self.f.func.let_ptrs.push(p);
                    }
                    self.bind_local(def, Local::Slot { ptr: p, ty, flag });
                }
            }
        }
        decl_params
    }

    /// A parameter that came in a vector register, put in memory where the rest of the code looks for it.
    pub(crate) fn vector_param(&mut self, ty: Ty, v: Value) -> Value {
        let slot = self.slot_for(ty);
        self.emit(Op::Store(slot, v), None, Span::new(0, 0));
        slot
    }

    /// The end of a function: the scope of the parameters ends, then the value is returned.
    /// Is `e`'s value a `result`? Such a value already says whether it is `ok`.
    pub(crate) fn is_result(&mut self, e: &Expr) -> bool {
        self.ty_of(e)
            .map(|t| self.conc(t))
            .is_some_and(|t| matches!(self.kind(t), TyKind::Result(..)))
    }

    fn finish_return(&mut self, r: Res, sig: &Sig, span: Span) {
        if self.f.cur.is_none() {
            self.f.scopes.pop();
            return;
        }
        match (sig.ret_pass, r) {
            (RetPass::Vec, _) => unreachable!("a body sees `body_sig`"),
            (RetPass::Val(_), Res::Val(v)) => {
                self.settle(v);
                self.pop_scope();
                self.terminate(Term::Return(Some(v)));
            }
            (RetPass::Void, _) => {
                self.pop_scope();
                self.terminate(Term::Return(None));
            }
            (RetPass::Sret, Res::Unit) | (RetPass::Sret, Res::Val(_)) => {
                // `void ! E` ends with success, unless the body is itself a call that gave a `void ! E`
                // (`fn g() -> void ! E = f()`): that value is already in place, error or not.
                if !self.body_placed {
                    self.write_ok_void(sig.ret);
                }
                self.pop_scope();
                self.terminate(Term::Return(None));
            }
            (RetPass::Val(_), _) => {
                self.unsupported(span, "a function body without a value");
            }
            (_, Res::Never) => {}
        }
    }

    /// Writes `ok(value)` at the return address; the value moves in.
    fn write_ok_value(&mut self, ret: Ty, src: Value, st: Ty) {
        let (Some(sret), Some(info)) = (self.f.sret, self.enum_info(ret)) else {
            return;
        };
        let zero = self.konst(info.tag, Const::Int(0), Span::new(0, 0));
        self.store_at(sret, 0, zero);
        if let Some(f) = info.variants[0].first() {
            let p = self.addr(sret, f.off);
            self.copy_mem(p, src, st);
        }
    }

    /// Writes the success case of a `void ! E` result at the return address, if the body did not.
    fn write_ok_void(&mut self, ret: Ty) {
        if let (Some(sret), TyKind::Result(ok, _)) = (self.f.sret, self.kind(ret)) {
            if matches!(self.kind(ok), TyKind::Void) {
                if let Some(info) = self.enum_info(ret) {
                    let zero = self.konst(info.tag, Const::Int(0), Span::new(0, 0));
                    self.store_at(sret, 0, zero);
                }
            }
        }
    }
}

/// A message that says the program is wrong, not that the compiler is incomplete (see `fail_diag`).
pub(crate) fn mistake(code: Code, message: impl std::fmt::Display) -> String {
    format!("error[{code}]: {message}")
}

/// The diagnostic for a function that could not be lowered. A message made by `mistake` stops the
/// build; any other is a feature not built yet (a note).
pub(crate) fn fail_diag(module: ModuleId, span: Span, msg: &str, name: &str) -> Diagnostic {
    let mistake = msg.strip_prefix("error[").and_then(|rest| {
        let (code, rest) = rest.split_once("]: ")?;
        Some((Code::parse(code)?, rest))
    });
    match mistake {
        Some((code, rest)) => Diagnostic::error(code, module, span, rest),
        None => Diagnostic::unbuilt(
            module,
            span,
            format!("not lowered yet: {msg} (in `{name}`)"),
        ),
    }
}
