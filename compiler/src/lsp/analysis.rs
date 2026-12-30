//! What the language server knows about a program: the checked package and the queries on it
//! (diagnostics, hover, definitions, references, symbols, semantic tokens).
//!
//! Positions in the protocol are a line and a column counted in UTF-16 units; the compiler uses
//! byte offsets. [`LineMap`] converts between them.

use super::docs;
use crate::deps::Tree;
use crate::highlight::{classify, Class};
use crate::keyword::Keyword;
use crate::lexer::tokenize;
use crate::package::{Diagnostic, ModuleId, PackageId, Program};
use crate::resolve::{resolve, DefId, DefKind, Resolved};
use crate::span::Span;
use crate::token::{Punct, TokenKind};
use crate::typecheck::{check, Typed};
use crate::types::TyKind;
use std::collections::{BTreeMap, HashMap};

/// One entry of a completion list: the name, its protocol kind, its signature and its description.
pub struct Completion {
    pub label: String,
    pub kind: u32,
    pub detail: String,
    pub doc: String,
    pub deprecated: bool,
}

/// One source file of the package being analysed.
pub struct SourceFile {
    pub uri: String,
    /// The module path inside the package (`geometry.shapes`).
    pub module: String,
    pub text: String,
}

pub struct Analysis {
    pub program: Program,
    pub resolved: Resolved,
    pub typed: Typed,
    pub diags: Vec<Diagnostic>,
    /// The module of each source file, with its uri.
    pub modules: Vec<(String, ModuleId)>,
    /// The modules of the packages Islet installed or the project imports: they can be opened,
    /// but their diagnostics and edits are not this package's.
    pub external: Vec<(String, ModuleId)>,
    /// The deprecated definitions.
    pub marked: std::collections::HashMap<DefId, crate::deprecation::Deprecation>,
}

/// What the package imports, with the sources of each package (in the order of `tree.packages`).
#[derive(Default)]
pub struct Dependencies {
    pub(crate) tree: Option<Tree>,
    pub(crate) files: Vec<Vec<SourceFile>>,
}

fn place_on_disk(program: &mut Program, package: PackageId, files: &[SourceFile]) {
    let mut top: Option<std::path::PathBuf> = None;
    for f in files {
        let Some(path) = uri_to_path(&f.uri) else {
            continue;
        };
        if let Some(dir) = path.parent() {
            if top
                .as_ref()
                .is_none_or(|t| dir.as_os_str().len() < t.as_os_str().len())
            {
                top = Some(dir.to_path_buf());
            }
        }
        if let Some(m) = program
            .modules
            .iter_mut()
            .find(|m| m.package == package && !m.synthetic && m.path == f.module)
        {
            m.disk = Some(path);
        }
    }
    if let Some(top) = top {
        program.packages[package.0 as usize].folder = Some(crate::embedfile::package_folder(&top));
    }
}

/// Checks a package made of `files` (and the core library).
pub fn analyze(name: &str, files: &[SourceFile], deps: &Dependencies) -> Analysis {
    // The core library is checked once; each change after it checks only the rest.
    let mut program = crate::warm::prepare();
    let refs: Vec<(&str, &str)> = files
        .iter()
        .map(|f| (f.module.as_str(), f.text.as_str()))
        .collect();
    let pid = program.add_package(name, &refs);
    let ids = match &deps.tree {
        Some(tree) => program
            .add_tree(pid, tree, &mut BTreeMap::new(), |i, _| {
                Ok(deps.files[i]
                    .iter()
                    .map(|f| (f.module.clone(), f.text.clone()))
                    .collect())
            })
            // The sources are already read, so nothing here can fail.
            .unwrap_or_default(),
        None => Vec::new(),
    };
    // Where each source is on disk, so that `embed` calls read the files next to it.
    place_on_disk(&mut program, pid, files);
    for (id, files) in ids.iter().zip(&deps.files) {
        place_on_disk(&mut program, *id, files);
    }
    let on_disk = files.first().and_then(|f| uri_to_path(&f.uri));
    if let Some(path) = on_disk {
        program.read_settings(pid, &path);
    }
    let resolved = resolve(&program);
    let typed = check(&program, &resolved);
    let mut diags = typed.diagnostics.clone();
    diags.extend(crate::values::check(&program, &resolved, &typed));
    diags.sort_by_key(|d| (d.module(), d.span().start, d.span().end));
    diags.dedup();
    let module_of = |package: PackageId, f: &SourceFile| {
        program
            .modules
            .iter()
            .find(|m| m.package == package && !m.synthetic && m.path == f.module)
            .map(|m| (f.uri.clone(), m.id))
    };
    let modules = files.iter().filter_map(|f| module_of(pid, f)).collect();
    let external = ids
        .iter()
        .zip(&deps.files)
        .flat_map(|(id, files)| files.iter().filter_map(|f| module_of(*id, f)))
        .collect();
    let marked = crate::deprecation::marked(&program, &resolved);
    Analysis {
        marked,
        program,
        resolved,
        typed,
        diags,
        modules,
        external,
    }
}

// ---- Positions ---------------------------------------------------------------------------------

pub struct LineMap<'a> {
    text: &'a str,
    starts: Vec<usize>,
}

