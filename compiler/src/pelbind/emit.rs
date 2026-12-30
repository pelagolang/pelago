//! C declarations as Pelago source.
//!
//! What is asked for is what the named headers declare (and any `--allow` prefix), plus the types that needs. A
//! declaration that Pelago cannot express is left out whole and listed with its reason at the end of the file.

mod translate;

use super::ctype::*;
use super::layout::{self, RecordLayout};
use super::target::{Os, Target};
use crate::keyword::{Keyword, Strength};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
pub use translate::Inline;

/// A `#define` that came to a constant.
pub struct Constant {
    pub name: String,
    pub value: Literal,
}

pub enum Literal {
    Int(Int, i128),
    Float(Float, f64),
    Text(String),
}

/// What to include.
#[derive(Default)]
pub struct Selection {
    /// The files whose declarations were asked for.
    pub files: HashSet<u32>,
    pub allow: Vec<String>,
    pub link: Vec<String>,
    /// The function-like macros to translate.
    pub macros: Vec<String>,
}

pub struct Output {
    pub source: String,
    /// `name: reason`, in the order met.
    pub skipped: Vec<String>,
    /// The functions bound, for the wrappers.
    pub bound: Vec<Bound>,
    /// The names of the constants written.
    pub constants: Vec<String>,
}

type Mapped<T> = Result<T, String>;

struct Emitter<'a> {
    unit: &'a Unit,
    target: Target,
    /// Names already taken at the top level.
    taken: HashSet<String>,
    /// Typedef names that are declared in the output.
    aliases: HashMap<String, String>,
    records: HashMap<usize, Mapped<String>>,
    enums: HashMap<usize, String>,
    /// Records by-value crossing is refused for: padding written as fields would mislead the call.
    by_address: HashSet<usize>,
    bound: Vec<Bound>,
    types: Vec<String>,
    helpers: Vec<String>,
    checks: Vec<String>,
    uses_ffi: bool,
    skipped: Vec<String>,
    /// The functions written in headers, by name.
    inlines: &'a HashMap<String, Inline>,
    /// Those already translated; `None` while one is being translated.
    translated: HashMap<String, Option<Mapped<bool>>>,
    /// The helpers that convert between integer types, by what they are for.
    conversions: HashMap<String, String>,
    functions: Vec<String>,
    /// External functions that translated bodies call.
    needed: BTreeSet<String>,
}

/// A C name as a Pelago one, or `None` when it cannot be written.
fn spell(name: &str) -> Option<String> {
    if name.is_empty() || !name.chars().all(|c| c == '_' || c.is_alphanumeric()) {
        return None;
    }
    let reserved = Keyword::from_ident(name).is_some_and(|k| k.strength() == Strength::Hard)
        || name == "_"
        || matches!(
            name,
            "int"
                | "float"
                | "bool"
                | "char"
                | "str"
                | "string"
                | "ptr"
                | "void"
                | "byte"
                | "never"
        )
        || ["int", "uint", "float"].iter().any(|p| {
            name.strip_prefix(p)
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        });
    Some(if reserved {
        format!("{name}_")
    } else {
        name.to_string()
    })
}

/// The `stdint.h` names that are Pelago types under another spelling.
fn standard_alias(name: &str) -> Option<(&'static str, bool)> {
    Some(match name {
        "int8_t" => ("int8", false),
        "int16_t" => ("int16", false),
        "int32_t" => ("int32", false),
        "int64_t" => ("int64", false),
        "uint8_t" => ("uint8", false),
        "uint16_t" => ("uint16", false),
        "uint32_t" => ("uint32", false),
        "uint64_t" => ("uint64", false),
        "size_t" => ("ffi.csize", true),
        "ssize_t" => ("ffi.cssize", true),
        _ => return None,
    })
}

fn is_function_pointer(t: &Type) -> Option<&Signature> {
    let Type::Pointer(p) = t.resolved() else {
        return None;
    };
    match p.resolved() {
        Type::Function(s) => Some(s),
        _ => None,
    }
}

