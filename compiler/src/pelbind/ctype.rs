//! C types as the parser builds them.

/// The integer types, by their C names. `Char` is plain `char`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Int {
    Char,
    SChar,
    UChar,
    Short,
    UShort,
    Int,
    UInt,
    Long,
    ULong,
    LongLong,
    ULongLong,
    Int128,
    UInt128,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Float {
    Half,
    Float,
    Double,
    LongDouble,
    Float128,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Type {
    Void,
    Bool,
    Int(Int),
    Float(Float),
    Complex(Float),
    Pointer(Box<Type>),
    /// The length is `None` for `[]`.
    Array(Box<Type>, Option<u64>),
    Function(Box<Signature>),
    /// An index into `Unit::records`.
    Record(usize),
    /// An index into `Unit::enums`.
    Enum(usize),
    /// A GNU vector: the element and the size in bytes.
    Vector(Box<Type>, u64),
    /// A typedef by name, with the type it stands for and any alignment it was given.
    Named(String, Box<Type>, Option<u64>),
    VaList,
}

impl Type {
    /// The type behind any typedef names.
    pub fn resolved(&self) -> &Type {
        match self {
            Type::Named(_, t, _) => t.resolved(),
            other => other,
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Signature {
    pub result: Type,
    pub params: Vec<Param>,
    pub variadic: bool,
    /// False for `f()`, which says nothing about the parameters.
    pub prototype: bool,
    /// `__stdcall` and friends, which matter only on 32-bit Windows.
    pub convention: Option<String>,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Param {
    pub name: Option<String>,
    pub ty: Type,
    /// `const` stands before what it points to.
    pub const_data: bool,
}

#[derive(Clone, Debug)]
pub struct Field {
    /// `None` for an anonymous member or an unnamed bit field.
    pub name: Option<String>,
    pub ty: Type,
    pub bits: Option<u32>,
    /// From `_Alignas` or `__attribute__((aligned))`.
    pub align: Option<u64>,
    pub packed: bool,
}

/// A `struct` or `union`.
#[derive(Clone, Debug, Default)]
pub struct Record {
    pub tag: Option<String>,
    /// The first typedef that names it, used when it has no tag.
    pub alias: Option<String>,
    /// An alignment given to that typedef.
    pub alias_align: Option<u64>,
    pub union: bool,
    pub complete: bool,
    pub fields: Vec<Field>,
    pub packed: bool,
    pub align: Option<u64>,
    /// The `#pragma pack` in force where it was defined.
    pub pack: Option<u64>,
    pub file: u32,
    pub line: u32,
}

#[derive(Clone, Debug, Default)]
pub struct Enum {
    pub tag: Option<String>,
    pub alias: Option<String>,
    pub complete: bool,
    /// Names and values, as the 64 bits of the value.
    pub values: Vec<(String, i128)>,
    pub underlying: Option<Type>,
    pub packed: bool,
    pub file: u32,
    pub line: u32,
}

#[derive(Clone, Debug)]
pub enum DeclKind {
    Function {
        ty: Type,
        inline: bool,
        /// Where the body is in the token stream, braces included, when it has one.
        body: Option<(usize, usize)>,
    },
    Variable {
        ty: Type,
        thread_local: bool,
    },
    Typedef(Type),
}

#[derive(Clone, Debug)]
pub struct Decl {
    pub name: String,
    pub kind: DeclKind,
    /// `static`, so there is no symbol to link to.
    pub internal: bool,
    /// The symbol from `__asm__("...")`.
    pub symbol: Option<String>,
    pub file: u32,
    pub line: u32,
}

/// Everything a set of headers declares.
#[derive(Debug, Default)]
pub struct Unit {
    pub records: Vec<Record>,
    pub enums: Vec<Enum>,
    pub decls: Vec<Decl>,
    /// Attributes that were not understood and may matter, with where.
    pub unknown: Vec<String>,
    /// Functions whose bodies compute with `_BitInt`, which no Pelago type does.
    pub untranslatable: Vec<String>,
}

/// The width and signedness of a `_BitInt` of at most 64 bits, through any typedefs.
pub fn bit_int_width(t: &Type) -> Option<(u32, bool)> {
    let mut t = t;
    while let Type::Named(name, inner, _) = t {
        let (signed, rest) = match name.strip_prefix("unsigned ") {
            Some(rest) => (false, rest),
            None => (true, name.as_str()),
        };
        if let Some(n) = rest.strip_prefix("_BitInt(") {
            return n.trim_end_matches(')').parse().ok().map(|n| (n, signed));
        }
        t = inner;
    }
    None
}
