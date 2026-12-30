//! The text the language server shows on hover and beside completions: what the keywords, the
//! built-in types and the built-in functions are for, and the doc comments of declarations.

use crate::keyword::Keyword;

/// A description and a short example, as markdown.
pub struct Doc {
    pub summary: &'static str,
    pub example: &'static str,
}

impl Doc {
    pub fn markdown(&self) -> String {
        if self.example.is_empty() {
            self.summary.to_string()
        } else {
            format!("{}\n\n```pelago\n{}\n```", self.summary, self.example)
        }
    }
}

const fn doc(summary: &'static str, example: &'static str) -> Doc {
    Doc { summary, example }
}

/// What a keyword does.
pub fn keyword(k: Keyword) -> Option<Doc> {
    use Keyword as K;
    Some(match k {
        K::Var => doc("Declares a variable that can be changed.", "var total = 0\ntotal += 5"),
        K::Const => doc("Declares a value that cannot be changed, all the way down.", "const name = \"Pelago\""),
        K::Fn => doc("Declares a function. The last expression of the body is its result.", "fn add(a: int, b: int) -> int {\n    a + b\n}"),
        K::Struct => doc("A bundle of named fields. A struct is a value: assigning it does not share it.", "struct point {\n    x: float\n    y: float\n}"),
        K::Enum => doc("A type that is exactly one of several named cases, each with its own data.", "enum shape {\n    circle(radius: float)\n    empty\n}"),
        K::Interface => doc("A list of methods a type promises to provide.", "interface area {\n    fn area(self) -> float\n}"),
        K::Impl => doc("Adds methods to a type, or says how a type provides an interface.", "impl area for circle {\n    fn area(self) -> float = 3.14 * self.radius * self.radius\n}"),
        K::Obj => doc("A heap object with inheritance, written with a colon.", "obj dog : animal {\n    override fn speak(self) -> string = \"Woof\"\n}"),
        K::Type => doc("Gives another name to an existing type.", "type id = int64"),
        K::Mod => doc("Names a module, usually one file.", "mod shapes"),
        K::Pkg => doc("In `pub pkg`: visible everywhere in the package, but not to packages that depend on it.", "pub pkg fn helper() -> int = 1"),
        K::Import | K::Use => doc("Brings a module or some of its names into scope. `use` is another spelling of `import`.", "import std.io\nimport { sqrt } = std.math"),
        K::Export => doc("Another spelling of `pub` for re-exports.", ""),
        K::Pub => doc("Makes a declaration visible outside its module.", "pub fn area(r: float) -> float = 3.14 * r * r"),
        K::Priv => doc("Keeps a declaration private to its module. This is the default.", ""),
        K::Ext => doc("Declares something defined outside Pelago, such as a C function.", "@link(\"m\")\next \"C\" fn cos(x: float64) -> float64"),
        K::Meta => doc("Code that runs while compiling.", "const table = meta build_table()"),
        K::Static => doc("A value that lives for the whole program, or belongs to a type.", ""),
        K::Operator => doc("Defines what an operator means for a type.", ""),
        K::Init => doc("Runs when a value is first created.", "init(name: string) { self.name = name }"),
        K::Deinit => doc("Runs when a value goes away.", "deinit { }"),
        K::New => doc("Puts a value on the heap and gives back an owned box.", ""),
        K::Delete => doc("Frees a boxed value now.", ""),
        K::Open => doc("Lets an `obj` be extended, or a method be overridden.", "open obj animal { }"),
        K::Abstract => doc("An `obj` or method that only its subtypes complete.", ""),
        K::Override => doc("Replaces a method of the parent `obj`.", "override fn speak(self) -> string = \"Woof\""),
        K::Final => doc("Cannot be extended or overridden.", ""),
        K::Super => doc("The parent `obj`.", ""),
        K::Let => doc("Read-only access to an argument. This is the default.", ""),
        K::Inout => doc("Exclusive, changeable access for the length of a call. Written at the call too; `x!` is the short form.", "fn clear(inout xs: [int]) { xs.clear!() }\nclear(inout scores)"),
        K::Sink => doc("Takes the value away from the caller. Written at the call too; `x!!` is the short form.", "fn finish(sink xs: [int]) -> int = xs.len()\nfinish(sink scores)"),
        K::Copy => doc("Makes an independent copy of a value that owns memory.", "const mine = copy names"),
        K::Any => doc("Any type that provides an interface, chosen while running.", "fn total(shapes: [any area]) -> float"),
        K::If => doc("Runs a block when the condition is true. It is also an expression.", "if score > 90 { print(\"A\") } else { print(\"B\") }"),
        K::Else => doc("The other branch of `if`, `unless` or `guard`.", ""),
        K::Unless => doc("Runs the block when the condition is false.", "unless done { work() }"),
        K::Switch => doc("Matches a value against patterns. Every case must be covered.", "switch shape {\n    case .circle(r): r\n    default: 0.0\n}"),
        K::Case => doc("One pattern of a `switch`.", "case n if n > 100: \"big\""),
        K::Default => doc("The `switch` case that matches anything left.", ""),
        K::Guard => doc("Leaves early unless the condition holds; names it binds stay in scope.", "guard opt is some(v) else { return }"),
        K::For => doc("Loops over a range or a collection.", "for i in 0..10 { }\nfor x of items { }"),
        K::In => doc("Loops over keys, indexes and ranges; also tests whether a range holds a value.", "for i in 0..10 { }"),
        K::Of => doc("Loops over the values of a collection.", "for x of items { }"),
        K::While => doc("Loops while the condition is true.", "while n > 0 { n-- }"),
        K::Do => doc("Runs the block once before `while` tests the condition.", "do { n++ } while n < 3"),
        K::Loop => doc("Loops until `break`, which can give the loop a value.", "const r = loop { break 5 }"),
        K::Break => doc("Leaves a loop, optionally one named by a label.", "break outer"),
        K::Continue => doc("Skips to the next turn of a loop.", ""),
        K::Return => doc("Leaves the function with a value.", ""),
        K::Defer => doc("Runs code when the current block is left, however it is left.", "defer close(file)"),
        K::Become => doc("A guaranteed tail call: the call reuses this function's stack frame.", "become sum(n - 1, acc + n)"),
        K::Yield => doc("Gives the next value of a generator, a function returning `iter<T>`.", ""),
        K::Is => doc("Tests a value against a pattern.", "if shape is .circle(r) { print(r) }"),
        K::True | K::False => doc("A `bool` value.", ""),
        K::None => doc("The absent value of an optional (`T?`). Pelago has no null.", "var cache: int? = none"),
        K::SelfValue => doc("The value a method was called on.", ""),
        K::SelfType => doc("The type being declared or implemented.", ""),
        K::Unsafe => doc("Marks code the compiler cannot check, such as raw pointer work.", "unsafe { poke(p, 1) }"),
        K::Async => doc("A function that can wait without blocking a thread.", "async fn fetch() -> int { 1 }"),
        K::Await => doc("Waits for an `async` call.", "const n = await fetch()"),
        _ => return None,
    })
}