impl<'a> LineMap<'a> {
    pub fn new(text: &'a str) -> LineMap<'a> {
        let mut starts = vec![0];
        for (i, b) in text.bytes().enumerate() {
            if b == b'\n' {
                starts.push(i + 1);
            }
        }
        LineMap { text, starts }
    }

    /// Line and UTF-16 column of a byte offset.
    pub fn position(&self, off: usize) -> (u32, u32) {
        let off = off.min(self.text.len());
        let line = self.starts.partition_point(|s| *s <= off) - 1;
        let mut start = self.starts[line];
        // Never inside a character.
        let mut end = off;
        while end > start && !self.text.is_char_boundary(end) {
            end -= 1;
        }
        if start > end {
            start = end;
        }
        let col: usize = self.text[start..end].chars().map(char::len_utf16).sum();
        (line as u32, col as u32)
    }

    /// The byte offset of a line and UTF-16 column (clamped to the line).
    pub fn offset(&self, line: u32, col: u32) -> usize {
        let Some(&start) = self.starts.get(line as usize) else {
            return self.text.len();
        };
        let end = self
            .starts
            .get(line as usize + 1)
            .copied()
            .unwrap_or(self.text.len());
        let mut units = 0u32;
        for (i, c) in self.text[start..end].char_indices() {
            if units >= col || c == '\n' {
                return start + i;
            }
            units += c.len_utf16() as u32;
        }
        end
    }
}

// ---- Uris ------------------------------------------------------------------------------------------

pub fn uri_to_path(uri: &str) -> Option<std::path::PathBuf> {
    uri_to_path_str(uri, cfg!(windows)).map(std::path::PathBuf::from)
}

pub fn path_to_uri(path: &std::path::Path) -> String {
    path_str_to_uri(&path.to_string_lossy(), cfg!(windows))
}

/// `file:///C:/Users/me/x.pel` (or `file:///c%3A/...`) to `C:\Users\me\x.pel` when `windows`;
/// otherwise the plain decoded path.
fn uri_to_path_str(uri: &str, windows: bool) -> Option<String> {
    let rest = uri.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h = std::str::from_utf8(&bytes[i + 1..i + 3])
                .ok()
                .and_then(|h| u8::from_str_radix(h, 16).ok());
            if let Some(h) = h {
                out.push(h);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let mut p = String::from_utf8(out).ok()?;
    if windows {
        // `/C:/dir` has a drive letter after the first slash.
        let b = p.as_bytes();
        if b.len() >= 3 && b[0] == b'/' && b[1].is_ascii_alphabetic() && b[2] == b':' {
            p.remove(0);
        }
        p = p.replace('/', "\\");
        if p.as_bytes().get(1) == Some(&b':') {
            // A drive letter is spelled in capitals, whatever the editor sent.
            let up = p[..1].to_ascii_uppercase();
            p.replace_range(..1, &up);
        }
    }
    Some(p)
}

fn path_str_to_uri(path: &str, windows: bool) -> String {
    let mut p = if windows {
        path.replace('\\', "/")
    } else {
        path.to_string()
    };
    if windows && p.as_bytes().get(1) == Some(&b':') {
        p.insert(0, '/');
    }
    let mut out = String::from("file://");
    for b in p.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            b':' if windows => out.push(':'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---- Queries ---------------------------------------------------------------------------------------

/// A symbol of the outline.
pub struct Symbol {
    pub name: String,
    /// The LSP `SymbolKind` number.
    pub kind: u32,
    pub span: Span,
    pub children: Vec<Symbol>,
}

/// The token types the server reports, in legend order.
pub const TOKEN_TYPES: &[&str] = &[
    "keyword",
    "type",
    "function",
    "method",
    "variable",
    "parameter",
    "property",
    "enumMember",
    "number",
    "string",
    "comment",
    "operator",
    "namespace",
    "decorator",
    "typeParameter",
    "struct",
    "enum",
    "interface",
];
/// The modifiers, in legend order. The first four are the protocol's own; the rest say which of the
/// highlighter's classes a token is, so that an editor can colour a `keyword`, `string` or
/// `operator` as `pelago highlight` does.
pub const TOKEN_MODIFIERS: &[&str] = &[
    "declaration",
    "documentation",
    "defaultLibrary",
    "readonly",
    "control",
    "binding",
    "mode",
    "constant",
    "self",
    "soft",
    "escape",
    "interpolation",
    "mark",
    "arrow",
    "optional",
];

/// The bit of the modifier that names a class, or 0.
fn class_modifier(class: Class) -> u32 {
    let name = match class {
        Class::DocComment => "documentation",
        Class::Control | Class::OtherKeyword => "control",
        Class::Binding => "binding",
        Class::Mode => "mode",
        Class::Constant => "constant",
        Class::SelfName => "self",
        Class::SoftKeyword => "soft",
        Class::Escape => "escape",
        Class::Interpolation => "interpolation",
        Class::Mark => "mark",
        Class::Arrow => "arrow",
        Class::Optional => "optional",
        _ => return 0,
    };
    TOKEN_MODIFIERS
        .iter()
        .position(|m| *m == name)
        .map_or(0, |i| 1 << i)
}

fn tt(name: &str) -> u32 {
    TOKEN_TYPES.iter().position(|t| *t == name).unwrap_or(0) as u32
}

/// A signature label, the byte ranges of its parameters in the label, and the active parameter.
pub type Signature = (String, Vec<(usize, usize)>, usize);

impl Analysis {
    fn text(&self, m: ModuleId) -> &str {
        &self.program.module(m).src
    }

    /// The identifier token that contains the byte offset (or ends right at it).
    pub fn ident_at(&self, m: ModuleId, off: usize) -> Option<Span> {
        let lex = tokenize(self.text(m));
        lex.tokens
            .iter()
            .find(|t| {
                t.kind == TokenKind::Ident
                    && (t.span.start as usize) <= off
                    && off <= t.span.end as usize
            })
            .map(|t| t.span)
    }

    fn def_of_name(&self, m: ModuleId, start: u32) -> Option<DefId> {
        self.resolved
            .uses
            .get(&(m, start))
            .or_else(|| self.resolved.decls.get(&(m, start)))
            .or_else(|| self.typed.member_uses.get(&(m, start)))
            .copied()
    }

    /// Is the name at `off` a local variable, which no other package can see?
    pub fn is_local(&self, m: ModuleId, off: usize) -> bool {
        self.ident_at(m, off)
            .and_then(|id| self.def_of_name(m, id.start))
            .is_some_and(|d| self.resolved.def(d).kind == DefKind::Local)
    }

    pub fn definition(&self, m: ModuleId, off: usize) -> Option<(ModuleId, Span)> {
        let id = self.ident_at(m, off)?;
        let def = self.resolved.def(self.def_of_name(m, id.start)?);
        if def.file.is_none() && def.kind == DefKind::Module {
            // A module that is a file: its scope has the module's index. Jump to the top of it.
            let idx = def.scope?;
            let module = self.program.modules.get(idx)?;
            return (!module.synthetic).then_some((module.id, Span::new(0, 0)));
        }
        Some((def.file?, def.span))
    }

    pub fn references(&self, m: ModuleId, off: usize, with_decl: bool) -> Vec<(ModuleId, Span)> {
        let Some(id) = self.ident_at(m, off) else {
            return Vec::new();
        };
        let Some(def) = self.def_of_name(m, id.start) else {
            return Vec::new();
        };
        let len = id.end - id.start;
        let mut out: Vec<(ModuleId, Span)> = self
            .resolved
            .uses
            .iter()
            .chain(self.typed.member_uses.iter())
            .filter(|(_, d)| **d == def)
            .map(|((f, s), _)| (*f, Span::new(*s, *s + len)))
            .collect();
        if with_decl {
            let d = self.resolved.def(def);
            if let Some(f) = d.file {
                out.push((f, d.span));
            }
        }
        out.sort_by_key(|(f, s)| (*f, s.start));
        out.dedup();
        out
    }

    /// The name under the cursor if it can be renamed: it must be declared in a file of the package
    /// or of another member it imports (not the library, an installed package or a built-in).
    pub fn prepare_rename(&self, m: ModuleId, off: usize) -> Option<(String, Span)> {
        let id = self.ident_at(m, off)?;
        let def = self.resolved.def(self.def_of_name(m, id.start)?);
        let file = def.file?;
        let ours = self.modules.iter().any(|(_, x)| *x == file)
            || self.external.iter().any(|(_, x)| *x == file)
                && !self
                    .program
                    .package(self.program.module(file).package)
                    .dependency;
        if !ours || def.kind == DefKind::Module {
            return None;
        }
        Some((def.name.clone(), id))
    }

    /// Every place that has to change to rename the name at `off`; an error message when the new
    /// name is not a plain identifier or the name cannot be renamed.
    pub fn rename(
        &self,
        m: ModuleId,
        off: usize,
        new: &str,
    ) -> Result<Vec<(ModuleId, Span)>, String> {
        let mut chars = new.chars();
        let ident = chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
            && chars.all(|c| c.is_alphanumeric() || c == '_')
            && new != "_";
        if !ident || crate::keyword::Keyword::from_ident(new).is_some() {
            return Err(format!("`{new}` is not a valid name"));
        }
        if self.prepare_rename(m, off).is_none() {
            return Err("this name cannot be renamed".to_string());
        }
        Ok(self.references(m, off, true))
    }

    /// Signature help for the call around `off`: the label, the byte ranges of the parameters
    /// inside the label, and the index of the parameter being written.
    pub fn signature_help(&self, m: ModuleId, off: usize) -> Option<Signature> {
        let lex = tokenize(self.text(m));
        let toks: Vec<_> = lex
            .tokens
            .iter()
            .filter(|t| (t.span.end as usize) <= off)
            .collect();
        // Walk back to the `(` that is still open, counting the commas at its own depth.
        let mut depth = 0i32;
        let mut commas = 0usize;
        let mut open = None;
        for (i, t) in toks.iter().enumerate().rev() {
            match t.kind {
                TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => depth += 1,
                TokenKind::Punct(Punct::LBracket | Punct::LBrace) => {
                    if depth == 0 {
                        return None;
                    }
                    depth -= 1;
                }
                TokenKind::Punct(Punct::LParen) => {
                    if depth == 0 {
                        open = Some(i);
                        break;
                    }
                    depth -= 1;
                }
                TokenKind::Punct(Punct::Comma) if depth == 0 => commas += 1,
                _ => {}
            }
        }
        // `xs.push!(4)` and `c.close!!()`: the `!` or `!!` belongs to the call.
        let mut before = open?.checked_sub(1)?;
        if matches!(
            toks.get(before)?.kind,
            TokenKind::Punct(Punct::Bang | Punct::BangBang)
        ) {
            before = before.checked_sub(1)?;
        }
        let callee = toks.get(before)?;
        if callee.kind != TokenKind::Ident {
            return None;
        }
        let def = self.def_of_name(m, callee.span.start)?;
        if !matches!(
            self.resolved.def(def).kind,
            DefKind::Fn | DefKind::BuiltinFn
        ) {
            return None;
        }
        let label = self.describe(def);
        let open_paren = label.find('(')?;
        // The parameters are the comma separated pieces of the top level inside the parentheses.
        let mut ranges = Vec::new();
        let (mut d, mut start) = (0i32, open_paren + 1);
        for (i, c) in label.char_indices().skip_while(|(i, _)| *i <= open_paren) {
            match c {
                '(' | '[' | '{' | '<' => d += 1,
                ')' if d == 0 => {
                    if i > start {
                        ranges.push((start, i));
                    }
                    break;
                }
                ')' | ']' | '}' | '>' => d -= 1,
                ',' if d == 0 => {
                    ranges.push((start, i));
                    start = i + 1;
                    while label[start..].starts_with(' ') {
                        start += 1;
                    }
                }
                _ => {}
            }
        }
        let info_has_self = self.typed.fn_infos.get(&def).is_some_and(|i| i.has_self);
        // A method called with a dot does not pass `self`: skip that piece of the label.
        let called_on_value = Some(before)
            .and_then(|o| o.checked_sub(1))
            .and_then(|k| toks.get(k))
            .is_some_and(|t| t.kind == TokenKind::Punct(Punct::Dot));
        let skip = usize::from(info_has_self && called_on_value);
        let ranges: Vec<_> = ranges.into_iter().skip(skip).collect();
        let active = commas.min(ranges.len().saturating_sub(1));
        Some((label, ranges, active))
    }

    /// The markdown shown on hover and the range it applies to.
    pub fn hover(&self, m: ModuleId, off: usize) -> Option<(String, Span)> {
        let code = |sig: &str| format!("```pelago\n{sig}\n```");
        if let Some(found) = self.hover_keyword(m, off) {
            return Some(found);
        }
        if let Some(id) = self.ident_at(m, off) {
            let word = &self.text(m)[id.start as usize..id.end as usize];
            if let Some(def) = self.def_of_name(m, id.start) {
                return Some((self.explain(def), id));
            }
            // A built-in name the resolver does not record, such as a type in an annotation.
            if let Some((sig, d)) = docs::builtin_fn(word) {
                return Some((format!("{}\n\n{}", code(sig), d.markdown()), id));
            }
            if let Some(d) = docs::builtin_type(word) {
                return Some((self.explain_builtin_type(word, &d), id));
            }
        }
        // No name here: the type of the smallest expression around the offset.
        let mut best: Option<(u32, u32, crate::types::Ty)> = None;
        for ((f, s, e), t) in &self.typed.tys {
            if *f == m
                && (*s as usize) <= off
                && off <= *e as usize
                && !self.typed.types.has_vars(*t)
            {
                let better = best.is_none_or(|(bs, be, _)| e - s < be - bs);
                if better {
                    best = Some((*s, *e, *t));
                }
            }
        }
        let (s, e, t) = best?;
        Some((code(&self.typed.show(t)), Span::new(s, e)))
    }

    /// Hover on a keyword.
    fn hover_keyword(&self, m: ModuleId, off: usize) -> Option<(String, Span)> {
        let src = self.text(m);
        let piece = classify(src).into_iter().find(|p| {
            p.start <= off
                && off < p.end
                && matches!(
                    p.class,
                    Class::Control
                        | Class::Declaration
                        | Class::Binding
                        | Class::Mode
                        | Class::Constant
                        | Class::SelfName
                        | Class::OtherKeyword
                        | Class::SoftKeyword
                )
        })?;
        let word = &src[piece.start..piece.end];
        let d = docs::keyword(Keyword::from_ident(word)?)?;
        Some((
            format!("```pelago\n{word}\n```\n\n{}", d.markdown()),
            Span::new(piece.start as u32, piece.end as u32),
        ))
    }

    /// The signature of a definition followed by everything known about it.
    fn explain(&self, def: DefId) -> String {
        let d = self.resolved.def(def);
        if d.kind == DefKind::BuiltinType {
            if let Some(doc) = docs::builtin_type(&d.name) {
                return self.explain_builtin_type(&d.name, &doc);
            }
        }
        if matches!(d.kind, DefKind::BuiltinFn | DefKind::BuiltinCase) {
            if let Some((sig, doc)) = docs::builtin_fn(&d.name) {
                return format!("```pelago\n{sig}\n```\n\n{}", doc.markdown());
            }
        }
        let mut out = format!("```pelago\n{}\n```", self.describe_long(def));
        if let Some(d) = self.marked.get(&def) {
            out.push_str(&format!("\n\n{}", d.sentence()));
        }
        if let Some(owner) = self.owner_of(def) {
            out.push_str(&format!("\n\n*in `{owner}`*"));
        }
        let text = self.doc_of(def);
        if !text.is_empty() {
            out.push_str("\n\n");
            out.push_str(&text);
        }
        out
    }

    /// A built-in type: what it is, and the methods it has.
    fn explain_builtin_type(&self, name: &str, doc: &docs::Doc) -> String {
        let mut out = format!("```pelago\ntype {name}\n```\n\n{}", doc.markdown());
        let canonical = match name {
            "int64" => "int",
            "uint64" => "uint",
            "float64" => "float",
            "byte" => "uint8",
            other => other,
        };
        let mut methods: Vec<&str> = self
            .typed
            .impls
            .iter()
            .filter(|i| {
                let shown = self.typed.show(i.self_ty);
                let head = shown.split('<').next().unwrap_or("");
                match canonical {
                    "list" => shown.starts_with('[') || head == "list",
                    "option" => shown.ends_with('?'),
                    "result" => shown.contains(" ! "),
                    // A `string` also has the methods of the view `str`.
                    "string" => head == "string" || head == "str",
                    _ => head == canonical,
                }
            })
            .flat_map(|i| i.methods.keys().map(|n| n.as_str()))
            .filter(|n| !n.starts_with("rt"))
            .collect();
        methods.sort_unstable();
        methods.dedup();
        if !methods.is_empty() {
            out.push_str(&format!("\n\n**Methods:** `{}`", methods.join("`, `")));
        }
        out
    }

    /// The type a method, field or case belongs to.
    fn owner_of(&self, def: DefId) -> Option<String> {
        if let Some(p) = self.resolved.def(def).parent {
            return Some(self.resolved.def(p).name.clone());
        }
        self.typed
            .impls
            .iter()
            .find(|i| i.methods.iter().any(|(_, f)| *f == def))
            .map(|i| self.typed.show(i.self_ty))
    }

    /// The doc comment of a definition.
    fn doc_of(&self, def: DefId) -> String {
        let d = self.resolved.def(def);
        if d.kind == DefKind::Module {
            return d
                .scope
                .and_then(|i| self.program.modules.get(i))
                .map(|m| docs::module_comment(&m.src))
                .unwrap_or_default();
        }
        if matches!(d.kind, DefKind::Local | DefKind::Param) {
            return String::new();
        }
        match d.file {
            Some(f) => docs::comment_above(&self.program.module(f).src, d.span.start as usize),
            None => String::new(),
        }
    }

    /// Like `describe`, with one field or case to a line for a type.
    fn describe_long(&self, def: DefId) -> String {
        let short = self.describe(def);
        let d = self.resolved.def(def);
        if !matches!(d.kind, DefKind::Struct | DefKind::Obj | DefKind::Enum) {
            return short;
        }
        let Some(a) = self.typed.adts.get(&def) else {
            return short;
        };
        let mut lines: Vec<String> = a
            .fields
            .iter()
            .map(|(f, t)| {
                format!(
                    "    {}: {}",
                    self.resolved.def(*f).name,
                    self.typed.show(*t)
                )
            })
            .collect();
        for (v, ps) in &a.variants {
            let name = &self.resolved.def(*v).name;
            let ts: Vec<String> = ps.iter().map(|(_, t)| self.typed.show(*t)).collect();
            lines.push(if ts.is_empty() {
                format!("    {name}")
            } else {
                format!("    {name}({})", ts.join(", "))
            });
        }
        if lines.is_empty() {
            return short;
        }
        let head = short.split(" {").next().unwrap_or(&short);
        format!("{head} {{\n{}\n}}", lines.join("\n"))
    }

    fn describe(&self, def: DefId) -> String {
        let d = self.resolved.def(def);
        let ty = |t| self.typed.show(t);
        match d.kind {
            DefKind::Fn | DefKind::BuiltinFn => {
                let Some(info) = self.typed.fn_infos.get(&def) else {
                    return format!("fn {}", d.name);
                };
                let mut ps: Vec<String> = Vec::new();
                if info.has_self {
                    ps.push(match info.self_mode {
                        Some(m) => format!("{} self", m.as_str()),
                        None => "self".to_string(),
                    });
                }
                for p in &info.params {
                    let mode = p.mode.map_or(String::new(), |m| format!("{} ", m.as_str()));
                    let dots = if p.variadic { "..." } else { "" };
                    ps.push(format!("{mode}{dots}{}: {}", p.name, ty(p.ty)));
                }
                let ret = self.typed.fn_rets.get(&def).copied().unwrap_or(info.ret);
                let ret = if matches!(self.typed.types.kind(ret), TyKind::Void) {
                    String::new()
                } else {
                    format!(" -> {}", ty(ret))
                };
                format!("fn {}({}){ret}", d.name, ps.join(", "))
            }
            DefKind::Struct | DefKind::Obj => {
                let kw = if d.kind == DefKind::Struct {
                    "struct"
                } else {
                    "obj"
                };
                match self.typed.adts.get(&def) {
                    Some(a) if !a.fields.is_empty() => {
                        let fs: Vec<String> = a
                            .fields
                            .iter()
                            .map(|(f, t)| format!("{}: {}", self.resolved.def(*f).name, ty(*t)))
                            .collect();
                        format!("{kw} {} {{ {} }}", d.name, fs.join(", "))
                    }
                    _ => format!("{kw} {}", d.name),
                }
            }
            DefKind::Enum => match self.typed.adts.get(&def) {
                Some(a) if !a.variants.is_empty() => {
                    let vs: Vec<String> = a
                        .variants
                        .iter()
                        .map(|(v, ps)| {
                            let name = &self.resolved.def(*v).name;
                            if ps.is_empty() {
                                name.clone()
                            } else {
                                let ts: Vec<String> = ps.iter().map(|(_, t)| ty(*t)).collect();
                                format!("{name}({})", ts.join(", "))
                            }
                        })
                        .collect();
                    format!("enum {} {{ {} }}", d.name, vs.join(", "))
                }
                _ => format!("enum {}", d.name),
            },
            DefKind::Interface => format!("interface {}", d.name),
            DefKind::TypeAlias => format!("type {}", d.name),
            DefKind::Module => format!("mod {}", d.name),
            DefKind::Variant | DefKind::BuiltinCase => format!("case {}", d.name),
            DefKind::GenericParam => format!("type parameter {}", d.name),
            DefKind::BuiltinType => format!("type {}", d.name),
            DefKind::Const | DefKind::Var | DefKind::Local | DefKind::Param | DefKind::Field => {
                let tag = match d.kind {
                    DefKind::Const => "const ".to_string(),
                    DefKind::Var => "var ".to_string(),
                    DefKind::Param => "(param) ".to_string(),
                    DefKind::Field => "(field) ".to_string(),
                    _ => "(local) ".to_string(),
                };
                // A field's type is recorded with its struct or obj.
                let field_ty = d
                    .parent
                    .and_then(|p| self.typed.adts.get(&p))
                    .and_then(|a| a.fields.iter().find(|(f, _)| *f == def))
                    .map(|(_, t)| t);
                // A bit field says how many bits it has.
                let width = d
                    .parent
                    .and_then(|p| {
                        let fields = &self.typed.adts.get(&p)?.fields;
                        let at = fields.iter().position(|(f, _)| *f == def)?;
                        let members = self.typed.c_bits.get(&p)?;
                        members.iter().find(|m| m.field == Some(at))?.width
                    })
                    .map_or(String::new(), |w| format!(" : {w}"));
                match self.typed.local_tys.get(&def).or(field_ty) {
                    Some(t) => format!("{tag}{}: {}{width}", d.name, ty(*t)),
                    None => format!("{tag}{}", d.name),
                }
            }
        }
    }

    /// Names that could be written at `off`. Not exact: after a dot, the members of the expression's
    /// type when it is a struct, enum or obj (otherwise every member); elsewhere the keywords, the
    /// declarations of the package and the library, and the locals of the enclosing item.
    pub fn completions(&self, m: ModuleId, off: usize) -> Vec<Completion> {
        let src = self.text(m);
        let off = off.min(src.len());
        // The prefix being typed, and what comes before it.
        let mut start = off;
        while start > 0 {
            let c = src[..start].chars().next_back().unwrap_or(' ');
            if c.is_alphanumeric() || c == '_' {
                start -= c.len_utf8();
            } else {
                break;
            }
        }
        let after_dot = src[..start].ends_with('.') && !src[..start].ends_with("..");
        let kind_num = |k: DefKind| match k {
            DefKind::Fn | DefKind::BuiltinFn => 3,
            DefKind::Struct | DefKind::Obj => 22,
            DefKind::Enum => 13,
            DefKind::Interface => 8,
            DefKind::TypeAlias | DefKind::BuiltinType | DefKind::GenericParam => 7,
            DefKind::Module => 9,
            DefKind::Field => 5,
            DefKind::Variant | DefKind::BuiltinCase => 20,
            DefKind::Const => 21,
            _ => 6,
        };
        let mut out: Vec<Completion> = Vec::new();
        let of_def = |label: &str, f: DefId| Completion {
            label: label.to_string(),
            kind: kind_num(self.resolved.def(f).kind),
            detail: self.describe(f),
            doc: self.doc_of(f),
            deprecated: self.marked.contains_key(&f),
        };
        if after_dot {
            let dot = start - 1;
            // `int.` offers the constants of the type (`MIN`, `MAX`, `BITS`).
            let before = &src[..dot];
            let word_start = before
                .rfind(|c: char| !(c.is_alphanumeric() || c == '_'))
                .map_or(0, |i| i + 1);
            let word = &before[word_start..];
            for n in crate::typeconst::names(word) {
                out.push(Completion {
                    label: n.to_string(),
                    kind: 21,
                    detail: format!("const {word}.{n}"),
                    doc: String::new(),
                    deprecated: false,
                });
            }
            // `math.`: the public items of a module.
            let module_scope = self
                .def_of_name(m, word_start as u32)
                .map(|d| self.resolved.def(d))
                .filter(|d| d.kind == DefKind::Module)
                .and_then(|d| d.scope);
            if let Some(scope) = module_scope.and_then(|i| self.program.modules.get(i)) {
                for (i, d) in self.resolved.defs.iter().enumerate() {
                    if d.file == Some(scope.id)
                        && d.parent.is_none()
                        && d.vis == crate::ast::Vis::Pub
                        && !matches!(d.kind, DefKind::Local | DefKind::Param)
                    {
                        out.push(of_def(&d.name, DefId(i as u32)));
                    }
                }
                out.sort_by(|a, b| a.label.cmp(&b.label));
                out.dedup_by(|a, b| a.label == b.label);
                return out;
            }
            // The type of the expression just before the dot.
            let owner_ty = self
                .typed
                .tys
                .iter()
                .filter(|((f, _, e), _)| *f == m && *e as usize == dot)
                .min_by_key(|((_, s, e), _)| e - s)
                .map(|(_, t)| self.typed.types.shallow(*t));
            let owner = owner_ty.and_then(|t| match self.typed.types.kind(t) {
                TyKind::Adt(d, _) => Some(*d),
                _ => None,
            });
            match (owner, owner_ty) {
                (None, Some(t)) if !matches!(self.typed.types.kind(t), TyKind::Error) => {
                    // A built-in type (list, string, number, ...): the methods of the `impl`
                    // blocks written for that kind of type, and of blanket impls.
                    for i in &self.typed.impls {
                        if self.same_head(i.self_ty, t) {
                            for (name, f) in &i.methods {
                                out.push(of_def(name, *f));
                            }
                        }
                    }
                }
                _ => {
                    for (i, d) in self.resolved.defs.iter().enumerate() {
                        let member = d.parent.is_some()
                            && matches!(d.kind, DefKind::Field | DefKind::Fn | DefKind::Variant);
                        let wanted = match owner {
                            Some(o) => {
                                d.parent == Some(o) || self.impl_method_of(o, DefId(i as u32))
                            }
                            None => true,
                        };
                        if member && wanted {
                            out.push(of_def(&d.name, DefId(i as u32)));
                        }
                    }
                }
            }
        } else {
            for k in crate::keyword::Keyword::ALL {
                if k.is_hard() {
                    out.push(Completion {
                        label: k.as_str().to_string(),
                        kind: 14,
                        detail: "keyword".to_string(),
                        doc: docs::keyword(*k).map(|d| d.markdown()).unwrap_or_default(),
                        deprecated: false,
                    });
                }
            }
            let module = self.program.module(m);
            let here = module
                .file
                .stmts
                .iter()
                .find(|s| (s.span.start as usize) <= off && off <= s.span.end as usize)
                .map(|s| s.span);
            for (i, d) in self.resolved.defs.iter().enumerate() {
                let in_package = d.file.is_some_and(|f| {
                    self.program.module(f).package == module.package
                        || d.vis == crate::ast::Vis::Pub
                });
                let top = d.parent.is_none();
                let local = matches!(d.kind, DefKind::Local | DefKind::Param)
                    && d.file == Some(m)
                    && here
                        .is_some_and(|h| h.start <= d.span.start && (d.span.start as usize) < off);
                let global = top
                    && !matches!(d.kind, DefKind::Local | DefKind::Param | DefKind::Variant)
                    && (d.file.is_none() || in_package);
                if global || local {
                    let def = DefId(i as u32);
                    let mut item = of_def(&d.name, def);
                    match d.kind {
                        DefKind::BuiltinType => {
                            if let Some(doc) = docs::builtin_type(&d.name) {
                                item.doc = doc.markdown();
                            }
                        }
                        DefKind::BuiltinFn | DefKind::BuiltinCase => {
                            if let Some((sig, doc)) = docs::builtin_fn(&d.name) {
                                item.detail = sig.to_string();
                                item.doc = doc.markdown();
                            }
                        }
                        _ => {}
                    }
                    out.push(item);
                }
            }
        }
        // A keyword and a definition may share a name: the first of them stays.
        out.sort_by(|a, b| a.label.cmp(&b.label));
        out.dedup_by(|a, b| a.label == b.label);
        out
    }

    /// Does an `impl` for `impl_ty` apply to values of the type `value`? Compares the kind of type
    /// (list, string, int of one width, ...), not the type arguments; a generic `impl<T> for T`
    /// applies to everything and `str` methods apply to `string`.
    fn same_head(&self, impl_ty: crate::types::Ty, value: crate::types::Ty) -> bool {
        use std::mem::discriminant;
        let types = &self.typed.types;
        let (a, b) = (
            types.kind(types.shallow(impl_ty)),
            types.kind(types.shallow(value)),
        );
        match (a, b) {
            (TyKind::Param(_), _) => true,
            (TyKind::Int(x), TyKind::Int(y)) => x == y,
            (TyKind::Float(x), TyKind::Float(y)) => x == y,
            (TyKind::Str, TyKind::String) => true,
            _ => discriminant(a) == discriminant(b),
        }
    }

    /// Is `f` a method written in an `impl` for the type `owner`?
    fn impl_method_of(&self, owner: DefId, f: DefId) -> bool {
        self.typed.impls.iter().any(|i| {
            i.methods.values().any(|m| *m == f)
                && matches!(self.typed.types.kind(self.typed.types.shallow(i.self_ty)), TyKind::Adt(d, _) if *d == owner)
        })
    }

    /// The outline of one module: its declarations, with members nested.
    pub fn symbols(&self, m: ModuleId) -> Vec<Symbol> {
        let mut by_parent: HashMap<Option<DefId>, Vec<DefId>> = HashMap::new();
        for (i, d) in self.resolved.defs.iter().enumerate() {
            if d.file != Some(m) || d.span.end == 0 && d.span.start == 0 {
                continue;
            }
            if !matches!(
                d.kind,
                DefKind::Module
                    | DefKind::Fn
                    | DefKind::Const
                    | DefKind::Var
                    | DefKind::Struct
                    | DefKind::Obj
                    | DefKind::Enum
                    | DefKind::Interface
                    | DefKind::Variant
                    | DefKind::TypeAlias
                    | DefKind::Field
            ) {
                continue;
            }
            // Locals of functions are not part of the outline; their parent is not set.
            by_parent.entry(d.parent).or_default().push(DefId(i as u32));
        }
        for v in by_parent.values_mut() {
            v.sort_by_key(|d| self.resolved.def(*d).span.start);
        }
        self.symbols_under(&by_parent, None)
    }

    fn symbols_under(
        &self,
        by_parent: &HashMap<Option<DefId>, Vec<DefId>>,
        parent: Option<DefId>,
    ) -> Vec<Symbol> {
        let Some(ids) = by_parent.get(&parent) else {
            return Vec::new();
        };
        ids.iter()
            .map(|id| {
                let d = self.resolved.def(*id);
                let kind = match d.kind {
                    DefKind::Module => 2,
                    DefKind::Fn if d.parent.is_some() => 6,
                    DefKind::Fn => 12,
                    DefKind::Const => 14,
                    DefKind::Var => 13,
                    DefKind::Struct => 23,
                    DefKind::Obj => 5,
                    DefKind::Enum => 10,
                    DefKind::Interface => 11,
                    DefKind::Variant => 22,
                    DefKind::Field => 8,
                    _ => 26,
                };
                Symbol {
                    name: d.name.clone(),
                    kind,
                    span: d.span,
                    children: self.symbols_under(by_parent, Some(*id)),
                }
            })
            .collect()
    }

    /// The semantic tokens of a module in the protocol's relative encoding.
    pub fn semantic_tokens(&self, m: ModuleId) -> Vec<u32> {
        let src = self.text(m);
        let map = LineMap::new(src);
        let mut out: Vec<u32> = Vec::new();
        let (mut last_line, mut last_col) = (0u32, 0u32);
        for p in classify(src) {
            let named = self.def_of_name(m, p.start as u32);
            let is_decl = self.resolved.decls.contains_key(&(m, p.start as u32));
            let (ty, mut mods) = match self.token_kind(p.class, named) {
                Some(x) => x,
                None => continue,
            };
            if is_decl {
                mods |= 1;
            }
            // A token cannot span lines: cut it at every newline.
            let mut start = p.start;
            for line in src[p.start..p.end].split_inclusive('\n') {
                let text = line.trim_end_matches(['\n', '\r']);
                if !text.is_empty() {
                    let (l, c) = map.position(start);
                    let len: u32 = text.chars().map(|c| c.len_utf16() as u32).sum();
                    let dl = l - last_line;
                    let dc = if dl == 0 { c - last_col } else { c };
                    out.extend([dl, dc, len, ty, mods]);
                    last_line = l;
                    last_col = c;
                }
                start += line.len();
            }
        }
        out
    }

    /// The token type and modifier bits for a piece, or `None` when it is not coloured.
    fn token_kind(&self, class: Class, def: Option<DefId>) -> Option<(u32, u32)> {
        if let Some(def) = def {
            let d = self.resolved.def(def);
            let (name, mods) = match d.kind {
                DefKind::Module => ("namespace", 0),
                // A method is a function written with `self`, in a type or in an `impl`.
                DefKind::Fn
                    if d.parent.is_some()
                        || self.typed.fn_infos.get(&def).is_some_and(|i| i.has_self) =>
                {
                    ("method", 0)
                }
                DefKind::Fn => ("function", 0),
                DefKind::BuiltinFn => ("function", 4),
                DefKind::Const => ("variable", 8),
                DefKind::Var | DefKind::Local => ("variable", 0),
                DefKind::Param => ("parameter", 0),
                DefKind::Field => ("property", 0),
                DefKind::Variant => ("enumMember", 0),
                DefKind::BuiltinCase => ("enumMember", 4),
                DefKind::Struct | DefKind::Obj => ("struct", 0),
                DefKind::Enum => ("enum", 0),
                DefKind::Interface => ("interface", 0),
                DefKind::TypeAlias => ("type", 0),
                DefKind::GenericParam => ("typeParameter", 0),
                DefKind::BuiltinType => ("type", 4),
            };
            if matches!(class, Class::Plain | Class::Type | Class::Function) {
                return Some((tt(name), mods));
            }
        }
        let name = match class {
            Class::Plain | Class::Error => return None,
            Class::Control
            | Class::Declaration
            | Class::Binding
            | Class::Mode
            | Class::Constant
            | Class::SelfName
            | Class::OtherKeyword
            | Class::SoftKeyword => "keyword",
            Class::Type => "type",
            Class::Function => "function",
            Class::Number | Class::Char => "number",
            Class::Str | Class::Escape | Class::Interpolation => "string",
            Class::Comment | Class::DocComment => "comment",
            Class::Attribute => "decorator",
            Class::Operator | Class::Mark | Class::Arrow | Class::Optional => "operator",
        };
        Some((tt(name), class_modifier(class)))
    }
}

// ---- Code actions ------------------------------------------------------------------------------

/// A quick fix: replace `edit` in the source with `new_text`. It is offered when the request
/// touches `trigger`, the range of the problem it answers.
pub struct Fix {
    pub title: String,
    pub trigger: Span,
    pub edit: Span,
    pub new_text: String,
    /// Further replacements that belong to the same fix (an import that the new name needs).
    pub also: Vec<(Span, String)>,
}

impl Analysis {
    /// The repairs the compiler offers for what it reported in `m`, as edits of that file.
    pub fn suggestion_fixes(&self, m: ModuleId) -> Vec<Fix> {
        let mut out = Vec::new();
        for d in self.diags.iter().filter(|d| d.module() == m) {
            let Some(fix) = &d.fix else {
                continue;
            };
            let Some((edit, more)) = fix.edits.split_last() else {
                continue;
            };
            if fix.edits.iter().any(|e| e.module != m) {
                continue;
            }
            out.push(Fix {
                title: fix.title.clone(),
                trigger: d.span(),
                edit: edit.span,
                new_text: edit.text.clone(),
                also: more.iter().map(|e| (e.span, e.text.clone())).collect(),
            });
        }
        out
    }

    /// Imports whose name is never mentioned again in the file. A name counts as mentioned when
    /// an identifier token has its text, or a string holds it (`#name` interpolation).
    /// `pub import` re-exports and `...` globs are left alone.
    pub fn unused_imports(&self, m: ModuleId) -> Vec<Fix> {
        use crate::ast::{ImportKind, ItemKind, StmtKind, Vis};
        let module = self.program.module(m);
        let src = module.src.as_str();
        let tokens = tokenize(src).tokens;
        let mentioned = |name: &str, item: Span| {
            tokens.iter().any(|t| {
                if t.span.start >= item.start && t.span.end <= item.end {
                    return false;
                }
                let s = &src[t.span.start as usize..t.span.end as usize];
                match t.kind {
                    TokenKind::Ident => s == name,
                    TokenKind::Str => s.contains(name),
                    _ => false,
                }
            })
        };
        let mut out = Vec::new();
        for stmt in &module.file.stmts {
            let StmtKind::Item(item) = &stmt.kind else {
                continue;
            };
            let ItemKind::Import(imp) = &item.kind else {
                continue;
            };
            if item.mods.vis != Vis::Default {
                continue;
            }
            let whole = {
                // Take the line break with it so no blank line is left behind.
                let end = item.span.end as usize;
                let end = if src[end..].starts_with("\r\n") {
                    end + 2
                } else if src[end..].starts_with('\n') {
                    end + 1
                } else {
                    end
                };
                Span::new(item.span.start, end as u32)
            };
            let name_of = |id: &crate::ast::Ident| id.text(src).to_string();
            match &imp.kind {
                ImportKind::Module | ImportKind::Alias(_) => {
                    let (local, at) = match &imp.kind {
                        ImportKind::Alias(a) => (name_of(a), a.span),
                        _ => match imp.path.segments.last() {
                            Some(l) => (name_of(l), l.span),
                            None => continue,
                        },
                    };
                    if !mentioned(&local, item.span) {
                        out.push(Fix {
                            title: "Remove unused import".to_string(),
                            trigger: at,
                            edit: whole,
                            new_text: String::new(),
                            also: Vec::new(),
                        });
                    }
                }
                ImportKind::Names { names, glob } => {
                    let unused: Vec<usize> = (0..names.len())
                        .filter(|&i| {
                            let n = &names[i];
                            let local = n.alias.as_ref().unwrap_or(&n.name);
                            !mentioned(&name_of(local), item.span)
                        })
                        .collect();
                    if unused.is_empty() {
                        continue;
                    }
                    if unused.len() == names.len() && !*glob {
                        out.push(Fix {
                            title: "Remove unused import".to_string(),
                            trigger: names[0].name.span,
                            edit: whole,
                            new_text: String::new(),
                            also: Vec::new(),
                        });
                        continue;
                    }
                    for i in unused {
                        let n = &names[i];
                        let end = n.alias.as_ref().map_or(n.name.span.end, |a| a.span.end) as usize;
                        let start = n.name.span.start as usize;
                        // Take the comma after the name, or the one before when it is the last.
                        let after = src[end..].trim_start();
                        let edit = if let Some(more) = after.strip_prefix(',') {
                            let skipped = src.len() - more.trim_start().len();
                            Span::new(start as u32, skipped as u32)
                        } else {
                            let before = src[..start].trim_end();
                            if before.ends_with(',') {
                                Span::new((before.len() - 1) as u32, end as u32)
                            } else {
                                Span::new(start as u32, end as u32)
                            }
                        };
                        out.push(Fix {
                            title: format!("Remove unused import `{}`", name_of(&n.name)),
                            trigger: Span::new(start as u32, end as u32),
                            edit,
                            new_text: String::new(),
                            also: Vec::new(),
                        });
                    }
                }
            }
        }
        out
    }
}

// ---- Navigation and structure ----------------------------------------------------------------------

/// A symbol found by name anywhere in the package.
pub struct FoundSymbol {
    pub module: ModuleId,
    pub name: String,
    pub kind: u32,
    pub span: Span,
    /// The enclosing declaration, when there is one.
    pub container: Option<String>,
}

/// The LSP `SymbolKind` number of a definition.
fn symbol_kind(kind: DefKind, has_parent: bool) -> u32 {
    match kind {
        DefKind::Module => 2,
        DefKind::Fn if has_parent => 6,
        DefKind::Fn => 12,
        DefKind::Const => 14,
        DefKind::Var => 13,
        DefKind::Struct => 23,
        DefKind::Obj => 5,
        DefKind::Enum => 10,
        DefKind::Interface => 11,
        DefKind::Variant => 22,
        DefKind::Field => 8,
        _ => 26,
    }
}

/// Does `query` occur in `name` as a subsequence, ignoring case? An empty query matches all.
fn fuzzy(name: &str, query: &str) -> bool {
    let mut q = query.chars().flat_map(char::to_lowercase);
    let mut next = q.next();
    for c in name.chars().flat_map(char::to_lowercase) {
        if Some(c) == next {
            next = q.next();
        }
    }
    next.is_none()
}

impl Analysis {
    /// Every occurrence of the name at `off` inside module `m`; `true` marks the declaration.
    pub fn highlights(&self, m: ModuleId, off: usize) -> Vec<(Span, bool)> {
        let Some(id) = self.ident_at(m, off) else {
            return Vec::new();
        };
        let Some(def) = self.def_of_name(m, id.start) else {
            return Vec::new();
        };
        let decl = self.resolved.def(def);
        let mut out: Vec<(Span, bool)> = self
            .references(m, off, false)
            .into_iter()
            .filter(|(f, _)| *f == m)
            .map(|(_, s)| (s, false))
            .collect();
        if decl.file == Some(m) {
            out.push((decl.span, true));
        }
        out.sort_by_key(|(s, _)| s.start);
        out.dedup();
        out
    }

    /// The declarations of the package whose name matches `query` (a case-insensitive
    /// subsequence), at most `limit`, exact and prefix matches first. Library modules are left out.
    pub fn workspace_symbols(&self, query: &str, limit: usize) -> Vec<FoundSymbol> {
        let mut out: Vec<(u8, FoundSymbol)> = Vec::new();
        for d in self.resolved.defs.iter() {
            let Some(file) = d.file else { continue };
            if !self.modules.iter().any(|(_, x)| *x == file)
                || (d.span.start == 0 && d.span.end == 0)
            {
                continue;
            }
            // Locals have no parent; the outline keeps declarations of the file and their members.
            let top = matches!(
                d.kind,
                DefKind::Fn
                    | DefKind::Const
                    | DefKind::Var
                    | DefKind::Struct
                    | DefKind::Obj
                    | DefKind::Enum
                    | DefKind::Interface
                    | DefKind::TypeAlias
                    | DefKind::Variant
                    | DefKind::Field
            );
            if !top || !fuzzy(&d.name, query) {
                continue;
            }
            let (l, q) = (d.name.to_lowercase(), query.to_lowercase());
            let rank = if l == q {
                0
            } else if l.starts_with(&q) {
                1
            } else {
                2
            };
            out.push((
                rank,
                FoundSymbol {
                    module: file,
                    name: d.name.clone(),
                    kind: symbol_kind(d.kind, d.parent.is_some()),
                    span: d.span,
                    container: d.parent.map(|p| self.resolved.def(p).name.clone()),
                },
            ));
        }
        out.sort_by(|a, b| (a.0, &a.1.name, a.1.span.start).cmp(&(b.0, &b.1.name, b.1.span.start)));
        out.into_iter().take(limit).map(|(_, s)| s).collect()
    }

    /// The matching bracket pairs of a module as (open, close) token spans, outermost first.
    fn bracket_pairs(&self, m: ModuleId) -> Vec<(Span, Span)> {
        let lex = tokenize(self.text(m));
        let mut stack: Vec<(Punct, Span)> = Vec::new();
        let mut out = Vec::new();
        for t in &lex.tokens {
            match t.kind {
                TokenKind::Punct(p @ (Punct::LParen | Punct::LBracket | Punct::LBrace)) => {
                    stack.push((p, t.span))
                }
                TokenKind::Punct(p @ (Punct::RParen | Punct::RBracket | Punct::RBrace)) => {
                    let want = match p {
                        Punct::RParen => Punct::LParen,
                        Punct::RBracket => Punct::LBracket,
                        _ => Punct::LBrace,
                    };
                    if let Some(i) = stack.iter().rposition(|(o, _)| *o == want) {
                        let (_, open) = stack[i];
                        stack.truncate(i);
                        out.push((open, t.span));
                    }
                }
                _ => {}
            }
        }
        out.sort_by_key(|(o, c)| (o.start, std::cmp::Reverse(c.end)));
        out
    }

    /// The ranges an editor can fold, as (first line, last line, is a comment): a bracket pair
    /// that spans lines folds from the line of the opener to the line before the closer, and a run
    /// of comment lines (or a block comment) folds as a whole.
    pub fn folding_ranges(&self, m: ModuleId) -> Vec<(u32, u32, bool)> {
        let src = self.text(m);
        let map = LineMap::new(src);
        let mut out: Vec<(u32, u32, bool)> = Vec::new();
        for (open, close) in self.bracket_pairs(m) {
            let (l1, _) = map.position(open.start as usize);
            let (l2, _) = map.position(close.start as usize);
            if l2 > l1 + 1 {
                out.push((l1, l2 - 1, false));
            }
        }
        // Comments: consecutive line comments of one kind form a run.
        let lex = tokenize(src);
        let mut run: Option<(u32, u32, TokenKind)> = None;
        let flush = |run: &mut Option<(u32, u32, TokenKind)>, out: &mut Vec<(u32, u32, bool)>| {
            if let Some((a, b, _)) = run.take() {
                if b > a {
                    out.push((a, b, true));
                }
            }
        };
        for t in &lex.tokens {
            let (l1, _) = map.position(t.span.start as usize);
            let (l2, _) = map.position(t.span.end.saturating_sub(1).max(t.span.start) as usize);
            match t.kind {
                TokenKind::LineComment | TokenKind::DocLineComment => match &mut run {
                    Some((_, b, k)) if *k == t.kind && l1 == *b + 1 => *b = l1,
                    _ => {
                        flush(&mut run, &mut out);
                        run = Some((l1, l1, t.kind));
                    }
                },
                TokenKind::BlockComment | TokenKind::DocBlockComment => {
                    flush(&mut run, &mut out);
                    if l2 > l1 {
                        out.push((l1, l2, true));
                    }
                }
                k if k.is_trivia() => {}
                _ => flush(&mut run, &mut out),
            }
        }
        flush(&mut run, &mut out);
        out.sort();
        out.dedup();
        out
    }

    /// The nested ranges around `off`, innermost first: the word, the inside of each bracket pair
    /// that holds it, the pair with its brackets, and at last the whole file.
    pub fn selection_chain(&self, m: ModuleId, off: usize) -> Vec<Span> {
        let src = self.text(m);
        let mut chain: Vec<Span> = Vec::new();
        let lex = tokenize(src);
        if let Some(t) = lex.tokens.iter().find(|t| {
            !t.kind.is_trivia() && (t.span.start as usize) <= off && off < t.span.end as usize
        }) {
            chain.push(t.span);
        }
        let mut pairs: Vec<(Span, Span)> = self
            .bracket_pairs(m)
            .into_iter()
            .filter(|(o, c)| (o.start as usize) <= off && off <= c.end as usize)
            .collect();
        // Innermost first: the latest opener.
        pairs.sort_by_key(|(o, _)| std::cmp::Reverse(o.start));
        for (o, c) in pairs {
            chain.push(Span::new(o.end, c.start));
            chain.push(Span::new(o.start, c.end));
        }
        chain.push(Span::new(0, src.len() as u32));
        // Each range must contain the one before it, and be larger.
        let mut out: Vec<Span> = Vec::new();
        for s in chain {
            match out.last() {
                Some(l)
                    if !(s.start <= l.start
                        && l.end <= s.end
                        && (s.start, s.end) != (l.start, l.end)) => {}
                _ => out.push(s),
            }
        }
        out
    }
}

// ---- Types, implementations and hints ---------------------------------------------------------------

/// A hint shown inside the text: where, what, and whether it is a type (else a parameter name).
pub struct InlayHint {
    pub at: u32,
    pub label: String,
    pub is_type: bool,
}

impl Analysis {
    /// The declaration of the struct, obj or enum behind the type of the name or expression at
    /// `off`, looking through `option`, `list`, `box` and the like.
    pub fn type_definition(&self, m: ModuleId, off: usize) -> Option<(ModuleId, Span)> {
        let ty = self.type_at(m, off)?;
        let def = self.adt_of(ty, 0)?;
        let d = self.resolved.def(def);
        Some((d.file?, d.span))
    }

    fn type_at(&self, m: ModuleId, off: usize) -> Option<crate::types::Ty> {
        if let Some(id) = self.ident_at(m, off) {
            if let Some(def) = self.def_of_name(m, id.start) {
                if let Some(t) = self.typed.local_tys.get(&def) {
                    return Some(*t);
                }
                // A type name itself: its own declaration.
                if matches!(
                    self.resolved.def(def).kind,
                    DefKind::Struct | DefKind::Obj | DefKind::Enum | DefKind::Interface
                ) {
                    return None;
                }
            }
        }
        let mut best: Option<(u32, u32, crate::types::Ty)> = None;
        for ((f, s, e), t) in &self.typed.tys {
            if *f == m
                && (*s as usize) <= off
                && off <= *e as usize
                && best.is_none_or(|(bs, be, _)| e - s < be - bs)
            {
                best = Some((*s, *e, *t));
            }
        }
        best.map(|(_, _, t)| t)
    }

    fn adt_of(&self, ty: crate::types::Ty, depth: u8) -> Option<DefId> {
        if depth > 8 {
            return None;
        }
        let types = &self.typed.types;
        match types.kind(types.shallow(ty)) {
            TyKind::Adt(d, _) => Some(*d),
            TyKind::List(t)
            | TyKind::Slice(t)
            | TyKind::Option(t)
            | TyKind::Box(t)
            | TyKind::Iter(t)
            | TyKind::Range(t)
            | TyKind::Set(t)
            | TyKind::Array(t, _) => self.adt_of(*t, depth + 1),
            TyKind::Result(t, _) => self.adt_of(*t, depth + 1),
            _ => None,
        }
    }

    /// The implementations of the interface or interface method under `off`: the `impl` blocks
    /// (or their methods) for it, as the places where the implementing type or method is declared.
    pub fn implementations(&self, m: ModuleId, off: usize) -> Vec<(ModuleId, Span)> {
        let Some(id) = self.ident_at(m, off) else {
            return Vec::new();
        };
        let Some(def) = self.def_of_name(m, id.start) else {
            return Vec::new();
        };
        let d = self.resolved.def(def);
        let (iface, method) = match d.kind {
            DefKind::Interface => (def, None),
            DefKind::Fn => match d.parent {
                Some(p) if self.resolved.def(p).kind == DefKind::Interface => {
                    (p, Some(d.name.clone()))
                }
                _ => return Vec::new(),
            },
            _ => return Vec::new(),
        };
        let mut out = Vec::new();
        for imp in &self.typed.impls {
            if imp.iface != Some(iface) {
                continue;
            }
            let target = match &method {
                Some(name) => imp.methods.get(name).copied(),
                None => self.adt_of(imp.self_ty, 0),
            };
            if let Some(t) = target {
                let td = self.resolved.def(t);
                if let Some(f) = td.file {
                    out.push((f, td.span));
                }
            }
        }
        out.sort_by_key(|(f, s)| (*f, s.start));
        out.dedup();
        out
    }

    /// The hints for the bytes `from..to` of a module: the type of each constant, variable and
    /// pattern name declared without one, and the parameter name before each argument of a call
    /// that is not already a plain name of the same spelling.
    pub fn inlay_hints(&self, m: ModuleId, from: usize, to: usize) -> Vec<InlayHint> {
        let src = self.text(m);
        let lex = tokenize(src);
        let toks: Vec<_> = lex.tokens.iter().filter(|t| !t.kind.is_trivia()).collect();
        let mut out = Vec::new();
        for (i, t) in toks.iter().enumerate() {
            if t.kind != TokenKind::Ident
                || (t.span.end as usize) < from
                || (t.span.start as usize) > to
            {
                continue;
            }
            let next = toks.get(i + 1).map(|n| n.kind);
            // A declaration of a local without a written type.
            if let Some(def) = self.resolved.decls.get(&(m, t.span.start)) {
                let d = self.resolved.def(*def);
                if matches!(d.kind, DefKind::Const | DefKind::Var | DefKind::Local)
                    && next != Some(TokenKind::Punct(Punct::Colon))
                {
                    if let Some(ty) = self.typed.local_tys.get(def) {
                        if !self.typed.types.has_vars(*ty) {
                            let label = self.typed.show(*ty);
                            if label != "error" && label != "void" {
                                out.push(InlayHint {
                                    at: t.span.end,
                                    label: format!(": {label}"),
                                    is_type: true,
                                });
                            }
                        }
                    }
                }
                continue;
            }
            // A call `name(` of a function with named parameters.
            if next != Some(TokenKind::Punct(Punct::LParen)) {
                continue;
            }
            let Some(def) = self.def_of_name(m, t.span.start) else {
                continue;
            };
            if !matches!(self.resolved.def(def).kind, DefKind::Fn) {
                continue;
            }
            let Some(info) = self.typed.fn_infos.get(&def) else {
                continue;
            };
            let on_value = i > 0 && toks[i - 1].kind == TokenKind::Punct(Punct::Dot);
            let params: Vec<&crate::typecheck::ParamInfo> = info.params.iter().collect();
            let params = if info.has_self && on_value && !params.is_empty() {
                // `self` is not an argument of a call on a value.
                if params.first().is_some_and(|p| p.name == "self") {
                    params[1..].to_vec()
                } else {
                    params
                }
            } else {
                params
            };
            // One parameter says little: `print(text: x)` is noise.
            if params.len() <= 1 {
                continue;
            }
            // The arguments: the first token of each piece at the top level of the parentheses.
            let mut depth = 0i32;
            let mut arg = 0usize;
            let mut at_start = true;
            for a in toks.iter().skip(i + 2) {
                match a.kind {
                    TokenKind::Punct(Punct::RParen) if depth == 0 => break,
                    TokenKind::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => {
                        if at_start && depth == 0 {
                            self.param_hint(&params, arg, a.span, from, to, src, &mut out);
                            at_start = false;
                        }
                        depth += 1;
                        continue;
                    }
                    TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => {
                        depth -= 1;
                        continue;
                    }
                    TokenKind::Punct(Punct::Comma) if depth == 0 => {
                        arg += 1;
                        at_start = true;
                        continue;
                    }
                    _ => {}
                }
                if at_start && depth == 0 {
                    self.param_hint(&params, arg, a.span, from, to, src, &mut out);
                    at_start = false;
                }
            }
        }
        out.sort_by_key(|h| h.at);
        out
    }

    #[allow(clippy::too_many_arguments)]
    fn param_hint(
        &self,
        params: &[&crate::typecheck::ParamInfo],
        arg: usize,
        first: Span,
        from: usize,
        to: usize,
        src: &str,
        out: &mut Vec<InlayHint>,
    ) {
        let Some(p) = params.get(arg) else { return };
        if p.variadic
            || p.name.is_empty()
            || p.name == "_"
            || (first.start as usize) < from
            || (first.start as usize) > to
        {
            return;
        }
        // An argument that is the same word as the parameter says it already.
        if src[first.start as usize..first.end as usize] == p.name {
            return;
        }
        out.push(InlayHint {
            at: first.start,
            label: format!("{}:", p.name),
            is_type: false,
        });
    }
}

// ---- Call hierarchy and code lens -------------------------------------------------------------------

/// A function in the call hierarchy.
pub struct CallItem {
    pub module: ModuleId,
    pub name: String,
    pub kind: u32,
    /// The whole function, from its name to the end of its body.
    pub range: Span,
    pub name_span: Span,
}

impl Analysis {
    /// From the name of a function to the end of its body: the matching `}` of its block, or for
    /// `fn f() = expr` the end of the line the expression ends on.
    fn fn_extent(&self, m: ModuleId, name: Span) -> Span {
        let lex = tokenize(self.text(m));
        let toks: Vec<_> = lex
            .tokens
            .iter()
            .filter(|t| !t.kind.is_trivia() && t.span.start >= name.end)
            .collect();
        let mut depth = 0i32;
        let mut i = 0;
        while i < toks.len() {
            match toks[i].kind {
                TokenKind::Punct(Punct::LParen | Punct::LBracket) => depth += 1,
                TokenKind::Punct(Punct::RParen | Punct::RBracket) => depth -= 1,
                TokenKind::Punct(Punct::LBrace) if depth <= 0 => {
                    let mut d = 0i32;
                    for t in &toks[i..] {
                        match t.kind {
                            TokenKind::Punct(Punct::LBrace) => d += 1,
                            TokenKind::Punct(Punct::RBrace) => {
                                d -= 1;
                                if d == 0 {
                                    return Span::new(name.start, t.span.end);
                                }
                            }
                            _ => {}
                        }
                    }
                    return Span::new(name.start, self.text(m).len() as u32);
                }
                TokenKind::Punct(Punct::Eq) if depth <= 0 => {
                    // An expression body: up to the last token before a line that starts at
                    // the left edge of a new item.
                    let src = self.text(m);
                    let mut end = toks[i].span.end;
                    for t in &toks[i + 1..] {
                        let gap = &src[end as usize..t.span.start as usize];
                        if gap.contains('\n') && depth <= 0 {
                            break;
                        }
                        match t.kind {
                            TokenKind::Punct(Punct::LParen | Punct::LBracket | Punct::LBrace) => {
                                depth += 1
                            }
                            TokenKind::Punct(Punct::RParen | Punct::RBracket | Punct::RBrace) => {
                                depth -= 1
                            }
                            _ => {}
                        }
                        end = t.span.end;
                    }
                    return Span::new(name.start, end);
                }
                // A declaration without a body (an interface method).
                TokenKind::Ident if depth <= 0 && i > 0 => {}
                _ => {}
            }
            i += 1;
        }
        Span::new(name.start, name.end)
    }

    fn call_item(&self, def: DefId) -> Option<CallItem> {
        let d = self.resolved.def(def);
        if d.kind != DefKind::Fn {
            return None;
        }
        let module = d.file?;
        Some(CallItem {
            module,
            name: d.name.clone(),
            kind: symbol_kind(d.kind, d.parent.is_some()),
            range: self.fn_extent(module, d.span),
            name_span: d.span,
        })
    }

    /// The function whose name is at `off`, or the function that holds `off`.
    pub fn call_hierarchy_item(&self, m: ModuleId, off: usize) -> Option<CallItem> {
        if let Some(id) = self.ident_at(m, off) {
            if let Some(def) = self.def_of_name(m, id.start) {
                if let Some(item) = self.call_item(def) {
                    return Some(item);
                }
            }
        }
        self.enclosing_fn(m, off as u32)
            .and_then(|d| self.call_item(d))
    }

    /// The innermost function of module `m` whose body holds `pos`.
    fn enclosing_fn(&self, m: ModuleId, pos: u32) -> Option<DefId> {
        let mut best: Option<(u32, DefId)> = None;
        for (i, d) in self.resolved.defs.iter().enumerate() {
            if d.kind != DefKind::Fn || d.file != Some(m) || (d.span.start == 0 && d.span.end == 0)
            {
                continue;
            }
            let ext = self.fn_extent(m, d.span);
            if ext.start <= pos && pos <= ext.end {
                let len = ext.end - ext.start;
                if best.is_none_or(|(l, _)| len < l) {
                    best = Some((len, DefId(i as u32)));
                }
            }
        }
        best.map(|(_, d)| d)
    }

    /// The functions that call the one named at `off`, each with the places of its calls.
    pub fn incoming_calls(&self, m: ModuleId, off: usize) -> Vec<(CallItem, Vec<Span>)> {
        let mut groups: Vec<(DefId, Vec<Span>)> = Vec::new();
        for (f, s) in self.references(m, off, false) {
            let Some(caller) = self.enclosing_fn(f, s.start) else {
                continue;
            };
            match groups.iter_mut().find(|(d, _)| *d == caller) {
                Some((_, v)) => v.push(s),
                None => groups.push((caller, vec![s])),
            }
        }
        groups
            .into_iter()
            .filter_map(|(d, v)| Some((self.call_item(d)?, v)))
            .collect()
    }

    /// The functions called inside the one named at `off`, each with the places it is called from.
    pub fn outgoing_calls(&self, m: ModuleId, off: usize) -> Vec<(CallItem, Vec<Span>)> {
        let Some(item) = self.call_hierarchy_item(m, off) else {
            return Vec::new();
        };
        let mut groups: Vec<(DefId, Vec<Span>)> = Vec::new();
        let mut uses: Vec<(&(ModuleId, u32), &DefId)> = self
            .resolved
            .uses
            .iter()
            .chain(self.typed.member_uses.iter())
            .filter(|((f, s), _)| {
                *f == item.module && item.range.start <= *s && *s < item.range.end
            })
            .collect();
        uses.sort_by_key(|((_, s), d)| (*s, d.0));
        for ((_, s), d) in uses {
            if self.resolved.def(*d).kind != DefKind::Fn
                || *d == self.def_at(item.module, item.name_span.start)
            {
                continue;
            }
            let len = self.resolved.def(*d).name.len() as u32;
            let span = Span::new(*s, *s + len);
            match groups.iter_mut().find(|(g, _)| g == d) {
                Some((_, v)) => v.push(span),
                None => groups.push((*d, vec![span])),
            }
        }
        groups
            .into_iter()
            .filter_map(|(d, v)| Some((self.call_item(d)?, v)))
            .collect()
    }

    fn def_at(&self, m: ModuleId, start: u32) -> DefId {
        self.def_of_name(m, start).unwrap_or(DefId(u32::MAX))
    }

    /// Every use of a definition (not its declaration).
    fn uses_of(&self, def: DefId) -> Vec<(ModuleId, Span)> {
        let len = self.resolved.def(def).name.len() as u32;
        let mut out: Vec<(ModuleId, Span)> = self
            .resolved
            .uses
            .iter()
            .chain(self.typed.member_uses.iter())
            .filter(|(_, d)| **d == def)
            .map(|((f, s), _)| (*f, Span::new(*s, *s + len)))
            .collect();
        out.sort_by_key(|(f, s)| (*f, s.start));
        out.dedup();
        out
    }

    /// For each declaration of module `m` that can be used elsewhere: its name and the places
    /// that use it; `is_main` marks the program's entry point.
    pub fn lenses(&self, m: ModuleId) -> Vec<Lens> {
        let mut out: Vec<Lens> = self
            .resolved
            .defs
            .iter()
            .enumerate()
            .filter(|(_, d)| {
                d.file == Some(m)
                    && !(d.span.start == 0 && d.span.end == 0)
                    && matches!(
                        d.kind,
                        DefKind::Fn
                            | DefKind::Struct
                            | DefKind::Obj
                            | DefKind::Enum
                            | DefKind::Interface
                            | DefKind::TypeAlias
                    )
            })
            .map(|(i, d)| Lens {
                span: d.span,
                uses: self.uses_of(DefId(i as u32)),
                is_main: d.kind == DefKind::Fn && d.name == "main" && d.parent.is_none(),
            })
            .collect();
        out.sort_by_key(|l| l.span.start);
        out
    }
}

/// A code lens: a declaration, where it is used, and whether it is `main`.
pub struct Lens {
    pub span: Span,
    pub uses: Vec<(ModuleId, Span)>,
    pub is_main: bool,
}

/// A refactoring: a title, its kind and the edits (a span and its new text) it makes.
pub struct Refactor {
    pub title: String,
    pub kind: &'static str,
    pub edits: Vec<(Span, String)>,
}

impl Analysis {
    /// The refactorings that fit the selection `from..to` of a module: extract an expression to
    /// a constant or a function, and inline a constant.
    pub fn refactors(&self, m: ModuleId, from: usize, to: usize) -> Vec<Refactor> {
        let src = self.text(m);
        let mut out = Vec::new();
        if from < to {
            // Trim the selection to the expression it covers.
            let sel = &src[from..to];
            let lead = sel.len() - sel.trim_start().len();
            let (from, to) = (from + lead, from + lead + sel.trim().len());
            out.extend(self.extract_refactors(m, from as u32, to as u32));
        } else {
            out.extend(self.inline_refactor(m, from));
        }
        out
    }

    fn line_start(src: &str, at: usize) -> usize {
        src[..at].rfind('\n').map_or(0, |i| i + 1)
    }

    fn fresh_name(&self, base: &str) -> String {
        let taken = |n: &str| self.resolved.defs.iter().any(|d| d.name == n);
        if !taken(base) {
            return base.to_string();
        }
        (2..)
            .map(|i| format!("{base}{i}"))
            .find(|n| !taken(n))
            .unwrap_or_else(|| base.to_string())
    }

    fn extract_refactors(&self, m: ModuleId, from: u32, to: u32) -> Vec<Refactor> {
        let src = self.text(m);
        let Some(ty) = self.typed.tys.get(&(m, from, to)).copied() else {
            return Vec::new();
        };
        if self.typed.types.has_vars(ty) || self.enclosing_fn(m, from).is_none() {
            return Vec::new();
        }
        let expr = &src[from as usize..to as usize];
        let shown = self.typed.show(ty);
        let ls = Self::line_start(src, from as usize);
        let indent: String = src[ls..]
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let mut out = Vec::new();
        // To a constant, on the line before: only for a value, on one line.
        if !expr.contains('\n') && shown != "void" && shown != "never" {
            let name = self.fresh_name("value");
            out.push(Refactor {
                title: "Extract to constant".to_string(),
                kind: "refactor.extract",
                edits: vec![
                    (
                        Span::new(ls as u32, ls as u32),
                        format!("{indent}const {name} = {expr}\n"),
                    ),
                    (Span::new(from, to), name),
                ],
            });
        }
        // To a function: what the expression reads from the function around it becomes a
        // parameter. It goes before the top-level function that holds it.
        let Some(holder) = self.enclosing_fn(m, from) else {
            return out;
        };
        let hd = self.resolved.def(holder);
        let hs = Self::line_start(src, hd.span.start as usize);
        if hd.parent.is_some() || src[hs..].starts_with([' ', '\t']) {
            return out;
        }
        let mut params: Vec<(String, String)> = Vec::new();
        let mut uses: Vec<(&(ModuleId, u32), &DefId)> = self
            .resolved
            .uses
            .iter()
            .filter(|((f, s), _)| *f == m && from <= *s && *s < to)
            .collect();
        uses.sort_by_key(|((_, s), _)| *s);
        for (_, d) in uses {
            let def = self.resolved.def(*d);
            let outside = def.span.start < from || def.span.start >= to;
            let local = matches!(def.kind, DefKind::Param | DefKind::Local)
                || (matches!(def.kind, DefKind::Const | DefKind::Var)
                    && self.enclosing_fn(m, def.span.start).is_some());
            if !outside || !local || params.iter().any(|(n, _)| *n == def.name) {
                continue;
            }
            let Some(t) = self.typed.local_tys.get(d) else {
                return out;
            };
            if self.typed.types.has_vars(*t) {
                return out;
            }
            params.push((def.name.clone(), self.typed.show(*t)));
        }
        let name = self.fresh_name("extracted");
        let list = params
            .iter()
            .map(|(n, t)| format!("{n}: {t}"))
            .collect::<Vec<_>>()
            .join(", ");
        let args = params
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let ret = if shown == "void" {
            String::new()
        } else {
            format!(" -> {shown}")
        };
        // Above the attributes and doc comments of the holder.
        let mut at = hs;
        while at > 0 {
            let prev = Self::line_start(src, at - 1);
            let line = src[prev..at].trim_start();
            if line.starts_with('@') || line.starts_with("//~") {
                at = prev;
            } else {
                break;
            }
        }
        out.push(Refactor {
            title: "Extract to function".to_string(),
            kind: "refactor.extract",
            edits: vec![
                (
                    Span::new(at as u32, at as u32),
                    format!("fn {name}({list}){ret} {{\n    {expr}\n}}\n\n"),
                ),
                (Span::new(from, to), format!("{name}({args})")),
            ],
        });
        out
    }

    /// Inline a `const` that sits on the cursor: its uses become its value and its line goes.
    fn inline_refactor(&self, m: ModuleId, off: usize) -> Option<Refactor> {
        let src = self.text(m);
        let id = self.ident_at(m, off)?;
        let def_id = *self.resolved.decls.get(&(m, id.start))?;
        let def = self.resolved.def(def_id);
        if !matches!(def.kind, DefKind::Const | DefKind::Local)
            || self.enclosing_fn(m, id.start).is_none()
        {
            return None;
        }
        let ls = Self::line_start(src, id.start as usize);
        let le = src[ls..].find('\n').map_or(src.len(), |i| ls + i + 1);
        let line = src[ls..le].trim();
        let rest = line.strip_prefix("const ")?.trim_start();
        let rest = rest.strip_prefix(def.name.as_str())?;
        // Skip a written type; the value follows the first `=` that is not `==`.
        let eq = rest.find('=')?;
        if rest[eq + 1..].starts_with('=') {
            return None;
        }
        let value = rest[eq + 1..].trim();
        if value.is_empty() || value.contains("//") {
            return None;
        }
        let uses = self.uses_of(def_id);
        if uses.is_empty() || uses.iter().any(|(f, _)| *f != m) {
            return None;
        }
        let calls = value.contains('(');
        if uses.len() > 1 && calls {
            // Inlining would run the call more than once.
            return None;
        }
        let toks: Vec<_> = tokenize(value)
            .tokens
            .into_iter()
            .filter(|t| t.kind != TokenKind::Eof && !t.kind.is_trivia())
            .collect();
        let simple = toks.len() == 1
            || (toks.first().is_some_and(|t| t.kind == TokenKind::Ident)
                && toks
                    .get(1)
                    .is_some_and(|t| t.kind == TokenKind::Punct(Punct::LParen))
                && toks
                    .last()
                    .is_some_and(|t| t.kind == TokenKind::Punct(Punct::RParen)));
        let text = if simple {
            value.to_string()
        } else {
            format!("({value})")
        };
        let mut edits = vec![(Span::new(ls as u32, le as u32), String::new())];
        edits.extend(uses.into_iter().map(|(_, s)| (s, text.clone())));
        edits.sort_by_key(|(s, _)| s.start);
        Some(Refactor {
            title: format!("Inline constant `{}`", def.name),
            kind: "refactor.inline",
            edits,
        })
    }
}

/// A `test` block of a module: the `test` word, and the label `pelago test --filter` matches
/// (`module: name`, or `module:line` for a block without a name).
pub struct TestBlock {
    pub span: Span,
    pub label: String,
}

impl Analysis {
    /// The top-level `test` blocks of module `m`.
    pub fn test_blocks(&self, m: ModuleId) -> Vec<TestBlock> {
        use crate::ast::{ItemKind, StmtKind};
        let module = self.program.module(m);
        // Tests live in a `tests/` folder; blocks elsewhere are not run.
        if !module.path.split('.').any(|seg| seg == "tests") {
            return Vec::new();
        }
        let src = module.src.as_str();
        let map = LineMap::new(src);
        let mut out = Vec::new();
        let mut main_span = None;
        for stmt in &module.file.stmts {
            let StmtKind::Item(item) = &stmt.kind else {
                continue;
            };
            if let ItemKind::Fn(f) = &item.kind {
                if &src[f.name.span.start as usize..f.name.span.end as usize] == "main" {
                    main_span = Some(Span::new(f.name.span.start, f.name.span.end));
                }
                continue;
            }
            let ItemKind::Test { name, .. } = &item.kind else {
                continue;
            };
            let at = item.span.start as usize;
            let label = match name {
                Some(n) => format!(
                    "{}: {}",
                    module.path,
                    src[n.span.start as usize..n.span.end as usize].trim_matches('"')
                ),
                None => format!("{}:{}", module.path, map.position(at).0 + 1),
            };
            out.push(TestBlock {
                span: Span::new(item.span.start, item.span.start + 4),
                label,
            });
        }
        // A file without blocks is one test: its `main`.
        if out.is_empty() {
            if let Some(span) = main_span {
                out.push(TestBlock {
                    span,
                    label: module.path.to_string(),
                });
            }
        }
        out
    }
}

#[cfg(test)]
mod uri_tests {
    use super::*;

    #[test]
    fn windows_paths_become_file_uris_and_back() {
        let uri = path_str_to_uri("C:\\Users\\me\\my dir\\a.pel", true);
        assert_eq!(uri, "file:///C:/Users/me/my%20dir/a.pel");
        assert_eq!(
            uri_to_path_str(&uri, true).unwrap(),
            "C:\\Users\\me\\my dir\\a.pel"
        );
        // What VS Code sends: a lower-case drive letter and an escaped colon.
        assert_eq!(
            uri_to_path_str("file:///c%3A/Users/me/a.pel", true).unwrap(),
            "C:\\Users\\me\\a.pel"
        );
    }

    #[test]
    fn unix_paths_are_unchanged() {
        let uri = path_str_to_uri("/home/me/a b.pel", false);
        assert_eq!(uri, "file:///home/me/a%20b.pel");
        assert_eq!(uri_to_path_str(&uri, false).unwrap(), "/home/me/a b.pel");
    }
}
