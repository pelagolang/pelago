//! Constant expressions, with C's types, so that `sizeof`, casts and unsigned wrap-around come out right.

use super::cond;
use super::ctype::{Float, Int, Type};
use super::layout;
use super::lex::Kind;
use super::parse::Parser;

/// A value and its C type. `value` is `None` for an expression that has a type but is not a constant.
#[derive(Clone, Debug)]
pub struct Value {
    pub ty: Type,
    pub value: Option<Scalar>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Scalar {
    Int(i128),
    Float(f64),
}

impl Value {
    pub fn int(v: i128) -> Value {
        Value {
            ty: Type::Int(Int::Int),
            value: Some(Scalar::Int(v)),
        }
    }

    pub fn unknown(ty: Type) -> Value {
        Value { ty, value: None }
    }
}

impl Parser<'_> {
    /// An integer constant expression.
    pub fn constant(&mut self) -> Result<i128, String> {
        match self.conditional()?.value {
            Some(Scalar::Int(v)) => Ok(v),
            Some(Scalar::Float(f)) => Ok(f as i128),
            None => Err("not a constant expression".into()),
        }
    }

    pub fn expression(&mut self) -> Result<Value, String> {
        let mut v = self.conditional()?;
        while self.eat(",") {
            v = self.conditional()?;
        }
        Ok(v)
    }

    pub fn conditional(&mut self) -> Result<Value, String> {
        self.enter()?;
        let c = self.binary(1)?;
        let v = if self.eat("?") {
            let a = if self.peek() == ":" {
                c.clone()
            } else {
                self.expression()?
            };
            self.expect(":")?;
            let b = self.conditional()?;
            let ty = self.common(&a.ty, &b.ty);
            let value = match c.value {
                Some(Scalar::Int(0)) => b.value,
                Some(Scalar::Float(0.0)) => b.value,
                Some(_) => a.value,
                None => None,
            };
            self.convert(
                Value {
                    ty: ty.clone(),
                    value,
                },
                &ty,
            )
        } else {
            c
        };
        self.leave();
        Ok(v)
    }

    fn binary(&mut self, min: u8) -> Result<Value, String> {
        let mut left = self.unary()?;
        loop {
            let op = self.peek().to_string();
            let p = match op.as_str() {
                "*" | "/" | "%" => 10,
                "+" | "-" => 9,
                "<<" | ">>" => 8,
                "<" | ">" | "<=" | ">=" => 7,
                "==" | "!=" => 6,
                "&" => 5,
                "^" => 4,
                "|" => 3,
                "&&" => 2,
                "||" => 1,
                _ => return Ok(left),
            };
            if p < min {
                return Ok(left);
            }
            self.skip_one();
            let right = self.binary(p + 1)?;
            left = self.apply(&op, left, right);
        }
    }

    /// The type both sides of an operator are converted to.
    pub(crate) fn common(&mut self, a: &Type, b: &Type) -> Type {
        let (a, b) = (self.promote(a), self.promote(b));
        match (&a, &b) {
            (Type::Float(x), Type::Float(y)) => {
                Type::Float(if rank_f(*x) >= rank_f(*y) { *x } else { *y })
            }
            (Type::Float(_), _) => a,
            (_, Type::Float(_)) => b,
            (Type::Int(x), Type::Int(y)) => {
                let t = self.target();
                let (sx, sy) = (layout::signed(*x, t), layout::signed(*y, t));
                if sx == sy {
                    return if rank(*x) >= rank(*y) { a } else { b };
                }
                let (s, u) = if sx { (*x, *y) } else { (*y, *x) };
                if rank(u) >= rank(s) {
                    Type::Int(u)
                } else if layout::int_size(s, t) > layout::int_size(u, t) {
                    Type::Int(s)
                } else {
                    Type::Int(unsigned_of(s))
                }
            }
            _ => a,
        }
    }

