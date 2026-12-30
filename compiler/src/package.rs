//! Packages and modules: the source files of a program, parsed.
//!
//! A file is a module and its file name is the module name. A directory
//! is a parent module: `geometry.pel` is `geometry`, `geometry/shapes.pel` is `geometry.shapes`,
//! and a front file `geometry.pel` next to the directory `geometry/` is the parent of what is
//! inside it. A parent without a front file is an empty module made up for the occasion.

use crate::ast::{File, ItemKind, StmtKind};
use crate::codes::Code;
use crate::lexer::tokenize;
use crate::parser::{parse_and_check_with, ParseOptions};
use crate::span::Span;
use crate::token::{Punct, TokenKind};
use std::collections::{BTreeMap, HashMap};
use std::path::Path;

/// The modules of the `core` package: `(module path, source)`. `core.pel` is the front file (the index) of
/// the modules in `compiler/core/core/`, which are its children (`core.lists`, ...).
pub const CORE_MODULES: &[(&str, &str)] = &[
    ("core", include_str!("../core/core.pel")),
    ("core.rt", include_str!("../core/core/rt.pel")),
    ("core.lists", include_str!("../core/core/lists.pel")),
    ("core.text", include_str!("../core/core/text.pel")),
    ("core.maps", include_str!("../core/core/maps.pel")),
    ("core.strings", include_str!("../core/core/strings.pel")),
    ("core.iters", include_str!("../core/core/iters.pel")),
    ("core.results", include_str!("../core/core/results.pel")),
    ("core.numbers", include_str!("../core/core/numbers.pel")),
    ("core.wide", include_str!("../core/core/wide.pel")),
    ("core.softfloat", include_str!("../core/core/softfloat.pel")),
    (
        "core.transcendental",
        include_str!("../core/core/transcendental.pel"),
    ),
    ("core.widemath", include_str!("../core/core/widemath.pel")),
    ("core.unicode", include_str!("../core/core/unicode.pel")),
    ("core.tasks", include_str!("../core/core/tasks.pel")),
    ("core.boxes", include_str!("../core/core/boxes.pel")),
    ("core.embed", include_str!("../core/core/embed.pel")),
    ("core.arena", include_str!("../core/core/arena.pel")),
    ("core.pool", include_str!("../core/core/pool.pel")),
    ("core.heap", include_str!("../core/core/heap.pel")),
    ("core.trim", include_str!("../core/core/trim.pel")),
    ("core.columns", include_str!("../core/core/columns.pel")),
    ("core.objects", include_str!("../core/core/objects.pel")),
    ("core.braid", include_str!("../core/core/braid.pel")),
    ("core.math", include_str!("../core/core/math.pel")),
];

