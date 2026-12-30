//! The Pelago expression that draws one value of a type from a `std.gen` tape. Property tests use it for
//! the parameters of a `test` block and `@derive(arbitrary)` for the parts of a type.

use crate::ast::{GenericArg, Type, TypeKind};

/// Writes draws against the tape `tp__`, collecting the helper functions they need.
pub struct Drawer {
    /// The name `std.gen` is imported as where the code goes.
    gen: &'static str,
    /// What the helper functions are named after.
    prefix: String,
    /// The helper functions written so far.
    pub code: String,
    made: usize,
    /// The types of the program whose `<name>Arbitrary` the code calls, as written.
    pub custom: Vec<String>,
}

impl Drawer {
    pub fn new(gen: &'static str, prefix: String) -> Drawer {
        Drawer {
            gen,
            prefix,
            code: String::new(),
            made: 0,
            custom: Vec::new(),
        }
    }

    /// The expression for one value of type `t`. A type without a generator becomes a call of a name that
    /// does not exist, so that the check says which type it is.
    pub fn draw(&mut self, src: &str, t: &Type) -> String {
        let written = &src[t.span.start as usize..t.span.end as usize];
        match &t.kind {
            TypeKind::Path { args, .. } if args.is_empty() => match written {
                "int" | "int64" => "tp__.whole!()".into(),
                "int8" => "tp__.between!(-128, 127).wrapToInt8()".into(),
                "int16" => "tp__.between!(-32768, 32767).wrapToInt16()".into(),
                "int32" => "tp__.between!(-2147483648, 2147483647).wrapToInt32()".into(),
                "uint8" | "byte" => "tp__.between!(0, 255).wrapToByte()".into(),
                "uint16" => "tp__.between!(0, 65535).wrapToUint16()".into(),
                "uint32" => "tp__.between!(0, 4294967295).wrapToUint32()".into(),
                "bool" => "tp__.boolean!()".into(),
                "float" | "float64" => "tp__.real!()".into(),
                "char" => "tp__.letter!()".into(),
                "string" => "tp__.text!()".into(),
                "uint" | "uint64" | "str" | "float16" | "float32" | "float128" | "float256"
                | "int128" | "uint128" | "int256" | "uint256" => self.none(written),
                // A type of the program makes itself (`@derive(arbitrary)`, or written by hand).
                _ => {
                    self.custom.push(written.to_string());
                    format!("{written}Arbitrary(inout tp__)")
                }
            },
            TypeKind::Path { path, args } => {
                let name = path
                    .segments
                    .last()
                    .map(|s| s.text(src))
                    .unwrap_or_default();
                let types: Vec<&Type> = args
                    .iter()
                    .filter_map(|a| match a {
                        GenericArg::Type(t) => Some(t),
                        _ => None,
                    })
                    .collect();
                match (name, types.as_slice()) {
                    ("set", [item]) => {
                        let item = self.draw(src, item);
                        self.helper(
                            written,
                            &format!(
                                "    var xs: {written} = set {{}}\n    var n = 0\n    while tp__.another!(n) {{\n        xs.insert!({item})\n        n += 1\n    }}\n    xs\n"
                            ),
                        )
                    }
                    ("map", [key, value]) => {
                        let key = self.draw(src, key);
                        let value = self.draw(src, value);
                        self.helper(
                            written,
                            &format!(
                                "    var xs: {written} = {{:}}\n    var n = 0\n    while tp__.another!(n) {{\n        var k = {key}\n        xs.insert!(sink k, {value})\n        n += 1\n    }}\n    xs\n"
                            ),
                        )
                    }
                    _ => self.none(written),
                }
            }
            TypeKind::List(item) => {
                let item = self.draw(src, item);
                self.helper(
                    written,
                    &format!(
                        "    var xs: {written} = []\n    while tp__.another!(xs.len()) {{ xs.push!({item}) }}\n    xs\n"
                    ),
                )
            }
            TypeKind::Option(inner) => {
                let inner = self.draw(src, inner);
                self.helper(
                    written,
                    &format!("    if !tp__.present!() {{ return none }}\n    {inner}\n"),
                )
            }
            TypeKind::Result(good, bad) => {
                let good = self.draw(src, good);
                let bad = self.draw(src, bad);
                self.helper(
                    written,
                    &format!("    if tp__.boolean!() {{ return err({bad}) }}\n    ok({good})\n"),
                )
            }
            TypeKind::Tuple(items) => {
                let items: Vec<String> = items.iter().map(|i| self.draw(src, i)).collect();
                format!("({})", items.join(", "))
            }
            _ => self.none(written),
        }
    }

    fn none(&self, written: &str) -> String {
        let plain: String = written
            .chars()
            .map(|c| if c.is_alphanumeric() { c } else { '_' })
            .collect();
        format!("{}.no_generator_for_{plain}()", self.gen)
    }

    fn helper(&mut self, ty: &str, body: &str) -> String {
        let name = format!("{}__draw{}", self.prefix, self.made);
        self.made += 1;
        self.code.push_str(&format!(
            "fn {name}(inout tp__: {}.tape) -> {ty} {{\n{body}}}\n",
            self.gen
        ));
        format!("{name}(inout tp__)")
    }
}
