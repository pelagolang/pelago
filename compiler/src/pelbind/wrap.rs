//! Safe wrappers: a second module that calls the raw bindings with `unsafe` inside.
//!
//! A function is wrapped only when `pelbind.yaml` names it under `wrappers`, and every pointer it takes or gives
//! must be explained by a hint, by the handle type it belongs to, or by being a `const char *`. Nothing is
//! guessed from names. A wrapper keeps no view of C's memory: it copies, or an owner holds the handle.

use super::emit::{Bound, BoundParam};
use super::hints::Wrapper;

/// A handle type: its name and the function that destroys it.
struct Handle<'a> {
    name: &'a str,
    destroy: &'a str,
}

const BUILTIN: &[&str] = &[
    "int8", "int16", "int32", "int64", "int", "uint8", "uint16", "uint32", "uint64", "bool", "ptr",
    "float", "float32",
];

/// A type of the raw bindings as the wrapper module writes it.
fn outside(ty: &str) -> String {
    if ty.starts_with("ffi.") || ty.starts_with("ext ") || BUILTIN.contains(&ty) {
        ty.to_string()
    } else {
        format!("bindings.{ty}")
    }
}

fn zero(ty: &str) -> Option<&'static str> {
    Some(match ty {
        "ptr" => "ffi.nullPtr()",
        "bool" => "false",
        "float" | "float32" | "ffi.cdouble" | "ffi.cfloat" => "0.0",
        t if BUILTIN.contains(&t) || t.starts_with("ffi.c") => "0",
        _ => return None,
    })
}

/// `!= SQLITE_OK`: the test that says a status is a failure.
fn condition(text: &str, constants: &[String]) -> Result<(String, String), String> {
    let wrong = || format!("`{text}` is not a test such as `!= SQLITE_OK` or `< 0`");
    let (op, value) = text.trim().split_once(' ').ok_or_else(wrong)?;
    if !matches!(op, "!=" | "==" | "<" | ">" | "<=" | ">=") {
        return Err(wrong());
    }
    let value = value.trim();
    let value = if value.parse::<i128>().is_ok() {
        value.to_string()
    } else if constants.iter().any(|c| c == value) {
        format!("bindings.{value}")
    } else {
        return Err(format!("`{value}` is not a constant of the bindings"));
    };
    Ok((op.to_string(), value))
}

fn handle_of<'a>(p: &[String], handles: &[Handle<'a>]) -> Option<&'a str> {
    handles
        .iter()
        .find(|h| p.iter().any(|n| n == h.name))
        .map(|h| h.name)
}

struct Function<'a> {
    signature: Vec<String>,
    before: Vec<String>,
    args: Vec<String>,
    /// What an `out` or `filled` hint hands back: the type, the value and the handle's destroy function.
    given: Option<(String, String)>,
    release: Option<(&'a str, String)>,
}