/// The modules of the `std` package: `(module name, source)`. The files live in `compiler/std/`.
/// Unlike `core`, the package is added only when a program imports `std.<module>`.
pub const STD_MODULES: &[(&str, &str)] = &[
    ("big", include_str!("../std/big.pel")),
    ("compress", include_str!("../std/compress/compress.pel")),
    ("compress.gzip", include_str!("../std/compress/gzip.pel")),
    ("compress.zlib", include_str!("../std/compress/zlib.pel")),
    ("compress.flate", include_str!("../std/compress/flate.pel")),
    ("compress.zstd", include_str!("../std/compress/zstd.pel")),
    ("compress.lz4", include_str!("../std/compress/lz4.pel")),
    (
        "compress.brotli",
        include_str!("../std/compress/brotli.pel"),
    ),
    (
        "collections.btree",
        include_str!("../std/collections/btree.pel"),
    ),
    (
        "collections.deque",
        include_str!("../std/collections/deque.pel"),
    ),
    (
        "collections.heap",
        include_str!("../std/collections/heap.pel"),
    ),
    ("io", include_str!("../std/io.pel")),
    ("fs", include_str!("../std/fs.pel")),
    ("os", include_str!("../std/os.pel")),
    ("os.linux", include_str!("../std/os/linux.pel")),
    ("os.macos", include_str!("../std/os/macos.pel")),
    ("os.windows", include_str!("../std/os/windows.pel")),
    ("env", include_str!("../std/env.pel")),
    ("process", include_str!("../std/process.pel")),
    ("signal", include_str!("../std/signal.pel")),
    ("time", include_str!("../std/time.pel")),
    ("calendar", include_str!("../std/calendar.pel")),
    ("tzdata", include_str!("../std/tzdata.pel")),
    ("zone", include_str!("../std/zone.pel")),
    ("timefmt", include_str!("../std/timefmt.pel")),
    ("random", include_str!("../std/random.pel")),
    ("gen", include_str!("../std/gen.pel")),
    ("hash", include_str!("../std/hash.pel")),
    ("sha2", include_str!("../std/sha2.pel")),
    ("mac", include_str!("../std/mac.pel")),
    ("kdf", include_str!("../std/kdf.pel")),
    ("sha3", include_str!("../std/sha3.pel")),
    ("legacy", include_str!("../std/legacy.pel")),
    ("checksum", include_str!("../std/checksum.pel")),
    ("blake2", include_str!("../std/blake2.pel")),
    ("blake3", include_str!("../std/blake3.pel")),
    ("fasthash", include_str!("../std/fasthash.pel")),
    ("ripemd", include_str!("../std/ripemd.pel")),
    ("sm3", include_str!("../std/sm3.pel")),
    ("streebog", include_str!("../std/streebog.pel")),
    ("whirlpool", include_str!("../std/whirlpool.pel")),
    ("chacha", include_str!("../std/chacha.pel")),
    ("poly1305", include_str!("../std/poly1305.pel")),
    ("aead", include_str!("../std/aead.pel")),
    ("aes", include_str!("../std/aes.pel")),
    ("csprng", include_str!("../std/csprng.pel")),
    ("password", include_str!("../std/password.pel")),
    ("bcrypt", include_str!("../std/bcrypt.pel")),
    ("path", include_str!("../std/path.pel")),
    ("url", include_str!("../std/url.pel")),
    ("http", include_str!("../std/http.pel")),
    ("secret", include_str!("../std/secret.pel")),
    ("base64", include_str!("../std/base64.pel")),
    ("pem", include_str!("../std/pem.pel")),
    ("mlkem", include_str!("../std/mlkem.pel")),
    ("der", include_str!("../std/der.pel")),
    ("x509", include_str!("../std/x509.pel")),
    ("tls", include_str!("../std/tls.pel")),
    ("field25519", include_str!("../std/field25519.pel")),
    ("x25519", include_str!("../std/x25519.pel")),
    ("ed25519", include_str!("../std/ed25519.pel")),
    ("montgomery", include_str!("../std/montgomery.pel")),
    ("weierstrass", include_str!("../std/weierstrass.pel")),
    ("p256", include_str!("../std/p256.pel")),
    ("p384", include_str!("../std/p384.pel")),
    ("rsa", include_str!("../std/rsa.pel")),
    ("ffi", include_str!("../std/ffi.pel")),
    ("ffi.library", include_str!("../std/ffi/library.pel")),
    ("net.ip", include_str!("../std/net/ip.pel")),
    ("net.sys", include_str!("../std/net/sys.pel")),
    ("net.dns", include_str!("../std/net/dns.pel")),
    ("net.tcp", include_str!("../std/net/tcp.pel")),
    ("net.udp", include_str!("../std/net/udp.pel")),
    ("json", include_str!("../std/json.pel")),
    ("regex", include_str!("../std/regex.pel")),
    ("regexunicode", include_str!("../std/regexunicode.pel")),
    ("simd", include_str!("../std/simd.pel")),
];

