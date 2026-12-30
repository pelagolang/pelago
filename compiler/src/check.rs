//! Syntax checks: rules that need the whole tree but no types and no name resolution.
//!
//! The parser accepts a little more than the language allows (it keeps going so one mistake does
//! not hide the rest). This pass reports the rest of the grammar's rules:
//!
//! * `break` and `continue` only inside a loop; `become` only with a call;
//! * `self` only as the first parameter of a method; `init` and `deinit` only inside a type;
//! * variadic parameters last and alone; every parameter has a type; no repeated names;
//! * functions have a body (except in interfaces, `abstract` and `ext`), and `ext` ones do not;
//! * declarations (`const` / `var`) are given a value, carry no access modes, and use patterns
//!   that cannot fail by syntax alone;
//! * assignment targets are places (`x`, `a.b`, `xs[i]`, `t.0`);
//! * modifiers fit the declaration (`open` only on `obj` and its methods, `linear` only on types, ...);
//! * a pattern binds each name once, and the alternatives of a `case` bind the same names;
//! * `switch` has at most one `default`, and it comes last; map builders give `key : value`;
//!   struct literals and calls do not repeat a field or argument name;
//! * attributes are known ones (`@derive`, `@json`, `@regex`, `@checkfree`, `@inline_always`,
//!   `@leaf`, `@noalloc`, `@meta_limit`) and `@derive` names derivable interfaces, so a misspelling is an error, not a silent no-op.

use crate::ast::*;
use crate::codes::Code;
use crate::parser::ParseError;
use crate::span::Span;
use crate::visit::{self, Visitor};

/// Checks a parsed file.
pub fn check_file(file: &File, src: &str) -> Vec<ParseError> {
    let mut c = Checker {
        src,
        errors: Vec::new(),
        owner: None,
        loops: 0,
        in_ext: false,
        in_body: 0,
    };
    c.visit_file(file);
    c.errors
}

/// The attributes the compiler reads. Anything else is an error.
const KNOWN_ATTRS: [&str; 25] = [
    "assume",
    "c",
    "longdouble",
    "vector",
    "packed",
    "align",
    "union",
    "link",
    "symbol",
    "indirect",
    "threadLocal",
    "export",
    "derive",
    "json",
    "regex",
    "checkfree",
    "inline_always",
    "leaf",
    "noalloc",
    "nowait",
    "pure",
    "meta_limit",
    "deprecated",
    "cases",
    "replay",
];

/// The words `@derive(...)` accepts.
const DERIVABLE: [&str; 9] = [
    "clone",
    "debug",
    "eq",
    "hash",
    "order",
    "show",
    "fromJson",
    "toJson",
    "arbitrary",
];

/// The candidate closest to `want`, when it is close enough to be a typo.
pub(crate) fn closest<'a>(want: &str, candidates: impl Iterator<Item = &'a str>) -> Option<String> {
    let limit = if want.chars().count() <= 4 { 1 } else { 2 };
    candidates
        .map(|c| (crate::resolve::edit_distance(want, c), c))
        .filter(|(d, c)| *d > 0 && *d <= limit && *c != want)
        .min_by_key(|(d, _)| *d)
        .map(|(_, c)| c.to_string())
}

/// The kind of type body a declaration sits directly inside.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    Struct,
    Obj,
    Enum,
    Interface,
    Impl,
}

struct Checker<'a> {
    src: &'a str,
    errors: Vec<ParseError>,
    owner: Option<Owner>,
    /// How many loops enclose the current position (inside the current function or closure).
    loops: u32,
    /// The declaration being visited is `ext`.
    in_ext: bool,
    /// How many function bodies enclose the current position.
    in_body: u32,
}

/// A name a pattern binds.
struct Bound {
    name: Ident,
    mode: Option<Mode>,
}

fn collect(p: &Pattern, out: &mut Vec<Bound>) {
    match &p.kind {
        PatternKind::Binding { mode, name } => out.push(Bound {
            name: *name,
            mode: *mode,
        }),
        PatternKind::As { name, pattern } => {
            out.push(Bound {
                name: *name,
                mode: None,
            });
            collect(pattern, out);
        }
        PatternKind::Tuple(ps) => ps.iter().for_each(|p| collect(p, out)),
        PatternKind::List(items) => {
            for i in items {
                match i {
                    ListPatItem::Pattern(p) => collect(p, out),
                    ListPatItem::Rest {
                        mode,
                        name: Some(name),
                        ..
                    } => out.push(Bound {
                        name: *name,
                        mode: *mode,
                    }),
                    ListPatItem::Rest { .. } => {}
                }
            }
        }
        PatternKind::Variant { args, .. } => {
            for a in args.iter().flatten() {
                collect(&a.pattern, out);
            }
        }
        PatternKind::Struct { fields, .. } => {
            for f in fields {
                match &f.pattern {
                    Some(p) => collect(p, out),
                    None => out.push(Bound {
                        name: f.name,
                        mode: f.mode,
                    }),
                }
            }
        }
        PatternKind::Wildcard
        | PatternKind::Literal(_)
        | PatternKind::Range { .. }
        | PatternKind::None
        | PatternKind::TypeTest(_)
        | PatternKind::Error => {}
    }
}

