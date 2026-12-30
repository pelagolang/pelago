//! Declarations: everything a header declares, with function bodies kept as tokens.
//!
//! The parser is for headers that a compiler already accepts, so it is lenient about what it need not check. A
//! declaration it cannot read is recorded and skipped, so one odd construct does not lose the whole header.

use super::cond;
use super::consteval::{Scalar, Value};
use super::ctype::*;
use super::emit::Literal;
use super::layout;
use super::lex::{Kind, Token};
use super::target::{Arch, Os, Target};
use std::collections::HashMap;

const MAX_DEPTH: u32 = 200;

/// What a name means in the current scope.
#[derive(Clone)]
enum Name {
    Typedef(Type),
    Constant(i128),
    Object(Type),
}

/// Attributes that change how a thing is laid out or found.
#[derive(Default, Clone)]
pub(crate) struct Attributes {
    packed: bool,
    aligned: Option<u64>,
    mode: Option<String>,
    vector: Option<u64>,
    convention: Option<String>,
}

#[derive(Default)]
struct Specifiers {
    ty: Option<Type>,
    typedef: bool,
    internal: bool,
    inline: bool,
    thread_local: bool,
    attributes: Attributes,
}

/// A declarator, inside out: what to wrap around the base type.
enum Wrap {
    Pointer,
    Array(Option<u64>),
    Function(Vec<Param>, bool, bool),
}

struct Declarator {
    name: Option<String>,
    /// Outermost first.
    wraps: Vec<Wrap>,
    attributes: Attributes,
    symbol: Option<String>,
}

/// Attributes with no effect on the binary interface.
const HARMLESS: &[&str] = &[
    "access",
    "alias",
    "alloc_align",
    "alloc_size",
    "always_inline",
    "artificial",
    "cold",
    "const",
    "constructor",
    "deprecated",
    "destructor",
    "error",
    "externally_visible",
    "fallthrough",
    "flatten",
    "format",
    "format_arg",
    "gnu_inline",
    "hot",
    "indirect_return",
    "leaf",
    "malloc",
    "may_alias",
    "no_instrument_function",
    "noinline",
    "nonnull",
    "noreturn",
    "nothrow",
    "pure",
    "returns_nonnull",
    "returns_twice",
    "sentinel",
    "unavailable",
    "unused",
    "used",
    "visibility",
    "warn_unused_result",
    "warning",
    "weak",
    "availability",
    "swift_name",
    "enum_extensibility",
    "flag_enum",
    "nonstring",
    "no_sanitize",
    "no_sanitize_address",
    "designated_init",
    "objc_bridge",
    "cf_returns_retained",
    "warn_if_not_aligned",
    "target",
    "optimize",
    "no_reorder",
    "assume_aligned",
    "copy",
    "symver",
    "tls_model",
    "transparent_union",
    "dllimport",
    "dllexport",
    "noalias",
    "restrict",
    "allocator",
    "selectany",
    "novtable",
    "uuid",
    "safebuffers",
    "nothrow_",
    "naked",
    "section",
    "cleanup",
    "common",
    "nocommon",
    "uninitialized",
    "diagnose_if",
    "enable_if",
    "overloadable",
    "nodebug",
    "min_vector_width",
    "nodiscard",
    "maybe_unused",
    "analyzer_noreturn",
    "nocf_check",
    "fd_arg",
    "null_terminated_string_arg",
    "access_",
    "expected_",
    "no_stack_protector",
    "pointer_to_key",
];

pub struct Parser<'a> {
    tokens: &'a [Token],
    at: usize,
    target: Target,
    pub unit: Unit,
    scopes: Vec<HashMap<String, Name>>,
    tags: HashMap<String, Type>,
    pack: Option<u64>,
    packs: Vec<Option<u64>>,
    depth: u32,
}

type Parsed<T> = Result<T, String>;

fn is_qualifier(s: &str) -> bool {
    matches!(
        s,
        "const"
            | "volatile"
            | "restrict"
            | "__const"
            | "__const__"
            | "__volatile"
            | "__volatile__"
            | "__restrict"
            | "__restrict__"
            | "_Nonnull"
            | "_Nullable"
            | "_Null_unspecified"
            | "__unaligned"
            | "__ptr32"
            | "__ptr64"
            | "__sptr"
            | "__uptr"
            | "__w64"
            | "_Atomic_"
    )
}

fn is_convention(s: &str) -> bool {
    matches!(
        s,
        "__cdecl"
            | "__stdcall"
            | "__fastcall"
            | "__vectorcall"
            | "__thiscall"
            | "__clrcall"
            | "_cdecl"
            | "_stdcall"
    )
}

impl<'a> Parser<'a> {
    pub fn new(tokens: &'a [Token], target: Target) -> Parser<'a> {
        let mut builtins = HashMap::new();
        let mut add = |n: &str, t: Type| {
            builtins.insert(n.to_string(), Name::Typedef(t));
        };
        add("__builtin_va_list", Type::VaList);
        add("__int128_t", Type::Int(Int::Int128));
        add("__uint128_t", Type::Int(Int::UInt128));
        Parser {
            tokens,
            at: 0,
            target,
            unit: Unit::default(),
            scopes: vec![builtins],
            tags: HashMap::new(),
            pack: None,
            packs: Vec::new(),
            depth: 0,
        }
    }

    // ----- tokens

    pub(crate) fn peek(&self) -> &'a str {
        self.tokens.get(self.at).map_or("", |t| &t.text)
    }

