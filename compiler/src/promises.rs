//! The promises a function makes about its machine code (`@leaf`, `@checkfree`, `@inline_always`), judged on the
//! optimised IR. `build` judges its own module; `check` and the editor call [`check`], which lowers and optimises
//! only when the program makes such a promise. Each error says what is left, and where.

use crate::codes::Code;
use crate::ir::Promise;
use crate::ir::{opt, Func, FuncId, Module, Op, Term};
use crate::lower::Lowered;
use crate::package::{Diagnostic, ModuleId, Program};
use crate::resolve::Resolved;
use crate::span::Span;
use crate::typecheck::Typed;

/// How many places one error shows.
const SHOWN: usize = 3;

/// Whether code outside `core` and `std` makes a promise. A look at the text, so that other programs pay nothing.
pub(crate) fn promised(program: &Program) -> bool {
    program.modules.iter().any(|m| {
        let name = &program.package(m.package).name;
        name != "core"
            && name != "std"
            && [
                "@leaf",
                "@checkfree",
                "@inline_always",
                "@noalloc",
                "@nowait",
                "@pure",
            ]
            .iter()
            .any(|a| m.src.contains(a))
    })
}

/// The broken promises of a program that has no other errors, as `build` would report them.
pub fn check(program: &Program, res: &Resolved, typed: &Typed) -> Vec<Diagnostic> {
    if !promised(program) {
        return Vec::new();
    }
    // As a default native build: it has its own heap everywhere but on Linux.
    let language_heap = program.target.os != "linux";
    let Lowered {
        mut module,
        diagnostics,
        files,
    } = crate::lower::lower_with(program, res, typed, language_heap, false);
    if diagnostics.iter().any(Diagnostic::is_error) {
        return diagnostics
            .into_iter()
            .filter(Diagnostic::is_error)
            .collect();
    }
    // Judged before optimisation, so that every build says the same.
    let allocating = effects(program, &files, &module);
    opt::optimize(&mut module, opt::Options::default());
    if language_heap {
        opt::expand_heap(&mut module);
    }
    let mut out = allocating;
    out.extend(calls_left(program, &files, &module));
    // A library has no `main`: all of it is judged.
    if module.funcs.iter().any(|f| f.name == "main") {
        prune(&mut module);
    }
    out.extend(checks_left(program, &files, &module));
    out
}

/// `@noalloc`, `@nowait` and `@pure`: judged on the IR as lowered. The error shows the first calls on the way and what is at the end.
pub fn effects(program: &Program, files: &[ModuleId], module: &Module) -> Vec<Diagnostic> {
    crate::ir::check_promises(module)
        .into_iter()
        .map(|b| {
            let word = b.promise.word();
            let message = format!("`{}` is `@{word}` but {}", b.name, b.what);
            let code = match b.promise {
                Promise::NoAlloc => Code::NoallocBroken,
                Promise::NoWait => Code::NowaitBroken,
                Promise::Pure => Code::PureBroken,
            };
            let d = Diagnostic::error(code, ModuleId(b.at.0), b.at.1, message);
            let mut places = b.places;
            if places.len() > SHOWN {
                places.drain(SHOWN - 1..places.len() - 1);
            }
            show(d, program, files, places)
        })
        .collect()
}

/// Drops the functions that neither `main` nor an export reaches.
pub fn prune(module: &mut Module) {
    let exported: Vec<String> = module.exports.iter().map(|e| e.func.clone()).collect();
    let mut roots: Vec<&str> = exported.iter().map(String::as_str).collect();
    roots.push("main");
    if module.concurrent {
        roots.push(crate::lower::LIBRARY_START);
    }
    opt::prune(module, &roots);
}

/// Adds a note for each of the first few places.
fn show(
    mut d: Diagnostic,
    program: &Program,
    files: &[ModuleId],
    places: Vec<(Span, String)>,
) -> Diagnostic {
    let mut seen: Vec<(Span, String)> = Vec::new();
    // A place the compiler made up says nothing once there are real ones.
    let located = places.iter().any(|(at, _)| at.place().is_some());
    for (at, what) in places {
        if located && at.place().is_none() {
            continue;
        }
        if seen.len() == SHOWN || seen.iter().any(|(a, w)| *a == at && *w == what) {
            continue;
        }
        seen.push((at, what.clone()));
        let found = at.place().and_then(|(file, line)| {
            let module = *files.get(file as usize - 1)?;
            let mut span = line_span(&program.module(module).src, line as usize)?;
            if let Some((col, len)) = at.columns() {
                let start = span.start - indent(&program.module(module).src, line as usize)?;
                let from = (start + col).min(span.end);
                span = Span::new(from, (from + len).min(span.end));
            }
            Some((module, span))
        });
        d = match found {
            Some((module, span)) => d.note_at(module, span, what),
            None => d.note(what),
        };
    }
    d
}