/// How the `std` modules are grouped for people: `(group id, title, what it holds, module paths)`, in the
/// order the website's foldable "std" tree shows them. This is the one list the sidebar and `pelago std`
/// print. Every path in `STD_MODULES` must be in exactly one group (a test checks it), so a new module
/// cannot be forgotten. A module path may be nested (`collections.deque` is `import std.collections.deque`);
/// the older modules keep their flat names.
pub const STD_GROUPS: &[(&str, &str, &str, &[&str])] = &[
    (
        "hashes",
        "Hashes and checksums",
        "cryptographic hashes, checksums, fast hashes, the legacy ones",
        &[
            "hash",
            "sha2",
            "sha3",
            "blake2",
            "blake3",
            "ripemd",
            "sm3",
            "streebog",
            "whirlpool",
            "fasthash",
            "legacy",
            "checksum",
        ],
    ),
    (
        "crypto",
        "Keys, MACs and passwords",
        "message authentication, key derivation, password hashing, wiping secrets",
        &["mac", "poly1305", "kdf", "password", "bcrypt", "secret"],
    ),
    (
        "public-key",
        "Public-key cryptography",
        "key agreement and signatures",
        &[
            "x25519",
            "ed25519",
            "field25519",
            "mlkem",
            "p256",
            "p384",
            "rsa",
            "montgomery",
            "weierstrass",
        ],
    ),
    (
        "certificates",
        "Certificates",
        "X.509 certificates and the DER they are written in",
        &["x509", "der"],
    ),
    (
        "tls",
        "TLS",
        "encrypted connections, client and server",
        &["tls"],
    ),
    (
        "ciphers",
        "Ciphers and AEAD",
        "stream ciphers and authenticated encryption",
        &["chacha", "aead", "aes"],
    ),
    (
        "compress",
        "Compression",
        "DEFLATE, gzip, zlib, Zstandard, LZ4 and Brotli compression",
        &[
            "compress",
            "compress.flate",
            "compress.gzip",
            "compress.zlib",
            "compress.zstd",
            "compress.lz4",
            "compress.brotli",
        ],
    ),
    (
        "collections",
        "Collections",
        "queues with two ends, priority queues, sorted maps and sets",
        &["collections.deque", "collections.heap", "collections.btree"],
    ),
    (
        "io",
        "Input, output and files",
        "standard streams, files, paths",
        &["io", "fs", "path"],
    ),
    (
        "time",
        "Time",
        "clocks, durations, calendar dates, time zones and formatting",
        &["time", "calendar", "zone", "timefmt", "tzdata"],
    ),
    (
        "random",
        "Random numbers",
        "seeded generators and the secure random generator",
        &["random", "csprng", "gen"],
    ),
    (
        "system",
        "System",
        "the process and its environment",
        &[
            "os",
            "os.linux",
            "os.macos",
            "os.windows",
            "env",
            "process",
            "signal",
            "ffi",
            "ffi.library",
        ],
    ),
    (
        "data",
        "Text and data formats",
        "JSON, base64, PEM and regular expressions",
        &["json", "base64", "pem", "regex", "regexunicode"],
    ),
    (
        "net",
        "Networking",
        "addresses, sockets, host names, HTTP",
        &[
            "net.ip", "net.tcp", "net.udp", "net.dns", "net.sys", "url", "http",
        ],
    ),
    (
        "math",
        "Math",
        "numbers beyond the machine's, and many at once",
        &["big", "simd"],
    ),
];

/// The `std` tree as text: each group with its modules, one per line.
pub fn std_tree_text() -> String {
    let mut out = String::new();
    for (id, title, about, mods) in STD_GROUPS {
        out.push_str(&format!("{id}: {title} ({about})\n"));
        for m in *mods {
            out.push_str(&format!("  std.{m}\n"));
        }
    }
    out
}

/// The `std` tree as JSON: `[{"group":..,"title":..,"about":..,"modules":["std.io",..]},..]`.
pub fn std_tree_json() -> String {
    let groups: Vec<String> = STD_GROUPS
        .iter()
        .map(|(id, title, about, mods)| {
            let list: Vec<String> = mods.iter().map(|m| format!("\"std.{m}\"")).collect();
            format!(
                "{{\"group\":\"{id}\",\"title\":\"{title}\",\"about\":\"{about}\",\"modules\":[{}]}}",
                list.join(",")
            )
        })
        .collect();
    format!("[{}]", groups.join(","))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ModuleId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PackageId(pub u32);

/// How much a diagnostic matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Stops compilation.
    Error,
    /// Something worth fixing that does not stop compilation.
    Warning,
    /// A feature that is not built yet. It has no code.
    Note,
}

/// A place in the source, and what to say there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Label {
    pub module: ModuleId,
    pub span: Span,
    /// Empty when the message says it all.
    pub text: String,
}

/// Why something is so, or what to do about it; with a place when there is one to show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    pub text: String,
    pub label: Option<Label>,
}