    pub(crate) fn peek_at(&self, n: usize) -> &'a str {
        self.tokens.get(self.at + n).map_or("", |t| &t.text)
    }

    pub(crate) fn peek_kind(&self) -> Option<Kind> {
        self.tokens.get(self.at).map(|t| t.kind)
    }

    fn done(&self) -> bool {
        self.at >= self.tokens.len()
    }

    fn next(&mut self) -> &'a str {
        let t = self.tokens.get(self.at).map_or("", |t| &t.text);
        self.at += 1;
        t
    }

    pub(crate) fn eat(&mut self, s: &str) -> bool {
        let yes = self.peek() == s;
        if yes {
            self.at += 1;
        }
        yes
    }

    pub(crate) fn expect(&mut self, s: &str) -> Parsed<()> {
        if self.eat(s) {
            Ok(())
        } else {
            Err(format!("expected `{s}`, found `{}`", self.peek()))
        }
    }

    fn position(&self) -> (u32, u32) {
        let t = self
            .tokens
            .get(self.at.min(self.tokens.len().saturating_sub(1)));
        t.map_or((0, 0), |t| (t.file, t.line))
    }

    /// Skips a bracketed group, the opening bracket being next.
    pub(crate) fn skip_group(&mut self) {
        let mut open = 0usize;
        while !self.done() {
            match self.next() {
                "(" | "[" | "{" => open += 1,
                ")" | "]" | "}" => {
                    open = open.saturating_sub(1);
                    if open == 0 {
                        return;
                    }
                }
                _ => {}
            }
        }
    }

    // ----- used by the body reader

    /// Reads from other tokens of the same stream, in a scope of their own.
    pub(crate) fn enter_tokens(&mut self, tokens: &'a [Token]) -> (&'a [Token], usize, usize) {
        let saved = (self.tokens, self.at, self.scopes.len());
        (self.tokens, self.at, self.depth) = (tokens, 0, 0);
        self.open_scope();
        saved
    }

    pub(crate) fn leave_tokens(&mut self, saved: (&'a [Token], usize, usize)) {
        (self.tokens, self.at) = (saved.0, saved.1);
        self.scopes.truncate(saved.2);
        self.depth = 0;
    }

    pub(crate) fn seek(&mut self, at: usize) {
        self.at = at;
    }

    pub(crate) fn position_index(&self) -> usize {
        self.at
    }

    pub(crate) fn open_scope(&mut self) {
        self.scopes.push(HashMap::new());
    }

    pub(crate) fn close_scope(&mut self) {
        self.scopes.pop();
    }

    pub(crate) fn local(&mut self, name: &str, ty: Type) {
        self.define(name, Name::Object(ty));
    }

    /// Whether `name` is a parameter or a local: an object declared inside the outermost scope.
    pub(crate) fn is_local(&self, name: &str) -> bool {
        self.scopes[1..]
            .iter()
            .any(|s| matches!(s.get(name), Some(Name::Object(_))))
    }

    /// The base type of a declaration inside a function, and whether it is `static` or a `typedef`.
    pub(crate) fn local_base(&mut self) -> Parsed<((Type, Attributes), bool)> {
        let spec = self.specifiers()?;
        let Some(base) = spec.ty.clone() else {
            return Err(format!("expected a type, found `{}`", self.peek()));
        };
        Ok(((base, spec.attributes), spec.internal || spec.typedef))
    }

    pub(crate) fn local_declarator(&mut self, base: &(Type, Attributes)) -> Parsed<(String, Type)> {
        let mut d = self.declarator()?;
        let mut a = base.1.clone();
        merge(&mut a, &d.attributes);
        let ty = self.build(base.0.clone(), std::mem::take(&mut d.wraps), &a)?;
        let name = d.name.clone().ok_or("a declaration without a name")?;
        Ok((name, ty))
    }

    // ----- used by the expression reader

    pub(crate) fn target(&self) -> Target {
        self.target
    }

    pub(crate) fn skip_one(&mut self) {
        self.at += 1;
    }

    pub(crate) fn word(&mut self) -> &'a str {
        self.next()
    }

    pub(crate) fn enter(&mut self) -> Parsed<()> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("an expression is nested too deeply".into());
        }
        Ok(())
    }

    pub(crate) fn leave(&mut self) {
        self.depth = self.depth.saturating_sub(1);
    }

    /// An enumerator or a declared object, by name.
    pub(crate) fn named(&self, name: &str) -> Option<Value> {
        match self.lookup(name)? {
            Name::Constant(v) => {
                let v = *v;
                let kind = if i32::try_from(v).is_ok() {
                    Int::Int
                } else if u32::try_from(v).is_ok() {
                    Int::UInt
                } else {
                    Int::LongLong
                };
                Some(Value {
                    ty: Type::Int(kind),
                    value: Some(Scalar::Int(v)),
                })
            }
            Name::Object(t) => Some(Value::unknown(t.clone())),
            Name::Typedef(_) => None,
        }
    }

    // ----- top level

    /// Reads all declarations. What cannot be read is listed in `unit.unknown`.
    pub fn run(&mut self) {
        while !self.done() {
            if self.pragma() || self.eat(";") {
                continue;
            }
            let start = self.at;
            let (file, line) = self.position();
            if let Err(e) = self.declaration() {
                self.unit.unknown.push(format!("{file}:{line}: {e}"));
                self.recover(start);
            }
            self.scopes.truncate(1);
            self.depth = 0;
        }
    }

    /// Reads all declarations and gives what was found.
    pub fn parse(mut self) -> Unit {
        self.run();
        self.unit
    }

    /// The constant a macro's expansion is, if the whole of it is one. Call after `run`.
    pub fn literal(&mut self, tokens: &'a [Token]) -> Option<Literal> {
        let (saved, at) = (self.tokens, self.at);
        let unknown = self.unit.unknown.len();
        (self.tokens, self.at, self.depth) = (tokens, 0, 0);
        let result = self.literal_here();
        (self.tokens, self.at) = (saved, at);
        self.unit.unknown.truncate(unknown);
        result
    }

    fn literal_here(&mut self) -> Option<Literal> {
        // Adjacent strings, perhaps in parentheses.
        let strings: Vec<&Token> = self
            .tokens
            .iter()
            .filter(|t| !(t.is("(") || t.is(")")))
            .collect();
        if !strings.is_empty() && strings.iter().all(|t| t.kind == Kind::Str) {
            let mut text = Vec::new();
            for t in strings {
                text.extend(cond::string(&t.text)?);
            }
            return String::from_utf8(text).ok().map(Literal::Text);
        }
        let v = self.expression().ok().filter(|_| self.done())?;
        match (v.ty.resolved(), v.value?) {
            (Type::Int(k), Scalar::Int(i)) => Some(Literal::Int(*k, i)),
            (Type::Float(f), Scalar::Float(x)) => Some(Literal::Float(*f, x)),
            (Type::Enum(_), Scalar::Int(i)) => Some(Literal::Int(Int::Int, i)),
            _ => None,
        }
    }

    /// Past the next `;` or function body at the top level.
    fn recover(&mut self, start: usize) {
        self.at = start;
        while !self.done() {
            match self.peek() {
                ";" => {
                    self.at += 1;
                    return;
                }
                "{" => {
                    self.skip_group();
                    if self.peek() != ";" && !matches!(self.peek_kind(), Some(Kind::Ident)) {
                        return;
                    }
                }
                "(" | "[" => self.skip_group(),
                _ => self.at += 1,
            }
        }
    }

    /// `#pragma pack(...)`, which the preprocessor passed through.
    fn pragma(&mut self) -> bool {
        if !(self.peek() == "#" && self.peek_at(1) == "pragma" && self.peek_at(2) == "pack") {
            return false;
        }
        self.at += 3;
        if self.peek() != "(" {
            return true;
        }
        let mut words = Vec::new();
        self.at += 1;
        while !self.done() && self.peek() != ")" {
            let w = self.next();
            if w != "," {
                words.push(w);
            }
        }
        self.at += 1;
        let number = words
            .iter()
            .find_map(|w| cond::number(w).ok())
            .map(|v| v.bits);
        match words.first().copied() {
            None => self.pack = None,
            Some("push") => {
                self.packs.push(self.pack);
                if number.is_some() {
                    self.pack = number;
                }
            }
            Some("pop") => self.pack = self.packs.pop().unwrap_or(None),
            Some("show") => {}
            Some(_) => self.pack = number,
        }
        true
    }

    fn declaration(&mut self) -> Parsed<()> {
        self.eat("__extension__");
        if matches!(
            self.peek(),
            "_Static_assert" | "static_assert" | "asm" | "__asm__" | "__asm"
        ) {
            self.at += 1;
            self.skip_group();
            self.eat(";");
            return Ok(());
        }
        // MSVC's headers wrap C declarations for C++; in C these are not seen. `__pragma(...)` is noise.
        if self.peek() == "__pragma" {
            self.at += 1;
            self.skip_group();
            return Ok(());
        }
        let (file, line) = self.position();
        let spec = self.specifiers()?;
        let Some(base) = spec.ty.clone() else {
            return Err(format!("expected a type, found `{}`", self.peek()));
        };
        if self.eat(";") {
            return Ok(());
        }
        let mut first = true;
        loop {
            let mut d = self.declarator()?;
            let mut attributes = spec.attributes.clone();
            merge(&mut attributes, &d.attributes);
            let ty = self.build(base.clone(), std::mem::take(&mut d.wraps), &attributes)?;
            let Some(name) = d.name.clone() else {
                return Err("a declaration without a name".into());
            };
            let mut decl = Decl {
                name: name.clone(),
                kind: DeclKind::Typedef(ty.clone()),
                internal: spec.internal,
                symbol: d.symbol.clone(),
                file,
                line,
            };
            if spec.typedef {
                match &ty {
                    Type::Record(id) => {
                        let r = &mut self.unit.records[*id];
                        // An alignment given to the typedef raises the name's, not the struct's size.
                        if r.alias.is_none() {
                            r.alias = Some(name.clone());
                            r.alias_align = attributes.aligned;
                        }
                    }
                    Type::Enum(id) => {
                        self.unit.enums[*id].alias.get_or_insert(name.clone());
                    }
                    _ => {}
                }
                let named = Type::Named(name.clone(), Box::new(ty), attributes.aligned);
                self.define(&name, Name::Typedef(named));
                self.unit.decls.push(decl);
            } else if matches!(ty.resolved(), Type::Function(_)) {
                let mut body = None;
                if first && (self.peek() == "{" || self.old_style_parameters()) {
                    while !self.done() && self.peek() != "{" {
                        self.at += 1;
                    }
                    let start = self.at;
                    self.skip_group();
                    body = Some((start, self.at.min(self.tokens.len())));
                }
                let has_body = body.is_some();
                let bit_body = body.is_some_and(|(from, to)| {
                    self.tokens[from..to].iter().any(|t| t.is("_BitInt"))
                });
                let bit_signature = matches!(&ty, Type::Function(s) if bit_int_width(&s.result).is_some()
                    || s.params.iter().any(|p| bit_int_width(&p.ty).is_some()));
                if has_body && (bit_body || bit_signature) {
                    self.unit.untranslatable.push(name.clone());
                }
                self.define(&name, Name::Object(ty.clone()));
                decl.kind = DeclKind::Function {
                    ty,
                    inline: spec.inline,
                    body,
                };
                self.unit.decls.push(decl);
                if has_body {
                    return Ok(());
                }
            } else {
                self.define(&name, Name::Object(ty.clone()));
                decl.kind = DeclKind::Variable {
                    ty,
                    thread_local: spec.thread_local,
                };
                self.unit.decls.push(decl);
                if self.eat("=") {
                    self.skip_initializer();
                }
            }
            first = false;
            if !self.eat(",") {
                return self.expect(";");
            }
        }
    }

    /// `int f(a, b) int a; char *b; {`
    fn old_style_parameters(&self) -> bool {
        !matches!(self.peek(), ";" | "," | "=" | "") && self.starts_type(self.peek())
    }

    fn skip_initializer(&mut self) {
        while !self.done() && !matches!(self.peek(), "," | ";") {
            if matches!(self.peek(), "(" | "[" | "{") {
                self.skip_group();
            } else {
                self.at += 1;
            }
        }
    }

    fn define(&mut self, name: &str, what: Name) {
        self.scopes
            .last_mut()
            .expect("a scope")
            .insert(name.to_string(), what);
    }

    fn lookup(&self, name: &str) -> Option<&Name> {
        self.scopes.iter().rev().find_map(|s| s.get(name))
    }

    fn is_typedef(&self, name: &str) -> bool {
        matches!(self.lookup(name), Some(Name::Typedef(_)))
    }

    pub(crate) fn starts_type(&self, s: &str) -> bool {
        is_qualifier(s)
            || self.is_typedef(s)
            || matches!(
                s,
                "void"
                    | "char"
                    | "short"
                    | "int"
                    | "long"
                    | "float"
                    | "double"
                    | "signed"
                    | "unsigned"
                    | "_Bool"
                    | "bool"
                    | "struct"
                    | "union"
                    | "enum"
                    | "_Complex"
                    | "__complex__"
                    | "__signed"
                    | "__signed__"
                    | "__int8"
                    | "__int16"
                    | "__int32"
                    | "__int64"
                    | "__int128"
                    | "_BitInt"
                    | "typeof"
                    | "__typeof__"
                    | "__typeof"
                    | "_Atomic"
                    | "_Alignas"
                    | "__attribute__"
                    | "__extension__"
                    | "_Float16"
                    | "_Float32"
                    | "_Float64"
                    | "_Float128"
                    | "_Float32x"
                    | "_Float64x"
                    | "__float128"
                    | "__fp16"
                    | "__bf16"
                    | "__ibm128"
                    | "__m64"
                    | "__declspec"
                    | "static"
                    | "extern"
                    | "typedef"
                    | "inline"
                    | "__inline"
                    | "__inline__"
                    | "register"
                    | "auto"
                    | "_Noreturn"
                    | "_Thread_local"
                    | "__thread"
                    | "__forceinline"
            )
    }

    // ----- attributes

    /// Reads any number of `__attribute__((...))`, `__declspec(...)` and `[[...]]`.
    fn attributes(&mut self, into: &mut Attributes) -> Parsed<()> {
        loop {
            match self.peek() {
                "__attribute__" | "__attribute" => {
                    self.at += 1;
                    self.expect("(")?;
                    self.expect("(")?;
                    while !self.done() && self.peek() != ")" {
                        self.attribute(into)?;
                        self.eat(",");
                    }
                    self.expect(")")?;
                    self.expect(")")?;
                }
                "__declspec" | "_declspec" => {
                    self.at += 1;
                    self.expect("(")?;
                    while !self.done() && self.peek() != ")" {
                        self.attribute(into)?;
                        self.eat(",");
                    }
                    self.expect(")")?;
                }
                "[" if self.peek_at(1) == "[" => self.skip_group(),
                c if is_convention(c) => {
                    into.convention = Some(c.trim_start_matches('_').to_string());
                    self.at += 1;
                }
                _ => return Ok(()),
            }
        }
    }

    fn attribute(&mut self, into: &mut Attributes) -> Parsed<()> {
        if self.peek_kind() != Some(Kind::Ident) {
            return Err(format!("malformed attribute at `{}`", self.peek()));
        }
        let raw = self.next();
        let name = raw.trim_start_matches("__").trim_end_matches("__");
        match name {
            "packed" => into.packed = true,
            "aligned" | "align" => {
                let n = if self.eat("(") {
                    let v = self.constant()?;
                    self.expect(")")?;
                    v as u64
                } else {
                    16
                };
                into.aligned = into.aligned.max(Some(n));
                return Ok(());
            }
            "mode" => {
                self.expect("(")?;
                into.mode = Some(self.next().trim_matches('_').to_string());
                self.expect(")")?;
                return Ok(());
            }
            "vector_size" => {
                self.expect("(")?;
                into.vector = Some(self.constant()? as u64);
                self.expect(")")?;
                return Ok(());
            }
            "cdecl" | "stdcall" | "fastcall" | "ms_abi" | "sysv_abi" | "vectorcall" => {
                into.convention = Some(name.to_string());
            }
            _ if HARMLESS.contains(&name) => {}
            _ => {
                let (file, line) = self.position();
                self.unit
                    .unknown
                    .push(format!("{file}:{line}: unknown attribute `{name}`"));
            }
        }
        if self.peek() == "(" {
            self.skip_group();
        }
        Ok(())
    }

    // ----- specifiers

    fn specifiers(&mut self) -> Parsed<Specifiers> {
        let mut s = Specifiers::default();
        let (mut longs, mut short, mut signedness, mut complex) = (0, false, None, false);
        let mut basic: Option<&str> = None;
        let mut bit_int: Option<u32> = None;
        loop {
            let word = self.peek();
            match word {
                "typedef" => s.typedef = true,
                "static" => s.internal = true,
                "extern" | "register" | "auto" | "__extension__" | "_Noreturn" => {}
                "inline" | "__inline" | "__inline__" | "__forceinline" => s.inline = true,
                "_Thread_local" | "__thread" | "thread_local" => s.thread_local = true,
                "long" => longs += 1,
                "short" => short = true,
                "signed" | "__signed" | "__signed__" => signedness = Some(true),
                "unsigned" => signedness = Some(false),
                "_Complex" | "__complex__" => complex = true,
                "void" | "char" | "int" | "float" | "double" | "_Bool" | "bool" | "__int8"
                | "__int16" | "__int32" | "__int64" | "__int128" | "_Float16" | "_Float32"
                | "_Float64" | "_Float128" | "_Float32x" | "_Float64x" | "__float128"
                | "__fp16" | "__bf16" | "__ibm128" => basic = Some(word),
                "_BitInt" => {
                    self.at += 1;
                    self.expect("(")?;
                    let n = self.constant()?;
                    self.expect(")")?;
                    bit_int = Some(
                        u32::try_from(n)
                            .ok()
                            .filter(|n| (1..=65535).contains(n))
                            .ok_or("a `_BitInt` of no size C allows")?,
                    );
                    continue;
                }
                "struct" | "union" => {
                    self.at += 1;
                    s.ty = Some(self.record(word == "union", &mut s.attributes)?);
                    continue;
                }
                "enum" => {
                    self.at += 1;
                    s.ty = Some(self.enumeration()?);
                    continue;
                }
                "typeof" | "__typeof__" | "__typeof" | "__typeof_unqual__" => {
                    self.at += 1;
                    self.expect("(")?;
                    let ty = if self.starts_type(self.peek()) {
                        self.type_name()?
                    } else {
                        self.expression()?.ty
                    };
                    self.expect(")")?;
                    s.ty = Some(ty);
                    continue;
                }
                // An atomic number has the layout of the plain one; `std.ffi` has the operations.
                "_Atomic" => {
                    self.at += 1;
                    let structure = matches!(self.peek(), "struct" | "union");
                    let mut atomic_record = structure;
                    if self.eat("(") {
                        let ty = self.type_name()?;
                        atomic_record = matches!(ty.resolved(), Type::Record(_));
                        s.ty = Some(ty);
                        self.expect(")")?;
                    }
                    if atomic_record {
                        let (file, line) = self.position();
                        self.unit
                            .unknown
                            .push(format!("{file}:{line}: an `_Atomic` struct"));
                    }
                    continue;
                }
                "_Alignas" | "alignas" => {
                    self.at += 1;
                    self.expect("(")?;
                    let n = if self.starts_type(self.peek()) {
                        let t = self.type_name()?;
                        layout::of(&self.unit, &t, self.target)?.align
                    } else {
                        self.constant()? as u64
                    };
                    self.expect(")")?;
                    s.attributes.aligned = s.attributes.aligned.max(Some(n));
                    continue;
                }
                "__attribute__" | "__attribute" | "__declspec" | "_declspec" => {
                    self.attributes(&mut s.attributes)?;
                    continue;
                }
                "[" if self.peek_at(1) == "[" => {
                    self.skip_group();
                    continue;
                }
                w if is_qualifier(w) => {}
                w if is_convention(w) => {
                    s.attributes.convention = Some(w.trim_start_matches('_').to_string())
                }
                w => {
                    let named = s.ty.is_none()
                        && basic.is_none()
                        && longs == 0
                        && !short
                        && signedness.is_none();
                    match self.lookup(w) {
                        Some(Name::Typedef(t)) if named => {
                            s.ty = Some(t.clone());
                            self.at += 1;
                            continue;
                        }
                        _ => break,
                    }
                }
            }
            self.at += 1;
        }
        if let Some(n) = bit_int {
            s.ty = Some(self.bit_int(n, signedness != Some(false)));
        }
        if s.ty.is_none() {
            let unsigned = signedness == Some(false);
            let int = |signed, plain| Type::Int(if unsigned { plain } else { signed });
            s.ty = Some(match basic {
                Some("void") => Type::Void,
                Some("_Bool" | "bool") => Type::Bool,
                Some("char" | "__int8") => Type::Int(match signedness {
                    Some(true) => Int::SChar,
                    Some(false) => Int::UChar,
                    None => Int::Char,
                }),
                Some("__int16") => int(Int::Short, Int::UShort),
                Some("__int32") => int(Int::Int, Int::UInt),
                Some("__int64") => int(Int::LongLong, Int::ULongLong),
                Some("__int128") => int(Int::Int128, Int::UInt128),
                Some("float" | "_Float32") => Type::Float(Float::Float),
                Some("double") if longs > 0 => Type::Float(Float::LongDouble),
                Some("double" | "_Float64" | "_Float32x") => Type::Float(Float::Double),
                Some("_Float64x") => Type::Float(Float::LongDouble),
                Some("_Float128" | "__float128" | "__ibm128") => Type::Float(Float::Float128),
                Some("_Float16" | "__fp16" | "__bf16") => Type::Float(Float::Half),
                _ if short => int(Int::Short, Int::UShort),
                _ if longs >= 2 => int(Int::LongLong, Int::ULongLong),
                _ if longs == 1 => int(Int::Long, Int::ULong),
                Some("int") => int(Int::Int, Int::UInt),
                None if signedness.is_some() => int(Int::Int, Int::UInt),
                None if complex => Type::Float(Float::Double),
                // Nothing that names a type.
                _ => return Ok(s),
            });
        }
        if complex {
            if let Some(Type::Float(f)) = s.ty {
                s.ty = Some(Type::Complex(f));
            }
        }
        Ok(s)
    }

    /// `_BitInt(n)`. Up to 64 bits it is the integer that holds it, under its C name. A wider one is a struct of
    /// 64-bit words, which has the same layout and crosses a call the same way.
    fn bit_int(&mut self, n: u32, signed: bool) -> Type {
        let sign = if signed { "" } else { "unsigned " };
        let name = format!("{sign}_BitInt({n})");
        if n <= 64 {
            let (s, u) = match n {
                0..=8 => (Int::SChar, Int::UChar),
                9..=16 => (Int::Short, Int::UShort),
                17..=32 => (Int::Int, Int::UInt),
                _ => (Int::LongLong, Int::ULongLong),
            };
            let kind = Type::Int(if signed { s } else { u });
            return Type::Named(name, Box::new(kind), None);
        }
        if let Some(t) = self.tags.get(&name) {
            return t.clone();
        }
        // AArch64 aligns them to 16 bytes, x86-64 to 8.
        let wide_align = self.target.arch == Arch::Aarch64;
        let mut words = u64::from(n.div_ceil(64));
        if wide_align {
            words = words.next_multiple_of(2);
        }
        let (file, line) = self.position();
        let id = self.unit.records.len();
        let word = Type::Int(Int::ULongLong);
        self.unit.records.push(Record {
            tag: Some(format!("{}bitint{n}", if signed { "" } else { "u" })),
            complete: true,
            align: wide_align.then_some(16),
            fields: vec![Field {
                name: Some("words".into()),
                ty: Type::Array(Box::new(word), Some(words)),
                bits: None,
                align: None,
                packed: false,
            }],
            file,
            line,
            ..Record::default()
        });
        self.tags.insert(name, Type::Record(id));
        Type::Record(id)
    }

    fn record(&mut self, union: bool, outer: &mut Attributes) -> Parsed<Type> {
        let mut a = Attributes::default();
        self.attributes(&mut a)?;
        let tag = (self.peek_kind() == Some(Kind::Ident)).then(|| self.next().to_string());
        let defining = self.peek() == "{";
        let known = tag.as_ref().and_then(|t| self.tags.get(t)).cloned();
        let id = match known {
            Some(Type::Record(id)) => id,
            _ => {
                let (file, line) = self.position();
                let id = self.unit.records.len();
                self.unit.records.push(Record {
                    tag: tag.clone(),
                    union,
                    file,
                    line,
                    ..Record::default()
                });
                if let Some(t) = &tag {
                    self.tags.insert(t.clone(), Type::Record(id));
                }
                id
            }
        };
        if !defining {
            merge(outer, &a);
            return Ok(Type::Record(id));
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("structs are nested too deeply".into());
        }
        self.at += 1;
        let pack = self.pack;
        let mut fields = Vec::new();
        while !self.eat("}") {
            if self.done() {
                return Err("a struct has no `}`".into());
            }
            if self.pragma() || self.eat(";") {
                continue;
            }
            self.field(&mut fields)?;
        }
        self.depth -= 1;
        // Attributes right after the brace belong to the struct.
        self.attributes(&mut a)?;
        let (file, line) = (self.unit.records[id].file, self.unit.records[id].line);
        let r = &mut self.unit.records[id];
        r.complete = true;
        r.fields = fields;
        r.packed = a.packed || outer.packed;
        r.align = a.aligned;
        r.pack = pack;
        r.file = file;
        r.line = line;
        outer.packed = false;
        Ok(Type::Record(id))
    }

    fn field(&mut self, fields: &mut Vec<Field>) -> Parsed<()> {
        if matches!(self.peek(), "_Static_assert" | "static_assert") {
            self.at += 1;
            self.skip_group();
            return self.expect(";");
        }
        let spec = self.specifiers()?;
        let Some(base) = spec.ty.clone() else {
            return Err(format!("expected a field type, found `{}`", self.peek()));
        };
        if self.eat(";") {
            // An anonymous struct or union; a tag alone declares nothing.
            if let Type::Record(id) = base.resolved() {
                if self.unit.records[*id].tag.is_none() || self.target.os == Os::Windows {
                    let a = spec.attributes;
                    fields.push(Field {
                        name: None,
                        ty: base,
                        bits: None,
                        align: a.aligned,
                        packed: a.packed,
                    });
                }
            }
            return Ok(());
        }
        loop {
            let (name, ty, attributes) = if self.peek() == ":" {
                (None, base.clone(), spec.attributes.clone())
            } else {
                let mut d = self.declarator()?;
                let mut a = spec.attributes.clone();
                merge(&mut a, &d.attributes);
                let ty = self.build(base.clone(), std::mem::take(&mut d.wraps), &a)?;
                (d.name, ty, a)
            };
            let mut after = attributes;
            let bits = if self.eat(":") {
                Some(self.constant()?.clamp(0, 1024) as u32)
            } else {
                None
            };
            self.attributes(&mut after)?;
            fields.push(Field {
                name,
                ty,
                bits,
                align: after.aligned,
                packed: after.packed,
            });
            if !self.eat(",") {
                return self.expect(";");
            }
        }
    }

    fn enumeration(&mut self) -> Parsed<Type> {
        let mut a = Attributes::default();
        self.attributes(&mut a)?;
        let tag = (self.peek_kind() == Some(Kind::Ident)).then(|| self.next().to_string());
        let underlying = if self.eat(":") {
            self.specifiers()?.ty
        } else {
            None
        };
        let known = tag.as_ref().and_then(|t| self.tags.get(t)).cloned();
        let id = match known {
            Some(Type::Enum(id)) => id,
            _ => {
                let (file, line) = self.position();
                let id = self.unit.enums.len();
                self.unit.enums.push(Enum {
                    tag: tag.clone(),
                    file,
                    line,
                    ..Enum::default()
                });
                if let Some(t) = &tag {
                    self.tags.insert(t.clone(), Type::Enum(id));
                }
                id
            }
        };
        if underlying.is_some() {
            self.unit.enums[id].underlying = underlying;
        }
        if !self.eat("{") {
            return Ok(Type::Enum(id));
        }
        let mut values = Vec::new();
        let mut next = 0i128;
        while !self.eat("}") {
            if self.peek_kind() != Some(Kind::Ident) {
                return Err(format!("expected an enumerator, found `{}`", self.peek()));
            }
            let name = self.next().to_string();
            self.attributes(&mut a)?;
            if self.eat("=") {
                next = self.constant()?;
            }
            // MSVC's enumerators are `int`.
            if self.target.os == Os::Windows && self.unit.enums[id].underlying.is_none() {
                next = i128::from(next as i32);
            }
            self.define(&name, Name::Constant(next));
            values.push((name, next));
            next = next.wrapping_add(1);
            self.eat(",");
        }
        self.attributes(&mut a)?;
        let e = &mut self.unit.enums[id];
        e.values = values;
        e.complete = true;
        e.packed = a.packed;
        Ok(Type::Enum(id))
    }

    // ----- declarators

    fn declarator(&mut self) -> Parsed<Declarator> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("a declarator is nested too deeply".into());
        }
        let mut d = Declarator {
            name: None,
            wraps: Vec::new(),
            attributes: Attributes::default(),
            symbol: None,
        };
        let mut pointers = 0;
        loop {
            self.attributes(&mut d.attributes)?;
            if self.eat("*") || self.eat("^") {
                pointers += 1;
            } else if is_qualifier(self.peek()) || self.peek() == "_Atomic" {
                self.at += 1;
            } else {
                break;
            }
        }
        // The direct declarator: a name, or a declarator in parentheses.
        let mut inner = None;
        if self.peek() == "(" && self.parenthesised_declarator() {
            self.at += 1;
            let i = self.declarator()?;
            self.expect(")")?;
            inner = Some(i);
        } else if self.peek_kind() == Some(Kind::Ident)
            && !matches!(self.peek(), "__asm__" | "__asm" | "asm")
        {
            d.name = Some(self.next().to_string());
        }
        // Suffixes.
        let mut suffixes = Vec::new();
        loop {
            self.attributes(&mut d.attributes)?;
            if self.peek() == "[" && self.peek_at(1) != "[" {
                self.at += 1;
                while matches!(
                    self.peek(),
                    "static"
                        | "const"
                        | "restrict"
                        | "volatile"
                        | "__restrict"
                        | "__restrict__"
                        | "*"
                ) && self.peek_at(1) != ")"
                {
                    self.at += 1;
                }
                let len = if self.peek() == "]" {
                    None
                } else {
                    let start = self.at;
                    match self.constant() {
                        Ok(v) => Some(u64::try_from(v).map_err(|_| "an array of negative length")?),
                        // A length that names a parameter: only the pointer matters.
                        Err(_) => {
                            self.at = start;
                            while !self.done() && self.peek() != "]" {
                                if matches!(self.peek(), "(" | "[") {
                                    self.skip_group();
                                } else {
                                    self.at += 1;
                                }
                            }
                            None
                        }
                    }
                };
                self.expect("]")?;
                suffixes.push(Wrap::Array(len));
            } else if self.peek() == "(" {
                self.at += 1;
                let (params, variadic, prototype) = self.parameters()?;
                suffixes.push(Wrap::Function(params, variadic, prototype));
            } else if matches!(self.peek(), "__asm__" | "__asm" | "asm") {
                self.at += 1;
                self.expect("(")?;
                let mut s = String::new();
                while self.peek_kind() == Some(Kind::Str) {
                    s.push_str(self.next().trim_matches('"'));
                }
                self.expect(")")?;
                d.symbol = Some(s);
            } else {
                break;
            }
        }
        // Outermost first: what is inside the parentheses, then the suffixes, then the pointers.
        if let Some(i) = inner {
            d.name = i.name;
            d.symbol = d.symbol.or(i.symbol);
            merge(&mut d.attributes, &i.attributes);
            d.wraps = i.wraps;
        }
        d.wraps.extend(suffixes);
        d.wraps.extend((0..pointers).map(|_| Wrap::Pointer));
        self.depth -= 1;
        Ok(d)
    }

    /// Whether a `(` starts a parenthesised declarator and not a parameter list.
    fn parenthesised_declarator(&self) -> bool {
        let next = self.peek_at(1);
        matches!(next, "*" | "^" | "(" | "[" | "__attribute__" | "__declspec")
            || is_convention(next)
            || (self
                .tokens
                .get(self.at + 1)
                .is_some_and(|t| t.kind == Kind::Ident)
                && !self.starts_type(next))
    }

    fn parameters(&mut self) -> Parsed<(Vec<Param>, bool, bool)> {
        let mut params = Vec::new();
        if self.eat(")") {
            return Ok((params, false, false));
        }
        let mut variadic = false;
        self.scopes.push(HashMap::new());
        loop {
            if self.eat("...") {
                variadic = true;
            } else if self.peek_kind() == Some(Kind::Ident)
                && !self.starts_type(self.peek())
                && matches!(self.peek_at(1), "," | ")")
            {
                // An old-style name without a type.
                params.push(Param {
                    name: Some(self.next().to_string()),
                    ty: Type::Int(Int::Int),
                    const_data: false,
                });
            } else {
                let start = self.at;
                let spec = self.specifiers()?;
                let Some(base) = spec.ty.clone() else {
                    return Err(format!(
                        "expected a parameter type, found `{}`",
                        self.peek()
                    ));
                };
                let mut d = self.declarator()?;
                let mut a = spec.attributes.clone();
                merge(&mut a, &d.attributes);
                let mut ty = self.build(base, std::mem::take(&mut d.wraps), &a)?;
                // Arrays and functions are passed as pointers.
                ty = match ty.resolved() {
                    Type::Array(elem, _) => Type::Pointer(elem.clone()),
                    Type::Function(_) => Type::Pointer(Box::new(ty)),
                    _ => ty,
                };
                if let Some(n) = &d.name {
                    self.define(n, Name::Object(ty.clone()));
                }
                let const_data = self.tokens[start..self.at]
                    .iter()
                    .map(|t| &*t.text)
                    .take_while(|t| *t != "*")
                    .any(|t| t == "const");
                params.push(Param {
                    name: d.name,
                    ty,
                    const_data,
                });
            }
            if !self.eat(",") {
                break;
            }
        }
        self.scopes.pop();
        self.expect(")")?;
        if params.len() == 1 && params[0].name.is_none() && params[0].ty.resolved() == &Type::Void {
            params.clear();
        }
        Ok((params, variadic, true))
    }

    fn build(&mut self, mut ty: Type, wraps: Vec<Wrap>, a: &Attributes) -> Parsed<Type> {
        if let Some(mode) = &a.mode {
            ty = with_mode(&ty, mode, self.target)?;
        }
        if let Some(size) = a.vector {
            // The attribute applies to the element, inside any pointer or array.
            ty = Type::Vector(Box::new(ty), size);
        }
        for w in wraps.into_iter().rev() {
            ty = match w {
                Wrap::Pointer => Type::Pointer(Box::new(ty)),
                Wrap::Array(n) => Type::Array(Box::new(ty), n),
                Wrap::Function(params, variadic, prototype) => {
                    Type::Function(Box::new(Signature {
                        result: ty,
                        params,
                        variadic,
                        prototype,
                        convention: a.convention.clone(),
                    }))
                }
            };
        }
        Ok(ty)
    }

    /// A type as written in a cast or `sizeof`.
    pub fn type_name(&mut self) -> Parsed<Type> {
        let spec = self.specifiers()?;
        let Some(base) = spec.ty.clone() else {
            return Err(format!("expected a type, found `{}`", self.peek()));
        };
        let mut d = self.declarator()?;
        let mut a = spec.attributes;
        merge(&mut a, &d.attributes);
        self.build(base, std::mem::take(&mut d.wraps), &a)
    }
}