/// The C spelling of a type, for doc comments.
fn c_type(unit: &Unit, t: &Type, inner: String) -> String {
    let with = |base: &str| {
        if inner.is_empty() {
            base.to_string()
        } else {
            format!("{base} {inner}")
        }
    };
    match t {
        Type::Void => with("void"),
        Type::Bool => with("_Bool"),
        Type::Int(k) => with(match k {
            Int::Char => "char",
            Int::SChar => "signed char",
            Int::UChar => "unsigned char",
            Int::Short => "short",
            Int::UShort => "unsigned short",
            Int::Int => "int",
            Int::UInt => "unsigned",
            Int::Long => "long",
            Int::ULong => "unsigned long",
            Int::LongLong => "long long",
            Int::ULongLong => "unsigned long long",
            Int::Int128 => "__int128",
            Int::UInt128 => "unsigned __int128",
        }),
        Type::Float(f) | Type::Complex(f) => {
            let base = match f {
                Float::Half => "_Float16",
                Float::Float => "float",
                Float::Double => "double",
                Float::LongDouble => "long double",
                Float::Float128 => "__float128",
            };
            if matches!(t, Type::Complex(_)) {
                with(&format!("{base} _Complex"))
            } else {
                with(base)
            }
        }
        Type::Pointer(p) => match p.as_ref() {
            Type::Function(_) | Type::Array(..) => c_type(unit, p, format!("(*{inner})")),
            _ => c_type(unit, p, format!("*{inner}")),
        },
        Type::Array(e, n) => c_type(
            unit,
            e,
            format!("{inner}[{}]", n.map_or(String::new(), |n| n.to_string())),
        ),
        Type::Function(s) => {
            let mut params: Vec<String> = s
                .params
                .iter()
                .map(|p| c_type(unit, &p.ty, String::new()))
                .collect();
            if s.variadic {
                params.push("...".into());
            }
            if params.is_empty() && s.prototype {
                params.push("void".into());
            }
            c_type(unit, &s.result, format!("{inner}({})", params.join(", ")))
        }
        Type::Record(id) => {
            let r = &unit.records[*id];
            let kind = if r.union { "union" } else { "struct" };
            match (&r.tag, &r.alias) {
                (Some(tag), _) => with(&format!("{kind} {tag}")),
                (None, Some(a)) => with(a),
                (None, None) => with(kind),
            }
        }
        Type::Enum(id) => {
            let e = &unit.enums[*id];
            match (&e.tag, &e.alias) {
                (Some(tag), _) => with(&format!("enum {tag}")),
                (None, Some(a)) => with(a),
                (None, None) => with("enum"),
            }
        }
        Type::Vector(e, n) => with(&format!("{} __vector({n})", c_type(unit, e, String::new()))),
        Type::Named(n, ..) => with(n),
        Type::VaList => with("va_list"),
    }
}

impl<'a> Emitter<'a> {
    fn ffi(&mut self, name: &str) -> String {
        self.uses_ffi = true;
        format!("ffi.{name}")
    }

    fn claim(&mut self, wanted: &str) -> String {
        let mut name = wanted.to_string();
        let mut n = 1;
        while !self.taken.insert(name.clone()) {
            n += 1;
            name = if n == 2 {
                format!("{wanted}_t")
            } else {
                format!("{wanted}_{n}")
            };
        }
        name
    }

    fn integer(&mut self, k: Int) -> String {
        match k {
            Int::Char => self.ffi("cchar"),
            Int::SChar => "int8".into(),
            Int::UChar => self.ffi("cuchar"),
            Int::Short => self.ffi("cshort"),
            Int::UShort => self.ffi("cushort"),
            Int::Int => self.ffi("cint"),
            Int::UInt => self.ffi("cuint"),
            Int::Long => self.ffi("clong"),
            Int::ULong => self.ffi("culong"),
            Int::LongLong => self.ffi("clonglong"),
            Int::ULongLong => self.ffi("culonglong"),
            Int::Int128 => "int128".into(),
            Int::UInt128 => "uint128".into(),
        }
    }

    /// The type of a parameter or result (`field` false) or of a struct field.
    fn map(&mut self, t: &Type, field: bool) -> Mapped<String> {
        match t {
            Type::Void => Err("`void` as a value".into()),
            Type::Bool => Ok("bool".into()),
            Type::Int(Int::Int128 | Int::UInt128) if field => {
                Err("a 128-bit integer in a struct".into())
            }
            Type::Int(k) => Ok(self.integer(*k)),
            Type::Float(Float::Float) => Ok("float32".into()),
            Type::Float(Float::Double) => Ok("float".into()),
            Type::Float(Float::Half) => Err("a 16-bit float".into()),
            Type::Float(_) if field => Err("a `long double` or 128-bit float in a struct".into()),
            Type::Float(Float::LongDouble) => Ok(self.ffi("clongdouble")),
            Type::Float(Float::Float128) => Ok("float128".into()),
            Type::Complex(f) => {
                let (name, part) = match f {
                    Float::Float => ("complex_float", "float32"),
                    Float::Double => ("complex_double", "float"),
                    _ => return Err("a complex `long double`".into()),
                };
                if self.taken.insert(name.into()) {
                    self.types.push(format!(
                        "@c pub struct {name} {{\n    pub re: {part}\n    pub im: {part}\n}}"
                    ));
                }
                Ok(name.into())
            }
            Type::Pointer(_) => match is_function_pointer(t) {
                Some(s) => Ok(self.function_type(s).unwrap_or_else(|_| "ptr".into())),
                None => Ok("ptr".into()),
            },
            Type::VaList => Ok("ptr".into()),
            Type::Array(elem, Some(n)) if field && *n > 0 => {
                Ok(format!("[{}; {n}]", self.map(elem, true)?))
            }
            Type::Array(..) => Err("an array of no or unknown length".into()),
            Type::Function(_) => Err("a function as a value".into()),
            Type::Record(id) => self.record(*id),
            Type::Enum(id) => Ok(self.enumeration(*id)),
            Type::Vector(..) => Err("a vector type".into()),
            Type::Named(name, inner, _) => {
                if let Some((alias, ffi)) = standard_alias(name) {
                    self.uses_ffi |= ffi;
                    return Ok(alias.into());
                }
                match self.aliases.get(name) {
                    Some(a) => Ok(a.clone()),
                    None => self.map(inner, field),
                }
            }
        }
    }