    pub(crate) fn promote(&mut self, t: &Type) -> Type {
        match t.resolved() {
            Type::Bool => Type::Int(Int::Int),
            Type::Int(Int::Char | Int::SChar | Int::UChar | Int::Short | Int::UShort) => {
                Type::Int(Int::Int)
            }
            Type::Enum(id) => {
                let e = &self.unit.enums[*id];
                let u = e.underlying.clone();
                match u {
                    Some(u) => self.promote(&u),
                    None => {
                        let big = e.values.iter().any(|v| v.1 > i128::from(i32::MAX));
                        Type::Int(if !big {
                            Int::Int
                        } else if e
                            .values
                            .iter()
                            .any(|v| v.1 < 0 || v.1 > i128::from(u32::MAX))
                        {
                            Int::LongLong
                        } else {
                            Int::UInt
                        })
                    }
                }
            }
            other => other.clone(),
        }
    }

    /// Converts a value to a type, wrapping integers to its width.
    pub fn convert(&mut self, v: Value, to: &Type) -> Value {
        let t = self.target();
        let value = v.value.and_then(|s| match to.resolved() {
            Type::Bool => Some(Scalar::Int(match s {
                Scalar::Int(i) => i128::from(i != 0),
                Scalar::Float(f) => i128::from(f != 0.0),
            })),
            Type::Int(k) => {
                let i = match s {
                    Scalar::Int(i) => i,
                    Scalar::Float(f) => f as i128,
                };
                Some(Scalar::Int(wrap(
                    i,
                    layout::int_size(*k, t) * 8,
                    layout::signed(*k, t),
                )))
            }
            Type::Enum(_) => Some(s),
            Type::Float(f) => {
                let x = match s {
                    Scalar::Int(i) => i as f64,
                    Scalar::Float(x) => x,
                };
                Some(Scalar::Float(if *f == Float::Float {
                    f64::from(x as f32)
                } else {
                    x
                }))
            }
            // A pointer made from a number, as `((void*)-1)`.
            Type::Pointer(_) => match s {
                Scalar::Int(i) => Some(Scalar::Int(wrap(i, 64, false))),
                Scalar::Float(_) => None,
            },
            _ => None,
        });
        Value {
            ty: to.clone(),
            value,
        }
    }