/// One replacement of a fix.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub module: ModuleId,
    pub span: Span,
    pub text: String,
}

/// A change that would repair the problem.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fix {
    pub title: String,
    pub edits: Vec<Edit>,
}

/// A problem found while loading, parsing or checking.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    /// Every error and warning has one; only a [`Severity::Note`] does not.
    pub code: Option<Code>,
    /// Where it is.
    pub primary: Label,
    /// One sentence, readable without the rest.
    pub message: String,
    /// Other places in the same story.
    pub secondary: Vec<Label>,
    pub notes: Vec<Note>,
    pub fix: Option<Fix>,
}

impl Diagnostic {
    fn new(
        severity: Severity,
        code: Option<Code>,
        module: ModuleId,
        span: Span,
        message: String,
    ) -> Self {
        Diagnostic {
            severity,
            code,
            primary: Label {
                module,
                span,
                text: String::new(),
            },
            message,
            secondary: Vec::new(),
            notes: Vec::new(),
            fix: None,
        }
    }

    pub fn error(code: Code, module: ModuleId, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Error, Some(code), module, span, message.into())
    }

    pub fn warning(code: Code, module: ModuleId, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Warning, Some(code), module, span, message.into())
    }

    /// Something the compiler cannot build yet.
    pub fn unbuilt(module: ModuleId, span: Span, message: impl Into<String>) -> Self {
        Self::new(Severity::Note, None, module, span, message.into())
    }

    /// Adds a second place.
    pub fn label(mut self, module: ModuleId, span: Span, text: impl Into<String>) -> Self {
        self.secondary.push(Label {
            module,
            span,
            text: text.into(),
        });
        self
    }

    /// Adds a note without a place.
    pub fn note(mut self, text: impl Into<String>) -> Self {
        self.notes.push(Note {
            text: text.into(),
            label: None,
        });
        self
    }

    /// Adds a note that shows a place.
    pub fn note_at(mut self, module: ModuleId, span: Span, text: impl Into<String>) -> Self {
        self.notes.push(Note {
            text: text.into(),
            label: Some(Label {
                module,
                span,
                text: String::new(),
            }),
        });
        self
    }

    /// Offers a repair.
    pub fn fix(mut self, title: impl Into<String>, edits: Vec<Edit>) -> Self {
        self.fix = Some(Fix {
            title: title.into(),
            edits,
        });
        self
    }

    /// Offers to replace what is underlined with the name that was probably meant.
    pub fn did_you_mean(self, name: &str) -> Self {
        let edit = Edit {
            module: self.module(),
            span: self.span(),
            text: name.to_string(),
        };
        self.fix(format!("Change to `{name}`"), vec![edit])
    }

    /// Rewrites the diagnostics reported since there were `from` of them, to say more about them.
    pub fn amend(list: &mut Vec<Diagnostic>, from: usize, f: impl Fn(Diagnostic) -> Diagnostic) {
        let late = list.split_off(from.min(list.len()));
        list.extend(late.into_iter().map(f));
    }

    pub fn module(&self) -> ModuleId {
        self.primary.module
    }

    pub fn span(&self) -> Span {
        self.primary.span
    }

    /// Whether it stops compilation.
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// `error[E0201]`, `warning[W0401]` or `note`.
    pub fn head(&self) -> String {
        let kind = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        };
        match self.code {
            Some(c) => format!("{kind}[{c}]"),
            None => kind.to_string(),
        }
    }
}

#[derive(Clone)]
pub struct Module {
    pub id: ModuleId,
    pub package: PackageId,
    /// The last segment: `shapes` for `geometry.shapes`.
    pub name: String,
    /// The full dotted path inside the package: `geometry.shapes`.
    pub path: String,
    pub parent: Option<ModuleId>,
    pub children: Vec<ModuleId>,
    pub src: String,
    pub file: File,
    /// The parts of `src` that attributes wrote, after the text of the file.
    pub generated: Vec<crate::derive::Block>,
    /// Where it was read from; `None` for `core`, `std` and sources given as text.
    pub disk: Option<std::path::PathBuf>,
    /// Made up because only a directory exists, not a front file.
    pub synthetic: bool,
}

