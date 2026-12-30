//! The arithmetic of `#if`: `intmax_t` and `uintmax_t`, after macros have been expanded.

use super::lex::{Kind, Token};

/// A value and whether it is unsigned.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Value {
    pub bits: u64,
    pub unsigned: bool,
}

impl Value {
    fn signed(v: i64) -> Value {
        Value {
            bits: v as u64,
            unsigned: false,
        }
    }

    pub fn truthy(self) -> bool {
        self.bits != 0
    }
}

struct Eval<'a> {
    tokens: &'a [Token],
    at: usize,
    depth: u32,
}

/// Evaluates a whole controlling expression. An identifier left over after expansion is 0.
pub fn evaluate(tokens: &[Token]) -> Result<Value, String> {
    let mut e = Eval {
        tokens,
        at: 0,
        depth: 0,
    };
    let v = e.comma(true)?;
    match e.tokens.get(e.at) {
        None => Ok(v),
        Some(t) => Err(format!("unexpected `{}` in the condition", t.text)),
    }
}

/// How tightly a binary operator binds.
fn precedence(op: &str) -> Option<u8> {
    Some(match op {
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
        _ => return None,
    })
}

impl Eval<'_> {
    fn peek(&self) -> &str {
        match self.tokens.get(self.at) {
            Some(t) if t.kind == Kind::Punct => &t.text,
            _ => "",
        }
    }

    fn expect(&mut self, p: &str) -> Result<(), String> {
        if self.peek() != p {
            return Err(format!("expected `{p}` in the condition"));
        }
        self.at += 1;
        Ok(())
    }

    fn comma(&mut self, live: bool) -> Result<Value, String> {
        let mut v = self.ternary(live)?;
        while self.peek() == "," {
            self.at += 1;
            v = self.ternary(live)?;
        }
        Ok(v)
    }

    /// `live` is false in a branch that is not taken: it is parsed, but a division by zero there is fine.
    fn ternary(&mut self, live: bool) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > 512 {
            return Err("the condition is nested more than 512 levels deep".into());
        }
        let c = self.binary(1, live)?;
        let v = if self.peek() == "?" {
            self.at += 1;
            let a = if self.peek() == ":" {
                c
            } else {
                self.comma(live && c.truthy())?
            };
            self.expect(":")?;
            let b = self.ternary(live && !c.truthy())?;
            let mut v = if c.truthy() { a } else { b };
            v.unsigned = a.unsigned || b.unsigned;
            v
        } else {
            c
        };
        self.depth -= 1;
        Ok(v)
    }

    fn binary(&mut self, min: u8, live: bool) -> Result<Value, String> {
        let mut left = self.unary(live)?;
        loop {
            let op = self.peek().to_string();
            let Some(p) = precedence(&op).filter(|p| *p >= min) else {
                return Ok(left);
            };
            self.at += 1;
            let right_live = live
                && match op.as_str() {
                    "&&" => left.truthy(),
                    "||" => !left.truthy(),
                    _ => true,
                };
            let right = self.binary(p + 1, right_live)?;
            left = apply(&op, left, right, right_live)?;
        }
    }

    fn unary(&mut self, live: bool) -> Result<Value, String> {
        self.depth += 1;
        if self.depth > 512 {
            return Err("the condition is nested more than 512 levels deep".into());
        }
        let Some(t) = self.tokens.get(self.at) else {
            return Err("the condition ends too early".into());
        };
        self.at += 1;
        let v = match t.kind {
            Kind::Number => number(&t.text)?,
            Kind::Char => Value::signed(character(&t.text)),
            Kind::Ident => Value::signed(0),
            Kind::Punct => match &*t.text {
                "(" => {
                    let v = self.comma(live)?;
                    self.expect(")")?;
                    v
                }
                "+" => self.unary(live)?,
                "-" => {
                    let v = self.unary(live)?;
                    Value {
                        bits: v.bits.wrapping_neg(),
                        ..v
                    }
                }
                "~" => {
                    let v = self.unary(live)?;
                    Value { bits: !v.bits, ..v }
                }
                "!" => Value::signed(!self.unary(live)?.truthy() as i64),
                other => return Err(format!("unexpected `{other}` in the condition")),
            },
            _ => return Err(format!("unexpected `{}` in the condition", t.text)),
        };
        self.depth -= 1;
        Ok(v)
    }
}

fn apply(op: &str, a: Value, b: Value, live: bool) -> Result<Value, String> {
    let unsigned = a.unsigned || b.unsigned;
    let (x, y) = (a.bits, b.bits);
    let (sx, sy) = (x as i64, y as i64);
    let value = |bits| Value { bits, unsigned };
    let truth = |t: bool| Value::signed(t as i64);
    Ok(match op {
        "*" => value(x.wrapping_mul(y)),
        "/" | "%" if y == 0 => {
            if live {
                return Err("division by zero in the condition".into());
            }
            value(0)
        }
        "/" if unsigned => value(x / y),
        "/" => value(sx.wrapping_div(sy) as u64),
        "%" if unsigned => value(x % y),
        "%" => value(sx.wrapping_rem(sy) as u64),
        "+" => value(x.wrapping_add(y)),
        "-" => value(x.wrapping_sub(y)),
        // A shift takes the type of its left side.
        "<<" => Value {
            bits: x.wrapping_shl(y as u32),
            unsigned: a.unsigned,
        },
        ">>" if a.unsigned => Value {
            bits: x.wrapping_shr(y as u32),
            unsigned: true,
        },
        ">>" => Value::signed(sx.wrapping_shr(y as u32)),
        "<" => truth(if unsigned { x < y } else { sx < sy }),
        ">" => truth(if unsigned { x > y } else { sx > sy }),
        "<=" => truth(if unsigned { x <= y } else { sx <= sy }),
        ">=" => truth(if unsigned { x >= y } else { sx >= sy }),
        "==" => truth(x == y),
        "!=" => truth(x != y),
        "&" => value(x & y),
        "^" => value(x ^ y),
        "|" => value(x | y),
        "&&" => truth(x != 0 && y != 0),
        _ => truth(x != 0 || y != 0),
    })
}

