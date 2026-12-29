//! The rules of inheritance between `obj`s.
//!
//! - An `obj` can be extended only when it is `open` or `abstract`, and never when it is `final`.
//! - `override fn` replaces a method of a base that is `open` or `abstract` (or itself an override), never a
//!   `final` one, and there must be a method to replace.
//! - An `abstract` method has no body; every `obj` that is not `abstract` must give each one a body.
//! - An `abstract obj` cannot be created on its own (see `struct_lit`).

use super::*;
use crate::codes::Code;

impl<'p> Checker<'p> {
    /// The fns written in the body of an `obj`.
    fn obj_methods(item: &'p Item) -> Vec<(&'p Item, &'p FnDecl)> {
        let ItemKind::Obj(td) = &item.kind else {
            return Vec::new();
        };
        td.members
            .iter()
            .filter_map(|m| match m {
                Member::Item(i) => match &i.kind {
                    ItemKind::Fn(f) => Some((i, &**f)),
                    _ => None,
                },
                _ => None,
            })
            .collect()
    }

    fn obj_base_def(&self, adts: &HashMap<DefId, AdtInfo>, d: DefId) -> Option<DefId> {
        match adts.get(&d)?.base.map(|b| self.tt.kind(b).clone()) {
            Some(TyKind::Adt(bd, _)) => Some(bd),
            _ => None,
        }
    }

    pub(crate) fn check_inheritance(&mut self, adts: &HashMap<DefId, AdtInfo>) {
        let mut defs: Vec<DefId> = self.obj_items.keys().copied().collect();
        defs.sort_by_key(|d| d.0);
        let saved = self.file;
        for d in defs {
            let item = self.obj_items[&d];
            let Some(Node::Adt { file, .. }) = self.nodes.get(&d).copied() else {
                continue;
            };
            self.file = file;
            let Some(bd) = self.obj_base_def(adts, d) else {
                // No base: an abstract method here has nothing to be given a body by, unless the obj is abstract.
                self.check_abstract_filled(adts, d, item);
                continue;
            };
            let name = self.def(d).name.clone();
            if let Some(&bitem) = self.obj_items.get(&bd) {
                let bname = self.def(bd).name.clone();
                if bitem.mods.is_final {
                    self.err(
                        Code::BadInheritance,
                        item.span,
                        format!("`{name}` cannot extend `{bname}`: it is `final`"),
                    );
                } else if !bitem.mods.is_open && !bitem.mods.is_abstract {
                    self.err(
                        Code::BadInheritance,
                        item.span,
                        format!("`{name}` cannot extend `{bname}`: mark it `open` to allow that"),
                    );
                }
            }
            for (mi, f) in Self::obj_methods(item) {
                if !mi.mods.is_override {
                    continue;
                }
                let fname = self.text(&f.name).to_string();
                match self.find_base_method(adts, bd, &fname) {
                    None => self.err(Code::BadOverride,
                        f.name.span,
                        format!("`override fn {fname}` has no method to replace in the base"),
                    ),
                    Some(bm) if bm.is_final => self.err(Code::BadOverride,
                        f.name.span,
                        format!("`{fname}` is `final` in the base and cannot be overridden"),
                    ),
                    Some(bm) if !bm.is_open && !bm.is_abstract && !bm.is_override => self.err(Code::BadOverride,
                        f.name.span,
                        format!("`{fname}` is not `open` in the base: mark it `open` to allow an override"),
                    ),
                    _ => {}
                }
            }
            self.check_abstract_filled(adts, d, item);
        }
        self.file = saved;
    }

    /// The modifiers of the nearest method called `name` in `d` or its bases.
    fn find_base_method(
        &self,
        adts: &HashMap<DefId, AdtInfo>,
        d: DefId,
        name: &str,
    ) -> Option<Modifiers> {
        let mut cur = Some(d);
        while let Some(c) = cur {
            let item = *self.obj_items.get(&c)?;
            for (mi, f) in Self::obj_methods(item) {
                if self.text_of(c, &f.name) == name {
                    return Some(mi.mods.clone());
                }
            }
            cur = self.obj_base_def(adts, c);
        }
        None
    }

    /// An `obj` that is not `abstract` gives a body to every abstract method of itself and its bases.
    fn check_abstract_filled(&mut self, adts: &HashMap<DefId, AdtInfo>, d: DefId, item: &'p Item) {
        if item.mods.is_abstract {
            return;
        }
        let mut chain = vec![d];
        while let Some(b) = self.obj_base_def(adts, *chain.last().unwrap()) {
            if chain.contains(&b) {
                break;
            }
            chain.push(b);
        }
        let mut bodies: Vec<String> = Vec::new();
        let mut missing: Vec<String> = Vec::new();
        for c in &chain {
            let Some(&it) = self.obj_items.get(c) else {
                continue;
            };
            for (mi, f) in Self::obj_methods(it) {
                let n = self.text_of(*c, &f.name);
                if mi.mods.is_abstract && matches!(f.body, FnBody::None) {
                    if !bodies.contains(&n) && !missing.contains(&n) {
                        missing.push(n);
                    }
                } else {
                    bodies.push(n);
                }
            }
        }
        if !missing.is_empty() {
            let name = self.def(d).name.clone();
            self.err(
                Code::MissingInterfaceMethod,
                item.span,
                format!(
                    "`{name}` is not `abstract`, so it must give a body to: {}",
                    missing.join(", ")
                ),
            );
        }
    }

    /// The name of fn `f`, written in the file that declares `d`.
    fn text_of(&self, d: DefId, name: &Ident) -> String {
        let file = match self.nodes.get(&d) {
            Some(Node::Adt { file, .. }) => *file,
            _ => self.file,
        };
        self.text_in(file, name).to_string()
    }

    /// The `obj` base of `d`, as a type.
    pub(crate) fn adt_base_ty(&mut self, d: DefId) -> Option<Ty> {
        self.bases_of(d).into_iter().find(|b| {
            matches!(self.tt.kind(*b), TyKind::Adt(bd, _) if self.def(*bd).kind == DefKind::Obj)
        })
    }
}