    fn function_type(&mut self, s: &Signature) -> Mapped<String> {
        if s.variadic || !s.prototype {
            return Err("a variadic or unprototyped function pointer".into());
        }
        let mut params = Vec::new();
        for p in &s.params {
            self.passable(&p.ty)?;
            params.push(self.map(&p.ty, false)?);
        }
        let result = if s.result.resolved() == &Type::Void {
            String::new()
        } else {
            self.passable(&s.result)?;
            format!(" -> {}", self.map(&s.result, false)?)
        };
        Ok(format!("ext \"C\" fn({}){result}", params.join(", ")))
    }

    /// Whether a value of this type may cross a call by value.
    fn passable(&mut self, t: &Type) -> Mapped<()> {
        if let Type::Record(id) = t.resolved() {
            self.record(*id)?;
            if self.by_address.contains(id) {
                return Err(
                    "passes by value a struct whose padding the call would take for data".into(),
                );
            }
        }
        Ok(())
    }

    fn enumeration(&mut self, id: usize) -> String {
        if let Some(n) = self.enums.get(&id) {
            return n.clone();
        }
        let unit = self.unit;
        let e = &unit.enums[id];
        let size = e
            .underlying
            .as_ref()
            .and_then(|u| layout::of(unit, u, self.target).ok())
            .map_or_else(
                || layout::enum_size(&e.values, e.packed, self.target),
                |l| l.size,
            );
        let negative = e.values.iter().any(|v| v.1 < 0);
        let unsigned = !negative && self.target.os != Os::Windows;
        let base = format!("{}int{}", if unsigned { "u" } else { "" }, size * 8);
        let name = e
            .alias
            .as_ref()
            .or(e.tag.as_ref())
            .and_then(|n| spell(n))
            .map(|n| self.claim(&n));
        let ty = match &name {
            Some(n) => {
                self.types.push(format!("pub type {n} = {base}"));
                n.clone()
            }
            None => base,
        };
        self.enums.insert(id, ty.clone());
        for (value_name, v) in &e.values {
            if let Some(n) = spell(value_name) {
                let n = self.claim(&n);
                self.types.push(format!("pub const {n}: {ty} = {v}"));
            }
        }
        ty
    }

    fn record(&mut self, id: usize) -> Mapped<String> {
        if let Some(r) = self.records.get(&id) {
            return r.clone();
        }
        let unit = self.unit;
        let r = &unit.records[id];
        let wanted = r
            .alias
            .as_ref()
            .or(r.tag.as_ref())
            .and_then(|n| spell(n))
            .unwrap_or_else(|| "anonymous".into());
        let name = self.claim(&wanted);
        self.record_as(id, name)
    }

    fn record_as(&mut self, id: usize, name: String) -> Mapped<String> {
        // A struct that holds itself by value cannot exist; this stops a damaged header looping.
        self.records
            .insert(id, Err("a struct that holds itself".into()));
        let result = self.define_record(id, &name).map(|()| name.clone());
        if let Err(e) = &result {
            self.skipped.push(format!("struct {name}: {e}"));
        }
        self.records.insert(id, result.clone());
        result
    }