    fn apply(&mut self, op: &str, a: Value, b: Value) -> Value {
        if matches!(op, "&&" | "||") {
            let truth = |v: &Value| {
                v.value
                    .map(|s| !matches!(s, Scalar::Int(0)) && s != Scalar::Float(0.0))
            };
            let value = match (op, truth(&a), truth(&b)) {
                ("&&", Some(false), _) => Some(false),
                ("&&", Some(true), y) => y,
                ("||", Some(true), _) => Some(true),
                ("||", Some(false), y) => y,
                _ => None,
            };
            return Value {
                ty: Type::Int(Int::Int),
                value: value.map(|b| Scalar::Int(b.into())),
            };
        }
        if matches!(op, "<<" | ">>") {
            let ty = self.promote(&a.ty);
            let a = self.convert(a, &ty);
            let value = match (a.value, b.value) {
                (Some(Scalar::Int(x)), Some(Scalar::Int(n))) if (0..128).contains(&n) => {
                    Some(Scalar::Int(if op == "<<" {
                        x.wrapping_shl(n as u32)
                    } else {
                        x >> n
                    }))
                }
                _ => None,
            };
            return self.convert(
                Value {
                    ty: ty.clone(),
                    value,
                },
                &ty,
            );
        }
        // Pointer arithmetic has a type but no constant here.
        if matches!(a.ty.resolved(), Type::Pointer(_) | Type::Array(..))
            || matches!(b.ty.resolved(), Type::Pointer(_) | Type::Array(..))
        {
            let comparison = matches!(op, "<" | ">" | "<=" | ">=" | "==" | "!=");
            let ty = if comparison {
                Type::Int(Int::Int)
            } else if matches!(a.ty.resolved(), Type::Pointer(_) | Type::Array(..)) {
                if matches!(b.ty.resolved(), Type::Pointer(_) | Type::Array(..)) {
                    Type::Int(Int::Long)
                } else {
                    a.ty
                }
            } else {
                b.ty
            };
            return Value::unknown(ty);
        }
        let ty = self.common(&a.ty, &b.ty);
        let (a, b) = (self.convert(a, &ty), self.convert(b, &ty));
        let comparison = matches!(op, "<" | ">" | "<=" | ">=" | "==" | "!=");
        let value = match (a.value, b.value) {
            (Some(Scalar::Int(x)), Some(Scalar::Int(y))) => {
                let unsigned = matches!(ty, Type::Int(k) if !layout::signed(k, self.target()));
                let (ux, uy) = (x as u128, y as u128);
                match op {
                    "+" => Some(x.wrapping_add(y)),
                    "-" => Some(x.wrapping_sub(y)),
                    "*" => Some(x.wrapping_mul(y)),
                    "/" if unsigned => ux.checked_div(uy).map(|v| v as i128),
                    "/" => x.checked_div(y),
                    "%" if unsigned => ux.checked_rem(uy).map(|v| v as i128),
                    "%" => x.checked_rem(y),
                    "&" => Some(x & y),
                    "|" => Some(x | y),
                    "^" => Some(x ^ y),
                    "<" => Some(i128::from(x < y)),
                    ">" => Some(i128::from(x > y)),
                    "<=" => Some(i128::from(x <= y)),
                    ">=" => Some(i128::from(x >= y)),
                    "==" => Some(i128::from(x == y)),
                    _ => Some(i128::from(x != y)),
                }
                .map(Scalar::Int)
            }
            (Some(Scalar::Float(x)), Some(Scalar::Float(y))) => match op {
                "+" => Some(Scalar::Float(x + y)),
                "-" => Some(Scalar::Float(x - y)),
                "*" => Some(Scalar::Float(x * y)),
                "/" => Some(Scalar::Float(x / y)),
                "<" => Some(Scalar::Int(i128::from(x < y))),
                ">" => Some(Scalar::Int(i128::from(x > y))),
                "<=" => Some(Scalar::Int(i128::from(x <= y))),
                ">=" => Some(Scalar::Int(i128::from(x >= y))),
                "==" => Some(Scalar::Int(i128::from(x == y))),
                "!=" => Some(Scalar::Int(i128::from(x != y))),
                _ => None,
            },
            _ => None,
        };
        let ty = if comparison { Type::Int(Int::Int) } else { ty };
        self.convert(
            Value {
                ty: ty.clone(),
                value,
            },
            &ty,
        )
    }

    /// A unary expression, such as `sizeof x`.
    pub(crate) fn expression_prefix(&mut self) -> Result<Value, String> {
        self.unary()
    }

    fn unary(&mut self) -> Result<Value, String> {
        self.enter()?;
        let v = self.unary_inner();
        self.leave();
        v
    }

