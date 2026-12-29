//! What happens to diagnostics before anyone sees them: one that only follows from another is dropped,
//! and one in code that an attribute wrote is moved to the attribute.

use crate::codes::Code;
use crate::package::{Diagnostic, Program};

pub fn tidy(program: &Program, found: &mut Vec<Diagnostic>) {
    drop_follow_ons(found);
    point_at_attributes(program, found);
}

/// After a name that does not exist, whatever it should have given has no type. Saying so again
/// helps nobody: a message about the unknown type (printed `_`), and "cannot work out the type" around
/// the name itself, go.
fn drop_follow_ons(found: &mut Vec<Diagnostic>) {
    let names: Vec<_> = found
        .iter()
        .filter(|d| d.is_error() && d.code == Some(Code::UnknownName))
        .map(|d| (d.module(), d.span()))
        .collect();
    if names.is_empty() {
        return;
    }
    found.retain(|d| {
        let unknown = ["`_`", "`_?", "<_", "[_"]
            .iter()
            .any(|t| d.message.contains(t));
        let around = d.code == Some(Code::CannotInferType)
            && names.iter().any(|&(module, at)| {
                module == d.module() && d.span().start <= at.start && at.end <= d.span().end
            });
        !(d.is_error() && (unknown || around))
    });
}

/// Nobody wrote the generated lines, so an error in them shows the attribute. If the type's own
/// declaration already has an error, that is the cause and the generated ones go. Each message shows
/// once for an attribute.
fn point_at_attributes(program: &Program, found: &mut Vec<Diagnostic>) {
    let block = |d: &Diagnostic| {
        let generated = &program.module(d.module()).generated;
        generated
            .iter()
            .rposition(|b| b.start <= d.span().start as usize)
    };
    if found.iter().all(|d| block(d).is_none()) {
        return;
    }
    // Errors inside a declaration that carries one of these attributes.
    let written: Vec<_> = found
        .iter()
        .filter(|d| d.is_error() && block(d).is_none())
        .map(|d| (d.module(), d.span()))
        .collect();
    let broken = |d: &Diagnostic, attr: crate::span::Span| {
        let file = &program.module(d.module()).file;
        let decl = file.stmts.iter().find(|s| match &s.kind {
            crate::ast::StmtKind::Item(item) => item.attrs.iter().any(|a| a.span == attr),
            _ => false,
        });
        decl.is_some_and(|s| {
            written
                .iter()
                .any(|&(m, at)| m == d.module() && s.span.start <= at.start && at.end <= s.span.end)
        })
    };
    // A block with a named cause needs no "cannot work out the type".
    let caused: Vec<_> = found
        .iter()
        .filter(|d| d.code != Some(Code::CannotInferType))
        .filter_map(|d| Some((d.module(), block(d)?)))
        .collect();
    let mut seen = Vec::new();
    found.retain_mut(|d| {
        let Some(index) = block(d) else {
            return true;
        };
        let written_by = &program.module(d.module()).generated[index];
        let echo = d.code == Some(Code::CannotInferType) && caused.contains(&(d.module(), index));
        let key = (d.module(), written_by.attr, d.message.clone());
        if echo || broken(d, written_by.attr) || seen.contains(&key) {
            return false;
        }
        seen.push(key);
        d.primary.span = written_by.attr;
        d.secondary.clear();
        d.notes.clear();
        d.fix = None;
        let note = format!("in the code that `{}` writes here", written_by.by);
        *d = d.clone().note(note);
        true
    });
}

#[cfg(test)]
mod tests {
    use crate::package::Program;

    fn errors(source: &str) -> Vec<(String, String)> {
        let mut program = Program::with_core();
        program.add_package("app", &[("main", source)]);
        let resolved = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &resolved);
        let module = program
            .modules
            .iter()
            .find(|m| m.path == "main")
            .unwrap()
            .id;
        typed
            .diagnostics
            .iter()
            .filter(|d| d.module() == module)
            .map(|d| {
                let at = d.span();
                let text = &program.module(module).src[at.start as usize..at.end as usize];
                (d.message.clone(), text.to_string())
            })
            .collect()
    }

    #[test]
    fn an_unknown_name_is_reported_once() {
        let found = errors("fn id<t>(x: t) -> t = x\nfn main() {\n    const a = id(nope)\n}\n");
        assert_eq!(found.len(), 1, "{found:?}");
        let found = errors("fn main() {\n    const b = [1].map(x ~> nope(x))\n    b.len()\n}\n");
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[test]
    fn a_generated_error_shows_the_attribute() {
        let found = errors("@derive(fromJson)\nstruct s {\n    a: int\n}\nfn main() {}\n");
        assert!(!found.is_empty());
        for (message, text) in &found {
            assert_eq!(text, "@derive(fromJson)", "{message}: {found:?}");
        }
        let mut messages: Vec<_> = found.iter().map(|f| &f.0).collect();
        messages.dedup();
        assert_eq!(messages.len(), found.len(), "{found:?}");
    }

    #[test]
    fn a_wrong_field_type_is_the_only_error() {
        let found = errors(
            "import std.json\n@derive(fromJson)\nstruct s {\n    a: nothing\n}\nfn main() {}\n",
        );
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].1, "nothing");
    }
}