fn merge(into: &mut Attributes, from: &Attributes) {
    into.packed |= from.packed;
    into.aligned = into.aligned.max(from.aligned);
    into.mode = from.mode.clone().or(into.mode.take());
    into.vector = from.vector.or(into.vector);
    into.convention = from.convention.clone().or(into.convention.take());
}

/// `__attribute__((mode(..)))` changes the width of an integer or float.
fn with_mode(ty: &Type, mode: &str, t: Target) -> Parsed<Type> {
    let unsigned = matches!(ty.resolved(), Type::Int(k) if !layout::signed(*k, t));
    let pick = |s, u| Type::Int(if unsigned { u } else { s });
    Ok(match mode {
        "QI" | "byte" => pick(Int::SChar, Int::UChar),
        "HI" => pick(Int::Short, Int::UShort),
        "SI" => pick(Int::Int, Int::UInt),
        "DI" | "word" | "pointer" | "unwind_word" => {
            if t.os == Os::Windows {
                pick(Int::LongLong, Int::ULongLong)
            } else {
                pick(Int::Long, Int::ULong)
            }
        }
        "TI" => pick(Int::Int128, Int::UInt128),
        "SF" => Type::Float(Float::Float),
        "DF" => Type::Float(Float::Double),
        "XF" => Type::Float(Float::LongDouble),
        "TF" | "KF" => Type::Float(Float::Float128),
        "SC" => Type::Complex(Float::Float),
        "DC" => Type::Complex(Float::Double),
        "XC" => Type::Complex(Float::LongDouble),
        "TC" | "KC" => Type::Complex(Float::Float128),
        other => return Err(format!("unknown machine mode `{other}`")),
    })
}

