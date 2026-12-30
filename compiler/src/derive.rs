//! `@derive(fromJson)`: the decoder of a type, written as source text.
//!
//! The derive appends ordinary Pelago code to the module before it is checked (the spans of the
//! generated items point into the appended text, so nothing else in the compiler has to know about
//! it). The code is what you would write by hand with the helpers of `std.json`:
//! a struct is an object read by field name, an enum without payloads is
//! the text of its case, an enum with payloads is an object with one member named after the case.
//! A type needs `import std.json` in the module that derives it.

use crate::ast::*;
use crate::codes::Code;
use crate::draw::Drawer;
use crate::span::Span;
use std::fmt::Write;

/// What the derive produced for a module: the text to append and what it could not do.
#[derive(Default)]
pub struct Expansion {
    pub text: String,
    pub errors: Vec<(Code, Span, String)>,
    /// Which attribute wrote which part of `text`.
    pub blocks: Vec<Block>,
}

/// A part of the appended text: where it starts, the attribute's place and what to call it.
#[derive(Clone)]
pub struct Block {
    pub start: usize,
    pub attr: Span,
    pub by: String,
}

const ERR: &str = "json.json_error";

/// The whole number types: name, smallest, largest, and the method that narrows an `int` to it.
const WHOLE: [(&str, &str, &str, &str); 6] = [
    ("int8", "-128", "127", "wrapToInt8"),
    ("int16", "-32768", "32767", "wrapToInt16"),
    ("int32", "-2147483648", "2147483647", "wrapToInt32"),
    ("uint8", "0", "255", "wrapToByte"),
    ("uint16", "0", "65535", "wrapToUint16"),
    ("uint32", "0", "4294967295", "wrapToUint32"),
];

/// Writes the decoders of every top-level type that derives `fromJson`.
pub fn expand(src: &str, file: &File) -> Expansion {
    let mut g = Gen {
        src,
        out: String::new(),
        errors: Vec::new(),
        tparams: Vec::new(),
    };
    let mut blocks = Vec::new();
    for stmt in &file.stmts {
        let StmtKind::Item(item) = &stmt.kind else {
            continue;
        };
        if derives(src, &item.attrs, "arbitrary") {
            if let Some(attr) = item.attrs.iter().find(|a| a.name.text(src) == "derive") {
                blocks.push(Block {
                    start: g.out.len(),
                    attr: attr.span,
                    by: "@derive(arbitrary)".to_string(),
                });
            }
            g.arbitrary(item);
        }
    }
    for stmt in &file.stmts {
        let StmtKind::Item(item) = &stmt.kind else {
            continue;
        };
        for (word, to) in [("fromJson", false), ("toJson", true)] {
            if !derives(src, &item.attrs, word) {
                continue;
            }
            if let Some(attr) = item.attrs.iter().find(|a| a.name.text(src) == "derive") {
                blocks.push(Block {
                    start: g.out.len(),
                    attr: attr.span,
                    by: format!("@derive({word})"),
                });
            }
            match &item.kind {
                ItemKind::Struct(d) if to && g.enter(&d.generics, item.span, "toJson") => {
                    g.encode_structure(d)
                }
                ItemKind::Enum(d) if to && g.enter(&d.generics, item.span, "toJson") => {
                    g.encode_enumeration(d)
                }
                ItemKind::Struct(d) if !to && g.enter(&d.generics, item.span, "fromJson") => {
                    g.structure(d, &item.attrs)
                }
                ItemKind::Enum(d) if !to && g.enter(&d.generics, item.span, "fromJson") => {
                    g.enumeration(d, &item.attrs)
                }
                ItemKind::Struct(_) | ItemKind::Enum(_) => {}
                _ => g.errors.push((
                    Code::CannotDerive,
                    item.span,
                    format!("`{word}` can be derived for a struct or an enum"),
                )),
            }
            g.tparams.clear();
        }
    }
    Expansion {
        text: g.out,
        errors: g.errors,
        blocks,
    }
}

fn derives(src: &str, attrs: &[Attr], word: &str) -> bool {
    attrs.iter().any(|a| {
        a.name.text(src) == "derive"
            && a.args
                .iter()
                .any(|e| src[e.span.start as usize..e.span.end as usize].trim() == word)
    })
}

struct Gen<'a> {
    src: &'a str,
    out: String,
    errors: Vec<(Code, Span, String)>,
    /// The type parameters of the generic type being expanded (empty for an ordinary type).
    tparams: Vec<String>,
}

/// One field of an object being read.
struct Slot {
    /// The field's name in the struct (or the label in a variant).
    name: String,
    /// The key in the document: the name, or the text of `@json("key")` on the field.
    key: String,
    ty: Type,
    default: Option<String>,
}