fn parameter<'a>(
    p: &BoundParam,
    hint: &Wrapper,
    bound: &Bound,
    handles: &[Handle<'a>],
    f: &mut Function<'a>,
) -> Result<(), String> {
    let n = p.name.as_str();
    let is = |list: &[String]| list.iter().any(|x| x == n || *x == p.c_name);
    let out = hint.out.as_deref().is_some_and(|o| o == n || o == p.c_name);
    if is(&hint.null) {
        f.args.push(match p.ty.as_str() {
            "ptr" => "ffi.nullPtr()".to_string(),
            t if t.starts_with("ext ") => format!("ffi.nullFn<{t}>()"),
            _ => return Err(format!("`null` names `{n}`, which is not a pointer")),
        });
        return Ok(());
    }
    if let Some(handle) = handle_of(&p.pointee_names, handles) {
        f.signature.push(format!("{n}: {handle}"));
        f.args.push(format!("{n}.handle"));
        return Ok(());
    }
    if out {
        if let Some(handle) = handle_of(&p.second_names, handles) {
            let destroy = handles.iter().find(|h| h.name == handle).map(|h| h.destroy);
            f.before.push(format!("var {n}_out = ffi.nullPtr()"));
            f.args.push(format!("ffi.address(inout {n}_out)"));
            f.given = Some((
                handle.to_string(),
                format!("{handle} {{ handle: {n}_out }}"),
            ));
            f.release = destroy.map(|d| (d, format!("{n}_out")));
            return Ok(());
        }
        let ty = p.pointee.as_deref().map(outside);
        let (ty, start) = ty
            .as_deref()
            .and_then(|t| Some((t.to_string(), zero(t)?)))
            .ok_or(format!(
                "`out` names `{n}`, which does not point to a number or a handle"
            ))?;
        f.before.push(format!("var {n}_out: {ty} = {start}"));
        f.args.push(format!("ffi.address(inout {n}_out)"));
        f.given = Some((ty, format!("{n}_out")));
        return Ok(());
    }
    // The pointer and length pairs.
    let element = || match p.pointee.as_deref() {
        Some("ffi.cchar" | "ffi.cuchar" | "ffi.cschar") | None => "uint8".to_string(),
        Some(t) => outside(t),
    };
    for (pair, filled) in [(&hint.slice, false), (&hint.filled, true)] {
        let Some((pointer, length)) = pair else {
            continue;
        };
        if pointer == n || *pointer == p.c_name {
            if p.ty != "ptr" {
                return Err(format!("`{n}` is not a pointer"));
            }
            let element = element();
            if filled || !p.const_data {
                f.signature.push(format!("inout {n}: slice<{element}>"));
                f.args.push(format!("ffi.dataMut(inout {n})"));
            } else {
                f.signature.push(format!("{n}: slice<{element}>"));
                f.args.push(format!("ffi.data({n})"));
            }
            return Ok(());
        }
        if length == n || *length == p.c_name {
            let of = bound
                .params
                .iter()
                .find(|q| q.name == *pointer || q.c_name == *pointer)
                .ok_or(format!("there is no parameter `{pointer}`"))?;
            let of = &of.name;
            if filled {
                // C reads the room there is and writes how much it used.
                let ty = p
                    .pointee
                    .as_deref()
                    .map(outside)
                    .ok_or(format!("`filled` needs `{n}` to point to the length"))?;
                f.before
                    .push(format!("var {n}_used: {ty} = sized<{ty}>({of}.len())"));
                f.args.push(format!("ffi.address(inout {n}_used)"));
                f.given = Some(("int".into(), format!("counted({n}_used)")));
            } else {
                f.args
                    .push(format!("sized<{}>({of}.len())", outside(&p.ty)));
            }
            return Ok(());
        }
    }
    if p.pointee.as_deref() == Some("ffi.cchar") && p.const_data {
        f.signature.push(format!("{n}: str"));
        f.before.push(format!("const {n}_c = cText({n})"));
        f.args.push(format!("{n}_c.ptr()"));
        return Ok(());
    }
    if p.ty == "ptr" || p.ty.starts_with("ext ") {
        return Err(format!("no hint says what the pointer `{n}` is"));
    }
    f.signature.push(format!("{n}: {}", outside(&p.ty)));
    f.args.push(n.to_string());
    Ok(())
}

fn wrapper(
    bound: &Bound,
    hint: &Wrapper,
    name: &str,
    handles: &[Handle],
    constants: &[String],
) -> Result<String, String> {
    let mut f = Function {
        signature: Vec::new(),
        before: Vec::new(),
        args: Vec::new(),
        given: None,
        release: None,
    };
    for p in &bound.params {
        parameter(p, hint, bound, handles, &mut f)?;
    }
    let listed = hint.null.iter().chain(&hint.out).chain(
        hint.slice
            .iter()
            .chain(&hint.filled)
            .flat_map(|p| [&p.0, &p.1]),
    );
    for n in listed {
        if !bound.params.iter().any(|p| p.name == *n || p.c_name == *n) {
            return Err(format!("there is no parameter `{n}`"));
        }
    }
    let call = format!("bindings.{}({})", bound.name, f.args.join(", "));
    let mut body = f.before;
    let result;
    if let Some(test) = &hint.error {
        let (op, value) = condition(test, constants)?;
        let status = outside(&bound.result.ty);
        body.push(format!("const status = {call}"));
        body.push(format!("if status {op} {value} {{"));
        if let Some((destroy, holder)) = &f.release {
            body.push(format!(
                "    if !ffi.isNull({holder}) {{ bindings.{destroy}({holder}) }}"
            ));
        }
        body.push("    return err(status)".into());
        body.push("}".into());
        let (ty, given) = f.given.unwrap_or((status.clone(), "status".into()));
        body.push(format!("return ok({given})"));
        result = format!(" -> result<{ty}, {status}>");
    } else if let Some((ty, given)) = f.given {
        body.push(call);
        body.push(format!("return {given}"));
        result = format!(" -> {ty}");
    } else if let Some(kind) = &hint.returns {
        if bound.result.ty != "ptr" {
            return Err("`returns` goes on a function that gives a pointer".into());
        }
        body.push(format!("const given = {call}"));
        body.push("if ffi.isNull(given) { return none }".into());
        body.push("const text = ffi.fromC(given)".into());
        if kind == "owned_string" {
            let free = hint.free.as_deref().ok_or("`owned_string` needs `free`")?;
            body.push(format!("bindings.{free}(given)"));
        }
        body.push("return text".into());
        result = " -> string?".to_string();
    } else if let Some(handle) = handle_of(&bound.result.pointee_names, handles) {
        body.push(format!("const given = {call}"));
        body.push("if ffi.isNull(given) { return none }".into());
        body.push(format!("return {handle} {{ handle: given }}"));
        result = format!(" -> {handle}?");
    } else if bound.result.ty.is_empty() {
        body.push(call);
        result = String::new();
    } else if bound.result.ty == "ptr" || bound.result.ty.starts_with("ext ") {
        return Err("no hint says what the pointer it gives is".into());
    } else {
        body.push(format!("return {call}"));
        result = format!(" -> {}", outside(&bound.result.ty));
    }
    let body: Vec<String> = body.iter().map(|l| format!("        {l}")).collect();
    Ok(format!(
        "pub fn {name}({}){result} {{\n    unsafe {{\n{}\n    }}\n}}",
        f.signature.join(", "),
        body.join("\n")
    ))
}

