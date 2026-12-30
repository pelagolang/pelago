//! C preprocessing tokens (translation phases 2 and 3).
//!
//! Line splices are removed first, and the newlines they held are put back after the logical line, so that every
//! later line keeps its number. Comments become white space. The lexer never fails: a character that starts no
//! token becomes `Kind::Other`, and an unterminated literal runs to the end of its line.

use std::rc::Rc;

/// What a preprocessing token is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Ident,
    Number,
    Char,
    Str,
    Punct,
    Other,
    /// Marks an empty argument next to `##`; never leaves the preprocessor.
    Placemarker,
}

/// A preprocessing token and where it came from.
#[derive(Clone, Debug)]
pub struct Token {
    pub kind: Kind,
    pub text: Rc<str>,
    /// White space (or a comment) stood before it.
    pub space: bool,
    /// It is the first token on its line.
    pub bol: bool,
    pub file: u32,
    pub line: u32,
    /// The macros that must not expand this token again (Prosser's hide set).
    pub hide: Hide,
}

impl Token {
    pub fn is(&self, text: &str) -> bool {
        self.kind == Kind::Punct && &*self.text == text
    }
}

/// An immutable set of macro names.
#[derive(Clone, Default, Debug)]
pub struct Hide(Option<Rc<Vec<Rc<str>>>>);

impl Hide {
    pub fn contains(&self, name: &str) -> bool {
        self.0
            .as_ref()
            .is_some_and(|v| v.iter().any(|n| &**n == name))
    }

    pub fn with(&self, name: &Rc<str>) -> Hide {
        if self.contains(name) {
            return self.clone();
        }
        let mut v = self.0.as_deref().cloned().unwrap_or_default();
        v.push(name.clone());
        Hide(Some(Rc::new(v)))
    }

    pub fn union(&self, other: &Hide) -> Hide {
        match (&self.0, &other.0) {
            (None, _) => other.clone(),
            (_, None) => self.clone(),
            (Some(_), Some(o)) => o.iter().fold(self.clone(), |h, n| h.with(n)),
        }
    }

    pub fn intersection(&self, other: &Hide) -> Hide {
        let Some(v) = &self.0 else {
            return Hide::default();
        };
        let both: Vec<Rc<str>> = v.iter().filter(|n| other.contains(n)).cloned().collect();
        if both.is_empty() {
            Hide::default()
        } else {
            Hide(Some(Rc::new(both)))
        }
    }
}

/// Removes backslash-newline pairs and normalises line ends.
fn splice(source: &str) -> Vec<u8> {
    let src = source.strip_prefix('\u{feff}').unwrap_or(source).as_bytes();
    let mut out = Vec::with_capacity(src.len());
    let mut owed = 0;
    let mut i = 0;
    while i < src.len() {
        let c = src[i];
        if c == b'\r' && src.get(i + 1) == Some(&b'\n') {
            i += 1;
            continue;
        }
        if c == b'\\' {
            let mut j = i + 1;
            while matches!(src.get(j), Some(b' ' | b'\t' | b'\r')) {
                j += 1;
            }
            if src.get(j) == Some(&b'\n') {
                owed += 1;
                i = j + 1;
                continue;
            }
        }
        out.push(c);
        if c == b'\n' {
            out.extend(std::iter::repeat_n(b'\n', owed));
            owed = 0;
        }
        i += 1;
    }
    out.extend(std::iter::repeat_n(b'\n', owed));
    out
}

/// Longest first, so the first match wins.
const PUNCTS: &[&str] = &[
    "%:%:", "...", "<<=", ">>=", "->*", "##", "->", "++", "--", "<<", ">>", "<=", ">=", "==", "!=",
    "&&", "||", "*=", "/=", "%=", "+=", "-=", "&=", "^=", "|=", "::", ".*", "<:", ":>", "<%", "%>",
    "%:", "[", "]", "(", ")", "{", "}", ".", "&", "*", "+", "-", "~", "!", "/", "%", "<", ">", "^",
    "|", "?", ":", ";", "=", ",", "#",
];

fn ident_start(c: u8) -> bool {
    c == b'_' || c == b'$' || c.is_ascii_alphabetic() || c >= 0x80
}

fn ident_part(c: u8) -> bool {
    ident_start(c) || c.is_ascii_digit()
}

