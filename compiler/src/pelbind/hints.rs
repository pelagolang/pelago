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
    /// By C name, in the order written.
    pub wrappers: Vec<(String, Wrapper)>,
    /// C names and the names their wrappers have.
    pub rename: Vec<(String, String)>,
}

/// What the headers cannot say about one function.
#[derive(Debug, Default, Clone)]
pub struct Wrapper {
    pub out: Option<String>,
    pub error: Option<String>,
    pub destroys: Option<String>,
    pub returns: Option<String>,
    pub free: Option<String>,
    /// A pointer C reads or writes, and the parameter that says how long it is.
    pub slice: Option<(String, String)>,
    /// A buffer C fills, and the parameter that holds its room and then what was written.
    pub filled: Option<(String, String)>,
    /// Pointers to pass as `NULL`.
    pub null: Vec<String>,
}

fn wrapper(name: &str, node: &Node) -> Result<Wrapper, String> {
    let mut w = Wrapper::default();
    let Val::Table(table) = &node.v else {
        return Err(format!("the wrapper of `{name}` is a map of hints"));
    };
    for e in &table.entries {
        let key = e.key.as_str();
        let text = || match &e.node.v {
            Val::Str(s) => Ok(s.clone()),
            _ => Err(format!("`{key}` of `{name}` is a text")),
        };
        let pair = || match texts(&e.node, key)?.as_slice() {
            [a, b] => Ok((a.clone(), b.clone())),
            _ => Err(format!("`{key}` of `{name}` is a pointer and its length")),
        };
        match key {
            "out" => w.out = Some(text()?),
            "error" => w.error = Some(text()?),
            "destroys" => w.destroys = Some(text()?),
            "returns" => {
                let kind = text()?;
                if !matches!(kind.as_str(), "library_string" | "owned_string") {
                    return Err("`returns` is `library_string` or `owned_string`".into());
                }
                w.returns = Some(kind);
            }
            "free" => w.free = Some(text()?),
            "slice" => w.slice = Some(pair()?),
            "filled" => w.filled = Some(pair()?),
            "null" => w.null = texts(&e.node, key)?,
            other => return Err(format!("unknown key `{other}` in the wrapper of `{name}`")),
        }
    }
    Ok(w)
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
            "wrappers" => {
                let Val::Table(all) = &entry.node.v else {
                    return Err("`wrappers` maps a function's name to its hints".into());
                };
                for w in &all.entries {
                    hints
                        .wrappers
                        .push((w.key.clone(), wrapper(&w.key, &w.node)?));
                }
            }
            "rename" => {
                let Val::Table(all) = &entry.node.v else {
                    return Err("`rename` maps a C name to a new one".into());
                };
                for r in &all.entries {
                    let Val::Str(new) = &r.node.v else {
                        return Err(format!("the new name of `{}` is a text", r.key));
                    };
                    hints.rename.push((r.key.clone(), new.clone()));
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