/// The wrapper module over the bindings in the module `raw`.
pub fn write(
    raw: &str,
    bound: &[Bound],
    constants: &[String],
    hints: &[(String, Wrapper)],
    rename: &[(String, String)],
    banner: &str,
) -> Result<String, String> {
    let find = |c: &str| {
        bound.iter().find(|b| b.c_name == c).ok_or(format!(
            "`wrappers` names `{c}`, which is not a bound function"
        ))
    };
    let mut handles = Vec::new();
    for (c, hint) in hints {
        if let Some(ty) = &hint.destroys {
            let b = find(c)?;
            if b.params.len() != 1 || handle_names(&b.params[0], ty).is_none() {
                return Err(format!(
                    "`{c}` does not take just a `{ty}`, so it cannot destroy one"
                ));
            }
            handles.push(Handle {
                name: ty,
                destroy: &b.name,
            });
        }
    }
    let mut blocks = Vec::new();
    for h in &handles {
        blocks.push(format!(
            "/// Owns a C `{name}`, and destroys it when it goes away.\npub struct {name} {{\n    handle: ptr\n\n    deinit {{\n        unsafe {{\n            bindings.{}(self.handle)\n        }}\n    }}\n}}",
            h.destroy,
            name = h.name
        ));
    }
    let mut text = false;
    for (c, hint) in hints {
        let b = find(c)?;
        if hint.destroys.is_some() {
            continue;
        }
        let name = rename
            .iter()
            .find(|r| r.0 == *c)
            .map_or(b.name.as_str(), |r| r.1.as_str());
        let wrapped = wrapper(b, hint, name, &handles, constants)
            .map_err(|e| format!("the wrapper of `{c}`: {e}"))?;
        text |= wrapped.contains("cText(");
        blocks.push(wrapped);
    }
    let mut out = String::new();
    for line in banner.lines() {
        out.push_str(&format!("/// {line}\n"));
    }
    out.push_str(&format!("\nimport std.ffi\nimport bindings = .{raw}\n\n"));
    if text {
        blocks.push(
            "fn cText(s: str) -> ffi.cstring {\n    switch ffi.cstr(s) {\n        case some(c): return c\n        case none: panic(\"a zero byte inside text given to C\")\n    }\n}"
                .into(),
        );
    }
    // A length that does not fit the other side's type stops.
    if blocks.iter().any(|b| b.contains("sized<")) {
        blocks.push("fn sized<T: integer>(n: int) -> T = n to T".into());
    }
    if blocks.iter().any(|b| b.contains("counted(")) {
        blocks.push("fn counted<T: integer>(n: T) -> int = n to int".into());
    }
    out.push_str(&blocks.join("\n\n"));
    out.push('\n');
    Ok(out)
}

fn handle_names(p: &BoundParam, ty: &str) -> Option<()> {
    p.pointee_names.iter().any(|n| n == ty).then_some(())
}