/// Can this pattern fail to match, judging by its shape alone?
pub(crate) fn refutable(p: &Pattern) -> bool {
    match &p.kind {
        PatternKind::Literal(_)
        | PatternKind::Range { .. }
        | PatternKind::None
        | PatternKind::TypeTest(_) => true,
        PatternKind::As { pattern, .. } => refutable(pattern),
        PatternKind::Tuple(ps) => ps.iter().any(refutable),
        PatternKind::Struct { fields, .. } => fields
            .iter()
            .any(|f| f.pattern.as_ref().is_some_and(refutable)),
        _ => false,
    }
}

fn has_mode(p: &Pattern) -> Option<Span> {
    let mut found = None;
    fn go(p: &Pattern, found: &mut Option<Span>) {
        match &p.kind {
            PatternKind::Binding { mode: Some(_), .. } => *found = found.or(Some(p.span)),
            PatternKind::As { pattern, .. } => go(pattern, found),
            PatternKind::Tuple(ps) => ps.iter().for_each(|p| go(p, found)),
            PatternKind::List(items) => {
                for i in items {
                    match i {
                        ListPatItem::Pattern(p) => go(p, found),
                        ListPatItem::Rest {
                            mode: Some(_),
                            span,
                            ..
                        } => *found = found.or(Some(*span)),
                        ListPatItem::Rest { .. } => {}
                    }
                }
            }
            PatternKind::Variant { args, .. } => {
                for a in args.iter().flatten() {
                    go(&a.pattern, found);
                }
            }
            PatternKind::Struct { fields, .. } => {
                for f in fields {
                    if f.mode.is_some() {
                        *found = found.or(Some(f.name.span));
                    }
                    if let Some(p) = &f.pattern {
                        go(p, found);
                    }
                }
            }
            _ => {}
        }
    }
    go(p, &mut found);
    found
}

fn is_place(e: &Expr, allow_underscore: bool) -> bool {
    match &e.kind {
        ExprKind::Name(_)
        | ExprKind::SelfValue
        | ExprKind::TupleIndex { .. }
        | ExprKind::Index { .. } => true,
        ExprKind::Field { optional, .. } => !optional,
        ExprKind::Paren(inner) => is_place(inner, false),
        ExprKind::Underscore => allow_underscore,
        _ => false,
    }
}

impl<'a> Checker<'a> {
    fn error(&mut self, code: Code, span: Span, message: impl Into<String>) {
        self.errors.push(ParseError {
            code,
            span,
            message: message.into(),
        });
    }