    fn define_record(&mut self, id: usize, name: &str) -> Mapped<()> {
        let unit = self.unit;
        let r = &unit.records[id];
        if !r.complete {
            return Err("declared but not defined".into());
        }
        let want = layout::record(unit, r, self.target)?;
        let count = r.fields.len();
        let mut fields: Vec<(String, String)> = Vec::new();
        let mut names = HashSet::new();
        let mut flexible = None;
        let mut misleading = false;
        for (i, f) in r.fields.iter().enumerate() {
            if let (Type::Array(elem, None | Some(0)), true) = (f.ty.resolved(), i + 1 == count) {
                flexible = Some((
                    f.name.clone().unwrap_or_else(|| "data".into()),
                    (**elem).clone(),
                    want.places[i].byte(),
                ));
                continue;
            }
            // A zero-length array in the middle takes no room; glibc pads with them on some targets.
            if matches!(f.ty.resolved(), Type::Array(_, Some(0))) {
                continue;
            }
            let mut field = match &f.name {
                Some(n) => spell(n).ok_or("a field name Pelago cannot write")?,
                None if f.bits.is_some() => "_".into(),
                None => format!("anon{i}"),
            };
            while field != "_" && !names.insert(field.clone()) {
                field.push('_');
            }
            // An anonymous or unnamed member type is named after where it is.
            let mut inner = &f.ty;
            while let Type::Array(e, _) = inner {
                inner = e;
            }
            if let Type::Record(child) = inner {
                let c = &unit.records[*child];
                if c.tag.is_none() && c.alias.is_none() && !self.records.contains_key(child) {
                    let child_name = self.claim(&format!("{name}_{field}"));
                    self.record_as(*child, child_name)?;
                }
            }
            let mut ty = match f.ty.resolved() {
                Type::Bool if r.union => "uint8".into(),
                _ => self.map(&f.ty, true)?,
            };
            if let Type::Record(child) = inner.resolved() {
                misleading |= self.by_address.contains(child);
            }
            if let Some(w) = f.bits {
                // A bit field names a sized type, not a C alias.
                ty = match f.ty.resolved() {
                    Type::Bool if !r.union => "bool".into(),
                    Type::Int(k) => {
                        let sign = if layout::signed(*k, self.target) {
                            ""
                        } else {
                            "u"
                        };
                        format!("{sign}int{}", layout::int_size(*k, self.target) * 8)
                    }
                    Type::Enum(_) => {
                        let size = layout::of(unit, &f.ty, self.target)?.size;
                        format!("uint{}", size * 8)
                    }
                    _ => ty,
                };
                ty = format!("{ty} : {w}");
            }
            fields.push((field, ty));
        }
        if fields.is_empty() {
            return Err("a struct with no field Pelago can declare".into());
        }
        let has_bits = r.fields.iter().any(|f| f.bits.is_some());
        let (attributes, padding) = self.reproduce(r, &want, flexible.is_some(), has_bits)?;
        if let Some(padding) = padding {
            // Explicit padding, last first so that the positions hold.
            for (index, bytes) in padding.into_iter().rev() {
                fields.insert(index, (format!("pad{index}_"), format!("[uint8; {bytes}]")));
            }
            // Bytes of padding count as integers. That changes how a call passes the floats beside them,
            // and which registers a 16-byte aligned struct takes.
            misleading |=
                want.layout.align >= 16 || r.fields.iter().any(|f| holds_float(unit, &f.ty));
        }
        if misleading {
            self.by_address.insert(id);
        }
        let union = if r.union { " @union" } else { "" };
        let mut text = format!("@c{union}{attributes} pub struct {name} {{\n");
        for (n, t) in &fields {
            let access = if n == "_" { "" } else { "pub " };
            text.push_str(&format!("    {access}{n}: {t}\n"));
        }
        text.push('}');
        self.types.push(text);
        let size = self.ffi("sizeOf");
        let align = self.ffi("alignOf");
        self.checks
            .push(format!("assert({size}<{name}>() == {})", want.layout.size));
        self.checks.push(format!(
            "assert({align}<{name}>() == {})",
            want.layout.align
        ));
        if let Some((member, elem, offset)) = flexible {
            self.flexible(name, &member, &elem, offset);
        }
        Ok(())
    }

