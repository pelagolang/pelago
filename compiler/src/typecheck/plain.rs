//! What an arena cannot take. `arena.new` rejects `linear` values: a reset would forget them.
//! `arena.get` (a copy) rejects a type holding something that must be released exactly once: a
//! `deinit`, an object, a function value or an `any` value.
//!
//! The `get` rule follows generics without any syntax: a function that reads its own `T` from an
//! arena makes `T` carry the rule, and so does whatever calls it with a `T` of its own. Each call
//! with a concrete type is then checked.
//!
//! `fixedarena.new` takes plain values only: anything that would need dropping is rejected, so that
//! `reset!` has nothing to free.

use super::*;
use crate::codes::Code;
use std::collections::HashSet;

impl<'p> Checker<'p> {
    pub(crate) fn check_arena_types(&mut self) {
        self.check_fixed_arena_types();
        let (Some(new), Some(alloc), Some(get)) = (
            self.arena_method("new"),
            self.arena_method("alloc"),
            self.arena_method("get"),
        ) else {
            return;
        };
        let calls: Vec<RawCall> = self.calls.clone();
        let mut copied: HashSet<DefId> = self
            .fn_sigs
            .get(&get)
            .map(|s| s.generics.iter().copied().collect())
            .unwrap_or_default();
        // Which other type parameters are copied out of an arena, to a fixpoint.
        loop {
            let before = copied.len();
            for (_, _, _, subst) in &calls {
                for (g, ty) in subst {
                    if copied.contains(g) {
                        let mut params = Vec::new();
                        self.releases(*ty, &mut HashSet::new(), &mut params);
                        copied.extend(params);
                    }
                }
            }
            if copied.len() == before {
                break;
            }
        }
        let mut reported = HashSet::new();
        for (file, span, def, subst) in &calls {
            if self.in_core_module(*file) {
                continue;
            }
            for (g, ty) in subst {
                let ty = self.tt.zonk(*ty);
                let message = if (*def == new || *def == alloc)
                    && linear_in(&self.tt, &self.linear, ty)
                {
                    let t = self.show(ty);
                    format!(
                        "`{t}` is `linear`, so it cannot go in an arena: a reset would forget it"
                    )
                } else if copied.contains(g)
                    && self.releases(ty, &mut HashSet::new(), &mut Vec::new())
                {
                    let t = self.show(ty);
                    let why = format!(
                        "`{t}` holds a `deinit`, an object, a function or an `any` value, and the copy would release it twice"
                    );
                    if *def == get {
                        format!("an arena cannot hand out a copy of `{t}`: {why}")
                    } else {
                        let (f, p) = (self.def(*def).name.clone(), self.def(*g).name.clone());
                        format!("`{f}` copies its `{p}` out of an arena: {why}")
                    }
                } else {
                    continue;
                };
                if reported.insert((*file, span.start)) {
                    let saved = self.file;
                    self.file = *file;
                    self.err(Code::LinearRestriction, *span, message);
                    self.file = saved;
                }
            }
        }
    }

    fn check_fixed_arena_types(&mut self) {
        let puts: Vec<DefId> = ["new", "alloc"]
            .iter()
            .filter_map(|n| self.method_of("fixedarena", n))
            .collect();
        if puts.is_empty() {
            return;
        }
        let calls: Vec<RawCall> = self.calls.clone();
        let mut put: HashSet<DefId> = puts
            .iter()
            .filter_map(|d| self.fn_sigs.get(d))
            .flat_map(|s| s.generics.iter().copied())
            .collect();
        loop {
            let before = put.len();
            for (_, _, _, subst) in &calls {
                for (g, ty) in subst {
                    if put.contains(g) {
                        let mut params = Vec::new();
                        self.holds_memory(*ty, &mut HashSet::new(), &mut params);
                        put.extend(params);
                    }
                }
            }
            if put.len() == before {
                break;
            }
        }
        let mut reported = HashSet::new();
        for (file, span, _, subst) in &calls {
            if self.in_core_module(*file) {
                continue;
            }
            for (g, ty) in subst {
                let ty = self.tt.zonk(*ty);
                if put.contains(g)
                    && self.holds_memory(ty, &mut HashSet::new(), &mut Vec::new())
                    && reported.insert((*file, span.start))
                {
                    let t = self.show(ty);
                    let saved = self.file;
                    self.file = *file;
                    self.err(
                        Code::LinearRestriction,
                        *span,
                        format!("a `fixedarena` takes plain values only, and `{t}` owns memory or has a `deinit`: use an `arena`"),
                    );
                    self.file = saved;
                }
            }
        }
    }

