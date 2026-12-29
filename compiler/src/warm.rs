//! The `core` library, resolved and checked once for a process that compiles more than once (a `serve`
//! worker, the language server).
//!
//! `core` is resolved and checked before everything else and cannot name the program, so what that left
//! behind is the same for every program. A compile starts from a copy of it and does only the other
//! packages. The copy refers into a parsed `core` that is kept for the life of the process.
//!
//! Nothing here is needed for a correct compile: `resolve` and `typecheck::check` do all the work
//! themselves when `prepare` was never called, or when the program was built for another target.

use crate::package::Program;
use crate::resolve::Resolver;
use crate::typecheck::Checker;
use std::cell::Cell;

pub(crate) struct Core {
    /// Nothing but the `core` package.
    pub(crate) program: &'static Program,
    pub(crate) resolver: Resolver<'static>,
    pub(crate) checker: Checker<'static>,
}

thread_local! {
    static CORE: Cell<Option<&'static Core>> = const { Cell::new(None) };
}

/// Resolves and checks `core` now and keeps the result for this thread. Returns a program that holds
/// `core`, ready for packages to be added. The first call pays; later ones only copy the program.
pub fn prepare() -> Program {
    if let Some(core) = CORE.get() {
        return core.program.clone();
    }
    let program: &'static Program = Box::leak(Box::new(Program::with_core()));
    // With anything to report, every compile does it all and reports it.
    if program.diagnostics.is_empty() {
        let resolver = crate::resolve::resolve_core(program);
        let resolved = Box::leak(Box::new(resolver.clone().finish()));
        let checker = crate::typecheck::check_core(program, resolved);
        if resolved.diagnostics.is_empty() && checker.is_silent() {
            CORE.set(Some(Box::leak(Box::new(Core {
                program,
                resolver,
                checker,
            }))));
        }
    }
    program.clone()
}

/// What `prepare` kept, if it is what this program would compute: its `core` is the same source, read
/// for the same target.
pub(crate) fn core_for(program: &Program) -> Option<&'static Core> {
    let core = CORE.get()?;
    let kept = &core.program.modules;
    let same = program.target == core.program.target
        && program.packages.first().is_some_and(|p| p.name == "core")
        && program.modules.len() >= kept.len()
        && kept
            .iter()
            .zip(&program.modules)
            .all(|(a, b)| a.package == b.package && a.path == b.path && a.src == b.src);
    same.then_some(core)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a compile of `source` comes to: diagnostics, definition count and the lowered program.
    fn compiled(mut program: Program, source: &str) -> (Vec<String>, usize, String) {
        program.add_package("app", &[("main", source)]);
        let resolved = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &resolved);
        let mut diags = typed.diagnostics.clone();
        diags.extend(crate::values::check(&program, &resolved, &typed));
        let said: Vec<String> = diags
            .iter()
            .map(|d| format!("{}:{}: {}", d.module().0, d.span().start, d.message))
            .collect();
        let ir = if diags.iter().all(|d| !d.is_error()) {
            crate::ir::print_module(&crate::lower::lower(&program, &resolved, &typed).module)
        } else {
            String::new()
        };
        (said, resolved.defs.len(), ir)
    }

    #[test]
    fn a_kept_core_changes_nothing() {
        let sources = [
            "fn main() {\n    print(\"hi\")\n}\n",
            "import std.collections.deque.{ deque }\n\ntype point { x: int, y: int }\n\nfn main() {\n    var q = deque<point>.new()\n    q.pushBack!(point(1, 2))\n    var xs = [3, 1, 2]\n    xs.sort!()\n    print(\"#(xs) #(q.len)\")\n}\n",
            "fn main() {\n    let x: int = \"no\"\n    missing(x)\n}\n",
            // A long braid cycle adds to `core`, so the kept one does not fit.
            "fn main() {\n    const a: (int, int, int, int, int, int, int; 7) = (1, 2, 3, 4, 5, 6, 7)\n    print(a.seventh(0))\n}\n",
        ];
        for source in sources {
            // A new thread has nothing kept, so it does it all.
            let cold = std::thread::scope(|s| {
                std::thread::Builder::new()
                    .stack_size(64 << 20)
                    .spawn_scoped(s, || compiled(Program::with_core(), source))
                    .unwrap()
                    .join()
                    .unwrap()
            });
            let program = prepare();
            assert!(core_for(&program).is_some(), "core was not kept");
            assert_eq!(compiled(program, source), cold);
        }
    }
}
