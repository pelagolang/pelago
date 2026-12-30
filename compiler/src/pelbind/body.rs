//! Function bodies and macro expansions, as typed syntax trees.
//!
//! This covers the statements and expressions that functions written inside headers use. Anything else is an
//! error that names the construct, and the function is then left out whole: nothing is translated approximately.

use super::ctype::*;
use super::lex::{Kind, Token};
use super::parse::Parser;

#[derive(Clone, Debug)]
pub struct Expr {
    pub kind: E,
    pub ty: Type,
}

#[derive(Clone, Debug)]
pub enum E {
    Int(i128),
    Float(f64),
    /// A parameter or a local.
    Local(String),
    /// `-`, `~`, `!`, `+`.
    Unary(&'static str, Box<Expr>),
    Deref(Box<Expr>),
    /// `++x`, `x++` and the like: the amount and whether the old value is the result.
    Step(Box<Expr>, i8, bool),
    Binary(&'static str, Box<Expr>, Box<Expr>),
    /// `=` when the operator is empty, else `+=` and the like.
    Assign(&'static str, Box<Expr>, Box<Expr>),
    Choose(Box<Expr>, Box<Expr>, Box<Expr>),
    Call(String, Vec<Expr>),
    Cast(Box<Expr>),
    Index(Box<Expr>, Box<Expr>),
    /// A struct or union, the field's name, and whether it was reached by `->`.
    Member(Box<Expr>, String, bool),
    Comma(Box<Expr>, Box<Expr>),
}

#[derive(Clone, Debug)]
pub enum Stmt {
    Expr(Expr),
    Local(String, Type, Option<Expr>),
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    /// The condition, the step and the body of a `while` or `for`.
    Loop(Option<Expr>, Option<Expr>, Box<Stmt>),
    DoWhile(Box<Stmt>, Expr),
    Return(Option<Expr>),
    Break,
    Continue,
    Asm(Box<Asm>),
}

/// GNU inline assembly: `__asm__("template" : outputs : inputs : clobbers)`.
#[derive(Clone, Debug)]
pub struct Asm {
    pub template: String,
    pub outputs: Vec<AsmOperand>,
    pub inputs: Vec<AsmOperand>,
    pub clobbers: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct AsmOperand {
    /// The `[name]` the template may use in place of the number.
    pub name: Option<String>,
    pub constraint: String,
    pub value: Expr,
}

const BINARY: &[(&str, u8)] = &[
    ("||", 1),
    ("&&", 2),
    ("|", 3),
    ("^", 4),
    ("&", 5),
    ("==", 6),
    ("!=", 6),
    ("<", 7),
    (">", 7),
    ("<=", 7),
    (">=", 7),
    ("<<", 8),
    (">>", 8),
    ("+", 9),
    ("-", 9),
    ("*", 10),
    ("/", 10),
    ("%", 10),
];

const ASSIGN: &[&str] = &[
    "=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>=",
];

fn int() -> Type {
    Type::Int(Int::Int)
}

fn node(kind: E, ty: Type) -> Expr {
    Expr { kind, ty }
}

impl<'a> Parser<'a> {
    /// The body of a function, braces included, with its parameters in scope.
    pub fn body(
        &mut self,
        tokens: &'a [Token],
        params: &[(String, Type)],
    ) -> Result<Vec<Stmt>, String> {
        self.within(tokens, params, |p| {
            p.expect("{")?;
            p.block()
        })
    }

    /// Statements without braces around them, such as a macro's `do { } while (0)`.
    pub fn statements(
        &mut self,
        tokens: &'a [Token],
        params: &[(String, Type)],
    ) -> Result<Vec<Stmt>, String> {
        self.within(tokens, params, |p| {
            let mut out = Vec::new();
            while p.peek() != "" {
                // The `;` after a macro's use is not part of its text.
                if p.peek() == "do" {
                    out.push(p.do_without_semicolon()?);
                } else {
                    p.statement(&mut out)?;
                }
            }
            Ok(out)
        })
    }

    fn do_without_semicolon(&mut self) -> Result<Stmt, String> {
        self.expect("do")?;
        let body = self.one_statement()?;
        self.expect("while")?;
        let c = self.condition()?;
        self.eat(";");
        Ok(Stmt::DoWhile(body, c))
    }

    /// The type named by the tokens from `from` up to `to` of the text being read, if they name one.
    pub fn cast_text(&mut self, from: usize, to: usize) -> Option<Type> {
        self.seek(from);
        if !self.starts_type(self.peek()) {
            return None;
        }
        let ty = self.type_name().ok()?;
        (self.position_index() == to).then_some(ty)
    }

    /// The whole of `tokens` as one expression, such as a macro's expansion.
    pub fn whole_expression(
        &mut self,
        tokens: &'a [Token],
        params: &[(String, Type)],
    ) -> Result<Expr, String> {
        self.within(tokens, params, |p| {
            let e = p.comma()?;
            if p.peek() != "" {
                return Err(format!("`{}` after the expression", p.peek()));
            }
            Ok(e)
        })
    }

    fn within<T>(
        &mut self,
        tokens: &'a [Token],
        params: &[(String, Type)],
        read: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let saved = self.enter_tokens(tokens);
        for (name, ty) in params {
            self.local(name, ty.clone());
        }
        let result = read(self);
        self.leave_tokens(saved);
        result
    }

    fn block(&mut self) -> Result<Vec<Stmt>, String> {
        self.open_scope();
        let mut out = Vec::new();
        while !self.eat("}") {
            if self.peek() == "" {
                return Err("a block without `}`".into());
            }
            self.statement(&mut out)?;
        }
        self.close_scope();
        Ok(out)
    }

    fn one_statement(&mut self) -> Result<Box<Stmt>, String> {
        let mut out = Vec::new();
        self.statement(&mut out)?;
        Ok(Box::new(if out.len() == 1 {
            out.remove(0)
        } else {
            Stmt::Block(out)
        }))
    }

    fn condition(&mut self) -> Result<Expr, String> {
        self.expect("(")?;
        let e = self.comma()?;
        self.expect(")")?;
        Ok(e)
    }

    fn statement(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        self.enter()?;
        let result = self.statement_inner(out);
        self.leave();
        result
    }

    fn statement_inner(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        self.eat("__extension__");
        match self.peek() {
            ";" => {
                self.skip_one();
            }
            "{" => {
                self.skip_one();
                let b = self.block()?;
                out.push(Stmt::Block(b));
            }
            "if" => {
                self.skip_one();
                let c = self.condition()?;
                let then = self.one_statement()?;
                let otherwise = if self.eat("else") {
                    Some(self.one_statement()?)
                } else {
                    None
                };
                out.push(Stmt::If(c, then, otherwise));
            }
            "while" => {
                self.skip_one();
                let c = self.condition()?;
                let body = self.one_statement()?;
                out.push(Stmt::Loop(Some(c), None, body));
            }
            "do" => {
                self.skip_one();
                let body = self.one_statement()?;
                self.expect("while")?;
                let c = self.condition()?;
                self.expect(";")?;
                out.push(Stmt::DoWhile(body, c));
            }
            "for" => {
                self.skip_one();
                self.expect("(")?;
                self.open_scope();
                let mut outer = Vec::new();
                if self.starts_type(self.peek()) {
                    self.declarations(&mut outer)?;
                } else {
                    if self.peek() != ";" {
                        outer.push(Stmt::Expr(self.comma()?));
                    }
                    self.expect(";")?;
                }
                let c = if self.peek() == ";" {
                    None
                } else {
                    Some(self.comma()?)
                };
                self.expect(";")?;
                let step = if self.peek() == ")" {
                    None
                } else {
                    Some(self.comma()?)
                };
                self.expect(")")?;
                let body = self.one_statement()?;
                self.close_scope();
                outer.push(Stmt::Loop(c, step, body));
                out.push(Stmt::Block(outer));
            }
            "return" => {
                self.skip_one();
                let e = if self.peek() == ";" {
                    None
                } else {
                    Some(self.comma()?)
                };
                self.expect(";")?;
                out.push(Stmt::Return(e));
            }
            "break" => {
                self.skip_one();
                self.expect(";")?;
                out.push(Stmt::Break);
            }
            "continue" => {
                self.skip_one();
                self.expect(";")?;
                out.push(Stmt::Continue);
            }
            w @ ("switch" | "goto" | "case" | "default") => return Err(format!("`{w}`")),
            "asm" | "__asm" | "__asm__" => out.push(Stmt::Asm(Box::new(self.asm()?))),
            "__try" | "__leave" => return Err("structured exception handling".into()),
            w if self.starts_type(w) => self.declarations(out)?,
            _ => {
                let e = self.comma()?;
                self.expect(";")?;
                out.push(Stmt::Expr(e));
            }
        }
        Ok(())
    }

    fn asm(&mut self) -> Result<Asm, String> {
        self.skip_one();
        while self.peek() != "(" {
            match self.peek() {
                "volatile" | "__volatile__" | "__volatile" | "inline" | "__inline__" => {
                    self.skip_one()
                }
                _ => return Err("inline assembly that jumps (`asm goto`)".into()),
            }
        }
        self.expect("(")?;
        let mut asm = Asm {
            template: self.string()?,
            outputs: Vec::new(),
            inputs: Vec::new(),
            clobbers: Vec::new(),
        };
        // The list being read: 1 outputs, 2 inputs, 3 clobbers.
        let mut list = 0;
        while self.peek() != ")" {
            match self.peek() {
                ":" => list += 1,
                "::" => list += 2,
                "," => {}
                _ if list == 3 => {
                    asm.clobbers.push(self.string()?);
                    continue;
                }
                _ if list == 1 || list == 2 => {
                    let name = if self.peek() == "[" {
                        self.skip_one();
                        let name = self.peek().to_string();
                        self.skip_one();
                        self.expect("]")?;
                        Some(name)
                    } else {
                        None
                    };
                    let constraint = self.string()?;
                    self.expect("(")?;
                    let value = self.comma()?;
                    self.expect(")")?;
                    let operand = AsmOperand {
                        name,
                        constraint,
                        value,
                    };
                    if list == 1 {
                        asm.outputs.push(operand);
                    } else {
                        asm.inputs.push(operand);
                    }
                    continue;
                }
                _ => return Err("inline assembly that pelbind cannot read".into()),
            }
            self.skip_one();
        }
        self.expect(")")?;
        self.expect(";")?;
        Ok(asm)
    }

    /// String literals side by side, joined, with their escapes undone.
    fn string(&mut self) -> Result<String, String> {
        let mut out = String::new();
        let mut any = false;
        while self.peek().starts_with('"') {
            let text = self.peek();
            let mut chars = text[1..text.len() - 1].chars();
            while let Some(c) = chars.next() {
                out.push(match c {
                    '\\' => match chars.next() {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some(c @ ('\\' | '"')) => c,
                        _ => return Err("an escape in inline assembly".into()),
                    },
                    c => c,
                });
            }
            self.skip_one();
            any = true;
        }
        if any {
            Ok(out)
        } else {
            Err("inline assembly that pelbind cannot read".into())
        }
    }

    fn declarations(&mut self, out: &mut Vec<Stmt>) -> Result<(), String> {
        let (base, fixed) = self.local_base()?;
        if fixed {
            return Err("a `static` or `typedef` inside a function".into());
        }
        loop {
            let (name, ty) = self.local_declarator(&base)?;
            let init = if self.eat("=") {
                if self.peek() == "{" {
                    return Err("an initializer list".into());
                }
                Some(self.assignment()?)
            } else {
                None
            };
            self.local(&name, ty.clone());
            out.push(Stmt::Local(name, ty, init));
            if !self.eat(",") {
                return self.expect(";");
            }
        }
    }

    fn comma(&mut self) -> Result<Expr, String> {
        let mut e = self.assignment()?;
        while self.eat(",") {
            let b = self.assignment()?;
            let ty = b.ty.clone();
            e = node(E::Comma(Box::new(e), Box::new(b)), ty);
        }
        Ok(e)
    }

    fn assignment(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let result = self.assignment_inner();
        self.leave();
        result
    }

    fn assignment_inner(&mut self) -> Result<Expr, String> {
        let c = self.operators(1)?;
        if let Some(op) = ASSIGN.iter().find(|op| **op == self.peek()) {
            self.skip_one();
            let value = self.assignment()?;
            let ty = c.ty.clone();
            return Ok(node(
                E::Assign(&op[..op.len() - 1], Box::new(c), Box::new(value)),
                ty,
            ));
        }
        if !self.eat("?") {
            return Ok(c);
        }
        let a = self.comma()?;
        self.expect(":")?;
        let b = self.assignment()?;
        let ty = self.join(&a.ty, &b.ty);
        Ok(node(E::Choose(Box::new(c), Box::new(a), Box::new(b)), ty))
    }

    /// The type of the two arms of `?:`.
    fn join(&mut self, a: &Type, b: &Type) -> Type {
        match (a.resolved(), b.resolved()) {
            (Type::Pointer(_), _) => a.clone(),
            (_, Type::Pointer(_)) => b.clone(),
            (Type::Int(_) | Type::Float(_) | Type::Enum(_) | Type::Bool, _) => self.common(a, b),
            _ => a.clone(),
        }
    }

    fn operators(&mut self, min: u8) -> Result<Expr, String> {
        let mut left = self.prefix()?;
        loop {
            let Some(&(op, level)) = BINARY.iter().find(|(op, _)| *op == self.peek()) else {
                return Ok(left);
            };
            if level < min {
                return Ok(left);
            }
            self.skip_one();
            let right = self.operators(level + 1)?;
            let pointers = (
                matches!(left.ty.resolved(), Type::Pointer(_) | Type::Array(..)),
                matches!(right.ty.resolved(), Type::Pointer(_) | Type::Array(..)),
            );
            let ty = match op {
                "||" | "&&" | "==" | "!=" | "<" | ">" | "<=" | ">=" => int(),
                "<<" | ">>" => self.promote(&left.ty),
                "-" if pointers == (true, true) => Type::Int(Int::Long),
                "+" | "-" if pointers.0 => left.ty.clone(),
                "+" if pointers.1 => right.ty.clone(),
                _ => self.common(&left.ty, &right.ty),
            };
            left = node(E::Binary(op, Box::new(left), Box::new(right)), ty);
        }
    }

    fn prefix(&mut self) -> Result<Expr, String> {
        self.enter()?;
        let result = self.prefix_inner();
        self.leave();
        result
    }

    fn prefix_inner(&mut self) -> Result<Expr, String> {
        match self.peek() {
            "__extension__" => {
                self.skip_one();
                self.prefix()
            }
            op @ ("-" | "+" | "~" | "!") => {
                self.skip_one();
                let v = self.prefix()?;
                let (op, ty) = match op {
                    "-" => ("-", self.promote(&v.ty)),
                    "+" => ("+", self.promote(&v.ty)),
                    "~" => ("~", self.promote(&v.ty)),
                    _ => ("!", int()),
                };
                Ok(node(E::Unary(op, Box::new(v)), ty))
            }
            "*" => {
                self.skip_one();
                let v = self.prefix()?;
                let ty = pointee(&v.ty)?;
                Ok(node(E::Deref(Box::new(v)), ty))
            }
            "&" => Err("the address of a value".into()),
            op @ ("++" | "--") => {
                let by = if op == "++" { 1 } else { -1 };
                self.skip_one();
                let v = self.prefix()?;
                let ty = v.ty.clone();
                Ok(node(E::Step(Box::new(v), by, false), ty))
            }
            "sizeof" | "_Alignof" | "__alignof__" | "__alignof" | "__builtin_offsetof" => {
                let v = self.expression_prefix()?;
                let Some(super::consteval::Scalar::Int(i)) = v.value else {
                    return Err("a size that is not a constant".into());
                };
                Ok(node(E::Int(i), v.ty))
            }
            "(" if self.starts_type(self.peek_at(1)) => {
                self.skip_one();
                let ty = self.type_name()?;
                self.expect(")")?;
                if self.peek() == "{" {
                    return Err("a compound literal".into());
                }
                let v = self.prefix()?;
                Ok(node(E::Cast(Box::new(v)), ty))
            }
            _ => {
                let primary = self.atom()?;
                self.suffixes(primary)
            }
        }
    }

    fn atom(&mut self) -> Result<Expr, String> {
        let kind = self.peek_kind();
        let text = self.peek();
        match kind {
            Some(Kind::Number | Kind::Char) => {
                let v = self.expression_prefix()?;
                match v.value {
                    Some(super::consteval::Scalar::Int(i)) => Ok(node(E::Int(i), v.ty)),
                    Some(super::consteval::Scalar::Float(f)) => Ok(node(E::Float(f), v.ty)),
                    None => Err(format!("the literal `{text}`")),
                }
            }
            Some(Kind::Str) => Err("a string inside a function".into()),
            Some(Kind::Ident) => {
                self.skip_one();
                if self.is_local(text) {
                    let v = self.named(text).ok_or("a local without a type")?;
                    return Ok(node(E::Local(text.to_string()), v.ty));
                }
                if self.peek() == "(" {
                    return self.call(text);
                }
                let v = self
                    .named(text)
                    .ok_or_else(|| format!("the name `{text}`"))?;
                match v.value {
                    Some(super::consteval::Scalar::Int(i)) => Ok(node(E::Int(i), v.ty)),
                    _ => Err(format!("the variable `{text}`")),
                }
            }
            _ if text == "(" => {
                self.skip_one();
                if self.peek() == "{" {
                    return Err("a statement inside an expression".into());
                }
                let e = self.comma()?;
                self.expect(")")?;
                Ok(e)
            }
            _ => Err(format!("`{text}`")),
        }
    }

    fn call(&mut self, name: &str) -> Result<Expr, String> {
        self.expect("(")?;
        let mut args = Vec::new();
        while !self.eat(")") {
            args.push(self.assignment()?);
            if !self.eat(",") {
                self.expect(")")?;
                break;
            }
        }
        let ty = match name {
            "__builtin_expect" => args.first().map(|a| a.ty.clone()).unwrap_or_else(int),
            "__builtin_bswap16" => Type::Int(Int::UShort),
            "__builtin_bswap32" => Type::Int(Int::UInt),
            "__builtin_bswap64" => Type::Int(Int::ULongLong),
            "__builtin_constant_p" => int(),
            _ if bit_count(name).is_some() => int(),
            _ => match self.named(name).map(|v| v.ty) {
                Some(t) => match t.resolved() {
                    Type::Function(s) => s.result.clone(),
                    _ => return Err(format!("a call of `{name}`")),
                },
                None => return Err(format!("a call of `{name}`")),
            },
        };
        Ok(node(E::Call(name.to_string(), args), ty))
    }

    fn suffixes(&mut self, mut e: Expr) -> Result<Expr, String> {
        loop {
            match self.peek() {
                "[" => {
                    self.skip_one();
                    let i = self.comma()?;
                    self.expect("]")?;
                    let ty = pointee(&e.ty)?;
                    e = node(E::Index(Box::new(e), Box::new(i)), ty);
                }
                op @ ("." | "->") => {
                    self.skip_one();
                    let name = self.word().to_string();
                    let arrow = op == "->";
                    let holder = if arrow { pointee(&e.ty)? } else { e.ty.clone() };
                    let ty = self
                        .member(&holder, &name, 0)
                        .ok_or_else(|| format!("the member `{name}`"))?;
                    e = node(E::Member(Box::new(e), name, arrow), ty);
                }
                op @ ("++" | "--") => {
                    self.skip_one();
                    let ty = e.ty.clone();
                    let by = if op == "++" { 1 } else { -1 };
                    e = node(E::Step(Box::new(e), by, true), ty);
                }
                "(" => return Err("a call through a pointer".into()),
                _ => return Ok(e),
            }
        }
    }
}

/// `__builtin_clz` and its like: the operation, and the unsigned type of the argument.
pub(crate) fn bit_count(name: &str) -> Option<(&'static str, Int)> {
    let rest = name.strip_prefix("__builtin_")?;
    ["clz", "ctz", "popcount"].iter().find_map(|op| {
        let ty = match rest.strip_prefix(op)? {
            "" => Int::UInt,
            "l" => Int::ULong,
            "ll" => Int::ULongLong,
            _ => return None,
        };
        Some((*op, ty))
    })
}

pub(crate) fn pointee(t: &Type) -> Result<Type, String> {
    match t.resolved() {
        Type::Pointer(p) => Ok((**p).clone()),
        Type::Array(e, _) => Ok((**e).clone()),
        _ => Err("`*` on something that is not a pointer".into()),
    }
}