    /// The attributes, and any explicit padding (by field index), that give Pelago the layout C has.
    #[allow(clippy::type_complexity)]
    fn reproduce(
        &mut self,
        r: &Record,
        want: &RecordLayout,
        flexible: bool,
        has_bits: bool,
    ) -> Mapped<(String, Option<Vec<(usize, u64)>>)> {
        let unit = self.unit;
        let align = want.layout.align;
        if !matches!(align, 1 | 2 | 4 | 8 | 16) {
            return Err(format!("an alignment of {align}"));
        }
        let mut plain = r.clone();
        if flexible {
            plain.fields.pop();
        }
        for f in &mut plain.fields {
            f.align = None;
            f.packed = false;
        }
        plain.pack = None;
        let kept = plain.fields.len();
        let same = |p: &Record| {
            layout::record(unit, p, self.target).is_ok_and(|l| {
                l.layout == want.layout
                    && l.places
                        .iter()
                        .zip(&want.places)
                        .take(kept)
                        .all(|(a, b)| a.bit == b.bit)
            })
        };
        // First as C wrote it, then with the whole struct packed or aligned.
        let natural = {
            plain.packed = false;
            plain.align = None;
            layout::record(unit, &plain, self.target)?.layout.align
        };
        for (packed, aligned) in [
            (false, None),
            (false, Some(align)),
            (true, None),
            (true, Some(align)),
        ] {
            plain.packed = packed;
            plain.align = aligned.filter(|a| packed || *a > natural);
            if same(&plain) {
                let mut s = String::new();
                if packed {
                    s.push_str(" @packed");
                }
                if let Some(a) = plain.align {
                    s.push_str(&format!(" @align({a})"));
                }
                return Ok((s, None));
            }
        }
        if has_bits || r.union {
            return Err("a packing that bit fields or a union cannot reproduce".into());
        }
        let mut padding = Vec::new();
        let mut at = 0;
        for (i, (f, place)) in r.fields.iter().zip(&want.places).take(kept).enumerate() {
            let gap = place.byte().checked_sub(at).ok_or("fields that overlap")?;
            if gap > 0 {
                padding.push((i, gap));
            }
            at = place.byte() + layout::of(unit, &f.ty, self.target)?.size;
        }
        if want.layout.size > at {
            padding.push((kept, want.layout.size - at));
        }
        let aligned = if align > 1 {
            format!(" @align({align})")
        } else {
            String::new()
        };
        Ok((format!(" @packed{aligned}"), Some(padding)))
    }

    /// Accessors for a flexible array member.
    fn flexible(&mut self, name: &str, member: &str, elem: &Type, offset: u64) {
        let base = format!("{name}_{member}");
        let data = self.claim(&base);
        self.helpers.push(format!("//~ The start of the flexible array `{member}`.\npub unsafe fn {data}(p: ptr) -> ptr = p + {offset}"));
        let Ok(l) = layout::of(self.unit, elem, self.target) else {
            return;
        };
        let size = l.size;
        let alloc = self.claim(&format!("{base}_alloc_size"));
        self.helpers.push(format!("//~ Bytes to allocate for a `{name}` with `n` elements.\npub fn {alloc}(n: int) -> int = {offset} + n * {size}"));
        if matches!(elem.resolved(), Type::Record(_) | Type::Array(..)) {
            return;
        }
        let Ok(ty) = self.map(elem, true) else {
            return;
        };
        let read = self.ffi("read");
        let write = self.ffi("write");
        let get = self.claim(&format!("{base}_at"));
        let set = self.claim(&format!("{base}_set"));
        self.helpers.push(format!(
            "pub unsafe fn {get}(p: ptr, i: int) -> {ty} = {read}<{ty}>(p, {offset} + i * {size})"
        ));
        self.helpers.push(format!("pub unsafe fn {set}(p: ptr, i: int, v: {ty}) {{\n    {write}<{ty}>(p, {offset} + i * {size}, v)\n}}"));
    }

    /// The attributes of an imported name.
    fn linkage(&self, link: &[String], name: &str, symbol: &str) -> String {
        let mut s = String::new();
        if let Some(l) = link.first() {
            s.push_str(&format!("@link(\"{}\")\n", escape(l)));
        }
        if name != symbol {
            s.push_str(&format!("@symbol(\"{}\")\n", escape(symbol)));
        }
        s
    }

    /// The names C has for a type: its typedef, its tag.
    fn names_of(&self, t: &Type) -> Vec<String> {
        let mut names = Vec::new();
        let mut t = t;
        while let Type::Named(n, inner, _) = t {
            names.push(n.clone());
            t = inner;
        }
        if let Type::Record(id) = t {
            let r = &self.unit.records[*id];
            names.extend(r.tag.clone());
            names.extend(r.alias.clone());
        }
        names
    }

    fn describe(&mut self, t: &Type, ty: String) -> BoundParam {
        let mut out = BoundParam {
            ty,
            ..BoundParam::default()
        };
        // A typedef of a pointer names what it points to as well (`gzFile`).
        if let Type::Pointer(inner) = t.resolved() {
            out.pointee_names = self.names_of(inner);
            out.pointee_names.extend(self.names_of(t));
            match inner.resolved() {
                Type::Int(_) | Type::Float(_) | Type::Bool | Type::Pointer(_) => {
                    out.pointee = self.map(inner, false).ok();
                }
                _ => {}
            }
            if let Type::Pointer(second) = inner.resolved() {
                out.second_names = self.names_of(second);
                out.second_names.extend(self.names_of(inner));
            }
        }
        out
    }