impl<'a> Gen<'a> {
    /// `<name>Arbitrary`: each part drawn from a `std.gen` tape, so the module imports `std.gen`.
    fn arbitrary(&mut self, item: &Item) {
        let (name, generics) = match &item.kind {
            ItemKind::Struct(d) => (d.name, &d.generics),
            ItemKind::Enum(d) => (d.name, &d.generics),
            _ => {
                let msg = "`arbitrary` can be derived for a struct or an enum";
                return self.fail(Code::CannotDerive, item.span, msg);
            }
        };
        if !generics.params.is_empty() {
            let msg = "`arbitrary` cannot be derived for a generic type";
            return self.fail(Code::CannotDerive, item.span, msg);
        }
        let name = name.text(self.src).to_string();
        let mut drawer = Drawer::new("gen", format!("{name}Arbitrary"));
        let body = match &item.kind {
            ItemKind::Struct(d) => {
                let fields: Vec<String> = d
                    .members
                    .iter()
                    .filter_map(|m| match m {
                        Member::Field(f) => {
                            let field = f.name.text(self.src);
                            Some(format!("{field}: {}", drawer.draw(self.src, &f.ty)))
                        }
                        _ => None,
                    })
                    .collect();
                format!(
                    "    const made__ = {name} {{ {} }}\n    tp__.leave!()\n    made__\n",
                    fields.join(", ")
                )
            }
            ItemKind::Enum(d) => {
                // The variants that hold no value of this type come first: 0 is the simplest, and only
                // they are picked once values are nested deep.
                let holds_itself = |v: &Variant| {
                    v.fields.iter().any(|f| {
                        self.text(f.ty.span)
                            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                            .any(|w| w == name)
                    })
                };
                let mut variants: Vec<&Variant> = d.variants.iter().collect();
                variants.sort_by_key(|v| holds_itself(v));
                let flat = variants.iter().filter(|v| !holds_itself(v)).count();
                let all = variants.len();
                let flat = if flat == 0 { all } else { flat };
                let mut body =
                    format!("    const k__ = tp__.below!(tp__.deep() ? {flat} : {all})\n");
                for (k, v) in variants.iter().enumerate() {
                    let values: Vec<String> = v
                        .fields
                        .iter()
                        .map(|f| {
                            let value = drawer.draw(self.src, &f.ty);
                            match &f.label {
                                Some(l) => format!("{}: {value}", l.text(self.src)),
                                None => value,
                            }
                        })
                        .collect();
                    let mut made = format!(".{}", v.name.text(self.src));
                    if !values.is_empty() {
                        made = format!("{made}({})", values.join(", "));
                    }
                    let arm = format!("const made__: {name} = {made}\n        tp__.leave!()\n        return made__");
                    if k + 1 < all {
                        let _ = writeln!(body, "    if k__ == {k} {{\n        {arm}\n    }}");
                    } else {
                        let _ = writeln!(body, "    {arm}");
                    }
                }
                body
            }
            _ => return,
        };
        let vis = match item.mods.vis {
            Vis::Pub | Vis::Export => "pub ",
            _ => "",
        };
        let _ = write!(
            self.out,
            "{}{vis}fn {name}Arbitrary(inout tp__: gen.tape) -> {name} {{\n    tp__.enter!()\n{body}}}\n",
            drawer.code
        );
    }