#[derive(Clone)]
pub struct Package {
    pub id: PackageId,
    pub name: String,
    /// The top-level modules.
    pub roots: Vec<ModuleId>,
    /// What the first segment of an import means inside this package: an installed dependency
    /// (`json` is the package `json@1.5.0`). Each package has its own table, so two packages may
    /// use different versions of one dependency.
    pub imports: BTreeMap<String, PackageId>,
    /// A second major of a dependency, by the first two segments: `("json", "v2")` is what
    /// `import json.v2.decode` reaches.
    pub majors: BTreeMap<(String, String), PackageId>,
    /// Installed code the program uses, as opposed to the program's own (the project, and the other
    /// members of its repository).
    pub dependency: bool,
    /// One of several projects checked together: its name is no import path for the others.
    pub project: bool,
    /// The folder its embeds must stay inside; `None` for a package not read from disk.
    pub folder: Option<std::path::PathBuf>,
    /// `deprecated: allow:` of the package's `pelago.yaml`.
    pub allow_deprecated: Vec<String>,
    /// What is wrong with that `pelago.yaml`, if it could not be read.
    pub settings_error: Option<String>,
}

/// Everything being compiled: the packages and all their modules.
#[derive(Clone, Default)]
pub struct Program {
    pub packages: Vec<Package>,
    pub modules: Vec<Module>,
    /// Syntax errors and syntax-check errors from all modules.
    pub diagnostics: Vec<Diagnostic>,
    /// What `target` means in a `meta if`.
    pub target: crate::meta::Target,
    /// `--allow-embed-outside`: the program's own packages may embed files from anywhere.
    pub embed_outside: bool,
    /// Modules added and not parsed yet.
    pending: Vec<ModuleId>,
    /// Braid cycle lengths whose methods were added to `core.braid`.
    long_cycles: std::collections::BTreeSet<usize>,
}

/// What one source text parses to.
struct Parsed {
    /// The text, with whatever derives and patterns appended to it.
    src: String,
    generated: Vec<crate::derive::Block>,
    file: crate::ast::File,
    problems: Vec<(Code, Span, String, bool)>,
    long_cycles: Vec<usize>,
}

/// Text below this many bytes is parsed on the calling thread.
const PARALLEL_FROM: usize = 64 << 10;

fn parse_all(sources: Vec<String>) -> Vec<Parsed> {
    let threads = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(sources.len())
        .min(8);
    if threads < 2 || sources.iter().map(String::len).sum::<usize>() < PARALLEL_FROM {
        return sources.into_iter().map(parse_one).collect();
    }
    let next = std::sync::atomic::AtomicUsize::new(0);
    let jobs: Vec<_> = sources
        .into_iter()
        .map(|s| std::sync::Mutex::new((Some(s), None)))
        .collect();
    let work = || loop {
        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some(job) = jobs.get(i) else {
            break;
        };
        let src = job.lock().unwrap().0.take().unwrap_or_default();
        let parsed = parse_one(src);
        job.lock().unwrap().1 = Some(parsed);
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            // As deep a stack as the compiler's own thread has: nesting is bounded by the source.
            let started = std::thread::Builder::new()
                .stack_size(256 << 20)
                .spawn_scoped(scope, work);
            if started.is_err() {
                break;
            }
        }
        work();
    });
    jobs.into_iter()
        .map(|j| {
            let done = j.into_inner().unwrap().1;
            done.expect("every module is parsed")
        })
        .collect()
}

/// For a syntax error that asks for a closing bracket, the bracket that is still open there.
fn unclosed_opener(src: &str, at: Span, message: &str) -> Option<(Span, &'static str)> {
    let wanted = message.split(", found ").next()?;
    let (open, close, shown) = [
        (Punct::LParen, Punct::RParen, "("),
        (Punct::LBracket, Punct::RBracket, "["),
        (Punct::LBrace, Punct::RBrace, "{"),
    ]
    .into_iter()
    .find(|(_, close, _)| {
        wanted.starts_with("expected ") && wanted.contains(&format!("`{}`", close.as_str()))
    })?;
    let mut depth = 0u32;
    let tokens = tokenize(src).tokens;
    for t in tokens.iter().rev().filter(|t| t.span.end <= at.start) {
        match t.kind {
            TokenKind::Punct(p) if p == close => depth += 1,
            TokenKind::Punct(p) if p == open => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => return Some((t.span, shown)),
            },
            _ => {}
        }
    }
    None
}