    fn function(&mut self, d: &Decl, s: &Signature, link: &[String]) -> Mapped<String> {
        let name = spell(&d.name).ok_or("a name Pelago cannot write")?;
        if !s.prototype {
            return Err("declared without a prototype".into());
        }
        if s.convention.as_deref().is_some_and(|c| {
            c == "ms_abi" && self.target.os != Os::Windows
                || c == "sysv_abi" && self.target.os == Os::Windows
        }) {
            return Err("another platform's calling convention".into());
        }
        let mut params = Vec::new();
        let mut described = Vec::new();
        let mut used = HashSet::new();
        let mut notes = String::new();
        for (i, p) in s.params.iter().enumerate() {
            self.passable(&p.ty)?;
            let ty = self.map(&p.ty, false)?;
            let mut n = p
                .name
                .as_deref()
                .map(|n| n.trim_start_matches("__"))
                .and_then(spell)
                .unwrap_or_else(|| format!("a{i}"));
            while !used.insert(n.clone()) {
                n.push('_');
            }
            if matches!(p.ty.resolved(), Type::VaList) {
                notes.push_str(&format!(
                    "//~ `{n}` is a C `va_list`, which only C can make.\n"
                ));
            }
            params.push(format!("{n}: {ty}"));
            let mut info = self.describe(&p.ty, ty);
            info.name = n;
            info.c_name = p.name.clone().unwrap_or_default();
            info.const_data = p.const_data;
            described.push(info);
        }
        if s.variadic {
            if params.is_empty() {
                return Err("variadic with no fixed parameter".into());
            }
            params.push("...".into());
        }
        let mut returned = BoundParam::default();
        let result = if s.result.resolved() == &Type::Void {
            String::new()
        } else {
            self.passable(&s.result)?;
            let ty = self.map(&s.result, false)?;
            returned = self.describe(&s.result, ty.clone());
            format!(" -> {ty}")
        };
        let result_type = returned.ty.clone();
        if !s.variadic {
            self.bound.push(Bound {
                c_name: d.name.clone(),
                name: name.clone(),
                params: described,
                result: returned,
            });
        }
        let doc = c_type(
            self.unit,
            &Type::Function(Box::new(s.clone())),
            d.name.clone(),
        );
        let symbol = d.symbol.clone().unwrap_or_else(|| d.name.clone());
        // C may leave anything above the top bit of a `_BitInt` it returns.
        let unclean = bit_int_width(&s.result).filter(|(n, _)| !matches!(n, 8 | 16 | 32 | 64));
        if let (Some((n, signed)), false) = (unclean, s.variadic) {
            let raw = format!("{name}_raw");
            let names: Vec<&str> = params
                .iter()
                .filter_map(|p| p.split_once(':').map(|p| p.0))
                .collect();
            let call = format!("{raw}({})", names.join(", "));
            let ty = &result_type;
            let width = if n < 8 { 8 } else { n.next_power_of_two() };
            let clean = if signed {
                let up = width - n;
                format!("(unsafe {{ {call} }} << {up}) >> {up}")
            } else {
                format!("unsafe {{ {call} }} & {:#x}", (1u64 << n) - 1)
            };
            return Ok(format!(
                "{}ext \"C\" fn {raw}({}){result}\n\n//~ `{doc}`\n{notes}pub unsafe fn {name}({}) -> {ty} = {clean}",
                self.linkage(link, &raw, &symbol),
                params.join(", "),
                params.join(", ")
            ));
        }
        Ok(format!(
            "//~ `{doc}`\n{notes}{}pub ext \"C\" fn {name}({}){result}",
            self.linkage(link, &name, &symbol),
            params.join(", ")
        ))
    }

    /// `__thread int x;` as `@threadLocal ext "C" var`. A Windows DLL cannot export one.
    fn thread_local(&mut self, d: &Decl, ty: &Type, link: &[String]) -> Mapped<String> {
        if self.target.os == Os::Windows {
            return Err("a thread-local variable, which a Windows DLL cannot export".into());
        }
        let text = self.variable(d, ty, link)?;
        let declared = "pub ext \"C\" var ";
        if !text.contains(declared) {
            return Err("a thread-local variable".into());
        }
        // The attribute goes right above the declaration, after its doc comment.
        Ok(text.replacen(declared, &format!("@threadLocal\n{declared}"), 1))
    }

    fn variable(&mut self, d: &Decl, ty: &Type, link: &[String]) -> Mapped<String> {
        let name = spell(&d.name).ok_or("a name Pelago cannot write")?;
        let doc = c_type(self.unit, ty, d.name.clone());
        let symbol = d.symbol.clone().unwrap_or_else(|| d.name.clone());
        // An array of unknown length has no type here: its first element is declared, and a function gives
        // its address.
        if let Type::Array(elem, None | Some(0)) = ty.resolved() {
            let elem = self.map(elem, true)?;
            let first = format!("{name}_first");
            return Ok(format!(
                "//~ `{doc}`\n{}pub ext \"C\" var {first}: {elem}\n\n//~ The start of C's array `{name}`.\n\
                 pub unsafe fn {name}() -> ptr = ffi.address(inout {first})",
                self.linkage(link, &first, &symbol)
            ));
        }
        let mapped = self.map(ty, true)?;
        Ok(format!(
            "//~ `{doc}`\n{}pub ext \"C\" var {name}: {mapped}",
            self.linkage(link, &name, &symbol)
        ))
    }
}

