//! `pelbind.yaml`: what a run needs that the headers cannot say. Every key is checked, so that a misspelt hint
//! is an error rather than silently nothing.

use super::ctype::{Float, Int, Type};
use crate::yaml::{self, Node, Val};

#[derive(Default, Debug)]
pub struct Hints {
    pub headers: Vec<String>,
    pub link: Vec<String>,
    pub allow: Vec<String>,
    /// `NAME` or `NAME=value`, as after `-D`.
    pub defines: Vec<String>,
    /// The signature of a function-like macro.
    pub types: Vec<(String, Signature)>,
}

#[derive(Debug, Clone)]
pub struct Signature {
    pub params: Vec<Type>,
    pub result: Type,
}

fn texts(node: &Node, key: &str) -> Result<Vec<String>, String> {
    let wrong = || format!("`{key}` is a list of texts");
    let Val::Arr(items) = &node.v else {
        return Err(wrong());
    };
    items
        .iter()
        .map(|n| match &n.v {
            Val::Str(s) => Ok(s.clone()),
            _ => Err(wrong()),
        })
        .collect()
}

/// A Pelago type name as the C type of the same size.
fn c_type(name: &str) -> Result<Type, String> {
    Ok(match name {
        "int8" => Type::Int(Int::SChar),
        "uint8" => Type::Int(Int::UChar),
        "int16" => Type::Int(Int::Short),
        "uint16" => Type::Int(Int::UShort),
        "int32" => Type::Int(Int::Int),
        "uint32" => Type::Int(Int::UInt),
        "int" | "int64" => Type::Int(Int::LongLong),
        "uint64" => Type::Int(Int::ULongLong),
        "bool" => Type::Bool,
        "float32" => Type::Float(Float::Float),
        "float" | "float64" => Type::Float(Float::Double),
        "ptr" => Type::Pointer(Box::new(Type::Void)),
        other => return Err(format!("`{other}` is not a type a hint can use")),
    })
}

/// `(uint16, int) -> uint16`; no arrow for a macro without a value.
fn signature(text: &str) -> Result<Signature, String> {
    let wrong = || format!("`{text}` is not a signature such as `(uint16) -> uint16`");
    let (params, result) = match text.split_once("->") {
        Some((p, r)) => (p.trim(), c_type(r.trim())?),
        None => (text.trim(), Type::Void),
    };
    let inner = params
        .strip_prefix('(')
        .and_then(|p| p.strip_suffix(')'))
        .ok_or_else(wrong)?;
    let params = inner
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(c_type)
        .collect::<Result<_, _>>()?;
    Ok(Signature { params, result })
}

pub fn parse(source: &str) -> Result<Hints, String> {
    let table = yaml::parse(source).map_err(|e| {
        let line = source[..e.at.min(source.len())].matches('\n').count() + 1;
        format!("line {line}: {}", e.msg)
    })?;
    let mut hints = Hints::default();
    for entry in &table.entries {
        match entry.key.as_str() {
            "headers" => hints.headers = texts(&entry.node, "headers")?,
            "link" => hints.link = texts(&entry.node, "link")?,
            "allow" => hints.allow = texts(&entry.node, "allow")?,
            "defines" => hints.defines = texts(&entry.node, "defines")?,
            "types" => {
                let Val::Table(types) = &entry.node.v else {
                    return Err("`types` maps a macro's name to its signature".into());
                };
                for t in &types.entries {
                    let Val::Str(text) = &t.node.v else {
                        return Err(format!("the signature of `{}` is a text", t.key));
                    };
                    hints.types.push((t.key.clone(), signature(text)?));
                }
            }
            other => return Err(format!("unknown key `{other}`")),
        }
    }
    Ok(hints)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_checked() {
        let h = parse(
            "link:\n  - sqlite3\ntypes:\n  SWAP: (int32, int32)\n  F: \"(uint16) -> uint16\"\n",
        )
        .unwrap();
        assert_eq!(h.link, ["sqlite3"]);
        assert_eq!(h.types.len(), 2);
        assert!(parse("lnk:\n  - x\n").unwrap_err().contains("unknown key"));
        assert!(parse("types:\n  F: uint16\n").is_err());
    }
}