    fn unary_inner(&mut self) -> Result<Value, String> {
        let op = self.peek().to_string();
        match op.as_str() {
            "-" | "+" | "~" => {
                self.skip_one();
                let v = self.unary()?;
                let ty = self.promote(&v.ty);
                let v = self.convert(v, &ty);
                let value = v.value.and_then(|s| match (op.as_str(), s) {
                    ("-", Scalar::Int(i)) => Some(Scalar::Int(i.wrapping_neg())),
                    ("-", Scalar::Float(f)) => Some(Scalar::Float(-f)),
                    ("~", Scalar::Int(i)) => Some(Scalar::Int(!i)),
                    ("+", s) => Some(s),
                    _ => None,
                });
                Ok(self.convert(
                    Value {
                        ty: ty.clone(),
                        value,
                    },
                    &ty,
                ))
            }
            "!" => {
                self.skip_one();
                let v = self.unary()?;
                let value = v.value.map(|s| {
                    Scalar::Int(i128::from(
                        matches!(s, Scalar::Int(0)) || s == Scalar::Float(0.0),
                    ))
                });
                Ok(Value {
                    ty: Type::Int(Int::Int),
                    value,
                })
            }
            "*" => {
                self.skip_one();
                let v = self.unary()?;
                Ok(Value::unknown(element(&v.ty)))
            }
            "&" => {
                self.skip_one();
                let v = self.unary()?;
                Ok(Value::unknown(Type::Pointer(Box::new(v.ty))))
            }
            "++" | "--" => {
                self.skip_one();
                let v = self.unary()?;
                Ok(Value::unknown(v.ty))
            }
            "__extension__" => {
                self.skip_one();
                self.unary()
            }
            "sizeof" | "_Alignof" | "__alignof__" | "__alignof" | "alignof" => {
                self.skip_one();
                let ty = if self.peek() == "(" && self.starts_type(self.peek_at(1)) {
                    self.skip_one();
                    let t = self.type_name()?;
                    self.expect(")")?;
                    // `sizeof (int){0}` is a compound literal.
                    if self.peek() == "{" {
                        self.skip_group();
                    }
                    t
                } else {
                    self.unary()?.ty
                };
                let l = layout::of(&self.unit, &ty, self.target())?;
                let n = if op == "sizeof" { l.size } else { l.align };
                let kind = if self.target().os == super::target::Os::Windows {
                    Int::ULongLong
                } else {
                    Int::ULong
                };
                Ok(Value {
                    ty: Type::Int(kind),
                    value: Some(Scalar::Int(n.into())),
                })
            }
            "(" if self.starts_type(self.peek_at(1)) => {
                self.skip_one();
                let ty = self.type_name()?;
                self.expect(")")?;
                if self.peek() == "{" {
                    self.skip_group();
                    return self.postfix(Value::unknown(ty));
                }
                let v = self.unary()?;
                Ok(self.convert(v, &ty))
            }
            _ => {
                let v = self.primary()?;
                self.postfix(v)
            }
        }
    }

    fn postfix(&mut self, mut v: Value) -> Result<Value, String> {
        loop {
            match self.peek() {
                "[" => {
                    self.skip_one();
                    self.expression()?;
                    self.expect("]")?;
                    v = Value::unknown(element(&v.ty));
                }
                "(" => {
                    self.skip_group();
                    let result = match v.ty.resolved() {
                        Type::Function(s) => s.result.clone(),
                        Type::Pointer(p) => match p.resolved() {
                            Type::Function(s) => s.result.clone(),
                            _ => Type::Int(Int::Int),
                        },
                        _ => Type::Int(Int::Int),
                    };
                    v = Value::unknown(result);
                }
                "." | "->" => {
                    let arrow = self.peek() == "->";
                    self.skip_one();
                    let name = self.word().to_string();
                    let base = if arrow { element(&v.ty) } else { v.ty.clone() };
                    v = Value::unknown(
                        self.member(&base, &name, 0)
                            .ok_or_else(|| format!("no member `{name}`"))?,
                    );
                }
                "++" | "--" => {
                    self.skip_one();
                    v.value = None;
                }
                _ => return Ok(v),
            }
        }
    }

    pub(crate) fn member(&self, ty: &Type, name: &str, depth: u32) -> Option<Type> {
        let Type::Record(id) = ty.resolved() else {
            return None;
        };
        for f in &self.unit.records[*id].fields {
            match &f.name {
                Some(n) if n == name => return Some(f.ty.clone()),
                None if depth < 32 => {
                    if let Some(t) = self.member(&f.ty, name, depth + 1) {
                        return Some(t);
                    }
                }
                _ => {}
            }
        }
        None
    }

