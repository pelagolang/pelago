//! Function bodies and macros as Pelago.
//!
//! C's promotions and conversions are written out, unsigned arithmetic wraps, and memory is reached through
//! `std.ffi`. A construct without an exact equivalent leaves the whole function out, with the construct named.

use super::{spell, Emitter, Mapped};
use crate::pelbind::body::{bit_count, pointee, Expr, Stmt, E};
use crate::pelbind::ctype::*;
use crate::pelbind::layout;
#[path = "translate_asm.rs"]
mod asm;

use std::collections::{HashMap, HashSet};

/// A function written in a header, or a function-like macro with the types it was given.
pub struct Inline {
    pub params: Vec<(String, Type)>,
    pub result: Type,
    pub body: Result<Vec<Stmt>, String>,
    /// A macro changes its caller's variable, so such a parameter is `inout`; a function changes a copy.
    pub is_macro: bool,
    /// A macro whose parameters nothing gives a type: it takes any one integer type, when what it does with
    /// them means the same at every width.
    pub generic: bool,
}

/// What a C type is in the output.
#[derive(Clone, Copy, PartialEq, Debug)]
enum K {
    /// Bits and whether it is signed.
    Int(u32, bool),
    Bool,
    Float(u32),
    Ptr,
    Record(usize),
    Void,
}

fn name_of(k: K) -> String {
    match k {
        K::Int(bits, true) => format!("int{bits}"),
        K::Int(bits, false) => format!("uint{bits}"),
        K::Bool => "bool".into(),
        K::Float(32) => "float32".into(),
        K::Float(_) => "float".into(),
        K::Ptr => "ptr".into(),
        K::Record(_) | K::Void => String::new(),
    }
}

/// Where a value can be stored.
enum Place {
    Named(String, K),
    Memory(String, String, K),
}

struct Value {
    text: String,
    k: K,
    /// A constant, so that conversions can be worked out now.
    constant: Option<i128>,
}

fn value(text: impl Into<String>, k: K) -> Value {
    Value {
        text: text.into(),
        k,
        constant: None,
    }
}

fn wrapped(v: i128, k: K) -> i128 {
    let K::Int(bits, signed) = k else { return v };
    if bits >= 128 {
        return v;
    }
    let low = v & ((1i128 << bits) - 1);
    if signed && low >> (bits - 1) != 0 {
        low - (1i128 << bits)
    } else {
        low
    }
}

#[derive(Default)]
struct Function {
    names: HashMap<String, String>,
    used: HashSet<String>,
    lines: Vec<String>,
    indent: usize,
    unsafe_: bool,
    temporaries: usize,
}

impl Function {
    fn line(&mut self, text: impl AsRef<str>) {
        self.lines
            .push(format!("{}{}", "    ".repeat(self.indent), text.as_ref()));
    }

    fn fresh(&mut self, wanted: &str) -> String {
        let mut name = wanted.to_string();
        let mut i = 1;
        while !self.used.insert(name.clone()) {
            i += 1;
            name = format!("{wanted}_{i}");
        }
        name
    }

    fn temporary(&mut self) -> String {
        self.temporaries += 1;
        let n = self.temporaries;
        self.fresh(&format!("t{n}"))
    }
}

/// The names a function assigns to.
fn assigned(stmts: &[Stmt], out: &mut HashSet<String>) {
    fn expr(e: &Expr, out: &mut HashSet<String>) {
        let target = |t: &Expr, out: &mut HashSet<String>| {
            if let E::Local(n) = &t.kind {
                out.insert(n.clone());
            }
            // A field of a struct held by value.
            if let E::Member(base, _, false) = &t.kind {
                if let E::Local(n) = &base.kind {
                    out.insert(n.clone());
                }
            }
        };
        match &e.kind {
            E::Int(_) | E::Float(_) | E::Local(_) => {}
            E::Unary(_, a) | E::Deref(a) | E::Cast(a) | E::Member(a, ..) => expr(a, out),
            E::Step(a, ..) => {
                target(a, out);
                expr(a, out);
            }
            E::Assign(_, a, b) => {
                target(a, out);
                expr(a, out);
                expr(b, out);
            }
            E::Binary(_, a, b) | E::Index(a, b) | E::Comma(a, b) => {
                expr(a, out);
                expr(b, out);
            }
            E::Choose(a, b, c) => {
                expr(a, out);
                expr(b, out);
                expr(c, out);
            }
            E::Call(_, args) => args.iter().for_each(|a| expr(a, out)),
        }
    }
    for s in stmts {
        match s {
            Stmt::Expr(e) => expr(e, out),
            Stmt::Asm(a) => {
                for o in &a.outputs {
                    if let E::Local(n) = &o.value.kind {
                        out.insert(n.clone());
                    }
                }
            }
            Stmt::Local(_, _, e) | Stmt::Return(e) => {
                if let Some(e) = e {
                    expr(e, out);
                }
            }
            Stmt::Block(b) => assigned(b, out),
            Stmt::If(c, a, b) => {
                expr(c, out);
                assigned(std::slice::from_ref(a), out);
                if let Some(b) = b {
                    assigned(std::slice::from_ref(b), out);
                }
            }
            Stmt::Loop(c, step, body) => {
                for e in c.iter().chain(step) {
                    expr(e, out);
                }
                assigned(std::slice::from_ref(body), out);
            }
            Stmt::DoWhile(body, c) => {
                expr(c, out);
                assigned(std::slice::from_ref(body), out);
            }
            Stmt::Break | Stmt::Continue => {}
        }
    }
}