fn parse_one(src: String) -> Parsed {
    let mut problems = Vec::new();
    let (out, lex) = parse_and_check_with(&src, ParseOptions::compile());
    for e in lex {
        problems.push((e.kind.code(), e.span, e.kind.message().to_string(), false));
    }
    for e in out.errors {
        problems.push((e.code, e.span, e.message, false));
    }
    let mut src = src;
    let mut file = out.file;
    // `@derive(fromJson)` appends the decoders it writes and the module is read again.
    let mut derived = crate::derive::expand(&src, &file);
    // `@regex("...")` appends the compiled pattern and its functions the same way.
    let patterns = crate::regexgen::expand(&src, &file);
    derived.errors.extend(patterns.errors);
    for (code, span, message) in patterns.warnings {
        problems.push((code, span, message, true));
    }
    let mut generated = derived.blocks;
    generated.extend(patterns.blocks.into_iter().map(|mut b| {
        b.start += derived.text.len();
        b
    }));
    derived.text.push_str(&patterns.text);
    for (code, span, message) in derived.errors {
        problems.push((code, span, message, false));
    }
    if !derived.text.is_empty() {
        let original = src.len() as u32;
        src.push('\n');
        for b in &mut generated {
            b.start += src.len();
        }
        src.push_str(&derived.text);
        let (again, _) = parse_and_check_with(&src, ParseOptions::compile());
        for e in again
            .errors
            .into_iter()
            .filter(|e| e.span.start >= original)
        {
            problems.push((e.code, e.span, e.message, false));
        }
        file = again.file;
    }
    Parsed {
        src,
        generated,
        file,
        problems,
        long_cycles: out.long_cycles,
    }
}

impl Program {
    pub fn new() -> Program {
        Program::default()
    }

    /// Adds the always-available library as the package `core`; the `pub` names of all its modules
    /// are in scope in every module.
    pub fn add_core(&mut self) -> PackageId {
        self.add_package("core", CORE_MODULES)
    }

    /// A program that already contains the core library.
    pub fn with_core() -> Program {
        let mut p = Program::new();
        p.add_core();
        p
    }

    pub fn module(&self, id: ModuleId) -> &Module {
        &self.modules[id.0 as usize]
    }

    pub fn package(&self, id: PackageId) -> &Package {
        &self.packages[id.0 as usize]
    }

    pub fn find_package(&self, name: &str) -> Option<PackageId> {
        self.packages.iter().find(|p| p.name == name).map(|p| p.id)
    }

    /// Adds a package made of `(module path, source)` pairs. A module path is dotted
    /// (`geometry.shapes`); slashes are accepted too.
    pub fn add_package(&mut self, name: &str, sources: &[(&str, &str)]) -> PackageId {
        let pid = PackageId(self.packages.len() as u32);
        self.packages.push(Package {
            id: pid,
            name: name.to_string(),
            roots: Vec::new(),
            imports: BTreeMap::new(),
            majors: BTreeMap::new(),
            dependency: false,
            project: false,
            folder: None,
            allow_deprecated: Vec::new(),
            settings_error: None,
        });
        let mut by_path: HashMap<String, ModuleId> = HashMap::new();
        // Real files first, so a front file is never replaced by a made-up parent.
        let mut ordered: Vec<(String, &str)> = sources
            .iter()
            .map(|(p, s)| (p.replace('/', "."), *s))
            .collect();
        ordered.sort_by_key(|(p, _)| p.matches('.').count());
        for (path, src) in &ordered {
            self.ensure_module(pid, path, Some(src), &mut by_path);
        }
        self.parse_pending();
        if name != "std" && self.find_package("std").is_none() && self.imports_std(pid) {
            self.add_package("std", STD_MODULES);
        }
        pid
    }

    /// Whether a top-level import of the package starts at `std`.
    fn imports_std(&self, pid: PackageId) -> bool {
        self.modules
            .iter()
            .filter(|m| m.package == pid)
            .flat_map(|m| m.file.stmts.iter().map(move |s| (m, s)))
            .any(|(m, s)| match &s.kind {
                StmtKind::Item(item) => match &item.kind {
                    ItemKind::Import(i) => {
                        i.levels == 0
                            && i.path
                                .segments
                                .first()
                                .is_some_and(|seg| seg.text(&m.src) == "std")
                    }
                    _ => false,
                },
                _ => false,
            })
    }

