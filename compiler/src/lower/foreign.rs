//! Calls to foreign functions (`ext "C" fn`): the arguments are scalars, the call is one `Op::CallForeign`
//! naming an entry of the module's foreign table. The system's loader finds the function when the program
//! starts; nothing here knows how (that is the backend's part).

use super::*;
use crate::ir::ForeignFn;

impl<'a> Lowerer<'a> {
    pub(crate) fn is_foreign(&self, def: DefId) -> bool {
        self.fns
            .get(&def)
            .is_some_and(|f| f.mods.is_ext && f.mods.ext_abi.is_some())
    }

    /// The first text argument of the attribute `name` on the function, without its quotes.
    fn attr_text(&self, def: DefId, name: &str) -> Option<String> {
        let entry = self.fns.get(&def)?;
        let src = &self.program.module(entry.file).src;
        let a = entry.attrs.iter().find(|a| {
            let n = &a.name;
            &src[n.span.start as usize..n.span.end as usize] == name
        })?;
        let e = a.args.first()?;
        let t = &src[e.span.start as usize..e.span.end as usize];
        Some(t.trim_matches('"').to_string())
    }

    pub(crate) fn foreign_call(&mut self, e: &'a Expr, def: DefId, args: &'a [Arg]) -> Res {
        let Some(info) = self.typed.fn_infos.get(&def).cloned() else {
            return self.unsupported(e.span, "a function without a signature");
        };
        let variadic = info
            .params
            .last()
            .is_some_and(|p| p.variadic && p.name == "...");
        let fixed = info.params.len() - usize::from(variadic);
        if args.len() < fixed || (!variadic && args.len() != fixed) {
            return self.unsupported(e.span, "a foreign call with the wrong number of arguments");
        }
        if args.iter().any(|a| a.label.is_some() || a.spread) {
            return self.unsupported(e.span, "a foreign call with labelled or spread arguments");
        }
        let mut params = Vec::new();
        for p in &info.params[..fixed] {
            match self.scalar_of(p.ty) {
                Some(t) => params.push(t),
                None => {
                    return self.unsupported(e.span, "a foreign parameter that is not a scalar")
                }
            }
        }
        let ret = match self.kind(info.ret) {
            TyKind::Void | TyKind::Never => IrTy::Void,
            _ => match self.scalar_of(info.ret) {
                Some(t) => t,
                None => return self.unsupported(e.span, "a foreign result that is not a scalar"),
            },
        };
        let mut vals = Vec::new();
        for (i, a) in args.iter().enumerate() {
            if i >= fixed {
                // Past the declared parameters the argument's own type decides what C receives.
                let ok = self
                    .ty_of(&a.value)
                    .and_then(|t| self.scalar_of(t))
                    .is_some_and(|t| t != IrTy::Void && t != IrTy::V2I64);
                if !ok {
                    return self.unsupported(
                        a.value.span,
                        "a C variadic argument that is not a number or an address",
                    );
                }
            }
            let Some(v) = self.scalar(&a.value) else {
                return Res::Never;
            };
            vals.push(v);
        }
        let symbol = self
            .attr_text(def, "symbol")
            .unwrap_or_else(|| self.res.def(def).name.clone());
        let id = self.module.add_foreign(ForeignFn {
            lib: self.attr_text(def, "link"),
            symbol,
            params,
            ret,
            variadic,
        });
        let result = self.emit(
            Op::CallForeign(id, vals),
            (ret != IrTy::Void).then_some(ret),
            e.span,
        );
        if matches!(self.kind(info.ret), TyKind::Never) {
            self.terminate(Term::Unreachable);
            return Res::Never;
        }
        match result {
            Some(v) => Res::Val(v),
            None if ret == IrTy::Void => Res::Unit,
            None => Res::Never,
        }
    }
}