    /// Would dropping a value of type `t` do anything? The type parameters that would decide are added
    /// to `params`.
    fn holds_memory(&mut self, t: Ty, seen: &mut HashSet<Ty>, params: &mut Vec<DefId>) -> bool {
        let t = self.tt.zonk(t);
        if linear_in(&self.tt, &self.linear, t) {
            return true;
        }
        let parts = match self.kind_of(t) {
            TyKind::String
            | TyKind::Error
            | TyKind::List(_)
            | TyKind::Map(..)
            | TyKind::Set(_)
            | TyKind::Soa(..)
            | TyKind::Iter(_)
            | TyKind::Box(_)
            | TyKind::Fn(..)
            | TyKind::Any(_) => return true,
            TyKind::Param(g) => {
                params.push(g);
                return false;
            }
            TyKind::Adt(d, _) if self.def(d).kind == DefKind::Obj => return true,
            TyKind::Adt(d, _) if self.res.member(d, "deinit").is_some() => return true,
            TyKind::Adt(d, args) => {
                if !seen.insert(t) {
                    return false;
                }
                self.field_types_of(d, &args)
            }
            TyKind::Tuple(ts) | TyKind::AltTuple(ts, _) => ts,
            TyKind::Array(e, _) | TyKind::Option(e) | TyKind::Range(e) => vec![e],
            TyKind::Result(a, b) => vec![a, b],
            _ => return false,
        };
        let mut found = false;
        for p in parts {
            found |= self.holds_memory(p, seen, params);
        }
        found
    }

    /// A method of the library's `arena`, when the program has the library.
    fn arena_method(&self, name: &str) -> Option<DefId> {
        self.method_of("arena", name)
    }

    fn method_of(&self, ty: &str, name: &str) -> Option<DefId> {
        self.impls.iter().find_map(|i| {
            let TyKind::Adt(d, _) = self.tt.kind(self.tt.shallow(i.self_ty)) else {
                return None;
            };
            (self.def(*d).name == ty && self.is_core_def(*d))
                .then(|| i.methods.get(name).copied())
                .flatten()
        })
    }

    fn in_core_module(&self, file: ModuleId) -> bool {
        self.program.package(self.program.module(file).package).name == "core"
    }

    /// Would copying a value of type `t` make a second release of something, whatever its type
    /// parameters are? The parameters that would decide the rest are added to `params`.
    fn releases(&mut self, t: Ty, seen: &mut HashSet<Ty>, params: &mut Vec<DefId>) -> bool {
        let t = self.tt.zonk(t);
        let parts = match self.kind_of(t) {
            TyKind::Fn(..) | TyKind::Any(_) => return true,
            TyKind::Param(g) => {
                params.push(g);
                return false;
            }
            TyKind::Adt(d, _) if self.def(d).kind == DefKind::Obj => return true,
            TyKind::Adt(d, _) if self.res.member(d, "deinit").is_some() => return true,
            TyKind::Adt(d, args) => {
                if !seen.insert(t) {
                    return false;
                }
                self.field_types_of(d, &args)
            }
            TyKind::Tuple(ts) | TyKind::AltTuple(ts, _) => ts,
            TyKind::List(e)
            | TyKind::Iter(e)
            | TyKind::Set(e)
            | TyKind::Box(e)
            | TyKind::Soa(e, _)
            | TyKind::Array(e, _)
            | TyKind::Option(e)
            | TyKind::Range(e) => vec![e],
            TyKind::Map(a, b) | TyKind::Result(a, b) => vec![a, b],
            _ => return false,
        };
        let mut found = false;
        for p in parts {
            found |= self.releases(p, seen, params);
        }
        found
    }
}
