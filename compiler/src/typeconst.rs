//! Constants that belong to a built-in number type: `int.MAX`, `uint8.MIN`, `int32.BITS`, `float.EPSILON`.
//!
//! The compiler derives each value from the type's width, so no library file restates a literal. The type checker
//! and the lowering both ask this table; a use is replaced by its value.

/// The value of a type constant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TypeConst {
    /// The constant has the integer type itself (`MIN`, `MAX`).
    Int(i128),
    /// The constant is an `int` (`BITS`).
    Bits(i64),
    /// The constant is a `float`.
    Float(f64),
}

/// `(bits, signed)` of a machine integer type name, or `None`.
pub fn int_shape(ty: &str) -> Option<(u32, bool)> {
    Some(match ty {
        "int" | "int64" => (64, true),
        "int8" => (8, true),
        "int16" => (16, true),
        "int32" => (32, true),
        "uint" | "uint64" => (64, false),
        "uint8" | "byte" => (8, false),
        "uint16" => (16, false),
        "uint32" => (32, false),
        _ => return None,
    })
}

/// The constant `name` of the type `ty`, when there is one.
pub fn lookup(ty: &str, name: &str) -> Option<TypeConst> {
    if let Some((bits, signed)) = int_shape(ty) {
        let (min, max): (i128, i128) = if signed {
            (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1)
        } else {
            (0, (1i128 << bits) - 1)
        };
        return match name {
            "MIN" => Some(TypeConst::Int(min)),
            "MAX" => Some(TypeConst::Int(max)),
            "BITS" => Some(TypeConst::Bits(bits as i64)),
            _ => None,
        };
    }
    if matches!(ty, "float" | "float64") {
        return match name {
            "MAX" => Some(TypeConst::Float(f64::MAX)),
            "MIN" => Some(TypeConst::Float(f64::MIN)),
            "MIN_POSITIVE" => Some(TypeConst::Float(f64::MIN_POSITIVE)),
            "EPSILON" => Some(TypeConst::Float(f64::EPSILON)),
            "INF" => Some(TypeConst::Float(f64::INFINITY)),
            "NEG_INF" => Some(TypeConst::Float(f64::NEG_INFINITY)),
            "NAN" => Some(TypeConst::Float(f64::NAN)),
            _ => None,
        };
    }
    None
}

/// The names of the constants of `ty`, for error messages and completion.
pub fn names(ty: &str) -> &'static [&'static str] {
    if int_shape(ty).is_some() {
        &["MIN", "MAX", "BITS"]
    } else if matches!(ty, "float" | "float64") {
        &[
            "MAX",
            "MIN",
            "MIN_POSITIVE",
            "EPSILON",
            "INF",
            "NEG_INF",
            "NAN",
        ]
    } else {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_ranges_come_from_the_width() {
        assert_eq!(lookup("int", "MAX"), Some(TypeConst::Int(i64::MAX as i128)));
        assert_eq!(lookup("int", "MIN"), Some(TypeConst::Int(i64::MIN as i128)));
        assert_eq!(lookup("uint8", "MAX"), Some(TypeConst::Int(255)));
        assert_eq!(lookup("int16", "MIN"), Some(TypeConst::Int(-32768)));
        assert_eq!(
            lookup("uint64", "MAX"),
            Some(TypeConst::Int(u64::MAX as i128))
        );
        assert_eq!(lookup("int32", "BITS"), Some(TypeConst::Bits(32)));
        assert_eq!(lookup("string", "MAX"), None);
    }
}