    /// The offset in bytes of `a.b[2].c` inside a record.
    fn offset_of(&mut self, ty: &Type) -> Result<u64, String> {
        let mut ty = ty.clone();
        let mut at = 0u64;
        loop {
            let name = self.word().to_string();
            let (offset, field) = self
                .field_offset(&ty, &name, 0)
                .ok_or_else(|| format!("no member `{name}`"))?;
            at += offset;
            ty = field;
            while self.eat("[") {
                let i = self.constant()? as u64;
                self.expect("]")?;
                ty = element(&ty);
                at += i * layout::of(&self.unit, &ty, self.target())?.size;
            }
            if !self.eat(".") {
                return Ok(at);
            }
        }
    }

    fn field_offset(&self, ty: &Type, name: &str, depth: u32) -> Option<(u64, Type)> {
        let Type::Record(id) = ty.resolved() else {
            return None;
        };
        let r = &self.unit.records[*id];
        let l = layout::record(&self.unit, r, self.target()).ok()?;
        for (f, p) in r.fields.iter().zip(&l.places) {
            match &f.name {
                Some(n) if n == name => return Some((p.byte(), f.ty.clone())),
                None if depth < 32 => {
                    if let Some((o, t)) = self.field_offset(&f.ty, name, depth + 1) {
                        return Some((p.byte() + o, t));
                    }
                }
                _ => {}
            }
        }
        None
    }

    fn primary(&mut self) -> Result<Value, String> {
        let kind = self.peek_kind();
        let text = self.word().to_string();
        match kind {
            Some(Kind::Number) => literal(&text, self.target()),
            Some(Kind::Char) => {
                let v = i128::from(cond::character(&text));
                Ok(Value {
                    ty: Type::Int(Int::Int),
                    value: Some(Scalar::Int(v)),
                })
            }
            Some(Kind::Str) => {
                let mut len = text.len().saturating_sub(2) as u64;
                while self.peek_kind() == Some(Kind::Str) {
                    len += self.word().len().saturating_sub(2) as u64;
                }
                Ok(Value::unknown(Type::Array(
                    Box::new(Type::Int(Int::Char)),
                    Some(len + 1),
                )))
            }
            Some(Kind::Ident) if text == "__builtin_offsetof" => {
                self.expect("(")?;
                let ty = self.type_name()?;
                self.expect(",")?;
                let at = self.offset_of(&ty)?;
                self.expect(")")?;
                Ok(Value {
                    ty: Type::Int(Int::ULong),
                    value: Some(Scalar::Int(at.into())),
                })
            }
            Some(Kind::Ident) => match self.named(&text) {
                Some(v) => Ok(v),
                None if self.peek() == "(" => Ok(Value::unknown(Type::Int(Int::Int))),
                None => Err(format!("`{text}` is not a constant")),
            },
            _ if text == "(" => {
                let v = self.expression()?;
                self.expect(")")?;
                Ok(v)
            }
            _ => Err(format!("unexpected `{text}` in an expression")),
        }
    }
}

/// What a pointer or array holds.
fn element(t: &Type) -> Type {
    match t.resolved() {
        Type::Pointer(e) | Type::Array(e, _) => (**e).clone(),
        _ => Type::Int(Int::Int),
    }
}

fn rank(k: Int) -> u8 {
    match k {
        Int::Char | Int::SChar | Int::UChar => 1,
        Int::Short | Int::UShort => 2,
        Int::Int | Int::UInt => 3,
        Int::Long | Int::ULong => 4,
        Int::LongLong | Int::ULongLong => 5,
        Int::Int128 | Int::UInt128 => 6,
    }
}

fn rank_f(f: Float) -> u8 {
    match f {
        Float::Half => 0,
        Float::Float => 1,
        Float::Double => 2,
        Float::LongDouble => 3,
        Float::Float128 => 4,
    }
}