    fn name(&self, id: &Ident) -> &'a str {
        id.text(self.src)
    }

    /// One scope of bindings: no name twice.
    fn check_scope(&mut self, pats: &[&Pattern]) {
        let mut seen: Vec<&str> = Vec::new();
        let mut all = Vec::new();
        for p in pats {
            collect(p, &mut all);
        }
        for b in &all {
            let n = self.name(&b.name);
            if n.is_empty() {
                continue;
            }
            if seen.contains(&n) {
                let msg = format!("`{n}` is bound twice in this pattern");
                self.error(Code::DuplicateDefinition, b.name.span, msg);
            } else {
                seen.push(n);
            }
        }
    }

    /// The alternatives of one `case` must bind the same names in the same modes.
    fn check_alternatives(&mut self, pats: &[Pattern]) {
        if pats.len() < 2 {
            return;
        }
        let key = |c: &Checker, p: &Pattern| {
            let mut b = Vec::new();
            collect(p, &mut b);
            let mut v: Vec<(String, Option<Mode>)> = b
                .iter()
                .map(|b| (c.name(&b.name).to_string(), b.mode))
                .collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        let first = key(self, &pats[0]);
        for p in &pats[1..] {
            let k = key(self, p);
            if k != first {
                let missing = first
                    .iter()
                    .find(|f| !k.contains(f))
                    .or_else(|| k.iter().find(|f| !first.contains(f)));
                let what = missing.map_or_else(String::new, |m| format!(" (`{}`)", m.0));
                self.error(Code::AlternativeBindings,
                    p.span,
                    format!("every alternative of a `case` must bind the same names in the same modes{what}"),
                );
                break;
            }
        }
    }

    fn check_decl_pattern(&mut self, d: &Decl) {
        if let Some(span) = has_mode(&d.pattern) {
            self.error(Code::BadModifier,
                span,
                "access modes belong to parameters, loops and `switch` patterns, not to `const` or `var`",
            );
        }
        if refutable(&d.pattern) {
            self.error(
                Code::RefutableBinding,
                d.pattern.span,
                "this pattern can fail to match; use `if x is ...` or `guard x is ... else { }`",
            );
        }
        self.check_scope(&[&d.pattern]);
    }

    fn check_modifiers(&mut self, i: &Item, owner: Option<Owner>) {
        let m = &i.mods;
        let kind = &i.kind;
        let is_obj = matches!(kind, ItemKind::Obj(_));
        let is_type = matches!(
            kind,
            ItemKind::Struct(_) | ItemKind::Obj(_) | ItemKind::Enum(_)
        );
        let is_fn = matches!(kind, ItemKind::Fn(_));
        let is_method_of_obj = is_fn && owner == Some(Owner::Obj);
        let is_decl = matches!(kind, ItemKind::Decl(_));
        let span = i.span;
        let bad = |on: bool, word: &str, ok: bool, what: &str, this: &mut Self| {
            if on && !ok {
                this.error(
                    Code::BadModifier,
                    span,
                    format!("`{word}` applies to {what}"),
                );
            }
        };
        bad(
            m.is_open,
            "open",
            is_obj || is_method_of_obj,
            "an `obj` or a method of an `obj`",
            self,
        );
        bad(
            m.is_abstract,
            "abstract",
            is_obj || is_method_of_obj,
            "an `obj` or a method of an `obj`",
            self,
        );
        bad(
            m.is_final,
            "final",
            is_obj || is_method_of_obj,
            "an `obj` or a method of an `obj`",
            self,
        );
        bad(
            m.is_override,
            "override",
            is_method_of_obj,
            "a method of an `obj`",
            self,
        );
        bad(
            m.is_linear,
            "linear",
            is_type,
            "a `struct`, `enum` or `obj`",
            self,
        );
        bad(
            m.is_static,
            "static",
            is_fn || is_decl,
            "a function or a variable",
            self,
        );
        bad(
            m.is_ext,
            "ext",
            is_fn || is_decl,
            "a function or a variable",
            self,
        );
        if let (ItemKind::Decl(d), true) = (kind, m.is_ext && m.ext_abi.is_some()) {
            self.check_foreign_var(i, d, owner);
        }
        bad(m.is_meta, "meta", is_fn, "a function", self);
        bad(m.is_unsafe, "unsafe", is_fn, "a function", self);
        if m.vis != Vis::Default && matches!(kind, ItemKind::Impl(_) | ItemKind::Test { .. }) {
            self.error(
                Code::BadModifier,
                span,
                "`pub` and `priv` do not apply to `impl` or `test`",
            );
        }
    }

    /// The rules for `ext "C" var name: T`: a variable a C library keeps.
    fn check_foreign_var(&mut self, i: &Item, d: &Decl, owner: Option<Owner>) {
        self.check_abi(i);
        if owner.is_some() {
            self.error(
                Code::BadForeignDecl,
                i.span,
                "a C variable is declared at module level, not in a type",
            );
        }
        if d.kind != DeclKind::Var {
            self.error(
                Code::BadForeignDecl,
                i.span,
                "declare a C variable with `var`, even one that C calls `const`",
            );
        }
        let named = matches!(d.pattern.kind, PatternKind::Binding { mode: None, .. });
        if !named || d.ty.is_none() || d.init.is_some() {
            self.error(
                Code::BadForeignDecl,
                i.span,
                "a C variable is one name with its type and no value: `ext \"C\" var name: T`",
            );
        }
        let (mut link, mut symbol) = (0, 0);
        for a in &i.attrs {
            if self.name(&a.name) == "threadLocal" && !a.args.is_empty() {
                self.error(
                    Code::BadAttributeUse,
                    a.span,
                    "`@threadLocal` takes no argument",
                );
            }
            match self.name(&a.name) {
                "link" => link += 1,
                "symbol" => symbol += 1,
                "indirect" => self.error(
                    Code::BadAttributeUse,
                    a.span,
                    "`@indirect` belongs on an `ext \"C\" fn`",
                ),
                _ => continue,
            }
            if !matches!(a.args.as_slice(), [e] if matches!(e.kind, ExprKind::Str(_))) {
                self.error(
                    Code::BadAttributeUse,
                    a.span,
                    "`@link` and `@symbol` take one string",
                );
            }
        }
        if link > 1 || symbol > 1 {
            self.error(
                Code::BadAttributeUse,
                i.span,
                "give `@link` and `@symbol` once each",
            );
        }
    }

    fn check_abi(&mut self, i: &Item) {
        if let Some(sp) = i.mods.ext_abi {
            let abi = self.src[sp.start as usize..sp.end as usize].trim_matches('"');
            if abi != "C" {
                self.error(
                    Code::ForeignConvention,
                    sp,
                    "the only foreign calling convention is `\"C\"`",
                );
            }
        }
    }

    /// The rules for `ext "C" fn name(...) -> T`: a function the system's loader provides.
    fn check_foreign_fn(&mut self, i: &Item, f: &FnDecl, owner: Option<Owner>) {
        self.check_abi(i);
        if owner.is_some() {
            self.error(
                Code::BadForeignDecl,
                f.name.span,
                "a foreign function stands on its own: it cannot be inside a type or an `impl`",
            );
        }
        if f.kind != FnKind::Fn {
            self.error(
                Code::BadForeignDecl,
                f.name.span,
                "`init` and `deinit` cannot be foreign",
            );
        }
        if !f.generics.params.is_empty() {
            self.error(
                Code::BadForeignDecl,
                f.name.span,
                "a foreign function cannot be generic",
            );
        }
        if i.mods.is_async || i.mods.is_meta || i.mods.is_abstract || i.mods.is_open {
            self.error(
                Code::BadForeignDecl,
                f.name.span,
                "a foreign function cannot be `async`, `meta`, `abstract` or `open`",
            );
        }
        for p in &f.params {
            if p.default.is_some() {
                self.error(
                    Code::BadForeignDecl,
                    p.span,
                    "a foreign function has no default values: C has none",
                );
            }
            if p.variadic && self.name(&p.name) != "..." {
                self.error(
                    Code::BadForeignDecl,
                    p.span,
                    "a C variadic is written `...` alone, after the fixed parameters",
                );
            }
        }
        let (mut link, mut symbol) = (0, 0);
        for a in &i.attrs {
            let n = self.name(&a.name);
            let strings = a.args.iter().all(|e| matches!(e.kind, ExprKind::Str(_)));
            match n {
                "link" => link += 1,
                "threadLocal" => self.error(
                    Code::BadAttributeUse,
                    a.span,
                    "`@threadLocal` belongs on an `ext \"C\" var`",
                ),
                "symbol" => {
                    symbol += 1;
                    if a.args.len() != 1 || !strings {
                        self.error(
                            Code::BadAttributeUse,
                            a.span,
                            "`@symbol(\"name\")` takes one text: the name the library exports",
                        );
                    }
                }
                _ => {}
            }
            if n == "link" && (a.args.is_empty() || !strings) {
                self.error(Code::BadAttributeUse, a.span, "`@link(\"name\")` takes the library's name (a file name such as \"libm.so.6\" is used as written; for different files per system, declare the function inside `meta if target.os == ...`)");
            }
        }
        if let Some(a) = i.attrs.iter().find(|a| self.name(&a.name) == "indirect") {
            let first_is_ptr = f.params.first().is_some_and(|p| {
                p.mode.is_none()
                    && p.ty.as_ref().is_some_and(|t| {
                        &self.src[t.span.start as usize..t.span.end as usize] == "ptr"
                    })
            });
            if !a.args.is_empty() || !first_is_ptr {
                self.error(Code::BadAttributeUse, a.span, "`@indirect` takes no argument, and the first parameter is the function's address, a `ptr`");
            }
            if link + symbol > 0 {
                self.error(Code::BadAttributeUse, a.span, "an `@indirect` function has no library or symbol: its address is the first argument");
            }
        }
        if link > 1 || symbol > 1 {
            self.error(
                Code::BadAttributeUse,
                i.span,
                "give `@link` and `@symbol` once each",
            );
        }
    }

    fn check_fn(&mut self, i: &Item, f: &FnDecl, owner: Option<Owner>) {
        let in_type = owner.is_some();
        let foreign = i.mods.is_ext && i.mods.ext_abi.is_some();
        if foreign {
            self.check_foreign_fn(i, f, owner);
        } else {
            for a in &i.attrs {
                let n = self.name(&a.name);
                if n == "link" || n == "symbol" || n == "indirect" {
                    self.error(
                        Code::BadAttributeUse,
                        a.name.span,
                        format!("`@{n}` belongs on an `ext \"C\" fn`"),
                    );
                }
            }
        }
        if let Some(a) = i.attrs.iter().find(|a| self.name(&a.name) == "export") {
            let named = a
                .args
                .first()
                .map(|e| &self.src[e.span.start as usize..e.span.end as usize]);
            let good = |n: &str| {
                let n = n.trim_matches('"');
                n.chars()
                    .next()
                    .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                    && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            };
            if a.args.len() > 1
                || a.args.iter().any(|e| !matches!(e.kind, ExprKind::Str(_)))
                || named.is_some_and(|n| !good(n))
            {
                self.error(
                    Code::BadExport,
                    a.span,
                    "`@export` or `@export(\"c_name\")`: the name is one C can call",
                );
            }
            if foreign || in_type || i.mods.is_async || matches!(f.body, FnBody::None) {
                self.error(
                    Code::BadExport,
                    a.span,
                    "`@export` belongs on a top-level `fn` with a body, not `async`",
                );
            }
        }
        // Parameters.
        let mut names: Vec<&str> = Vec::new();
        let last = f.params.len().saturating_sub(1);
        let mut variadics = 0;
        for (idx, p) in f.params.iter().enumerate() {
            if p.is_self {
                if idx != 0 || !in_type || f.kind == FnKind::Init {
                    let why = if f.kind == FnKind::Init {
                        "`init` has no `self` parameter"
                    } else {
                        "`self` is only the first parameter of a method"
                    };
                    self.error(Code::BadParameterList, p.span, why);
                }
                if p.variadic || p.default.is_some() {
                    self.error(
                        Code::BadParameterList,
                        p.span,
                        "`self` cannot be variadic or have a default",
                    );
                }
            } else if self.name(&p.name) == "..." {
                // A C variadic: only closing the list of a foreign function.
                if !foreign || idx != last || idx == 0 {
                    self.error(Code::BadParameterList,
                        p.span,
                        "`...` alone marks a C variadic: it closes the parameters of an `ext \"C\" fn`, after at least one fixed parameter",
                    );
                }
            } else {
                if p.ty.is_none() {
                    self.error(
                        Code::BadParameterList,
                        p.span,
                        "a parameter needs a type, like `x: int`",
                    );
                }
                let n = self.name(&p.name);
                if !n.is_empty() {
                    if names.contains(&n) {
                        let msg = format!("the parameter `{n}` appears twice");
                        self.error(Code::DuplicateDefinition, p.name.span, msg);
                    } else {
                        names.push(n);
                    }
                }
            }
            if p.variadic {
                variadics += 1;
                if idx != last {
                    self.error(
                        Code::BadParameterList,
                        p.span,
                        "a variadic parameter must come last",
                    );
                } else if variadics > 1 {
                    self.error(
                        Code::BadParameterList,
                        p.span,
                        "only one variadic parameter is allowed",
                    );
                }
            }
        }
        // Special functions.
        match f.kind {
            FnKind::Init => {
                if !in_type {
                    self.error(
                        Code::BadSpecialMethod,
                        f.name.span,
                        "`init` belongs inside a type",
                    );
                }
            }
            FnKind::Deinit => {
                if !matches!(owner, Some(Owner::Struct | Owner::Obj | Owner::Enum)) {
                    self.error(
                        Code::BadSpecialMethod,
                        f.name.span,
                        "`deinit` belongs inside a `struct`, `obj` or `enum`",
                    );
                }
                if !f.params.is_empty() || f.ret.is_some() {
                    self.error(
                        Code::BadSpecialMethod,
                        f.name.span,
                        "`deinit` takes nothing and gives nothing back: it cannot fail",
                    );
                }
            }
            FnKind::Fn => {}
        }
        // Body.
        let may_lack_body = owner == Some(Owner::Interface) || i.mods.is_abstract || i.mods.is_ext;
        match (&f.body, i.mods.is_ext) {
            (FnBody::None, false) if !may_lack_body => {
                self.error(
                    Code::MissingBody,
                    f.name.span,
                    "this function needs a body: `{ ... }` or `= expr`",
                );
            }
            (FnBody::Block(_) | FnBody::Expr(_), true) => {
                self.error(
                    Code::MissingBody,
                    f.name.span,
                    "an `ext` function is defined outside the language and has no body",
                );
            }
            _ => {}
        }
    }

    fn check_import(&mut self, imp: &Import) {
        if let ImportKind::Names { names, glob } = &imp.kind {
            if names.is_empty() && !*glob {
                self.error(
                    Code::BadImport,
                    imp.path.span,
                    "this import brings in no names; write `...` for everything",
                );
            }
            // Each name is brought in once, under its final name.
            let mut seen: Vec<&str> = Vec::new();
            for n in names {
                let local = self.name(n.alias.as_ref().unwrap_or(&n.name));
                if seen.contains(&local) {
                    let msg = format!("`{local}` is imported twice");
                    self.error(Code::DuplicateDefinition, n.name.span, msg);
                } else {
                    seen.push(local);
                }
            }
        }
    }

    /// Reports an attribute nobody reads, or a `derive` of something that cannot be derived.
    fn check_attrs(&mut self, attrs: &[Attr]) {
        for a in attrs {
            let name = self.name(&a.name);
            if !KNOWN_ATTRS.contains(&name) {
                let mut msg = format!("unknown attribute `@{name}`");
                if let Some(s) = closest(name, KNOWN_ATTRS.iter().copied()) {
                    msg.push_str(&format!("; did you mean `@{s}`?"));
                } else {
                    msg.push_str(&format!(
                        "; the attributes are {}",
                        KNOWN_ATTRS.map(|k| format!("`@{k}`")).join(", ")
                    ));
                }
                self.error(Code::UnknownAttribute, a.name.span, msg);
                continue;
            }
            if name == "deprecated" {
                self.check_deprecated_args(a);
                continue;
            }
            if let Some(l) = a.labels.iter().flatten().next() {
                let msg = format!("`@{name}` takes no named arguments");
                self.error(Code::BadAttributeUse, l.span, msg);
            }
            if name != "derive" {
                continue;
            }
            for e in &a.args {
                let word = self.src[e.span.start as usize..e.span.end as usize].trim();
                if DERIVABLE.contains(&word) {
                    continue;
                }
                let mut msg = format!("`{word}` cannot be derived");
                if let Some(s) = closest(word, DERIVABLE.iter().copied()) {
                    msg.push_str(&format!("; did you mean `{s}`?"));
                } else {
                    msg.push_str(&format!(
                        "; the derivable words are {}",
                        DERIVABLE.join(", ")
                    ));
                }
                self.error(Code::CannotDerive, e.span, msg);
            }
        }
    }

    /// `@deprecated("message", since: "1.2.3")`: both parts are optional plain strings.
    fn check_deprecated_args(&mut self, a: &Attr) {
        let (mut message, mut since) = (false, false);
        for (label, arg) in a.labels.iter().zip(&a.args) {
            let text = crate::deprecation::plain_string(arg, self.src);
            match label {
                None if !message && !since => {
                    message = true;
                    if !text.is_some_and(|t| !t.contains('\n')) {
                        let msg = "the message of `@deprecated` is one plain string on one line";
                        self.error(Code::BadAttributeUse, arg.span, msg.to_string());
                    }
                }
                Some(l) if self.name(l) == "since" && !since => {
                    since = true;
                    if !text.is_some_and(|t| crate::deprecation::is_version(&t)) {
                        let msg = "`since` is a version such as `\"1.2.0\"`";
                        self.error(Code::BadAttributeUse, arg.span, msg.to_string());
                    }
                }
                _ => {
                    let msg = "`@deprecated` takes a message and then `since:`";
                    self.error(Code::BadAttributeUse, arg.span, msg.to_string());
                }
            }
        }
    }

    /// `@cases(n)` and `@replay("token")` belong on a `test` block with parameters.
    fn check_property_attrs(&mut self, i: &Item) {
        for a in &i.attrs {
            let name = self.name(&a.name);
            if name != "cases" && name != "replay" {
                continue;
            }
            let property = matches!(&i.kind, ItemKind::Test { params, .. } if !params.is_empty());
            let arg = match a.args.as_slice() {
                [e] => Some(&self.src[e.span.start as usize..e.span.end as usize]),
                _ => None,
            };
            let msg = if !property {
                format!("`@{name}` goes on a `test` block with parameters")
            } else if name == "cases"
                && !arg.is_some_and(|n| n.replace('_', "").parse::<u32>().is_ok_and(|n| n > 0))
            {
                "`@cases` takes a number above 0".to_string()
            } else if name == "replay" && arg.and_then(|t| t.strip_prefix('"')).is_none() {
                "`@replay` takes the token a failure printed, as a string".to_string()
            } else {
                continue;
            };
            self.error(Code::BadAttributeUse, a.name.span, msg);
        }
    }

    /// Where `@deprecated` may not be written.
    fn check_deprecated_place(&mut self, i: &Item) {
        let Some(a) = i.attrs.iter().find(|a| self.name(&a.name) == "deprecated") else {
            return;
        };
        let what = match &i.kind {
            ItemKind::Impl(_) => "an `impl`",
            ItemKind::Mod { .. } => "a module",
            ItemKind::Test { .. } => "a test",
            ItemKind::Import(_) if !matches!(i.mods.vis, Vis::Pub | Vis::PubPkg | Vis::Export) => {
                "an import that is not `pub`"
            }
            _ if self.in_body > 0 => "a local declaration",
            _ => return,
        };
        let msg = format!("{what} cannot be deprecated");
        self.error(Code::BadAttributeUse, a.name.span, msg);
    }

    /// `@assume(noalloc, nowait)` takes a C function's promise on trust, so it is written where the program
    /// already says it is unsafe.
    fn check_assume(&mut self, i: &Item) {
        for a in &i.attrs {
            if self.name(&a.name) != "assume" {
                continue;
            }
            if !(i.mods.is_ext && i.mods.is_unsafe && matches!(i.kind, ItemKind::Fn(_))) {
                let msg = "`@assume` belongs on an `unsafe ext fn` declaration".to_string();
                self.error(Code::UnknownAttribute, a.name.span, msg);
                continue;
            }
            let words: Vec<&str> = a
                .args
                .iter()
                .map(|e| self.src[e.span.start as usize..e.span.end as usize].trim())
                .collect();
            if words.is_empty() || words.iter().any(|w| !matches!(*w, "noalloc" | "nowait")) {
                let msg = "`@assume` takes `noalloc`, `nowait` or both".to_string();
                self.error(Code::UnknownAttribute, a.name.span, msg);
            }
        }
    }

    fn check_field_attrs(&mut self, members: &[Member]) {
        for m in members {
            if let Member::Field(f) = m {
                self.check_attrs(&f.attrs);
            }
        }
    }

    fn check_members(&mut self, members: &[Member], what: &str) {
        for m in members {
            if let Member::Field(f) = m {
                self.error(
                    Code::FieldsNotAllowed,
                    f.span,
                    format!("{what} cannot have fields"),
                );
            }
        }
    }
}