/// The text of a line (from 1), without the blanks around it.
fn line_span(src: &str, line: usize) -> Option<Span> {
    let text = src.split('\n').nth(line.checked_sub(1)?)?;
    let start = text.as_ptr() as usize - src.as_ptr() as usize;
    let lead = text.len() - text.trim_start().len();
    Some(Span::new(
        (start + lead) as u32,
        (start + text.trim_end().len()) as u32,
    ))
}

/// How many blank bytes a line (from 1) starts with.
fn indent(src: &str, line: usize) -> Option<u32> {
    let text = src.split('\n').nth(line.checked_sub(1)?)?;
    Some((text.len() - text.trim_start().len()) as u32)
}

/// The calls and stack slots of `f`, with what to say about each. `only` keeps the calls to one function.
fn remaining(module: &Module, f: &Func, only: Option<FuncId>) -> Vec<(Span, String)> {
    let mut out = Vec::new();
    for &i in f.blocks.iter().flat_map(|b| &b.insts) {
        let inst = &f.insts[i];
        let what = match &inst.op {
            Op::Call(id, _) if only.is_none_or(|g| g == *id) => {
                format!(
                    "a call to `{}` is left here",
                    module.funcs[id.0 as usize].name
                )
            }
            Op::CallPtr(..) if only.is_none() => {
                "a call through a function value is left here".into()
            }
            Op::CallForeign(..) if only.is_none() => {
                "a call to a foreign function is left here".into()
            }
            Op::Asm(..) if only.is_none() => "an `asm` block is left here".into(),
            Op::Slot(..) if only.is_none() => "a value is kept on the stack here".into(),
            _ => continue,
        };
        out.push((inst.span, what));
    }
    out
}

/// `@inline_always` and `@leaf`: judged before unreachable functions are dropped.
pub fn calls_left(program: &Program, files: &[ModuleId], module: &Module) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for (fi, f) in module.funcs.iter().enumerate() {
        let me = FuncId(fi as u32);
        let error = |at: (u32, Span), code: Code, what: &str| {
            Diagnostic::error(code, ModuleId(at.0), at.1, format!("`{}` {what}", f.name))
        };
        if let Some(at) = f.inline_always {
            if module.funcs.iter().any(|g| opt::calls(g, me)) {
                let d = error(
                    at,
                    Code::InlineAlwaysBroken,
                    "is `@inline_always` but a call to it is left (it is recursive)",
                );
                let places = module
                    .funcs
                    .iter()
                    .flat_map(|g| remaining(module, g, Some(me)))
                    .collect();
                out.push(show(d, program, files, places));
            }
        }
        if let Some(at) = f.leaf.filter(|_| !opt::is_leaf(f)) {
            let d = error(
                at,
                Code::LeafBroken,
                "is `@leaf` but makes a call or keeps a stack slot",
            );
            out.push(show(d, program, files, remaining(module, f, None)));
        }
    }
    out
}

/// `@checkfree`: judged on the functions that are left.
pub fn checks_left(program: &Program, files: &[ModuleId], module: &Module) -> Vec<Diagnostic> {
    let mut out = Vec::new();
    for f in &module.funcs {
        let Some((file, span)) = f.checkfree else {
            continue;
        };
        let kept = opt::kept_checks(f);
        if kept == 0 {
            continue;
        }
        let message = format!(
            "`{}` is `@checkfree` but keeps {kept} index test(s) the optimiser could not prove",
            f.name
        );
        let d = Diagnostic::error(Code::CheckfreeBroken, ModuleId(file), span, message);
        let places = opt::kept_check_places(f)
            .into_iter()
            .map(|at| {
                let what = "the index here is still tested";
                (at, what.to_string())
            })
            .collect();
        out.push(show(d, program, files, places));
    }
    out
}

/// Where a `Stop` of a block is: its location, or none.
pub(crate) fn stop_place(term: &Option<Term>) -> Span {
    match term {
        Some(Term::Stop(_, at)) => *at,
        _ => Span::default(),
    }
}