fn always_returns(s: &Stmt) -> bool {
    match s {
        Stmt::Return(_) => true,
        Stmt::Block(b) => b.iter().any(always_returns),
        Stmt::If(_, a, Some(b)) => always_returns(a) && always_returns(b),
        _ => false,
    }
}

/// Whether a loop body has a `continue` of its own.
fn continues(s: &Stmt) -> bool {
    match s {
        Stmt::Continue => true,
        Stmt::Block(b) => b.iter().any(continues),
        Stmt::If(_, a, b) => continues(a) || b.as_deref().is_some_and(continues),
        _ => false,
    }
}

const NO_TYPE: &str =
    "a macro whose parameters have no types; give them under `types` in pelbind.yaml";

/// `MIN`, `WIFEXITED` and their like. Comparing, choosing, `&`, `|`, `^` and `>>` give what C's promotions
/// would give at any width; adding or shifting left does not, so such a macro needs a hint.
fn generic(name: &str, inline: &Inline, to: &str) -> Mapped<String> {
    let Ok([Stmt::Return(Some(e))]) = inline.body.as_deref() else {
        return Err(NO_TYPE.into());
    };
    let mut names = HashMap::new();
    let mut signature = Vec::new();
    // The type's name must not be one of the parameters'.
    let mut t = "T".to_string();
    while inline.params.iter().any(|p| p.0 == t) {
        t.push('_');
    }
    for (c_name, _) in &inline.params {
        let spelled = spell(c_name).ok_or("a parameter name Pelago cannot write")?;
        signature.push(format!("{spelled}: {t}"));
        names.insert(c_name.as_str(), spelled);
    }
    let spelled = spell(name).ok_or("a name Pelago cannot write")?;
    // `MACRO(x)` that gives `x` back only decorates a declaration.
    if matches!(e.kind, E::Local(_)) {
        return Err(NO_TYPE.into());
    }
    // `to` is followed by the type's name wherever it converts a constant.
    let to = format!("{to}<{t}, int>");
    let (text, truth) = generic_expr(e, &names, &to)?;
    // A comparison of constants alone would have no `T` in it.
    let uses = |p: &String| {
        text.split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|w| w == p)
    };
    if names.is_empty() || !names.values().all(uses) {
        return Err(NO_TYPE.into());
    }
    let result = if truth { "bool" } else { t.as_str() };
    Ok(format!(
        "pub fn {spelled}<{t}: integer>({}) -> {result} = {text}",
        signature.join(", ")
    ))
}

/// The text of an expression, and whether it is a truth value.
fn generic_expr(e: &Expr, names: &HashMap<&str, String>, to: &str) -> Mapped<(String, bool)> {
    let no = || NO_TYPE.to_string();
    let number = |e: &Expr| -> Mapped<String> {
        match generic_expr(e, names, to)? {
            (text, false) => Ok(text),
            _ => Err(NO_TYPE.into()),
        }
    };
    let truth = |e: &Expr| -> Mapped<String> {
        Ok(match generic_expr(e, names, to)? {
            (text, true) => text,
            (text, false) => format!("({text} != 0)"),
        })
    };
    Ok(match &e.kind {
        E::Local(n) => (names.get(n.as_str()).ok_or_else(no)?.clone(), false),
        // A generic literal must fit every width; a larger one is converted, which stops if `T` is too small.
        E::Int(i) if (0..128).contains(i) => (i.to_string(), false),
        E::Int(i) if *i > 0 && *i <= i128::from(i64::MAX) => (format!("{to}({i})"), false),
        E::Unary("!", a) => (format!("!{}", truth(a)?), true),
        E::Binary(op @ ("==" | "!=" | "<" | ">" | "<=" | ">="), a, b) => {
            (format!("({} {op} {})", number(a)?, number(b)?), true)
        }
        E::Binary(op @ ("&&" | "||"), a, b) => {
            (format!("({} {op} {})", truth(a)?, truth(b)?), true)
        }
        E::Binary(op @ ("&" | "|" | "^" | ">>"), a, b) => {
            (format!("({} {op} {})", number(a)?, number(b)?), false)
        }
        E::Choose(c, a, b) => {
            let c = truth(c)?;
            let (x, y) = (generic_expr(a, names, to)?, generic_expr(b, names, to)?);
            if x.1 != y.1 {
                return Err(no());
            }
            (format!("({c} ? {} : {})", x.0, y.0), x.1)
        }
        _ => return Err(no()),
    })
}

fn bit_helper(op: &str, bits: u32) -> String {
    let (start, condition, step) = match op {
        "popcount" => ("0", "v != 0", "v = v & (v -% 1)\n        n += 1"),
        "ctz" => ("0", "v & 1 == 0 && n < BITS", "v = v >> 1\n        n += 1"),
        _ => ("BITS", "v != 0", "v = v >> 1\n        n -= 1"),
    };
    let text = format!(
        "priv fn NAME(x: uint{bits}) -> int32 {{\n    var v = x\n    var n: int32 = {start}\n    \
         while {condition} {{\n        {step}\n    }}\n    n\n}}"
    );
    text.replace("BITS", &bits.to_string())
}