fn unsigned_of(k: Int) -> Int {
    match k {
        Int::Char | Int::SChar => Int::UChar,
        Int::Short => Int::UShort,
        Int::Int => Int::UInt,
        Int::Long => Int::ULong,
        Int::LongLong => Int::ULongLong,
        Int::Int128 => Int::UInt128,
        other => other,
    }
}

fn wrap(v: i128, bits: u64, signed: bool) -> i128 {
    if bits >= 128 {
        return v;
    }
    let low = (v as u128) & ((1u128 << bits) - 1);
    if signed && low >> (bits - 1) != 0 {
        (low as i128) - (1i128 << bits)
    } else {
        low as i128
    }
}

/// A numeric literal with the type C gives it.
pub fn literal(text: &str, t: super::target::Target) -> Result<Value, String> {
    let lower = text.replace('\'', "").to_ascii_lowercase();
    let hex = lower.starts_with("0x");
    let is_float = lower.contains('.')
        || (!hex && lower.contains('e') && !lower.ends_with("i64"))
        || (hex && lower.contains('p'));
    if is_float {
        let (body, kind) = if let Some(b) = lower.strip_suffix("f128") {
            (b, Float::Float128)
        } else if let Some(b) = lower.strip_suffix("f64") {
            (b, Float::Double)
        } else if let Some(b) = lower.strip_suffix("f32") {
            (b, Float::Float)
        } else if let Some(b) = lower.strip_suffix('f') {
            (b, Float::Float)
        } else if let Some(b) = lower.strip_suffix('l') {
            (b, Float::LongDouble)
        } else {
            (lower.as_str(), Float::Double)
        };
        let v = if hex {
            hex_float(body)
        } else {
            body.parse::<f64>().ok()
        };
        let v = v.ok_or_else(|| format!("`{text}` is not a number"))?;
        let v = if kind == Float::Float {
            f64::from(v as f32)
        } else {
            v
        };
        return Ok(Value {
            ty: Type::Float(kind),
            value: Some(Scalar::Float(v)),
        });
    }
    let v = cond::number(text)?;
    let suffix: String = lower
        .chars()
        .rev()
        .take_while(|c| matches!(c, 'u' | 'l'))
        .collect();
    let unsigned = suffix.contains('u') || lower.ends_with("ui64") || lower.ends_with("ui32");
    let longs = if lower.ends_with("i64") {
        2
    } else {
        suffix.matches('l').count()
    };
    let decimal = !lower.starts_with('0');
    let candidates: &[Int] = &[
        Int::Int,
        Int::UInt,
        Int::Long,
        Int::ULong,
        Int::LongLong,
        Int::ULongLong,
    ];
    let kind = candidates.iter().copied().find(|k| {
        let signed = layout::signed(*k, t);
        let bits = layout::int_size(*k, t) * 8;
        let fits = v.bits <= (u64::MAX >> (64 - bits)) >> u32::from(signed);
        let long_enough = rank(*k) >= 3 + longs as u8;
        // A decimal literal without `u` stays signed.
        let allowed = if unsigned {
            !signed
        } else {
            signed || !decimal
        };
        fits && long_enough && allowed
    });
    Ok(Value {
        ty: Type::Int(kind.unwrap_or(Int::ULongLong)),
        value: Some(Scalar::Int(v.bits.into())),
    })
}

fn hex_float(s: &str) -> Option<f64> {
    let s = s.strip_prefix("0x")?;
    let (mantissa, exponent) = s.split_once('p')?;
    let exponent: i32 = exponent.parse().ok()?;
    let (whole, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut v = 0f64;
    for c in whole.chars() {
        v = v * 16.0 + f64::from(c.to_digit(16)?);
    }
    let mut scale = 1.0 / 16.0;
    for c in frac.chars() {
        v += f64::from(c.to_digit(16)?) * scale;
        scale /= 16.0;
    }
    Some(v * 2f64.powi(exponent))
}