impl Visitor for Checker<'_> {
    fn visit_item(&mut self, i: &Item) {
        let outer = self.owner;
        self.check_modifiers(i, outer);
        self.check_attrs(&i.attrs);
        self.check_deprecated_place(i);
        self.check_property_attrs(i);
        self.check_assume(i);
        match &i.kind {
            ItemKind::Struct(d) | ItemKind::Obj(d) | ItemKind::Interface(d) => {
                self.check_field_attrs(&d.members)
            }
            _ => {}
        }
        let child_owner = match &i.kind {
            ItemKind::Struct(_) => Some(Owner::Struct),
            ItemKind::Obj(_) => Some(Owner::Obj),
            ItemKind::Enum(_) => Some(Owner::Enum),
            ItemKind::Interface(_) => Some(Owner::Interface),
            ItemKind::Impl(_) => Some(Owner::Impl),
            _ => None,
        };
        match &i.kind {
            ItemKind::Import(imp) => self.check_import(imp),
            ItemKind::Fn(f) => {
                self.check_fn(i, f, outer);
            }
            ItemKind::Interface(d) => self.check_members(&d.members, "an `interface`"),
            ItemKind::Impl(d) => self.check_members(&d.members, "an `impl`"),
            _ => {}
        }
        let saved_ext = self.in_ext;
        self.in_ext = i.mods.is_ext;
        self.owner = child_owner;
        let saved_loops = self.loops;
        self.loops = 0;
        let body = u32::from(matches!(i.kind, ItemKind::Fn(_) | ItemKind::Test { .. }));
        self.in_body += body;
        visit::walk_item(self, i);
        self.in_body -= body;
        self.loops = saved_loops;
        self.owner = outer;
        self.in_ext = saved_ext;
    }

    fn visit_decl(&mut self, d: &Decl) {
        self.check_decl_pattern(d);
        if d.init.is_none() && !self.in_ext {
            self.error(
                Code::MissingValue,
                d.pattern.span,
                "a variable must be given a value when it is created",
            );
        }
        if d.init.is_some() && self.in_ext {
            self.error(
                Code::BadForeignDecl,
                d.pattern.span,
                "an `ext` variable is defined outside the language and has no value",
            );
        }
        visit::walk_decl(self, d);
    }

    fn visit_expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Break { label: None, .. } if self.loops == 0 => {
                self.error(
                    Code::JumpOutsideLoop,
                    e.span,
                    "`break` must be inside a loop",
                );
            }
            ExprKind::Continue { .. } if self.loops == 0 => {
                self.error(
                    Code::JumpOutsideLoop,
                    e.span,
                    "`continue` must be inside a loop",
                );
            }
            ExprKind::Become(call) if !matches!(call.kind, ExprKind::Call { .. }) => {
                self.error(
                    Code::JumpOutsideLoop,
                    call.span,
                    "`become` takes a function call: `become f(x)`",
                );
            }
            ExprKind::Defer(inner) => {
                let mut f = Escapes { found: Vec::new() };
                f.visit_expr(inner);
                for (span, what) in f.found {
                    self.error(
                        Code::BadDefer,
                        span,
                        format!("`defer` runs when the scope ends, so it cannot use {what}"),
                    );
                }
            }
            ExprKind::Assign { op, lhs, .. } => {
                if !is_place(lhs, *op == crate::token::Punct::Eq) {
                    self.error(Code::NotAssignable, lhs.span, "this cannot be assigned to; use a name, a field, an index or a tuple position");
                }
            }
            ExprKind::IncDec { operand, .. } if !is_place(operand, false) => {
                self.error(
                    Code::NotAssignable,
                    operand.span,
                    "`++` and `--` need a variable, a field or an index",
                );
            }
            ExprKind::Is { pattern, .. } => self.check_scope(&[pattern]),
            ExprKind::Switch(s) => {
                let mut defaults = 0;
                for (i, arm) in s.arms.iter().enumerate() {
                    if arm.is_default {
                        defaults += 1;
                        if defaults > 1 {
                            self.error(
                                Code::BadArms,
                                arm.span,
                                "a `switch` has only one `default`",
                            );
                        } else if i + 1 != s.arms.len() {
                            self.error(Code::BadArms, arm.span, "`default` must be the last arm");
                        }
                    }
                    for p in &arm.patterns {
                        self.check_scope(&[p]);
                    }
                    self.check_alternatives(&arm.patterns);
                }
            }
            ExprKind::Select(arms) => {
                let defaults = arms.iter().filter(|a| a.op.is_none()).count();
                if defaults > 1 {
                    self.error(Code::BadArms, e.span, "a `select` has only one `default`");
                }
            }
            ExprKind::Builder(b) => {
                if b.kind == BuilderKind::Map && (b.result.is_none() || b.value.is_none()) {
                    self.error(
                        Code::BadArms,
                        e.span,
                        "a map builder gives `key : value` after `~>`",
                    );
                }
                for c in &b.clauses {
                    if let Clause::Of { pats, .. } = c {
                        let refs: Vec<&Pattern> = pats.iter().collect();
                        self.check_scope(&refs);
                    }
                }
            }
            ExprKind::For(f) => match &f.head {
                ForHead::Of { pats, .. } => {
                    let refs: Vec<&Pattern> = pats.iter().collect();
                    self.check_scope(&refs);
                }
                ForHead::In { pat, .. } => self.check_scope(&[pat]),
                ForHead::C { .. } => {}
            },
            ExprKind::Closure(c) => {
                let refs: Vec<&Pattern> = c.params.iter().map(|p| &p.pattern).collect();
                self.check_scope(&refs);
            }
            ExprKind::StructLit { fields, .. } => {
                let mut seen: Vec<&str> = Vec::new();
                for f in fields {
                    if let StructInit::Field(f) = f {
                        let n = self.name(&f.name);
                        if seen.contains(&n) {
                            let msg = format!("the field `{n}` is given twice");
                            self.error(Code::DuplicateDefinition, f.name.span, msg);
                        } else {
                            seen.push(n);
                        }
                    }
                }
            }
            ExprKind::Call { args, .. } => {
                let mut seen: Vec<&str> = Vec::new();
                for a in args {
                    if let Some(l) = &a.label {
                        let n = self.name(l);
                        if seen.contains(&n) {
                            let msg = format!("the argument `{n}` is given twice");
                            self.error(Code::DuplicateDefinition, l.span, msg);
                        } else {
                            seen.push(n);
                        }
                    }
                }
            }
            _ => {}
        }
        // Loops and closures change what `break` and `continue` may do.
        let saved = self.loops;
        match &e.kind {
            ExprKind::Loop(_)
            | ExprKind::While { .. }
            | ExprKind::DoWhile { .. }
            | ExprKind::For(_) => {
                self.loops += 1;
            }
            ExprKind::Closure(_) => self.loops = 0,
            _ => {}
        }
        visit::walk_expr(self, e);
        self.loops = saved;
    }
}

/// Finds the ways code inside `defer` could leave the scope early.
struct Escapes {
    found: Vec<(Span, &'static str)>,
}

impl Visitor for Escapes {
    fn visit_expr(&mut self, e: &Expr) {
        match &e.kind {
            // A closure has its own `return` and `?`.
            ExprKind::Closure(_) => return,
            ExprKind::Return(_) => self.found.push((e.span, "`return`")),
            ExprKind::Try(_) => self.found.push((e.span, "`?`")),
            ExprKind::Break { .. } => self.found.push((e.span, "`break`")),
            ExprKind::Continue { .. } => self.found.push((e.span, "`continue`")),
            ExprKind::Become(_) => self.found.push((e.span, "`become`")),
            _ => {}
        }
        visit::walk_expr(self, e);
    }
}