    fn ensure_module(
        &mut self,
        pid: PackageId,
        path: &str,
        src: Option<&str>,
        by_path: &mut HashMap<String, ModuleId>,
    ) -> ModuleId {
        if let Some(&id) = by_path.get(path) {
            // A made-up parent may later turn out to have a real file.
            if let Some(src) = src {
                let m = &mut self.modules[id.0 as usize];
                if m.synthetic {
                    m.synthetic = false;
                    m.src = src.to_string();
                    let id = m.id;
                    self.pending.push(id);
                }
            }
            return id;
        }
        let (parent_path, name) = match path.rsplit_once('.') {
            Some((p, n)) => (Some(p), n),
            None => (None, path),
        };
        let parent = parent_path.map(|p| self.ensure_module(pid, p, None, by_path));
        let id = ModuleId(self.modules.len() as u32);
        let empty = crate::ast::File {
            stmts: Vec::new(),
            span: Span::new(0, 0),
        };
        self.modules.push(Module {
            id,
            package: pid,
            name: name.to_string(),
            path: path.to_string(),
            parent,
            children: Vec::new(),
            src: src.unwrap_or("").to_string(),
            file: empty,
            disk: None,
            generated: Vec::new(),
            synthetic: src.is_none(),
        });
        by_path.insert(path.to_string(), id);
        match parent {
            Some(p) => self.modules[p.0 as usize].children.push(id),
            None => self.packages[pid.0 as usize].roots.push(id),
        }
        if src.is_some() {
            self.pending.push(id);
        }
        id
    }

    /// Parses every module still waiting, on several threads when there is enough text to pay for them.
    /// Modules and their diagnostics end up as if parsed one after another in the order they were added.
    fn parse_pending(&mut self) {
        let ids = std::mem::take(&mut self.pending);
        let sources: Vec<String> = ids
            .iter()
            .map(|id| std::mem::take(&mut self.modules[id.0 as usize].src))
            .collect();
        let mut long_cycles = Vec::new();
        for (id, parsed) in ids.into_iter().zip(parse_all(sources)) {
            long_cycles.extend(parsed.long_cycles);
            let m = &mut self.modules[id.0 as usize];
            m.src = parsed.src;
            m.generated = parsed.generated;
            m.file = parsed.file;
            let src = &m.src;
            self.diagnostics.extend(parsed.problems.into_iter().map(
                |(code, span, message, warning)| {
                    if warning {
                        return Diagnostic::warning(code, id, span, message);
                    }
                    let opened = unclosed_opener(src, span, &message);
                    let d = Diagnostic::error(code, id, span, message);
                    match opened {
                        Some((at, text)) => d.label(id, at, format!("`{text}` is opened here")),
                        None => d,
                    }
                },
            ));
        }
        self.add_braid_methods(long_cycles);
    }

    /// Writes the methods of the longer braid cycles that were met into `core.braid`, and reads it again.
    fn add_braid_methods(&mut self, lengths: Vec<usize>) {
        let before = self.long_cycles.len();
        self.long_cycles.extend(lengths);
        if self.long_cycles.len() == before {
            return;
        }
        let Some((_, base)) = CORE_MODULES.iter().find(|(p, _)| *p == "core.braid") else {
            return;
        };
        let Some(m) = self.modules.iter_mut().find(|m| m.path == "core.braid") else {
            return;
        };
        let mut src = base.to_string();
        for k in &self.long_cycles {
            src.push_str(&crate::braidgen::methods(*k));
        }
        let parsed = parse_one(src);
        m.src = parsed.src;
        m.generated = parsed.generated;
        m.file = parsed.file;
    }

    /// Reads a package from disk. `root` is a directory (every `.pel` file below it is a module)
    /// or a single `.pel` file (a package of one module).
    pub fn add_package_from_path(&mut self, root: &Path) -> Result<PackageId, String> {
        self.add_package_from_path_mapped(root, |files| files)
    }