/// The digraphs stand for the usual spellings.
fn spelling(punct: &'static str) -> &'static str {
    match punct {
        "<:" => "[",
        ":>" => "]",
        "<%" => "{",
        "%>" => "}",
        "%:" => "#",
        "%:%:" => "##",
        other => other,
    }
}

/// Splits a whole file into tokens.
pub fn lex(source: &str, file: u32) -> Vec<Token> {
    let src = splice(source);
    let mut out = Vec::new();
    let (mut i, mut line, mut space, mut bol) = (0, 1u32, false, true);
    while i < src.len() {
        let c = src[i];
        if c == b'\n' {
            line += 1;
            bol = true;
            space = false;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() || c == 0x0b {
            space = true;
            i += 1;
            continue;
        }
        if c == b'/' && src.get(i + 1) == Some(&b'/') {
            while i < src.len() && src[i] != b'\n' {
                i += 1;
            }
            space = true;
            continue;
        }
        if c == b'/' && src.get(i + 1) == Some(&b'*') {
            i += 2;
            while i < src.len() && !(src[i] == b'*' && src.get(i + 1) == Some(&b'/')) {
                if src[i] == b'\n' {
                    line += 1;
                }
                i += 1;
            }
            i = (i + 2).min(src.len());
            space = true;
            continue;
        }
        let start = i;
        let mut punct = None;
        let kind = if c.is_ascii_digit()
            || (c == b'.' && src.get(i + 1).is_some_and(u8::is_ascii_digit))
        {
            i += 1;
            while i < src.len() {
                let d = src[i];
                if matches!(d, b'e' | b'E' | b'p' | b'P')
                    && matches!(src.get(i + 1), Some(b'+' | b'-'))
                {
                    i += 2;
                } else if ident_part(d)
                    || d == b'.'
                    || (d == b'\'' && src.get(i + 1).is_some_and(|n| ident_part(*n)))
                {
                    i += 1;
                } else {
                    break;
                }
            }
            Kind::Number
        } else if c == b'"' || c == b'\'' || literal_prefix(&src[i..]).is_some() {
            i += literal_prefix(&src[i..]).unwrap_or(0);
            let quote = src[i];
            i += 1;
            while i < src.len() && src[i] != quote && src[i] != b'\n' {
                if src[i] == b'\\' && src.get(i + 1).is_some_and(|n| *n != b'\n') {
                    i += 1;
                }
                i += 1;
            }
            if i < src.len() && src[i] == quote {
                i += 1;
            }
            if quote == b'"' {
                Kind::Str
            } else {
                Kind::Char
            }
        } else if ident_start(c) {
            while i < src.len() && ident_part(src[i]) {
                i += 1;
            }
            Kind::Ident
        } else if let Some(p) = PUNCTS.iter().find(|p| src[i..].starts_with(p.as_bytes())) {
            i += p.len();
            punct = Some(spelling(p));
            Kind::Punct
        } else {
            i += 1;
            Kind::Other
        };
        let text: Rc<str> = match punct {
            Some(p) => p.into(),
            None => String::from_utf8_lossy(&src[start..i]).into(),
        };
        out.push(Token {
            kind,
            text,
            space,
            bol,
            file,
            line,
            hide: Hide::default(),
        });
        space = false;
        bol = false;
    }
    out
}

/// The length of `L`, `u`, `U` or `u8` when a quote follows it.
fn literal_prefix(s: &[u8]) -> Option<usize> {
    let n = match s {
        [b'u', b'8', ..] => 2,
        [b'L' | b'u' | b'U', ..] => 1,
        _ => return None,
    };
    matches!(s.get(n), Some(b'"' | b'\'')).then_some(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(s: &str) -> Vec<String> {
        lex(s, 0).iter().map(|t| t.text.to_string()).collect()
    }

    #[test]
    fn splices_keep_line_numbers() {
        let t = lex("a\\\nb\nc", 0);
        assert_eq!(texts("a\\\nb\nc"), ["ab", "c"]);
        assert_eq!(t[1].line, 3);
    }

    #[test]
    fn literals_numbers_and_punctuators() {
        assert_eq!(
            texts("u8\"a\\\"\" L'x' 1.5e+3f x->y ... <::>"),
            [
                "u8\"a\\\"\"",
                "L'x'",
                "1.5e+3f",
                "x",
                "->",
                "y",
                "...",
                "[",
                "]"
            ]
        );
        assert_eq!(texts("a/**/b // c\n\"open"), ["a", "b", "\"open"]);
    }
}