/// Text for a Pelago string literal.
pub fn escape(text: &str) -> String {
    let mut s = String::new();
    for c in text.chars() {
        match c {
            '\\' | '"' | '#' => {
                s.push('\\');
                s.push(c);
            }
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '\r' => s.push_str("\\r"),
            '\0' => s.push_str("\\0"),
            c if c.is_control() => s.push_str(&format!("\\u{{{:x}}}", c as u32)),
            c => s.push(c),
        }
    }
    s
}

/// A bound function, as the wrappers need to know it.
#[derive(Debug)]
pub struct Bound {
    pub c_name: String,
    pub name: String,
    pub params: Vec<BoundParam>,
    pub result: BoundParam,
}

#[derive(Debug, Default)]
pub struct BoundParam {
    pub c_name: String,
    pub name: String,
    /// The type in the bindings; empty for no result.
    pub ty: String,
    pub const_data: bool,
    /// Of a pointer to a number or a pointer: the type there.
    pub pointee: Option<String>,
    /// The C names of the type, or of what it points to.
    pub pointee_names: Vec<String>,
    /// The same, one pointer further in.
    pub second_names: Vec<String>,
}

/// Writes the bindings for what `select` asks for.
pub fn emit(
    unit: &Unit,
    constants: &[Constant],
    select: &Selection,
    target: Target,
    banner: &str,
    inlines: &HashMap<String, Inline>,
) -> Output {
    let mut e = Emitter {
        unit,
        target,
        taken: HashSet::new(),
        aliases: HashMap::new(),
        records: HashMap::new(),
        enums: HashMap::new(),
        by_address: HashSet::new(),
        bound: Vec::new(),
        types: Vec::new(),
        helpers: Vec::new(),
        checks: Vec::new(),
        uses_ffi: false,
        skipped: Vec::new(),
        inlines,
        translated: HashMap::new(),
        conversions: HashMap::new(),
        functions: Vec::new(),
        needed: BTreeSet::new(),
    };
    let wanted = |name: &str, file: u32| {
        select.files.contains(&file) || select.allow.iter().any(|a| name.starts_with(a.as_str()))
    };
    // One declaration per name, the fullest.
    let mut chosen: BTreeMap<&str, (usize, &Decl)> = BTreeMap::new();
    for (i, d) in unit.decls.iter().enumerate() {
        if !wanted(&d.name, d.file) {
            continue;
        }
        let better = match chosen.get(d.name.as_str()) {
            None => true,
            Some((_, old)) => old.symbol.is_none() && d.symbol.is_some(),
        };
        if better {
            let at = chosen.get(d.name.as_str()).map_or(i, |c| c.0);
            chosen.insert(&d.name, (at, d));
        }
    }
    let mut chosen: Vec<(usize, &Decl)> = chosen.into_values().collect();
    chosen.sort_by_key(|c| c.0);
    // Functions and variables keep their names; a type that collides moves.
    for (_, d) in &chosen {
        if !matches!(d.kind, DeclKind::Typedef(_)) {
            if let Some(n) = spell(&d.name) {
                e.taken.insert(n);
            }
        }
    }
    // Typedefs first, so that later signatures use their names.
    for (_, d) in &chosen {
        let DeclKind::Typedef(ty) = &d.kind else {
            continue;
        };
        if standard_alias(&d.name).is_some() {
            continue;
        }
        let Some(name) = spell(&d.name) else {
            continue;
        };
        match ty.resolved() {
            // A struct or enum takes this name itself; an incomplete struct is only ever behind a pointer.
            Type::Record(id) if unit.records[*id].alias.as_deref() == Some(&d.name) => {
                if unit.records[*id].complete {
                    let _ = e.record(*id);
                }
            }
            Type::Enum(id) if unit.enums[*id].alias.as_deref() == Some(&d.name) => {
                e.enumeration(*id);
            }
            Type::Record(id) if !unit.records[*id].complete => {}
            Type::Void | Type::Array(..) | Type::Function(_) => {}
            _ => match e.map(ty, false) {
                Ok(mapped) => {
                    let name = e.claim(&name);
                    e.types.push(format!("pub type {name} = {mapped}"));
                    e.aliases.insert(d.name.clone(), name);
                }
                Err(why) => e.skipped.push(format!("type {}: {why}", d.name)),
            },
        }
    }
    for (id, r) in unit.records.iter().enumerate() {
        let name = r.tag.as_deref().or(r.alias.as_deref());
        if r.complete && name.is_some_and(|n| wanted(n, r.file)) {
            let _ = e.record(id);
        }
    }
    for (id, en) in unit.enums.iter().enumerate() {
        let name = en
            .tag
            .as_deref()
            .or(en.alias.as_deref())
            .or(en.values.first().map(|v| v.0.as_str()));
        if en.complete && name.is_some_and(|n| wanted(n, en.file)) {
            e.enumeration(id);
        }
    }
    let mut consts = Vec::new();
    for c in constants {
        let Some(name) = spell(&c.name) else {
            continue;
        };
        // `#define X X` beside an enumerator, or a name already declared.
        if e.taken.contains(&name) {
            continue;
        }
        let name = e.claim(&name);
        consts.push(match &c.value {
            Literal::Int(k, v) => format!("pub const {name}: {} = {v}", e.integer(*k)),
            Literal::Float(f, v) if v.is_finite() => {
                let ty = if *f == Float::Float {
                    "float32"
                } else {
                    "float"
                };
                format!("pub const {name}: {ty} = {v:?}")
            }
            Literal::Float(..) => continue,
            Literal::Text(t) => format!("pub const {name} = \"{}\"", escape(t)),
        });
    }
    let mut bound = HashSet::new();
    for (_, d) in &chosen {
        if unit.untranslatable.contains(&d.name) && e.inlines.contains_key(&d.name) {
            e.skipped.push(format!(
                "{}: computes with `_BitInt`, which no Pelago type does",
                d.name
            ));
            continue;
        }
        if e.inlines.contains_key(&d.name) {
            if let Err(why) = e.inline(&d.name) {
                e.skipped.push(format!("{}: {why}", d.name));
            }
            continue;
        }
        let built = match &d.kind {
            DeclKind::Typedef(_) => continue,
            DeclKind::Function { ty, .. } => {
                bound.insert(d.name.as_str());
                if d.internal {
                    Err("`static` and without a body".into())
                } else if let Type::Function(s) = ty.resolved() {
                    e.function(d, s, &select.link)
                } else {
                    Err("not a function".into())
                }
            }
            DeclKind::Variable { ty, thread_local } => {
                if d.internal {
                    Err("a `static` variable".into())
                } else if *thread_local {
                    e.thread_local(d, ty, &select.link)
                } else {
                    e.variable(d, ty, &select.link)
                }
            }
        };
        match built {
            Ok(text) => e.functions.push(text),
            Err(why) => e.skipped.push(format!("{}: {why}", d.name)),
        }
    }
    for name in &select.macros {
        if let Err(why) = e.inline(name) {
            e.skipped.push(format!("{name}: {why}"));
        }
    }
    // What translated bodies call and was not asked for by name.
    for name in std::mem::take(&mut e.needed) {
        if bound.contains(name.as_str()) {
            continue;
        }
        let found = unit.decls.iter().find(|d| d.name == name && !d.internal);
        if let Some(d) = found {
            if let DeclKind::Function { ty, .. } = &d.kind {
                if let Type::Function(s) = ty.resolved() {
                    match e.function(d, s, &select.link) {
                        Ok(text) => e.functions.push(text),
                        Err(why) => e.skipped.push(format!("{name}: {why}")),
                    }
                }
            }
        }
    }
    let mut source = String::new();
    for line in banner.lines() {
        source.push_str(&format!("/// {line}\n"));
    }
    source.push('\n');
    if e.uses_ffi {
        source.push_str("import std.ffi\n\n");
    }
    let constant_lines = consts.join("\n");
    for block in e
        .types
        .iter()
        .chain([&constant_lines])
        .chain(&e.helpers)
        .chain(&e.functions)
        .filter(|b| !b.is_empty())
    {
        source.push_str(block);
        source.push_str("\n\n");
    }
    if !e.checks.is_empty() {
        source.push_str("test \"structs are laid out as C lays them out\" {\n");
        for c in &e.checks {
            source.push_str(&format!("    {c}\n"));
        }
        source.push_str("}\n");
    }
    if !e.skipped.is_empty() {
        source.push_str("\n/// Left out:\n");
        for s in &e.skipped {
            source.push_str(&format!("///   {s}\n"));
        }
    }
    Output {
        source,
        skipped: e.skipped,
        bound: e.bound,
        constants: e.taken.into_iter().collect(),
    }
}

/// Whether there is a floating-point number anywhere inside a value of this type.
fn holds_float(unit: &Unit, t: &Type) -> bool {
    match t.resolved() {
        Type::Float(_) => true,
        Type::Array(e, _) => holds_float(unit, e),
        Type::Record(id) => unit.records[*id]
            .fields
            .iter()
            .any(|f| holds_float(unit, &f.ty)),
        _ => false,
    }
}