/// What a built-in type is.
pub fn builtin_type(name: &str) -> Option<Doc> {
    Some(match name {
        "int" | "int64" => doc("A signed 64-bit integer. `int` and `int64` are the same. Overflow stops the program; `+%` wraps.", "const n: int = 1_000_000\nprint(int.MAX)"),
        "int8" => doc("A signed 8-bit integer, -128 to 127.", "const n: int8 = -5"),
        "int16" => doc("A signed 16-bit integer, -32768 to 32767.", ""),
        "int32" => doc("A signed 32-bit integer.", ""),
        "int128" => doc("A signed 128-bit integer.", ""),
        "int256" => doc("A signed 256-bit integer.", ""),
        "uint" | "uint64" => doc("An unsigned 64-bit integer. `uint` and `uint64` are the same.", ""),
        "uint8" => doc("An unsigned 8-bit integer, 0 to 255.", ""),
        "byte" => doc("One byte, 0 to 255: an unsigned 8-bit integer.", "const b: byte = 'a'.wrapToByte()"),
        "uint16" => doc("An unsigned 16-bit integer, 0 to 65535.", ""),
        "uint32" => doc("An unsigned 32-bit integer.", ""),
        "uint128" => doc("An unsigned 128-bit integer.", ""),
        "uint256" => doc("An unsigned 256-bit integer.", ""),
        "float" | "float64" => doc("A 64-bit IEEE floating-point number. `float` and `float64` are the same.", "const ratio = 3.14"),
        "float16" => doc("A 16-bit IEEE floating-point number.", ""),
        "float32" => doc("A 32-bit IEEE floating-point number.", ""),
        "float128" => doc("A 128-bit IEEE floating-point number.", ""),
        "float256" => doc("A 256-bit IEEE floating-point number.", ""),
        "bool" => doc("`true` or `false`.", "const ready = n > 0"),
        "char" => doc("One Unicode character.", "const letter = 'a'"),
        "string" => doc("Owned, growable UTF-8 text. `#name` and `#(expr)` put values into a literal.", "var s = \"total: #total\"\ns.pushStr!(\"!\")"),
        "str" => doc("A view of UTF-8 text that something else owns.", "fn greet(name: str) { print(\"hi #name\") }"),
        "list" => doc("A growable list of values of one type, also written `[T]`.", "var xs: [int] = [1, 2]\nxs.push!(3)"),
        "slice" => doc("A window `[T..]` into part of a list or array, without copying.", "fn sum(xs: [int..]) -> int"),
        "iter" => doc("A sequence of items to walk through, with `map`, `filter`, `fold` and more.", "xs.iter().filter(~> it > 0).toList()"),
        "map" => doc("Keys and their values, kept in the order the keys were inserted.", "var ages = map { \"ann\": 31 }\nages.insert!(\"bo\", 25)"),
        "set" => doc("A collection without duplicates, kept in insertion order.", "var seen = set { 1, 2 }\nseen.insert!(3)"),
        "range" => doc("A span of values: `a..b` stops before `b`, `a..=b` includes it.", "for i in 0..10 { }"),
        "option" => doc("A value or `none`, written `T?`.", "const i: int? = names.indexOf(\"a\")\nconst at = i ?? -1"),
        "result" => doc("A success or a failure, written `T ! E`. `?` passes a failure up.", "fn read(s: str) -> int ! parse_error {\n    const n = s.parseInt()?\n    ok(n)\n}"),
        "box" => doc("An owned value on the heap.", "enum tree { leaf, node(box<tree>, int, box<tree>) }"),
        "soa" => doc("A list of structs stored one column per field.", "var cloud: soa<point> = soa []"),
        "rc" => doc("Reserved for a reference-counted value.", ""),
        "ptr" => doc("A raw memory address, for `unsafe` and foreign code.", ""),
        "void" => doc("The type of no value.", ""),
        "never" => doc("The type of code that does not return, such as `panic`.", ""),
        "error" => doc("A general failure with a message.", ""),
        "braid" => doc("A fixed sequence whose slot types alternate, also written `(A, B; N)`.", "const pairs: (int, string; 4) = (1, \"one\", 2, \"two\")"),
        _ => return None,
    })
}