/// An integer literal with its suffix.
pub fn number(text: &str) -> Result<Value, String> {
    let clean: String = text.chars().filter(|c| *c != '\'').collect();
    let lower = clean.to_ascii_lowercase();
    let digits = lower.trim_end_matches(['u', 'l', 'z']);
    let suffix = &lower[digits.len()..];
    let (radix, body) = if let Some(h) = digits.strip_prefix("0x") {
        (16, h)
    } else if let Some(b) = digits.strip_prefix("0b") {
        (2, b)
    } else if digits.len() > 1 && digits.starts_with('0') {
        (8, &digits[1..])
    } else {
        (10, digits)
    };
    // MSVC's `i64` and `ui64` suffixes.
    let (body, ms_unsigned) = match body
        .strip_suffix("i64")
        .or_else(|| body.strip_suffix("i32"))
    {
        Some(b) => (b.strip_suffix('u').unwrap_or(b), b.ends_with('u')),
        None => (body, false),
    };
    let bits =
        u64::from_str_radix(body, radix).map_err(|_| format!("`{text}` is not an integer"))?;
    let unsigned = ms_unsigned || suffix.contains('u') || bits > i64::MAX as u64;
    Ok(Value { bits, unsigned })
}

/// The value of a character constant (`char` is signed; a wide one keeps its code point).
pub fn character(text: &str) -> i64 {
    let wide = !text.starts_with('\'');
    let inner = &text[text.find('\'').map_or(0, |i| i + 1)..];
    let inner = inner.strip_suffix('\'').unwrap_or(inner);
    let mut chars = inner.chars();
    let mut values = Vec::new();
    while let Some(c) = chars.next() {
        if c != '\\' {
            values.push(c as i64);
            continue;
        }
        let Some(e) = chars.next() else { break };
        values.push(match e {
            'n' => 10,
            't' => 9,
            'r' => 13,
            'a' => 7,
            'b' => 8,
            'f' => 12,
            'v' => 11,
            'e' => 27,
            'x' | 'u' | 'U' => {
                let mut v = 0i64;
                while let Some(d) = chars.clone().next().and_then(|d| d.to_digit(16)) {
                    v = v.wrapping_mul(16).wrapping_add(d as i64);
                    chars.next();
                }
                v
            }
            '0'..='7' => {
                let mut v = e.to_digit(8).unwrap_or(0) as i64;
                for _ in 0..2 {
                    match chars.clone().next().and_then(|d| d.to_digit(8)) {
                        Some(d) => v = v * 8 + d as i64,
                        None => break,
                    }
                    chars.next();
                }
                v
            }
            other => other as i64,
        });
    }
    match values.as_slice() {
        [v] if !wide => *v as u8 as i8 as i64,
        [v] => *v,
        many => many
            .iter()
            .fold(0i64, |acc, v| (acc << 8 | (v & 0xff)) as i32 as i64),
    }
}

/// The bytes of a narrow string literal (`"..."` or `u8"..."`).
pub fn string(text: &str) -> Option<Vec<u8>> {
    let inner = text
        .strip_prefix("u8")
        .unwrap_or(text)
        .strip_prefix('"')?
        .strip_suffix('"')?;
    let mut out = Vec::new();
    let mut chars = inner.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
            continue;
        }
        let e = chars.next()?;
        let mut digits = |radix: u32, limit: usize, mut v: u32| {
            for _ in 0..limit {
                let Some(d) = chars.peek().and_then(|d| d.to_digit(radix)) else {
                    break;
                };
                v = v.wrapping_mul(radix).wrapping_add(d);
                chars.next();
            }
            v
        };
        match e {
            'x' => out.push(digits(16, usize::MAX, 0) as u8),
            '0'..='7' => out.push(digits(8, 2, e.to_digit(8)?) as u8),
            'u' | 'U' => {
                let v = char::from_u32(digits(16, if e == 'u' { 4 } else { 8 }, 0))?;
                out.extend_from_slice(v.encode_utf8(&mut [0; 4]).as_bytes());
            }
            other => out.push(character(&format!("'\\{other}'")) as u8),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pelbind::lex::lex;

    fn eval(s: &str) -> u64 {
        evaluate(&lex(s, 0)).unwrap().bits
    }

    #[test]
    fn follows_c_arithmetic() {
        assert_eq!(eval("1 + 2 * 3 == 7"), 1);
        assert_eq!(eval("-1 < 0"), 1);
        assert_eq!(eval("-1 < 0u"), 0);
        assert_eq!(eval("0 && 1/0"), 0);
        assert_eq!(eval("1 ? 2 : 1/0"), 2);
        assert_eq!(eval("'a' == 97 && '\\n' == 10 && '\\xff' < 0"), 1);
        assert_eq!(eval("0x10UL + 010 + 0b11"), 27);
        assert!(evaluate(&lex("1/0", 0)).is_err());
    }
}