    /// Like `add_package_from_path`; `map` may change the list of `(module path, source)` files
    /// before they are parsed (`pelago test` rewrites test blocks this way).
    pub fn add_package_from_path_mapped(
        &mut self,
        root: &Path,
        map: impl FnOnce(Vec<(String, String)>) -> Vec<(String, String)>,
    ) -> Result<PackageId, String> {
        self.read_package(root, map, true)
    }

    /// Like `add_package_from_path`, leaving `deps/map.yaml` unread.
    pub(crate) fn add_package_alone(&mut self, root: &Path) -> Result<PackageId, String> {
        self.read_package(root, |files| files, false)
    }

    /// Records where each module of `pid`, read from `root`, is on disk.
    pub(crate) fn set_disk(&mut self, pid: PackageId, root: &Path) {
        for m in self.modules.iter_mut().filter(|m| m.package == pid) {
            let on_disk = if root.is_dir() {
                let mut path = root.to_path_buf();
                path.extend(m.path.split('.'));
                path.set_extension("pel");
                path
            } else {
                root.to_path_buf()
            };
            m.disk = (!m.synthetic && on_disk.is_file()).then_some(on_disk);
        }
    }

    fn read_package(
        &mut self,
        root: &Path,
        map: impl FnOnce(Vec<(String, String)>) -> Vec<(String, String)>,
        with_dependencies: bool,
    ) -> Result<PackageId, String> {
        let mut files: Vec<(String, String)> = Vec::new();
        let name;
        if root.is_dir() {
            name = root
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("main")
                .to_string();
            collect_files(root, root, &mut files)?;
        } else {
            let stem = root
                .file_stem()
                .and_then(|n| n.to_str())
                .ok_or_else(|| format!("`{}` is not a source file", root.display()))?;
            name = stem.to_string();
            let src = std::fs::read_to_string(root)
                .map_err(|e| format!("cannot read `{}`: {e}", root.display()))?;
            files.push((stem.to_string(), src));
        }
        if files.is_empty() {
            return Err(format!("no `.pel` files in `{}`", root.display()));
        }
        files.sort();
        let files = map(files);
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(p, s)| (p.as_str(), s.as_str()))
            .collect();
        let pid = self.add_package(&name, &refs);
        self.packages[pid.0 as usize].folder = Some(crate::embedfile::package_folder(root));
        self.set_disk(pid, root);
        self.read_settings(pid, root);
        if with_dependencies {
            self.add_dependencies(root, pid)?;
        }
        Ok(pid)
    }
}

impl Program {
    /// Reads what the `pelago.yaml` above `root` says about the package.
    pub(crate) fn read_settings(&mut self, pid: PackageId, root: &Path) {
        let package = &mut self.packages[pid.0 as usize];
        match crate::config::Config::find(root) {
            Ok(c) => package.allow_deprecated = c.allow_deprecated,
            Err(e) => package.settings_error = Some(e),
        }
    }
}

pub(crate) fn collect_files(
    root: &Path,
    dir: &Path,
    out: &mut Vec<(String, String)>,
) -> Result<(), String> {
    let entries =
        std::fs::read_dir(dir).map_err(|e| format!("cannot read `{}`: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        // A link to a folder (a symlink or a Windows junction) may loop back to a parent, and
        // the folders of tools (`node_modules`, `.git`) hold no source of this package: neither is walked.
        let is_link = entry.file_type().map(|t| t.is_symlink()).unwrap_or(false);
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir()
            && (is_link || name == "node_modules" || (name.starts_with('.') && name.len() > 1))
        {
            continue;
        }
        if path.is_dir() {
            // `deps/` is where Islet links installed packages; they are not part of this one.
            if path.file_name().is_some_and(|n| n == "deps") && path.join("map.yaml").is_file() {
                continue;
            }
            collect_files(root, &path, out)?;
        } else if path.extension().and_then(|e| e.to_str()) == Some("pel") {
            let rel = path.strip_prefix(root).unwrap_or(&path).with_extension("");
            let module_path = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(".");
            let src = std::fs::read_to_string(&path)
                .map_err(|e| format!("cannot read `{}`: {e}", path.display()))?;
            out.push((module_path, src));
        }
    }
    Ok(())
}