/// The signature and description of a built-in function or constructor.
pub fn builtin_fn(name: &str) -> Option<(&'static str, Doc)> {
    Some(match name {
        "print" => (
            "fn print(value)",
            doc(
                "Writes a value and a line break to standard output.",
                "print(\"score: #score\")",
            ),
        ),
        "assert" => (
            "fn assert(condition: bool)",
            doc(
                "Stops the program when the condition is false.",
                "assert(total == 3)",
            ),
        ),
        "panic" => (
            "fn panic(message: string) -> never",
            doc(
                "Stops the program with a message.",
                "panic(\"cannot happen\")",
            ),
        ),
        "todo" => (
            "fn todo() -> never",
            doc(
                "Marks code that is not written yet; stops the program if reached.",
                "",
            ),
        ),
        "unreachable" => (
            "fn unreachable() -> never",
            doc(
                "Marks code that cannot be reached; stops the program if it is.",
                "",
            ),
        ),
        "ok" => (
            "case ok(value)",
            doc("The success of a `T ! E` result.", "ok(n)"),
        ),
        "err" => (
            "case err(failure)",
            doc("The failure of a `T ! E` result.", "return err(not_found)"),
        ),
        "some" => (
            "case some(value)",
            doc("An optional (`T?`) that holds a value.", "case some(v): v"),
        ),
        _ => return None,
    })
}

/// The comment written directly above the declaration that starts at or around `at`: `//~` doc
/// comments (also `//~* *~//`) and `///` line comments. Attribute lines between them are skipped.
pub fn comment_above(src: &str, at: usize) -> String {
    let at = at.min(src.len());
    let mut end = src[..at].rfind('\n').map_or(0, |i| i + 1);
    let mut lines: Vec<&str> = Vec::new();
    let mut in_block = false;
    while end > 0 {
        let start = src[..end - 1].rfind('\n').map_or(0, |i| i + 1);
        let line = src[start..end - 1].trim();
        end = start;
        if in_block {
            if let Some(rest) = line.strip_prefix("//~*") {
                lines.push(rest.trim());
                in_block = false;
            } else {
                lines.push(line);
            }
        } else if let Some(body) = line.strip_suffix("*~//") {
            match body.strip_prefix("//~*") {
                Some(one) => lines.push(one.trim()),
                None => {
                    lines.push(body.trim());
                    in_block = true;
                }
            }
        } else if let Some(body) = line.strip_prefix("//~") {
            lines.push(body.strip_prefix(' ').unwrap_or(body));
        } else if is_line_comment(line) {
            let body = &line[3..];
            // A `/// ---- Section ----` banner heads a group, it does not describe one item.
            if body.trim_start().starts_with("----") {
                break;
            }
            lines.push(body.strip_prefix(' ').unwrap_or(body));
        } else if !line.starts_with('@') {
            break;
        }
    }
    lines.reverse();
    lines.join("\n").trim().to_string()
}

fn is_line_comment(line: &str) -> bool {
    line.starts_with("///") && !line.starts_with("///*") && !line.starts_with("////")
}

/// The comment at the top of a file, which describes its module.
pub fn module_comment(src: &str) -> String {
    let lines: Vec<&str> = src
        .lines()
        .map(str::trim)
        .take_while(|l| is_line_comment(l) || l.starts_with("//~"))
        .map(|l| {
            let body = &l[3..];
            body.strip_prefix(' ').unwrap_or(body)
        })
        .collect();
    lines.join("\n").trim().to_string()
}