    fn text(&self, s: Span) -> &'a str {
        &self.src[s.start as usize..s.end as usize]
    }

    /// `@json(strict)` on a type: unknown keys, duplicate keys and invalid UTF-8 are errors.
    fn strict(&self, attrs: &[Attr]) -> bool {
        attrs.iter().any(|a| {
            a.name.text(self.src) == "json"
                && a.args.iter().any(|e| self.text(e.span).trim() == "strict")
        })
    }

    /// The key of a field in the document: the text of `@json("key")`, or the field's own name.
    fn json_key(&self, attrs: &[Attr], name: &str) -> String {
        for a in attrs.iter().filter(|a| a.name.text(self.src) == "json") {
            for e in &a.args {
                let t = self.text(e.span).trim();
                if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
                    return t[1..t.len() - 1].to_string();
                }
            }
        }
        name.to_string()
    }

    /// The key and value types of a `map<K, V>`. A JSON object's keys are text, so `K` is `string`, a whole number, `bool`, or a
    /// type of the program that reads from and writes to text (an enum of cases without values).
    fn map_parts<'t>(&self, ty: &'t Type) -> Option<(&'t Type, &'t Type)> {
        let TypeKind::Path { path, args } = &ty.kind else {
            return None;
        };
        if path.segments.len() != 1 || path.segments[0].text(self.src) != "map" || args.len() != 2 {
            return None;
        }
        match (&args[0], &args[1]) {
            (GenericArg::Type(k), GenericArg::Type(v)) => Some((k, v)),
            _ => None,
        }
    }

    /// How a map key of this type is read: 0 text, 1 whole number, 2 `bool`; `None` for a type with no key form.
    fn key_kind(&self, k: &Type) -> Option<i32> {
        let t = self.text(k.span).trim();
        match t {
            "string" => Some(0),
            "int" | "uint" | "int8" | "int16" | "int32" | "int64" | "uint8" | "uint16"
            | "uint32" | "uint64" => Some(1),
            "bool" => Some(2),
            "float" | "float16" | "float32" | "float64" | "float128" | "float256" | "int128"
            | "uint128" | "int256" | "uint256" => None,
            _ => match &k.kind {
                TypeKind::Path { path, args } if args.is_empty() && path.segments.len() <= 2 => {
                    Some(0)
                }
                _ => None,
            },
        }
    }

    /// Starts a type: remembers its type parameters. False (with an error) for a parameter that is not a type.
    fn enter(&mut self, g: &Generics, span: Span, word: &str) -> bool {
        self.tparams.clear();
        for p in &g.params {
            if p.is_meta {
                self.fail(
                    Code::CannotDerive,
                    span,
                    &format!("`{word}` cannot be derived for a type with a `meta` parameter"),
                );
                self.tparams.clear();
                return false;
            }
            self.tparams.push(p.name.text(self.src).to_string());
        }
        true
    }

    /// `<T, U>` for a generic type being expanded, else nothing.
    fn tgp(&self) -> String {
        if self.tparams.is_empty() {
            String::new()
        } else {
            format!("<{}>", self.tparams.join(", "))
        }
    }

    /// The reader parameters of a generic type's functions: `, dec_T: fn(...) -> T ! json.json_error`.
    fn tdec(&self) -> String {
        self.tparams
            .iter()
            .map(|p| format!(", dec_{p}: fn(json.value, inout [int]) -> {p} ! {ERR}"))
            .collect()
    }

    fn tenc(&self) -> String {
        self.tparams
            .iter()
            .map(|p| format!(", enc_{p}: fn({p}) -> json.value"))
            .collect()
    }

    fn dargs(&self) -> String {
        self.tparams.iter().map(|p| format!(", dec_{p}")).collect()
    }

    fn eargs(&self) -> String {
        self.tparams.iter().map(|p| format!(", enc_{p}")).collect()
    }

    fn fail(&mut self, code: Code, at: Span, message: &str) {
        self.errors.push((code, at, message.to_string()));
    }

    /// The decoder for a type: the name of a function taking `(json.value, inout [int])`. Leaf and
    /// container types get a small function of their own named `base`; a type of the program is
    /// decoded by its own `fromJson`.
    fn decoder(&mut self, ty: &Type, base: &str) -> Option<String> {
        if let Some(p) = self.tparam_of(ty) {
            return Some(format!("dec_{p}"));
        }
        let r = self.decoder_inner(ty, base)?;
        if r == base && self.mentions(ty) {
            let ps = self.tparams.join(", ");
            let ds: Vec<String> = self.tparams.iter().map(|p| format!("dec_{p}")).collect();
            return Some(format!(
                "((x: json.value, inout a: [int]) ~> {base}<{ps}>(x, inout a, {}))",
                ds.join(", ")
            ));
        }
        Some(r)
    }

    /// The type parameter a type is, if it is one.
    fn tparam_of(&self, ty: &Type) -> Option<String> {
        let t = self.text(ty.span).trim();
        self.tparams.iter().find(|p| p.as_str() == t).cloned()
    }

    /// Whether a type mentions a type parameter of the type being expanded.
    fn mentions(&self, ty: &Type) -> bool {
        let t = self.text(ty.span);
        self.tparams.iter().any(|p| {
            t.split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|w| w == p)
        })
    }

    /// The generic parameters and the reader arguments a helper for `ty` takes (empty when it mentions no type parameter).
    fn gsig_dec(&self, ty: &Type) -> (String, String) {
        if !self.mentions(ty) {
            return (String::new(), String::new());
        }
        let gp = format!("<{}>", self.tparams.join(", "));
        let gx: String = self
            .tparams
            .iter()
            .map(|p| format!(", dec_{p}: fn(json.value, inout [int]) -> {p} ! {ERR}"))
            .collect();
        (gp, gx)
    }

    fn gsig_enc(&self, ty: &Type) -> (String, String) {
        if !self.mentions(ty) {
            return (String::new(), String::new());
        }
        let gp = format!("<{}>", self.tparams.join(", "));
        let gx: String = self
            .tparams
            .iter()
            .map(|p| format!(", enc_{p}: fn({p}) -> json.value"))
            .collect();
        (gp, gx)
    }

    fn decoder_inner(&mut self, ty: &Type, base: &str) -> Option<String> {
        let ret = self.text(ty.span).to_string();
        let (gp, gx) = self.gsig_dec(ty);
        match &ty.kind {
            TypeKind::Path { path, args } if args.is_empty() && path.segments.len() == 1 => {
                let name = path.segments[0].text(self.src);
                let body = match name {
                    "int" => "v.toInt(at)".to_string(),
                    "float" => "v.toFloat(at)".to_string(),
                    "float16" => "v.toFloat16(at)".to_string(),
                    "float128" => "v.toFloat128(at)".to_string(),
                    "float256" => "v.toFloat256(at)".to_string(),
                    "int128" => "v.toInt128(at)".to_string(),
                    "uint128" => "v.toUint128(at)".to_string(),
                    "int256" => "v.toInt256(at)".to_string(),
                    "uint256" => "v.toUint256(at)".to_string(),
                    "bool" => "v.toBool(at)".to_string(),
                    "string" => "v.toText(at)".to_string(),
                    _ => {
                        if let Some((_, lo, hi, wrap)) = WHOLE.iter().find(|w| w.0 == name) {
                            format!(
                                "{{\n        const n = v.toRanged({lo}, {hi}, \"{name}\", at)?\n        ok(n.{wrap}())\n    }}"
                            )
                        } else {
                            return Some(format!("{name}FromJson"));
                        }
                    }
                };
                let sep = if body.starts_with('{') { " " } else { " = " };
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR}{sep}{body}\n"
                );
                Some(base.to_string())
            }
            TypeKind::Path { path, .. } if path.segments.len() > 1 => {
                // `shapes.circle`: a type of another module, which has its own `circleFromJson`.
                let last = path.segments.len() - 1;
                let module =
                    &self.src[path.span.start as usize..path.segments[last].span.start as usize];
                Some(format!(
                    "{module}{}FromJson",
                    path.segments[last].text(self.src)
                ))
            }
            TypeKind::Path { .. } if self.map_parts(ty).is_some() => {
                let (kt, value) = self.map_parts(ty)?;
                let Some(kind) = self.key_kind(kt) else {
                    self.fail(Code::CannotDerive, kt.span, &format!("`fromJson` cannot read a map keyed by `{}`: use `string`, a whole number, `bool` or an enum", self.text(kt.span)));
                    return None;
                };
                let inner = self.decoder(value, &format!("{base}_value"))?;
                let key = if self.text(kt.span).trim() == "string" {
                    "copy keys[i]".to_string()
                } else {
                    let kd = self.decoder(kt, &format!("{base}_key"))?;
                    format!("{kd}(json.keyValue(keys[i], {kind}), inout at)?")
                };
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR} {{
    switch v {{
        case .fields(keys, values):
            var out: {ret} = {{:}}
            for i in 0..keys.len() {{
                at.push!(i)
                const x = {inner}(values[i], inout at)?
                const k = {key}
                at.pop!()
                const old = out.insert!(sink k, sink x)
            }}
            ok(out)
        case _: err(v.mismatch(\"an object\", at))
    }}
}}\n"
                );
                Some(base.to_string())
            }
            // `pair<int>`: a generic type of the program, read with the readers of its arguments.
            TypeKind::Path { path, args } if !args.is_empty() => {
                let last = path.segments.len() - 1;
                let module = self.src
                    [path.span.start as usize..path.segments[last].span.start as usize]
                    .to_string();
                let name = path.segments[last].text(self.src).to_string();
                let mut texts = Vec::new();
                let mut decs = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    let GenericArg::Type(t) = a else {
                        self.fail(
                            Code::CannotDerive,
                            ty.span,
                            "`fromJson` reads a generic type only with type arguments",
                        );
                        return None;
                    };
                    texts.push(self.text(t.span).to_string());
                    decs.push(self.decoder(t, &format!("{base}_arg{i}"))?);
                }
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR} = {module}{name}FromJson<{}>(v, inout at, {})\n",
                    texts.join(", "),
                    decs.join(", ")
                );
                Some(base.to_string())
            }
            TypeKind::List(elem) => {
                let inner = self.decoder(elem, &format!("{base}_item"))?;
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR} {{
    var out: {ret} = []
    switch v {{
        case .items(values):
            for i in 0..values.len() {{
                at.push!(i)
                out.push!({inner}(values[i], inout at)?)
                at.pop!()
            }}
        case _: return err(v.mismatch(\"an array\", at))
    }}
    ok(out)
}}\n"
                );
                Some(base.to_string())
            }
            // `[T; N]`: exactly `N` elements.
            TypeKind::Array(elem, n) => {
                let inner = self.decoder(elem, &format!("{base}_item"))?;
                let n = self.text(n.span).trim().to_string();
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR} {{
    switch v {{
        case .items(values):
            if values.len() != {n} {{ return err(v.wrongLength({n}, at)) }}
            var out: [{elem_text}] = []
            for i in 0..values.len() {{
                at.push!(i)
                out.push!({inner}(values[i], inout at)?)
                at.pop!()
            }}
            const r: {ret} = out.asArray()
            ok(r)
        case _: return err(v.mismatch(\"an array\", at))
    }}
}}\n",
                    elem_text = self.text(elem.span)
                );
                Some(base.to_string())
            }
            // `(A, B; N)` and `braid<A, B; N>`: one flat array, slot `i` read as the type of slot `i mod k`.
            TypeKind::FixedTuple(ts, n, _) => {
                let n = self.text(n.span).trim().to_string();
                let Ok(count) = n.replace('_', "").parse::<usize>() else {
                    self.fail(
                        Code::CannotDerive,
                        ty.span,
                        "`fromJson` needs the length of a braid to be a plain number",
                    );
                    return None;
                };
                let mut decs = Vec::new();
                for (i, t) in ts.iter().enumerate() {
                    decs.push(self.decoder(t, &format!("{base}_slot{i}"))?);
                }
                let mut body = String::new();
                for i in 0..count {
                    let _ = write!(
                        body,
                        "            at.push!({i})\n            const s{i} = {}(values[{i}], inout at)?\n            at.pop!()\n",
                        decs[i % decs.len()]
                    );
                }
                let slots: Vec<String> = (0..count).map(|i| format!("s{i}")).collect();
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR} {{
    switch v {{
        case .items(values):
            if values.len() != {n} {{ return err(v.wrongLength({n}, at)) }}
{body}            const r: {ret} = ({})
            ok(r)
        case _: return err(v.mismatch(\"an array\", at))
    }}
}}\n",
                    slots.join(", ")
                );
                Some(base.to_string())
            }
            // `(A, B)`: a two-element array.
            TypeKind::Tuple(ts) if !ts.is_empty() => {
                let mut decs = Vec::new();
                for (i, t) in ts.iter().enumerate() {
                    decs.push(self.decoder(t, &format!("{base}_slot{i}"))?);
                }
                let count = ts.len();
                let mut body = String::new();
                for (i, d) in decs.iter().enumerate() {
                    let _ = write!(
                        body,
                        "            at.push!({i})\n            const s{i} = {d}(values[{i}], inout at)?\n            at.pop!()\n"
                    );
                }
                let slots: Vec<String> = (0..count).map(|i| format!("s{i}")).collect();
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR} {{
    switch v {{
        case .items(values):
            if values.len() != {count} {{ return err(v.wrongLength({count}, at)) }}
{body}            ok(({}))
        case _: return err(v.mismatch(\"an array\", at))
    }}
}}\n",
                    slots.join(", ")
                );
                Some(base.to_string())
            }
            TypeKind::Option(inner_ty) => {
                let inner = self.decoder(inner_ty, &format!("{base}_some"))?;
                let _ = write!(
                    self.out,
                    "\nfn {base}{gp}(v: json.value, inout at: [int]{gx}) -> {ret} ! {ERR} {{
    switch v {{
        case .nothing: ok(none)
        case _:
            const x = {inner}(v, inout at)?
            ok(x)
    }}
}}\n"
                );
                Some(base.to_string())
            }
            _ => {
                self.fail(Code::CannotDerive,
                    ty.span,
                    &format!(
                        "`fromJson` cannot read a field of type `{ret}` (numbers, `bool`, `string`, lists, options and types that derive `fromJson` are supported)"
                    ),
                );
                None
            }
        }
    }

    /// The statements that read `slots` out of the object `v` and make the value with `ctor`.
    fn object_body(
        &mut self,
        owner: &str,
        slots: &[Slot],
        ctor: &str,
        strict: bool,
    ) -> Option<String> {
        let mut b = String::new();
        let mut args = Vec::new();
        for (i, s) in slots.iter().enumerate() {
            let dec = self.decoder(&s.ty, &format!("jsonDecode_{owner}_{}", s.name))?;
            let optional = s.default.is_some() || matches!(s.ty.kind, TypeKind::Option(_));
            if optional {
                let init = match (&s.default, &s.ty.kind) {
                    (Some(d), _) => d.clone(),
                    _ => "none".to_string(),
                };
                let _ = write!(
                    b,
                    "            var f{i}: {} = {init}\n            const i{i} = v.indexOf(\"{}\")\n            if i{i} >= 0 {{\n                at.push!(i{i})\n                f{i} = {dec}(values[i{i}], inout at)?\n                at.pop!()\n            }}\n",
                    self.text(s.ty.span),
                    s.name
                );
            } else {
                let _ = write!(
                    b,
                    "            const i{i} = v.indexOf(\"{}\")\n            if i{i} < 0 {{ return err(v.missing(\"{}\", at)) }}\n            at.push!(i{i})\n            const f{i} = {dec}(values[i{i}], inout at)?\n            at.pop!()\n",
                    s.key, s.key
                );
            }
            args.push(format!("{}: f{i}", s.name));
        }
        let made = ctor.replace("$", &args.join(", "));
        if strict {
            let known: Vec<String> = slots.iter().map(|s| format!("\"{}\"", s.key)).collect();
            let _ = writeln!(
                b,
                "            const known = json.rejectUnknown(v, [{}], inout at)?",
                known.join(", ")
            );
        }
        Some(format!(
            "    switch v {{\n        case .fields(_, values):\n{b}            ok({made})\n        case _: err(v.mismatch(\"an object\", at))\n    }}\n"
        ))
    }

    // ---- Writing: `@derive(toJson)` -------------------------------------------------------------------

    /// The encoder for a type: the name of a function taking the value (read-only) and returning a `json.value`.
    /// It mirrors `decoder`: numbers, `bool`, `string`, lists, `[T; N]`, tuples, braids (one flat array), options
    /// (`none` is `null`), and types of the program that derive `toJson`.
    fn encoder(&mut self, ty: &Type, base: &str) -> Option<String> {
        if let Some(p) = self.tparam_of(ty) {
            return Some(format!("enc_{p}"));
        }
        let r = self.encoder_inner(ty, base)?;
        if r == base && self.mentions(ty) {
            let ps = self.tparams.join(", ");
            let es: Vec<String> = self.tparams.iter().map(|p| format!("enc_{p}")).collect();
            return Some(format!(
                "((x: {}) ~> {base}<{ps}>(x, {}))",
                self.text(ty.span),
                es.join(", ")
            ));
        }
        Some(r)
    }

    fn encoder_inner(&mut self, ty: &Type, base: &str) -> Option<String> {
        let ret = self.text(ty.span).to_string();
        let (gp, gx) = self.gsig_enc(ty);
        let head = format!("\nfn {base}{gp}(x: {ret}{gx}) -> json.value");
        match &ty.kind {
            TypeKind::Path { path, args } if args.is_empty() && path.segments.len() == 1 => {
                let name = path.segments[0].text(self.src);
                let body = match name {
                    "int" => "json.value.integer(x)".to_string(),
                    "float" => "json.value.number(x)".to_string(),
                    // Too wide for a JSON number that other readers keep exact: written as text (digits, or the shortest text that reads back).
                    "int128" | "uint128" | "int256" | "uint256" | "float16" | "float128"
                    | "float256" => "json.value.text(\"#x\")".to_string(),
                    "bool" => "json.value.flag(x)".to_string(),
                    "string" => "json.value.text(copy x)".to_string(),
                    _ if WHOLE.iter().any(|w| w.0 == name) => {
                        "json.value.integer(x to int)".to_string()
                    }
                    _ => return Some(format!("{name}ToJson")),
                };
                let _ = writeln!(self.out, "{head} = {body}");
                Some(base.to_string())
            }
            TypeKind::Path { path, .. } if path.segments.len() > 1 => {
                let last = path.segments.len() - 1;
                let module =
                    &self.src[path.span.start as usize..path.segments[last].span.start as usize];
                Some(format!(
                    "{module}{}ToJson",
                    path.segments[last].text(self.src)
                ))
            }
            TypeKind::Path { .. } if self.map_parts(ty).is_some() => {
                let (kt, value) = self.map_parts(ty)?;
                if self.key_kind(kt).is_none() {
                    self.fail(Code::CannotDerive, kt.span, &format!("`toJson` cannot write a map keyed by `{}`: use `string`, a whole number, `bool` or an enum", self.text(kt.span)));
                    return None;
                }
                let inner = self.encoder(value, &format!("{base}_value"))?;
                let key = if self.text(kt.span).trim() == "string" {
                    "copy ks[i]".to_string()
                } else {
                    let ke = self.encoder(kt, &format!("{base}_key"))?;
                    format!("json.keyText({ke}(ks[i]))")
                };
                let _ = write!(
                    self.out,
                    "{head} {{
    const ks = x.keys().toList()
    const vs = x.values().toList()
    var keys: [string] = []
    var values: [json.value] = []
    for i in 0..ks.len() {{
        keys.push!({key})
        values.push!({inner}(vs[i]))
    }}
    json.value.fields(keys, values)
}}\n"
                );
                Some(base.to_string())
            }
            // `pair<int>`: a generic type of the program, written with the writers of its arguments.
            TypeKind::Path { path, args } if !args.is_empty() => {
                let last = path.segments.len() - 1;
                let module = self.src
                    [path.span.start as usize..path.segments[last].span.start as usize]
                    .to_string();
                let name = path.segments[last].text(self.src).to_string();
                let mut texts = Vec::new();
                let mut encs = Vec::new();
                for (i, a) in args.iter().enumerate() {
                    let GenericArg::Type(t) = a else {
                        self.fail(
                            Code::CannotDerive,
                            ty.span,
                            "`toJson` writes a generic type only with type arguments",
                        );
                        return None;
                    };
                    texts.push(self.text(t.span).to_string());
                    encs.push(self.encoder(t, &format!("{base}_arg{i}"))?);
                }
                let _ = writeln!(
                    self.out,
                    "{head} = {module}{name}ToJson<{}>(x, {})",
                    texts.join(", "),
                    encs.join(", ")
                );
                Some(base.to_string())
            }
            TypeKind::List(elem) | TypeKind::Array(elem, _) => {
                let inner = self.encoder(elem, &format!("{base}_item"))?;
                let _ = write!(
                    self.out,
                    "{head} {{\n    var out: [json.value] = []\n    for i in 0..x.len() {{ out.push!({inner}(x[i])) }}\n    json.value.items(out)\n}}\n"
                );
                Some(base.to_string())
            }
            TypeKind::Tuple(ts) if !ts.is_empty() => {
                let slots: Vec<&Type> = ts.iter().collect();
                self.encode_slots(&head, base, &slots, ts.len(), true)
            }
            TypeKind::FixedTuple(ts, n, _) => {
                let n = self.text(n.span).trim().replace('_', "");
                let Ok(count) = n.parse::<usize>() else {
                    self.fail(
                        Code::CannotDerive,
                        ty.span,
                        "`toJson` needs the length of a braid to be a plain number",
                    );
                    return None;
                };
                let slots: Vec<&Type> = ts.iter().collect();
                self.encode_slots(&head, base, &slots, count, false)
            }
            TypeKind::Option(inner_ty) => {
                let inner = self.encoder(inner_ty, &format!("{base}_some"))?;
                let _ = write!(
                    self.out,
                    "{head} {{\n    switch x {{\n        case some(v): {inner}(v)\n        case _: json.value.nothing\n    }}\n}}\n"
                );
                Some(base.to_string())
            }
            _ => {
                self.fail(Code::CannotDerive,
                    ty.span,
                    &format!(
                        "`toJson` cannot write a field of type `{ret}` (numbers, `bool`, `string`, lists, arrays, tuples, braids, options and types that derive `toJson` are supported)"
                    ),
                );
                None
            }
        }
    }

    /// A tuple or a braid as one flat array: slot `i` is written by the encoder of the type at `i mod k`.
    fn encode_slots(
        &mut self,
        head: &str,
        base: &str,
        types: &[&Type],
        count: usize,
        dotted: bool,
    ) -> Option<String> {
        let mut encs = Vec::new();
        for (i, t) in types.iter().enumerate() {
            encs.push(self.encoder(t, &format!("{base}_slot{i}"))?);
        }
        let mut body = String::new();
        for i in 0..count {
            let slot = if dotted {
                format!("x.{i}")
            } else {
                format!("x[{i}]")
            };
            let _ = writeln!(
                body,
                "    out.push!({}({slot}))",
                encs[i % encs.len().max(1)]
            );
        }
        let _ = write!(
            self.out,
            "{head} {{\n    var out: [json.value] = []\n{body}    json.value.items(out)\n}}\n"
        );
        Some(base.to_string())
    }

    /// The fields of an object, in order: `json.value.fields(keys, values)`.
    fn object_writer(&mut self, owner: &str, slots: &[Slot], access: &str) -> Option<String> {
        let mut keys = Vec::new();
        let mut values = Vec::new();
        for s in slots {
            let enc = self.encoder(&s.ty, &format!("jsonEncode_{owner}_{}", s.name))?;
            keys.push(format!("\"{}\"", s.key));
            values.push(format!("{enc}({access}{})", s.name));
        }
        Some(format!(
            "json.value.fields([{}], [{}])",
            keys.join(", "),
            values.join(", ")
        ))
    }

    fn encode_entry(&mut self, name: &str) {
        let tn = format!("{name}{}", self.tgp());
        let (gp, genc, ea) = (self.tgp(), self.tenc(), self.eargs());
        let _ = write!(
            self.out,
            "
//~ Writes a `{name}` as JSON text.
pub fn {name}Encode{gp}(x: {tn}{genc}) -> string = {name}ToJson{gp}(x{ea}).encode()

//~ Writes a `{name}` as JSON spread over lines, `indent` spaces per level.
pub fn {name}EncodePretty{gp}(x: {tn}{genc}, indent: int = 2) -> string = {name}ToJson{gp}(x{ea}).pretty(indent)
"
        );
    }

    fn encode_structure(&mut self, d: &TypeDecl) {
        let name = d.name.text(self.src).to_string();
        let tn = format!("{name}{}", self.tgp());
        let (gp, genc) = (self.tgp(), self.tenc());
        let slots: Vec<Slot> = d
            .members
            .iter()
            .filter_map(|m| match m {
                Member::Field(f) => Some(Slot {
                    name: f.name.text(self.src).to_string(),
                    key: self.json_key(&f.attrs, f.name.text(self.src)),
                    ty: f.ty.clone(),
                    default: None,
                }),
                Member::Item(_) => None,
            })
            .collect();
        let mark = self.out.len();
        let Some(body) = self.object_writer(&name, &slots, "x.") else {
            self.out.truncate(mark);
            return;
        };
        let _ = write!(
            self.out,
            "\n//~ Makes the JSON value of a `{name}`: an object with a member per field.\npub fn {name}ToJson{gp}(x: {tn}{genc}) -> json.value = {body}\n"
        );
        self.encode_entry(&name);
    }

    fn encode_enumeration(&mut self, d: &EnumDecl) {
        let name = d.name.text(self.src).to_string();
        let tn = format!("{name}{}", self.tgp());
        let (gp, genc) = (self.tgp(), self.tenc());
        let mut arms = String::new();
        for v in &d.variants {
            let vname = v.name.text(self.src).to_string();
            let key = self.json_key(&v.attrs, &vname);
            if v.fields.is_empty() {
                let _ = writeln!(arms, "        case .{vname}: json.value.text(\"{key}\")");
                continue;
            }
            let named = v.fields.iter().all(|f| f.label.is_some());
            if named {
                let labels: Vec<String> = v
                    .fields
                    .iter()
                    .map(|f| {
                        f.label
                            .as_ref()
                            .map(|l| l.text(self.src))
                            .unwrap_or("")
                            .to_string()
                    })
                    .collect();
                let slots: Vec<Slot> = v
                    .fields
                    .iter()
                    .zip(labels.iter())
                    .map(|(f, l)| Slot {
                        name: l.clone(),
                        key: l.clone(),
                        ty: f.ty.clone(),
                        default: None,
                    })
                    .collect();
                let Some(obj) = self.object_writer(&format!("{name}_{vname}"), &slots, "") else {
                    continue;
                };
                let _ = writeln!(
                    arms,
                    "        case .{vname}({}): json.value.fields([\"{key}\"], [{obj}])",
                    labels.join(", ")
                );
            } else if v.fields.len() == 1 {
                let Some(enc) =
                    self.encoder(&v.fields[0].ty, &format!("jsonEncode_{name}_{vname}_value"))
                else {
                    continue;
                };
                let _ = writeln!(
                    arms,
                    "        case .{vname}(x): json.value.fields([\"{key}\"], [{enc}(x)])"
                );
            } else {
                self.fail(Code::CannotDerive,
                    v.span,
                    "`toJson` writes a case with several unnamed values only when they are named; give them labels",
                );
            }
        }
        let _ = write!(
            self.out,
            "\n//~ Makes the JSON value of a `{name}`: the case name as text, or an object with one member.\npub fn {name}ToJson{gp}(x: {tn}{genc}) -> json.value {{\n    switch x {{\n{arms}    }}\n}}\n"
        );
        self.encode_entry(&name);
    }

    fn decode_entry(&mut self, name: &str, strict: bool) {
        let tn = format!("{name}{}", self.tgp());
        let (gp, gdx, da) = (self.tgp(), self.tdec(), self.dargs());
        let read = if strict { "documentStrict" } else { "document" };
        let _ = write!(
            self.out,
            "
//~ Reads a `{name}` from JSON text; an error has a path, a line and a column.
pub fn {name}Decode{gp}(text: str{gdx}) -> {tn} ! {ERR} {{
    const root = json.{read}(text)?
    var at: [int] = []
    const r = {name}FromJson{gp}(root, inout at{da})
    if r.isErr() {{
        switch r {{
            case err(e): return err(json.located(text, root, e))
            case ok(_):
        }}
    }}
    return r
}}
"
        );
    }

    fn structure(&mut self, d: &TypeDecl, attrs: &[Attr]) {
        let name = d.name.text(self.src).to_string();
        let tn = format!("{name}{}", self.tgp());
        let (gp, gdx) = (self.tgp(), self.tdec());
        let slots: Vec<Slot> = d
            .members
            .iter()
            .filter_map(|m| match m {
                Member::Field(f) => Some(Slot {
                    name: f.name.text(self.src).to_string(),
                    key: self.json_key(&f.attrs, f.name.text(self.src)),
                    ty: f.ty.clone(),
                    default: f.default.as_ref().map(|e| self.text(e.span).to_string()),
                }),
                Member::Item(_) => None,
            })
            .collect();
        let mark = self.out.len();
        let strict = self.strict(attrs);
        let Some(body) = self.object_body(&name, &slots, &format!("{tn} {{ $ }}"), strict) else {
            self.out.truncate(mark);
            return;
        };
        let _ = write!(
            self.out,
            "\n//~ Reads a `{name}` from a parsed document; `at` is the place being read.\npub fn {name}FromJson{gp}(v: json.value, inout at: [int]{gdx}) -> {tn} ! {ERR} {{\n{body}}}\n"
        );
        self.decode_entry(&name, strict);
    }

    fn enumeration(&mut self, d: &EnumDecl, attrs: &[Attr]) {
        let strict = self.strict(attrs);
        let name = d.name.text(self.src).to_string();
        let tn = format!("{name}{}", self.tgp());
        let (gp, gdx, da) = (self.tgp(), self.tdec(), self.dargs());
        let mut texts = String::new();
        let mut objects = String::new();
        for v in &d.variants {
            let vname = v.name.text(self.src).to_string();
            let key = self.json_key(&v.attrs, &vname);
            if v.fields.is_empty() {
                let _ = writeln!(
                    texts,
                    "            if t == \"{key}\" {{ return ok({tn}.{vname}) }}"
                );
                continue;
            }
            let helper = format!("jsonDecode_{name}_{vname}");
            let named = v.fields.iter().all(|f| f.label.is_some());
            if named {
                let slots: Vec<Slot> = v
                    .fields
                    .iter()
                    .map(|f| {
                        let label = f
                            .label
                            .as_ref()
                            .map(|l| l.text(self.src))
                            .unwrap_or("")
                            .to_string();
                        Slot {
                            key: label.clone(),
                            name: label,
                            ty: f.ty.clone(),
                            default: None,
                        }
                    })
                    .collect();
                let Some(body) = self.object_body(
                    &format!("{name}_{vname}"),
                    &slots,
                    &format!("{tn}.{vname}($)"),
                    strict,
                ) else {
                    continue;
                };
                let _ = write!(
                    self.out,
                    "\nfn {helper}{gp}(v: json.value, inout at: [int]{gdx}) -> {tn} ! {ERR} {{\n{body}}}\n"
                );
            } else if v.fields.len() == 1 {
                let Some(dec) = self.decoder(&v.fields[0].ty, &format!("{helper}_value")) else {
                    continue;
                };
                let _ = write!(
                    self.out,
                    "\nfn {helper}{gp}(v: json.value, inout at: [int]{gdx}) -> {tn} ! {ERR} {{\n    const x = {dec}(v, inout at)?\n    ok({tn}.{vname}(x))\n}}\n"
                );
            } else {
                self.fail(Code::CannotDerive,
                    v.span,
                    "`fromJson` reads a case with several unnamed values only when they are named; give them labels",
                );
                continue;
            }
            let _ = write!(
                objects,
                "            if keys[0] == \"{key}\" {{\n                const r = {helper}{gp}(values[0], inout at{da})?\n                at.pop!()\n                return ok(r)\n            }}\n"
            );
        }
        let _ = write!(
            self.out,
            "\n//~ Reads a `{name}` from a parsed document; `at` is the place being read.
pub fn {name}FromJson{gp}(v: json.value, inout at: [int]{gdx}) -> {tn} ! {ERR} {{
    switch v {{
        case .text(t):
{texts}            err(json.failure(\"unknown case \\\"#t\\\"\", at))
        case .fields(keys, values):
            if keys.len() != 1 {{ return err(v.mismatch(\"an object with one member\", at)) }}
            at.push!(0)
{objects}            err(json.failure(\"unknown case \\\"#(keys[0])\\\"\", at))
        case _: err(v.mismatch(\"text or an object\", at))
    }}
}}
"
        );
        self.decode_entry(&name, strict);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expansion(src: &str) -> Expansion {
        let (out, _) = crate::parser::parse_source(src);
        expand(src, &out.file)
    }

    #[test]
    fn a_struct_gets_a_decoder_and_an_entry_point() {
        let e = expansion("@derive(fromJson)\nstruct p { x: int, tags: [string], n: uint8? }");
        assert!(e.errors.is_empty());
        assert!(e.text.contains("pub fn pFromJson("));
        assert!(e.text.contains("pub fn pDecode("));
        assert!(e.text.contains("toRanged(0, 255, \"uint8\""));
    }

    #[test]
    fn types_without_the_derive_are_left_alone() {
        assert!(expansion("@derive(eq)\nstruct p { x: int }")
            .text
            .is_empty());
        assert!(expansion("struct p { x: int }").text.is_empty());
    }

    #[test]
    fn string_keyed_maps_are_read_and_written() {
        let e = expansion("@derive(fromJson, toJson)\nstruct p { m: map<string, int> }");
        assert!(e.errors.is_empty());
        assert!(e.text.contains("out.insert!(sink k, sink x)"));
        assert!(e.text.contains("x.keys().toList()"));
    }

    #[test]
    fn a_field_it_cannot_read_is_an_error_at_the_field() {
        let src = "@derive(fromJson)\nstruct p { m: map<float, int> }";
        let e = expansion(src);
        assert_eq!(e.errors.len(), 1);
        let (_, span, message) = &e.errors[0];
        assert_eq!(&src[span.start as usize..span.end as usize], "float");
        assert!(message.contains("cannot read a map keyed by"));
    }

    #[test]
    fn a_generic_type_takes_the_readers_and_writers_of_its_parameters() {
        let e = expansion("@derive(fromJson, toJson)\nstruct p<T> { a: T, xs: [T] }");
        assert!(e.errors.is_empty(), "{:?}", e.errors);
        assert!(e
            .text
            .contains("pub fn pFromJson<T>(v: json.value, inout at: [int], dec_T: fn("));
        assert!(e.text.contains("pub fn pDecode<T>(text: str, dec_T"));
        assert!(e
            .text
            .contains("pub fn pToJson<T>(x: p<T>, enc_T: fn(T) -> json.value)"));
        assert!(e.text.contains("pub fn pEncodePretty<T>("));
        let m = expansion("@derive(fromJson)\nstruct q<meta N: int> { a: int }");
        assert_eq!(m.errors.len(), 1);
    }

    #[test]
    fn json_attributes_rename_fields_and_make_a_type_strict() {
        let e = expansion(
            "@derive(fromJson)\n@json(strict)\nstruct p { @json(\"user_id\")\n id: int }",
        );
        assert!(e.errors.is_empty());
        assert!(e.text.contains("v.indexOf(\"user_id\")"));
        assert!(e.text.contains("f0"));
        assert!(e.text.contains("id: f0"));
        assert!(e.text.contains("json.rejectUnknown(v, [\"user_id\"]"));
        assert!(e.text.contains("json.documentStrict(text)"));
        let plain = expansion("@derive(fromJson)\nstruct p { id: int }");
        assert!(!plain.text.contains("rejectUnknown"));
    }

    #[test]
    fn only_structs_and_enums_can_derive_it() {
        let e = expansion("@derive(fromJson)\nfn f() {}");
        assert_eq!(e.errors.len(), 1);
    }
}