#[cfg(test)]
mod tests {
    use super::super::lex::lex;
    use super::super::target::{Arch, Os, Target};
    use super::*;

    const LINUX: Target = Target {
        os: Os::Linux,
        arch: Arch::X86_64,
        gnu: false,
    };

    fn read(source: &str) -> Unit {
        Parser::new(&lex(source, 0), LINUX).parse()
    }

    #[test]
    fn declarators_read_inside_out() {
        let u = read(
            "int (*(*f)(int, char *const *))[3]; void (*signal(int sig, void (*h)(int)))(int);",
        );
        assert!(u.unknown.is_empty(), "{:?}", u.unknown);
        assert_eq!(u.decls.len(), 2);
        let DeclKind::Variable {
            ty: Type::Pointer(p),
            ..
        } = &u.decls[0].kind
        else {
            panic!("{:?}", u.decls[0])
        };
        let Type::Function(s) = &**p else { panic!() };
        assert_eq!(s.params.len(), 2);
        assert!(matches!(&s.result, Type::Pointer(a) if matches!(**a, Type::Array(_, Some(3)))));
        assert!(matches!(&u.decls[1].kind, DeclKind::Function { .. }));
    }

    #[test]
    fn constants_follow_c_types() {
        let u = read("enum { A = sizeof(int) << 2, B = -1u > 0, C = (char)257, D = sizeof(long) == 8 ? 7 : 1/0, E };");
        let v: Vec<i128> = u.enums[0].values.iter().map(|v| v.1).collect();
        assert_eq!(v, [16, 1, 1, 7, 8]);
    }

    #[test]
    fn what_cannot_be_read_is_listed_and_the_rest_kept() {
        let u = read("int a; nonsense here ; int b(void) { return (1); } int c;");
        assert_eq!(
            u.decls.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert_eq!(u.unknown.len(), 1);
    }

    #[test]
    fn never_panics_on_damaged_input() {
        let text = "typedef struct s { int x : 3; union { char c[sizeof(struct s *)]; }; } t __attribute__((aligned(8))); enum e { Q = (t *)0 != 0 }; int (*f(t, ...))[];";
        for i in 0..text.len() {
            for j in [i + 1, i + 7, text.len()] {
                let _ = read(&format!("{}{}", &text[..i], &text[j.min(text.len())..]));
            }
        }
        let _ = read(&"(".repeat(100_000));
        let _ = read(&format!(
            "int {}x{};",
            "(*".repeat(50_000),
            ")".repeat(50_000)
        ));
        let _ = read(&format!("enum {{ A = {}1 }};", "-".repeat(100_000)));
    }
}