impl Emitter<'_> {
    fn kind(&mut self, t: &Type) -> Mapped<K> {
        let target = self.target;
        Ok(match t.resolved() {
            Type::Void => K::Void,
            Type::Bool => K::Bool,
            Type::Int(Int::Int128 | Int::UInt128) => return Err("128-bit arithmetic".into()),
            Type::Int(i) => K::Int(
                layout::int_size(*i, target) as u32 * 8,
                layout::signed(*i, target),
            ),
            Type::Enum(id) => {
                let e = &self.unit.enums[*id];
                let negative = e.values.iter().any(|v| v.1 < 0);
                let big = e.values.iter().any(|v| v.1 > i128::from(u32::MAX));
                K::Int(if big { 64 } else { 32 }, negative || !big)
            }
            Type::Float(Float::Float) => K::Float(32),
            Type::Float(Float::Double) => K::Float(64),
            Type::Pointer(_) => K::Ptr,
            Type::Record(id) => K::Record(*id),
            Type::Array(..) => return Err("an array inside a function".into()),
            _ => return Err("a type Pelago has no arithmetic for".into()),
        })
    }

    /// The Pelago name of a value's type, declaring a struct's if it must.
    fn type_text(&mut self, k: K) -> Mapped<String> {
        match k {
            K::Record(id) => self.record(id),
            K::Void => Err("a `void` value".into()),
            k => Ok(name_of(k)),
        }
    }

    fn helper_once(&mut self, name: &str, text: impl FnOnce() -> String) -> String {
        if let Some(n) = self.conversions.get(name) {
            return n.clone();
        }
        let claimed = self.claim(name);
        self.conversions.insert(name.to_string(), claimed.clone());
        let text = text().replace("NAME", &claimed);
        self.helpers.push(text);
        claimed
    }

    /// A function that converts between integer types, stopping when the value does not fit.
    fn converter(&mut self) -> String {
        self.helper_once("c_to", || {
            "priv fn NAME<T: integer, S: integer>(x: S) -> T = x to T".into()
        })
    }

    /// A function that gives the low bits of an integer as `to`, as C converts.
    fn wrap_to(&mut self, bits: u32, signed: bool) -> String {
        let to = self.converter();
        let wide = self.helper_once("c_uint64", || {
            format!("priv fn NAME<S: integer>(x: S) -> uint64 = x >= 0 ? {to}<uint64, S>(x) : ~{to}<uint64, S>(~x)")
        });
        match (bits, signed) {
            (64, false) => wide,
            (64, true) => self.helper_once("c_int64", || {
                format!(
                    "priv fn NAME<S: integer>(x: S) -> int64 {{\n    const u = {wide}(x)\n    \
                     u >> 63 == 0 ? {to}<int64, uint64>(u) : -{to}<int64, uint64>(~u) - 1\n}}"
                )
            }),
            (bits, false) => self.helper_once(&format!("c_uint{bits}"), || {
                let mask = (1u64 << bits) - 1;
                format!("priv fn NAME<S: integer>(x: S) -> uint{bits} = {to}<uint{bits}, uint64>({wide}(x) & {mask})")
            }),
            (bits, true) => self.helper_once(&format!("c_int{bits}"), || {
                let mask = (1u64 << bits) - 1;
                let half = 1u64 << (bits - 1);
                let whole = 1u64 << bits;
                format!(
                    "priv fn NAME<S: integer>(x: S) -> int{bits} {{\n    const u = {wide}(x) & {mask}\n    \
                     u < {half} ? {to}<int{bits}, uint64>(u) : {to}<int{bits}, int64>({to}<int64, uint64>(u) - {whole})\n}}"
                )
            }),
        }
    }

    fn convert(&mut self, f: &mut Function, v: Value, to: K) -> Mapped<String> {
        if let (Some(c), K::Int(..)) = (v.constant, to) {
            return Ok(wrapped(c, to).to_string());
        }
        if v.k == to {
            return Ok(v.text);
        }
        let t = v.text;
        Ok(match (v.k, to) {
            (K::Int(..), K::Bool) => format!("({t}) != 0"),
            (K::Ptr, K::Bool) => {
                self.uses_ffi = true;
                format!("!ffi.isNull({t})")
            }
            (K::Float(_), K::Bool) => format!("({t}) != 0.0"),
            (K::Bool, K::Int(..)) => {
                let name = name_of(to);
                let helper = self.helper_once(&format!("c_bool_{name}"), || {
                    format!("priv fn NAME(b: bool) -> {name} = b ? 1 : 0")
                });
                format!("{helper}({t})")
            }
            (K::Int(a, sa), K::Int(b, sb)) if a < b && (!sa || sb) => {
                format!("(({t}) to {})", name_of(to))
            }
            (K::Int(..), K::Int(b, sb)) => format!("{}({t})", self.wrap_to(b, sb)),
            (K::Int(a, _), K::Float(64)) if a <= 32 => format!("(({t}) to float)"),
            (K::Float(32), K::Float(64)) => format!("(({t}) to float)"),
            (K::Int(..), K::Ptr) if v.constant == Some(0) => {
                self.uses_ffi = true;
                let _ = f;
                "ffi.nullPtr()".into()
            }
            (from, to) => {
                return Err(format!(
                    "a conversion from {} to {}",
                    self.type_text(from)?,
                    self.type_text(to)?
                ))
            }
        })
    }

    fn converted(&mut self, f: &mut Function, e: &Expr, to: K) -> Mapped<String> {
        let v = self.value(f, e)?;
        self.convert(f, v, to)
    }

    fn truth(&mut self, f: &mut Function, e: &Expr) -> Mapped<String> {
        self.converted(f, e, K::Bool)
    }

    fn size_of(&mut self, t: &Type) -> Mapped<u64> {
        layout::of(self.unit, t, self.target)
            .map(|l| l.size)
            .map_err(|_| "a type without a size".into())
    }

    /// `p + i` elements, in bytes.
    fn offset_text(&mut self, f: &mut Function, index: &Expr, element: &Type) -> Mapped<String> {
        let size = self.size_of(element)?;
        let v = self.value(f, index)?;
        if let Some(c) = v.constant {
            return Ok((c * i128::from(size)).to_string());
        }
        let i = self.convert(f, v, K::Int(64, true))?;
        Ok(if size == 1 {
            i
        } else {
            format!("({i}) * {size}")
        })
    }

    /// The text of an expression that may be read more than once.
    fn held(&mut self, f: &mut Function, text: String) -> String {
        if text.chars().all(|c| c.is_alphanumeric() || c == '_') {
            return text;
        }
        let t = f.temporary();
        f.line(format!("const {t} = {text}"));
        t
    }

    fn place(&mut self, f: &mut Function, e: &Expr) -> Mapped<Place> {
        let k = self.kind(&e.ty)?;
        Ok(match &e.kind {
            E::Local(n) => Place::Named(f.names[n].clone(), k),
            E::Deref(p) => {
                let text = self.converted(f, p, K::Ptr)?;
                Place::Memory(self.held(f, text), "0".into(), k)
            }
            E::Index(p, i) => {
                let text = self.converted(f, p, K::Ptr)?;
                let base = self.held(f, text);
                let element = pointee(&p.ty)?;
                let offset = self.offset_text(f, i, &element)?;
                Place::Memory(base, self.held(f, offset), k)
            }
            E::Member(base, name, arrow) => {
                let holder = if *arrow {
                    pointee(&base.ty)?
                } else {
                    base.ty.clone()
                };
                let Type::Record(id) = holder.resolved() else {
                    return Err("a member of something that is not a struct".into());
                };
                let unit = self.unit;
                let r = &unit.records[*id];
                let i = r
                    .fields
                    .iter()
                    .position(|x| x.name.as_deref() == Some(name))
                    .ok_or("a member of an anonymous member")?;
                if r.fields[i].bits.is_some() {
                    return Err("a bit field".into());
                }
                let offset = layout::record(unit, r, self.target)?.places[i].byte();
                if *arrow {
                    let text = self.converted(f, base, K::Ptr)?;
                    Place::Memory(self.held(f, text), offset.to_string(), k)
                } else {
                    match self.place(f, base)? {
                        Place::Named(n, _) => {
                            self.record(*id)?;
                            let field = spell(name).ok_or("a field name Pelago cannot write")?;
                            Place::Named(format!("{n}.{field}"), k)
                        }
                        Place::Memory(p, at, _) => Place::Memory(p, format!("{at} + {offset}"), k),
                    }
                }
            }
            _ => return Err("an assignment to something that is not a place".into()),
        })
    }

    fn read(&mut self, place: &Place, f: &mut Function) -> Mapped<Value> {
        Ok(match place {
            Place::Named(n, k) => value(n.clone(), *k),
            Place::Memory(p, at, k) => {
                let ty = self.type_text(*k)?;
                self.uses_ffi = true;
                f.unsafe_ = true;
                value(format!("ffi.read<{ty}>({p}, {at})"), *k)
            }
        })
    }

    fn write(&mut self, place: &Place, f: &mut Function, text: &str) -> Mapped<()> {
        match place {
            Place::Named(n, _) => f.line(format!("{n} = {text}")),
            Place::Memory(p, at, k) => {
                let ty = self.type_text(*k)?;
                self.uses_ffi = true;
                f.unsafe_ = true;
                f.line(format!("ffi.write<{ty}>({p}, {at}, {text})"));
            }
        }
        Ok(())
    }

    /// The operator applied to two values already converted to what C converts them to.
    fn operation(
        &mut self,
        f: &mut Function,
        op: &str,
        a: &Expr,
        b: &Expr,
        ty: &Type,
    ) -> Mapped<Value> {
        let pointer = |t: &Type| matches!(t.resolved(), Type::Pointer(_) | Type::Array(..));
        if matches!(op, "&&" | "||") {
            let left = self.truth(f, a)?;
            // What the right side does happens only if it is evaluated.
            let mark = f.lines.len();
            f.indent += 1;
            let right = self.truth(f, b)?;
            f.indent -= 1;
            if f.lines.len() == mark {
                return Ok(value(format!("({left}) {op} ({right})"), K::Bool));
            }
            let after = f.lines.split_off(mark);
            let t = f.temporary();
            f.line(format!("var {t} = {left}"));
            let not = if op == "||" { "!" } else { "" };
            f.line(format!("if {not}{t} {{"));
            f.lines.extend(after);
            f.indent += 1;
            f.line(format!("{t} = {right}"));
            f.indent -= 1;
            f.line("}");
            return Ok(value(t, K::Bool));
        }
        if pointer(&a.ty) || pointer(&b.ty) {
            return match op {
                "+" | "-" if !(pointer(&a.ty) && pointer(&b.ty)) => {
                    let (p, i) = if pointer(&a.ty) { (a, b) } else { (b, a) };
                    let base = self.converted(f, p, K::Ptr)?;
                    let element = pointee(&p.ty)?;
                    let mut offset = self.offset_text(f, i, &element)?;
                    if op == "-" {
                        offset = format!("-({offset})");
                    }
                    self.uses_ffi = true;
                    f.unsafe_ = true;
                    Ok(value(format!("ffi.offset({base}, {offset})"), K::Ptr))
                }
                "==" | "!=" => {
                    let (x, y) = (self.value(f, a)?, self.value(f, b)?);
                    let null = |v: &Value| v.constant == Some(0);
                    let not = if op == "!=" { "!" } else { "" };
                    self.uses_ffi = true;
                    if null(&y) {
                        let x = self.convert(f, x, K::Ptr)?;
                        Ok(value(format!("{not}ffi.isNull({x})"), K::Bool))
                    } else if null(&x) {
                        let y = self.convert(f, y, K::Ptr)?;
                        Ok(value(format!("{not}ffi.isNull({y})"), K::Bool))
                    } else {
                        Err("a comparison of two pointers".into())
                    }
                }
                _ => Err("arithmetic between two pointers".into()),
            };
        }
        let compare = matches!(op, "==" | "!=" | "<" | ">" | "<=" | ">=");
        let shift = matches!(op, "<<" | ">>");
        let common = if compare {
            let (x, y) = (self.kind(&a.ty)?, self.kind(&b.ty)?);
            match (x, y) {
                (K::Float(p), K::Float(q)) => K::Float(p.max(q)),
                (K::Float(p), _) | (_, K::Float(p)) => K::Float(p),
                (x, y) => {
                    // The usual arithmetic conversions, on promoted widths.
                    let promote = |k: K| match k {
                        K::Int(bits, _) if bits < 32 => (32, true),
                        K::Int(bits, s) => (bits, s),
                        _ => (32, true),
                    };
                    let ((p, ps), (q, qs)) = (promote(x), promote(y));
                    let signed = match (ps, qs) {
                        (true, true) => true,
                        (false, false) => false,
                        (true, false) => p > q,
                        (false, true) => q > p,
                    };
                    K::Int(p.max(q), signed)
                }
            }
        } else {
            self.kind(ty)?
        };
        let x = self.value(f, a)?;
        let x = self.convert(f, x, common)?;
        let y = self.value(f, b)?;
        let y = if shift {
            let K::Int(..) = y.k else {
                return Err("a shift by something that is not an integer".into());
            };
            self.convert(f, y, common)?
        } else {
            self.convert(f, y, common)?
        };
        let wraps = matches!(common, K::Int(_, false));
        let spelled = match op {
            "+" if wraps => "+%",
            "-" if wraps => "-%",
            "*" if wraps => "*%",
            other => other,
        };
        // A constant on the left would take no type from the other side.
        let x = if x.parse::<i128>().is_ok() && !y.is_empty() {
            let t = f.temporary();
            let name = self.type_text(common)?;
            f.line(format!("const {t}: {name} = {x}"));
            t
        } else {
            x
        };
        Ok(value(
            format!("({x} {spelled} {y})"),
            if compare { K::Bool } else { common },
        ))
    }

    fn value(&mut self, f: &mut Function, e: &Expr) -> Mapped<Value> {
        Ok(match &e.kind {
            E::Int(i) => {
                let k = self.kind(&e.ty)?;
                Value {
                    text: wrapped(*i, k).to_string(),
                    k,
                    constant: Some(*i),
                }
            }
            E::Float(x) => {
                if !x.is_finite() {
                    return Err("an infinite number".into());
                }
                value(format!("{x:?}"), self.kind(&e.ty)?)
            }
            E::Local(_) | E::Deref(_) | E::Index(..) => {
                let place = self.place(f, e)?;
                self.read(&place, f)?
            }
            E::Member(..) => {
                let place = self.place(f, e)?;
                self.read(&place, f)?
            }
            E::Unary(op, a) => match *op {
                "!" => value(format!("!({})", self.truth(f, a)?), K::Bool),
                op => {
                    let k = self.kind(&e.ty)?;
                    let v = self.value(f, a)?;
                    let x = self.convert(f, v, k)?;
                    let constant = x.parse::<i128>().ok().filter(|_| matches!(k, K::Int(..)));
                    match (op, constant) {
                        ("-", Some(c)) => Value {
                            text: wrapped(-c, k).to_string(),
                            k,
                            constant: Some(wrapped(-c, k)),
                        },
                        ("~", Some(c)) => Value {
                            text: wrapped(!c, k).to_string(),
                            k,
                            constant: Some(wrapped(!c, k)),
                        },
                        ("-", None) if matches!(k, K::Int(_, false)) => {
                            let t = f.temporary();
                            let name = self.type_text(k)?;
                            f.line(format!("const {t}: {name} = 0"));
                            value(format!("({t} -% {x})"), k)
                        }
                        ("+", _) => value(x, k),
                        (op, _) => value(format!("{op}({x})"), k),
                    }
                }
            },
            E::Cast(a) => {
                let k = self.kind(&e.ty)?;
                if k == K::Void {
                    self.effect(f, a)?;
                    return Ok(value("", K::Void));
                }
                let v = self.value(f, a)?;
                let constant = v.constant;
                match (v.k, k) {
                    (K::Ptr, K::Ptr) => value(v.text, K::Ptr),
                    _ => Value {
                        constant: constant
                            .filter(|_| matches!(k, K::Int(..)))
                            .map(|c| wrapped(c, k)),
                        text: self.convert(f, v, k)?,
                        k,
                    },
                }
            }
            E::Binary(op, a, b) => self.operation(f, op, a, b, &e.ty)?,
            E::Step(target, by, after) => {
                let place = self.place(f, target)?;
                let old = self.read(&place, f)?;
                let k = old.k;
                let before = if *after {
                    let t = f.temporary();
                    f.line(format!("const {t} = {}", old.text));
                    Some(t)
                } else {
                    None
                };
                let current = before.clone().unwrap_or(old.text);
                let new = match k {
                    K::Int(_, signed) => {
                        let wrap = if signed { "" } else { "%" };
                        let op = if *by > 0 { "+" } else { "-" };
                        format!("{current} {op}{wrap} 1")
                    }
                    K::Ptr => {
                        let element = pointee(&target.ty)?;
                        let size = i128::from(self.size_of(&element)?) * i128::from(*by);
                        self.uses_ffi = true;
                        f.unsafe_ = true;
                        format!("ffi.offset({current}, {size})")
                    }
                    _ => return Err("`++` on something that is not an integer".into()),
                };
                self.write(&place, f, &new)?;
                match before {
                    Some(t) => value(t, k),
                    None => self.read(&place, f)?,
                }
            }
            E::Assign(op, target, source) => {
                let place = self.place(f, target)?;
                let k = self.kind(&target.ty)?;
                let new = if op.is_empty() {
                    self.converted(f, source, k)?
                } else {
                    // `a op= b` is `a = a op b`, with `a` found once.
                    let old = self.read(&place, f)?;
                    let t = f.temporary();
                    f.line(format!("const {t} = {}", old.text));
                    let c_name = format!(" {t}");
                    f.names.insert(c_name.clone(), t);
                    let left = Expr {
                        kind: E::Local(c_name),
                        ty: target.ty.clone(),
                    };
                    let ty = match (*op, k) {
                        ("<<" | ">>", K::Int(bits, _)) if bits >= 32 => target.ty.clone(),
                        ("<<" | ">>", _) => Type::Int(Int::Int),
                        (_, K::Ptr) => target.ty.clone(),
                        _ => self.arithmetic_type(&target.ty, &source.ty),
                    };
                    let v = self.operation(f, op, &left, source, &ty)?;
                    self.convert(f, v, k)?
                };
                self.write(&place, f, &new)?;
                self.read(&place, f)?
            }
            E::Choose(c, a, b) => {
                let k = self.kind(&e.ty)?;
                if k == K::Void {
                    return Err("`?:` without a value".into());
                }
                let c = self.truth(f, c)?;
                let mark = f.lines.len();
                f.indent += 1;
                let x = self.converted(f, a, k)?;
                let first = f.lines.split_off(mark);
                let y = self.converted(f, b, k)?;
                let second = f.lines.split_off(mark);
                f.indent -= 1;
                let t = f.temporary();
                let name = self.type_text(k)?;
                if first.is_empty() && second.is_empty() {
                    f.line(format!("const {t}: {name} = {c} ? {x} : {y}"));
                } else {
                    let initial = self.zero(k)?;
                    f.line(format!("var {t}: {name} = {initial}"));
                    f.line(format!("if {c} {{"));
                    f.lines.extend(first);
                    f.line(format!("    {t} = {x}"));
                    f.line("} else {");
                    f.lines.extend(second);
                    f.line(format!("    {t} = {y}"));
                    f.line("}");
                }
                value(t, k)
            }
            E::Call(name, args) => self.call(f, name, args, &e.ty)?,
            E::Comma(a, b) => {
                self.effect(f, a)?;
                self.value(f, b)?
            }
        })
    }

    /// The type `a op b` is computed in.
    fn arithmetic_type(&mut self, a: &Type, b: &Type) -> Type {
        let rank = |t: &Type, target| match t.resolved() {
            Type::Float(Float::Float) => (100, true),
            Type::Float(_) => (200, true),
            Type::Int(i) => {
                let bits = layout::int_size(*i, target) * 8;
                if bits < 32 {
                    (32, true)
                } else {
                    (bits, layout::signed(*i, target))
                }
            }
            _ => (32, true),
        };
        let ((p, ps), (q, qs)) = (rank(a, self.target), rank(b, self.target));
        let bits = p.max(q);
        let signed = match (ps, qs) {
            (true, true) => true,
            (false, false) => false,
            (true, false) => p > q,
            (false, true) => q > p,
        };
        match (bits, signed) {
            (100, _) => Type::Float(Float::Float),
            (200, _) => Type::Float(Float::Double),
            (64, true) => Type::Int(Int::LongLong),
            (64, false) => Type::Int(Int::ULongLong),
            (_, true) => Type::Int(Int::Int),
            (_, false) => Type::Int(Int::UInt),
        }
    }

    fn zero(&mut self, k: K) -> Mapped<String> {
        Ok(match k {
            K::Int(..) => "0".into(),
            K::Bool => "false".into(),
            K::Float(_) => "0.0".into(),
            K::Ptr => {
                self.uses_ffi = true;
                "ffi.nullPtr()".into()
            }
            K::Record(id) => self.zero_record(id, 0)?,
            K::Void => return Err("a `void` value".into()),
        })
    }

    /// A struct with every field zero, for one declared without a value.
    fn zero_record(&mut self, id: usize, depth: u32) -> Mapped<String> {
        let name = self.record(id)?;
        let unit = self.unit;
        let r = &unit.records[id];
        let plain = !r.union && !r.packed && r.align.is_none() && r.pack.is_none();
        if !plain || depth > 8 {
            return Err("a struct with a special layout declared without a value".into());
        }
        let mut fields = Vec::new();
        for field in &r.fields {
            let (Some(n), None, None) = (&field.name, field.bits, field.align) else {
                return Err("a struct with a special layout declared without a value".into());
            };
            let n = spell(n).ok_or("a field name Pelago cannot write")?;
            let value = match field.ty.resolved() {
                Type::Record(child) => self.zero_record(*child, depth + 1)?,
                ty => {
                    let k = self.kind(ty)?;
                    self.zero(k)?
                }
            };
            fields.push(format!("{n}: {value}"));
        }
        Ok(format!("{name} {{ {} }}", fields.join(", ")))
    }

    fn call(
        &mut self,
        f: &mut Function,
        name: &str,
        args: &[Expr],
        result: &Type,
    ) -> Mapped<Value> {
        match (name, args) {
            ("__builtin_expect", [a, _]) => return self.value(f, a),
            ("__builtin_constant_p", _) => {
                return Ok(Value {
                    text: "0".into(),
                    k: K::Int(32, true),
                    constant: Some(0),
                })
            }
            ("__builtin_bswap16" | "__builtin_bswap32" | "__builtin_bswap64", [a]) => {
                let k = self.kind(result)?;
                let K::Int(bits, _) = k else {
                    return Err("a byte swap".into());
                };
                let ty = name_of(k);
                let helper = self.helper_once(&format!("c_bswap{bits}"), || {
                    let parts: Vec<String> = (0..bits / 8)
                        .map(|i| format!("(((x >> {}) & 255) << {})", i * 8, bits - 8 - i * 8))
                        .collect();
                    format!("priv fn NAME(x: {ty}) -> {ty} = {}", parts.join(" | "))
                });
                let x = self.converted(f, a, k)?;
                return Ok(value(format!("{helper}({x})"), k));
            }
            (_, [a]) if bit_count(name).is_some() => {
                let (op, ty) = bit_count(name).expect("just matched");
                let k = self.kind(&Type::Int(ty))?;
                let K::Int(bits, _) = k else {
                    return Err("a bit count".into());
                };
                let helper = self.helper_once(&format!("c_{op}{bits}"), || bit_helper(op, bits));
                let x = self.converted(f, a, k)?;
                return Ok(value(format!("{helper}({x})"), K::Int(32, true)));
            }
            _ => {}
        }
        let (spelled, params, unsafe_) = self.callee(name)?;
        if params.len() != args.len() {
            return Err(format!(
                "a call of `{name}` with another number of arguments"
            ));
        }
        let mut texts = Vec::new();
        for (a, p) in args.iter().zip(&params) {
            let k = self.kind(p)?;
            let v = self.value(f, a)?;
            let text = match (v.k, k) {
                (K::Ptr, K::Ptr) => v.text,
                _ => self.convert(f, v, k)?,
            };
            texts.push(text);
        }
        f.unsafe_ |= unsafe_;
        let k = self.kind(result)?;
        Ok(value(format!("{spelled}({})", texts.join(", ")), k))
    }

    /// The name, parameter types and safety of a function a body calls. One it needs is bound with the rest.
    fn callee(&mut self, name: &str) -> Mapped<(String, Vec<Type>, bool)> {
        if let Some(inline) = self.inlines.get(name) {
            let params = inline.params.iter().map(|p| p.1.clone()).collect();
            let unsafe_ = self.inline(name)?;
            let spelled = spell(name).ok_or("a name Pelago cannot write")?;
            return Ok((spelled, params, unsafe_));
        }
        let unit = self.unit;
        let decl = unit
            .decls
            .iter()
            .find(|d| d.name == name && !d.internal && matches!(d.kind, DeclKind::Function { .. }))
            .ok_or_else(|| format!("a call of `{name}`, which has no symbol"))?;
        let DeclKind::Function { ty, .. } = &decl.kind else {
            return Err(format!("a call of `{name}`"));
        };
        let Type::Function(s) = ty.resolved() else {
            return Err(format!("a call of `{name}`"));
        };
        if s.variadic || !s.prototype {
            return Err(format!("a call of `{name}`, which takes any arguments"));
        }
        self.needed.insert(name.to_string());
        let spelled = spell(name).ok_or("a name Pelago cannot write")?;
        Ok((
            spelled,
            s.params.iter().map(|p| p.ty.clone()).collect(),
            true,
        ))
    }

    /// An expression evaluated for what it does.
    fn effect(&mut self, f: &mut Function, e: &Expr) -> Mapped<()> {
        match &e.kind {
            E::Comma(a, b) => {
                self.effect(f, a)?;
                self.effect(f, b)
            }
            E::Call(..) => {
                let v = self.value(f, e)?;
                if v.k == K::Void {
                    f.line(v.text);
                } else if !v.text.is_empty() {
                    f.line(format!("const _ = {}", v.text));
                }
                Ok(())
            }
            E::Cast(a) if matches!(e.ty.resolved(), Type::Void) => self.effect(f, a),
            _ => {
                self.value(f, e)?;
                Ok(())
            }
        }
    }

    fn statements(&mut self, f: &mut Function, stmts: &[Stmt], result: K) -> Mapped<()> {
        for s in stmts {
            self.statement(f, s, result)?;
            // What follows a jump is never reached.
            if matches!(s, Stmt::Return(_) | Stmt::Break | Stmt::Continue) {
                break;
            }
        }
        Ok(())
    }

    fn inside(&mut self, f: &mut Function, s: &Stmt, result: K) -> Mapped<()> {
        f.indent += 1;
        match s {
            Stmt::Block(b) => self.statements(f, b, result)?,
            s => self.statement(f, s, result)?,
        }
        f.indent -= 1;
        Ok(())
    }

    /// Leaves a loop when its condition no longer holds.
    fn leave_unless(&mut self, f: &mut Function, c: &Expr) -> Mapped<()> {
        let c = self.truth(f, c)?;
        f.line(format!("if !({c}) {{ break }}"));
        Ok(())
    }

    fn statement(&mut self, f: &mut Function, s: &Stmt, result: K) -> Mapped<()> {
        match s {
            Stmt::Expr(e) => self.effect(f, e)?,
            Stmt::Local(c_name, ty, init) => {
                let k = self.kind(ty)?;
                let type_name = self.type_text(k)?;
                let text = match init {
                    Some(e) => {
                        let v = self.value(f, e)?;
                        match (v.k, k) {
                            (K::Ptr, K::Ptr) => v.text,
                            _ => self.convert(f, v, k)?,
                        }
                    }
                    None => self.zero(k)?,
                };
                let name = f.fresh(&spell(c_name).ok_or("a name Pelago cannot write")?);
                f.names.insert(c_name.clone(), name.clone());
                f.line(format!("var {name}: {type_name} = {text}"));
            }
            Stmt::Block(b) => {
                let outer = f.names.clone();
                self.statements(f, b, result)?;
                f.names = outer;
            }
            Stmt::If(c, then, otherwise) => {
                let c = self.truth(f, c)?;
                f.line(format!("if {c} {{"));
                self.inside(f, then, result)?;
                if let Some(o) = otherwise {
                    f.line("} else {");
                    self.inside(f, o, result)?;
                }
                f.line("}");
            }
            Stmt::Loop(c, step, body) => {
                // `continue` must still run the step, so it is run at the top of every turn but the first.
                let first = if step.is_some() && continues(body) {
                    let t = f.temporary();
                    f.line(format!("var {t} = true"));
                    Some(t)
                } else {
                    None
                };
                f.line("while true {");
                f.indent += 1;
                if let (Some(t), Some(step)) = (&first, step) {
                    f.line(format!("if !{t} {{"));
                    f.indent += 1;
                    self.effect(f, step)?;
                    f.indent -= 1;
                    f.line("}");
                    f.line(format!("{t} = false"));
                }
                if let Some(c) = c {
                    self.leave_unless(f, c)?;
                }
                f.indent -= 1;
                self.inside(f, body, result)?;
                if let (None, Some(step)) = (&first, step) {
                    if !always_returns(body) {
                        f.indent += 1;
                        self.effect(f, step)?;
                        f.indent -= 1;
                    }
                }
                f.line("}");
            }
            Stmt::DoWhile(body, c) => {
                if continues(body) {
                    let t = f.temporary();
                    f.line(format!("var {t} = true"));
                    f.line("while true {");
                    f.indent += 1;
                    f.line(format!("if !{t} {{"));
                    f.indent += 1;
                    self.leave_unless(f, c)?;
                    f.indent -= 1;
                    f.line("}");
                    f.line(format!("{t} = false"));
                    f.indent -= 1;
                    self.inside(f, body, result)?;
                } else if matches!(c.kind, E::Int(0)) {
                    // `do { } while (0)`, as macros are written.
                    f.line("while true {");
                    self.inside(f, body, result)?;
                    if !always_returns(body) {
                        f.line("    break");
                    }
                } else {
                    f.line("while true {");
                    self.inside(f, body, result)?;
                    f.indent += 1;
                    self.leave_unless(f, c)?;
                    f.indent -= 1;
                }
                f.line("}");
            }
            Stmt::Return(Some(e)) if result != K::Void => {
                let v = self.value(f, e)?;
                let text = match (v.k, result) {
                    (K::Ptr, K::Ptr) => v.text,
                    _ => self.convert(f, v, result)?,
                };
                f.line(format!("return {text}"));
            }
            Stmt::Return(e) => {
                if let Some(e) = e {
                    self.effect(f, e)?;
                }
                f.line("return");
            }
            Stmt::Asm(a) => self.asm(f, a)?,
            Stmt::Break => f.line("break"),
            Stmt::Continue => f.line("continue"),
        }
        Ok(())
    }

    fn translate(&mut self, name: &str) -> Mapped<(String, bool)> {
        let inlines = self.inlines;
        let inline = &inlines[name];
        if inline.generic {
            let to = self.converter();
            return generic(name, inline, &to).map(|text| (text, false));
        }
        let body = inline.body.as_ref().map_err(Clone::clone)?;
        let spelled = spell(name).ok_or("a name Pelago cannot write")?;
        let result = self.kind(&inline.result)?;
        let mut f = Function {
            indent: 1,
            ..Function::default()
        };
        let mut changed = HashSet::new();
        assigned(body, &mut changed);
        let mut signature = Vec::new();
        for (c_name, ty) in &inline.params {
            let k = self.kind(ty)?;
            let type_name = self.type_text(k)?;
            let local = f.fresh(&spell(c_name).ok_or("a parameter name Pelago cannot write")?);
            f.names.insert(c_name.clone(), local.clone());
            if changed.contains(c_name) && inline.is_macro {
                signature.push(format!("inout {local}: {type_name}"));
            } else if changed.contains(c_name) {
                let given = f.fresh(&format!("{local}_in"));
                signature.push(format!("{given}: {type_name}"));
                f.line(format!("var {local} = {given}"));
            } else {
                signature.push(format!("{local}: {type_name}"));
            }
        }
        self.statements(&mut f, body, result)?;
        if result != K::Void && !body.iter().any(always_returns) {
            f.line("panic(\"the C function gives no value here\")");
        }
        let arrow = if result == K::Void {
            String::new()
        } else {
            format!(" -> {}", self.type_text(result)?)
        };
        let unsafe_ = if f.unsafe_ { "unsafe " } else { "" };
        Ok((
            format!(
                "pub {unsafe_}fn {spelled}({}){arrow} {{\n{}\n}}",
                signature.join(", "),
                f.lines.join("\n")
            ),
            f.unsafe_,
        ))
    }

    /// Translates an inline function once, and says whether calling it is unsafe.
    pub(super) fn inline(&mut self, name: &str) -> Mapped<bool> {
        match self.translated.get(name) {
            Some(Some(done)) => return done.clone(),
            Some(None) => return Err(format!("`{name}`, which calls itself")),
            None => {}
        }
        self.translated.insert(name.to_string(), None);
        let done = self.translate(name).map(|(text, unsafe_)| {
            self.functions.push(text);
            unsafe_
        });
        self.translated.insert(name.to_string(), Some(done.clone()));
        done
    }
}
