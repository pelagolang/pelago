//! How an error reaches people and tools: the full form with source lines, the one line `short` form
//! and `json` (one object per line).
//!
//! The rules: the message comes first, then `--> path:line:col`. `^` marks the primary place and `-`
//! the others. Tabs print as four spaces, wide characters count as two columns, and a line over
//! [`MAX_WIDTH`] columns is cut around the marked part. The layout is ASCII only. Lines and columns
//! count from 1; a column counts characters. Spans outside their source are clamped, never a panic.

use crate::lsp::json::{num, obj, text, Json};
use crate::package::{self, Diagnostic, ModuleId, Program};
use crate::span::Span;
use std::sync::atomic::{AtomicU8, Ordering};

/// A line wider than this is cut.
pub const MAX_WIDTH: usize = 120;
/// The full form prints this many errors and counts the rest.
pub const MAX_ERRORS: usize = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    /// Something the compiler does not build yet.
    Note,
}

impl Severity {
    pub fn word(self) -> &'static str {
        match self {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Note => "note",
        }
    }
}

/// A marked place. `file` is what [`Sources::add`] returned.
#[derive(Clone, Debug)]
pub struct Label {
    pub file: usize,
    pub span: Span,
    /// Printed after the underline; may be empty.
    pub text: String,
}

/// A cause or advice, with its own excerpt when it has places.
#[derive(Clone, Debug, Default)]
pub struct Note {
    pub message: String,
    /// The first is the note's own place, the rest are marked with `-`.
    pub labels: Vec<Label>,
}

#[derive(Clone, Debug)]
pub struct Fix {
    pub title: String,
    pub edits: Vec<Label>,
}

/// One problem, ready to print. `primary` is `None` when there is no place to point at.
#[derive(Clone, Debug)]
pub struct Report {
    pub severity: Severity,
    pub code: Option<String>,
    pub message: String,
    pub primary: Option<Label>,
    pub secondary: Vec<Label>,
    pub notes: Vec<Note>,
    pub fix: Option<Fix>,
}

impl Report {
    pub fn new(severity: Severity, message: impl Into<String>) -> Report {
        Report {
            severity,
            code: None,
            message: message.into(),
            primary: None,
            secondary: Vec::new(),
            notes: Vec::new(),
            fix: None,
        }
    }
}

struct Source<'a> {
    path: String,
    src: &'a str,
    /// Where each line starts.
    starts: Vec<usize>,
}

/// The files that reports point into.
#[derive(Default)]
pub struct Sources<'a> {
    files: Vec<Source<'a>>,
}

/// The path printed for a module that was not read from a file, such as `<std>/collections/deque.pel`.
pub fn builtin_path(package: &str, module_path: &str) -> String {
    let inside = module_path
        .strip_prefix(package)
        .and_then(|rest| rest.strip_prefix('.'))
        .unwrap_or(module_path);
    format!("<{package}>/{}.pel", inside.replace('.', "/"))
}

/// A position: line and column from 1.
#[derive(Clone, Copy)]
struct Pos {
    line: usize,
    col: usize,
}

impl<'a> Sources<'a> {
    pub fn new() -> Sources<'a> {
        Sources::default()
    }

    pub fn add(&mut self, path: impl Into<String>, src: &'a str) -> usize {
        let mut starts = vec![0];
        starts.extend(src.match_indices('\n').map(|(i, _)| i + 1));
        self.files.push(Source {
            path: path.into(),
            src,
            starts,
        });
        self.files.len() - 1
    }

    /// The span's ends, inside the source and on character boundaries.
    fn clamp(&self, label: &Label) -> (usize, usize) {
        let src = self.files[label.file].src;
        let floor = |mut at: usize| {
            at = at.min(src.len());
            while !src.is_char_boundary(at) {
                at -= 1;
            }
            at
        };
        let start = floor(label.span.start as usize);
        (start, floor(label.span.end as usize).max(start))
    }

    fn pos(&self, file: usize, offset: usize) -> Pos {
        let f = &self.files[file];
        let line = f.starts.partition_point(|&s| s <= offset) - 1;
        Pos {
            line: line + 1,
            col: f.src[f.starts[line]..offset].chars().count() + 1,
        }
    }

    fn line(&self, file: usize, line: usize) -> &'a str {
        let f = &self.files[file];
        let start = f.starts[line - 1];
        let end = f.starts.get(line).map_or(f.src.len(), |&s| s - 1);
        f.src[start..end].trim_end_matches('\r')
    }

    /// The first and last line a label marks. A span ending just after a newline stays on its line.
    fn lines_of(&self, label: &Label) -> (usize, usize) {
        let (start, mut end) = self.clamp(label);
        if end > start && self.files[label.file].src.as_bytes()[end - 1] == b'\n' {
            end -= 1;
        }
        (
            self.pos(label.file, start).line,
            self.pos(label.file, end).line,
        )
    }
}

/// Columns a character takes on a terminal.
fn width(c: char) -> usize {
    match c as u32 {
        0x0300..=0x036F | 0x200B..=0x200F | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F => {
            0
        }
        0x1100..=0x115F
        | 0x2E80..=0x303E
        | 0x3041..=0x33FF
        | 0x3400..=0x4DBF
        | 0x4E00..=0x9FFF
        | 0xA000..=0xA4CF
        | 0xAC00..=0xD7A3
        | 0xF900..=0xFAFF
        | 0xFE30..=0xFE4F
        | 0xFF00..=0xFF60
        | 0xFFE0..=0xFFE6
        | 0x1F300..=0x1F64F
        | 0x1F900..=0x1F9FF
        | 0x20000..=0x3FFFD => 2,
        _ => 1,
    }
}

/// The line as printed, one entry per column (a wide character is followed by an empty entry), and
/// the column each byte offset lands on. Control characters print as `?`, so source text cannot
/// send escape codes to the terminal.
fn layout(line: &str) -> (Vec<String>, Vec<usize>) {
    let mut cells: Vec<String> = Vec::new();
    let mut at = vec![0; line.len() + 1];
    for (i, c) in line.char_indices() {
        at[i..i + c.len_utf8()].fill(cells.len());
        if c == '\t' {
            cells.extend(std::iter::repeat_n(" ".to_string(), 4));
            continue;
        }
        let c = if c.is_control() { '?' } else { c };
        match (width(c), cells.iter_mut().rev().find(|s| !s.is_empty())) {
            (0, Some(last)) => last.push(c),
            (w, _) => {
                cells.push(c.to_string());
                if w == 2 {
                    cells.push(String::new());
                }
            }
        }
    }
    at[line.len()] = cells.len();
    (cells, at)
}

#[derive(Clone, Copy)]
struct Paint(bool);

impl Paint {
    fn wrap(self, style: &str, s: &str) -> String {
        if self.0 && !s.is_empty() {
            format!("\x1b[{style}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }

    fn severity(self, severity: Severity) -> &'static str {
        match severity {
            Severity::Error => "1;31",
            Severity::Warning => "1;33",
            Severity::Note => "1;36",
        }
    }
}

const GUTTER: &str = "1;34";

/// The part of one line a label underlines.
struct Mark<'r> {
    /// Byte offsets in the line.
    from: usize,
    to: usize,
    primary: bool,
    text: &'r str,
}

/// The excerpts for a set of labels: one block per file, the first label's file first.
fn excerpts(
    out: &mut String,
    sources: &Sources,
    labels: &[(&Label, bool)],
    gutter: usize,
    style: &str,
    paint: Paint,
) {
    let mut files: Vec<usize> = Vec::new();
    for (label, _) in labels {
        if !files.contains(&label.file) {
            files.push(label.file);
        }
    }
    let bar = paint.wrap(GUTTER, "|");
    let pad = " ".repeat(gutter);
    for file in files {
        let here: Vec<_> = labels.iter().filter(|(l, _)| l.file == file).collect();
        let (lead, _) = here[0];
        let at = sources.pos(file, sources.clamp(lead).0);
        out.push_str(&format!(
            "{pad}{} {}:{}:{}\n{pad} {bar}\n",
            paint.wrap(GUTTER, "-->"),
            sources.files[file].path,
            at.line,
            at.col
        ));
        let mut marks: std::collections::BTreeMap<usize, Vec<Mark>> = Default::default();
        for (label, primary) in here {
            let (start, end) = sources.clamp(label);
            let (first, last) = sources.lines_of(label);
            let offset = |line: usize, at: usize| {
                at.saturating_sub(sources.files[file].starts[line - 1])
                    .min(sources.line(file, line).len())
            };
            if first == last {
                marks.entry(first).or_default().push(Mark {
                    from: offset(first, start),
                    to: offset(first, end),
                    primary: *primary,
                    text: &label.text,
                });
            } else {
                let tail = sources.line(file, last);
                marks.entry(first).or_default().push(Mark {
                    from: offset(first, start),
                    to: sources.line(file, first).len(),
                    primary: *primary,
                    text: "",
                });
                marks.entry(last).or_default().push(Mark {
                    from: tail.len() - tail.trim_start().len(),
                    to: offset(last, end).max(tail.len() - tail.trim_start().len()),
                    primary: *primary,
                    text: &label.text,
                });
            }
        }
        let mut shown = 0;
        for (&number, marks) in &marks {
            if shown != 0 && number == shown + 2 {
                // One line apart: show it instead of an ellipsis.
                source_line(out, sources, file, shown + 1, gutter, &[], style, paint);
            } else if shown != 0 && number > shown + 2 {
                out.push_str(&paint.wrap(GUTTER, "..."));
                out.push('\n');
            }
            source_line(out, sources, file, number, gutter, marks, style, paint);
            shown = number;
        }
        out.push_str(&format!("{pad} {bar}\n"));
    }
}

#[allow(clippy::too_many_arguments)]
fn source_line(
    out: &mut String,
    sources: &Sources,
    file: usize,
    number: usize,
    gutter: usize,
    marks: &[Mark],
    style: &str,
    paint: Paint,
) {
    let line = sources.line(file, number);
    let (cells, at) = layout(line);
    // The columns each mark covers; an empty span still gets one.
    let columns: Vec<(usize, usize)> = marks
        .iter()
        .map(|m| (at[m.from], at[m.to].max(at[m.from] + 1)))
        .collect();
    let (mut from, mut to) = (0, cells.len());
    if cells.len() > MAX_WIDTH {
        let focus = marks
            .iter()
            .zip(&columns)
            .find(|(m, _)| m.primary)
            .map_or_else(|| columns.first().map_or(0, |c| c.0), |(_, c)| c.0);
        from = focus
            .saturating_sub(MAX_WIDTH / 3)
            .min(cells.len() - MAX_WIDTH);
        to = from + MAX_WIDTH;
    }
    let head = if from > 0 { "..." } else { "" };
    let tail = if to < cells.len() { "..." } else { "" };
    let body: String = cells[from..to].concat();
    let shown = format!("{head}{body}{tail}");
    let prefix = paint.wrap(GUTTER, &format!("{number:>gutter$} |"));
    out.push_str(format!("{prefix} {shown}").trim_end());
    out.push('\n');
    let blank = paint.wrap(GUTTER, &format!("{:gutter$} |", ""));
    for (mark, &(a, b)) in marks.iter().zip(&columns) {
        let a = a.clamp(from, to);
        let b = b.min(to.max(a + 1)).max(a + 1);
        let under = if mark.primary { "^" } else { "-" }.repeat(b - a);
        let colour = if mark.primary { style } else { GUTTER };
        let text = if mark.text.is_empty() {
            String::new()
        } else {
            format!(" {}", mark.text)
        };
        out.push_str(&format!(
            "{blank} {}{}\n",
            " ".repeat(a - from + head.len()),
            paint.wrap(colour, &format!("{under}{text}"))
        ));
    }
}

/// The full form of one report.
pub fn full(report: &Report, sources: &Sources, colour: bool) -> String {
    let paint = Paint(colour);
    let style = paint.severity(report.severity);
    let code = report
        .code
        .as_ref()
        .map_or(String::new(), |c| format!("[{c}]"));
    let mut out = format!(
        "{}{}\n",
        paint.wrap(style, &format!("{}{code}", report.severity.word())),
        paint.wrap("1", &format!(": {}", report.message))
    );
    // One gutter width for the whole report, so the bars line up.
    let gutter = report
        .primary
        .iter()
        .chain(&report.secondary)
        .chain(report.notes.iter().flat_map(|n| &n.labels))
        .map(|l| sources.lines_of(l).1.to_string().len())
        .max()
        .unwrap_or(1);
    let labels: Vec<_> = report
        .primary
        .iter()
        .map(|l| (l, true))
        .chain(report.secondary.iter().map(|l| (l, false)))
        .collect();
    excerpts(&mut out, sources, &labels, gutter, style, paint);
    for note in &report.notes {
        out.push_str(&format!(
            "{}: {}\n",
            paint.wrap(paint.severity(Severity::Note), "note"),
            note.message
        ));
        let labels: Vec<_> = note
            .labels
            .iter()
            .enumerate()
            .map(|(i, l)| (l, i == 0))
            .collect();
        let note_style = paint.severity(Severity::Note);
        excerpts(&mut out, sources, &labels, gutter, note_style, paint);
    }
    if let Some(fix) = &report.fix {
        out.push_str(&format!(
            "{}: {}\n",
            paint.wrap(paint.severity(Severity::Note), "help"),
            fix.title
        ));
    }
    out
}

/// `file:line:col: error[code]: message`, one line.
pub fn short(report: &Report, sources: &Sources) -> String {
    let place = report.primary.as_ref().map_or(String::new(), |l| {
        let at = sources.pos(l.file, sources.clamp(l).0);
        format!("{}:{}:{}: ", sources.files[l.file].path, at.line, at.col)
    });
    let code = report
        .code
        .as_ref()
        .map_or(String::new(), |c| format!("[{c}]"));
    format!(
        "{place}{}{code}: {}\n",
        report.severity.word(),
        report.message.replace(['\r', '\n'], " ")
    )
}

fn place(sources: &Sources, label: &Label) -> Vec<(&'static str, Json)> {
    let (start, end) = sources.clamp(label);
    let (a, b) = (sources.pos(label.file, start), sources.pos(label.file, end));
    vec![
        ("file", text(sources.files[label.file].path.clone())),
        ("line", num(a.line as u32)),
        ("column", num(a.col as u32)),
        ("endLine", num(b.line as u32)),
        ("endColumn", num(b.col as u32)),
    ]
}

fn marked(sources: &Sources, label: &Label, primary: bool) -> Json {
    let mut fields = place(sources, label);
    fields.push(("text", text(label.text.clone())));
    fields.push(("primary", Json::Bool(primary)));
    obj(fields)
}

/// One JSON object on one line.
pub fn json(report: &Report, sources: &Sources) -> String {
    let labels = report
        .primary
        .iter()
        .map(|l| marked(sources, l, true))
        .chain(report.secondary.iter().map(|l| marked(sources, l, false)))
        .collect();
    let notes = report
        .notes
        .iter()
        .map(|n| {
            let labels = n
                .labels
                .iter()
                .enumerate()
                .map(|(i, l)| marked(sources, l, i == 0))
                .collect();
            obj(vec![
                ("message", text(n.message.clone())),
                ("labels", Json::Arr(labels)),
            ])
        })
        .collect();
    let fix = report.fix.as_ref().map_or(Json::Null, |fix| {
        let edits = fix
            .edits
            .iter()
            .map(|e| {
                let mut fields = place(sources, e);
                fields.push(("text", text(e.text.clone())));
                obj(fields)
            })
            .collect();
        obj(vec![
            ("title", text(fix.title.clone())),
            ("edits", Json::Arr(edits)),
        ])
    });
    let line = obj(vec![
        ("severity", text(report.severity.word())),
        ("code", report.code.clone().map_or(Json::Null, text)),
        ("message", text(report.message.clone())),
        ("labels", Json::Arr(labels)),
        ("notes", Json::Arr(notes)),
        ("fix", fix),
    ]);
    format!("{}\n", line.dump())
}

/// `--error-format=`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Format {
    #[default]
    Full,
    Short,
    Json,
}

impl Format {
    pub fn parse(value: &str) -> Option<Format> {
        match value {
            "full" => Some(Format::Full),
            "short" => Some(Format::Short),
            "json" => Some(Format::Json),
            _ => None,
        }
    }
}

/// `--color=`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Colour {
    #[default]
    Auto,
    Always,
    Never,
}

impl Colour {
    pub fn parse(value: &str) -> Option<Colour> {
        match value {
            "auto" => Some(Colour::Auto),
            "always" => Some(Colour::Always),
            "never" => Some(Colour::Never),
            _ => None,
        }
    }

    /// Whether to colour what goes to standard error. `auto` colours a terminal unless `NO_COLOR`
    /// is set to something.
    pub fn on_stderr(self) -> bool {
        use std::io::IsTerminal;
        let wanted = match self {
            Colour::Always => true,
            Colour::Never => false,
            Colour::Auto => {
                std::io::stderr().is_terminal()
                    && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
            }
        };
        wanted && (enable_ansi() || self == Colour::Always)
    }
}

/// An older Windows console prints escape codes as text until it is told otherwise.
#[cfg(windows)]
fn enable_ansi() -> bool {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetStdHandle(which: u32) -> isize;
        fn GetConsoleMode(handle: isize, mode: *mut u32) -> i32;
        fn SetConsoleMode(handle: isize, mode: u32) -> i32;
    }
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const VIRTUAL_TERMINAL: u32 = 0x4;
    // SAFETY: plain console calls; `mode` lives across the call that writes it.
    unsafe {
        let handle = GetStdHandle(STD_ERROR_HANDLE);
        let mut mode = 0;
        GetConsoleMode(handle, &mut mode) != 0
            && SetConsoleMode(handle, mode | VIRTUAL_TERMINAL) != 0
    }
}

#[cfg(not(windows))]
fn enable_ansi() -> bool {
    true
}

/// Everything a command prints for its problems. The full form stops after [`MAX_ERRORS`] errors;
/// `short` and `json` are for tools and give them all.
pub fn render(reports: &[Report], sources: &Sources, format: Format, colour: bool) -> String {
    let mut out = String::new();
    let (mut errors, mut left) = (0, 0);
    for report in reports {
        if format == Format::Full && report.severity == Severity::Error {
            errors += 1;
            if errors > MAX_ERRORS {
                left += 1;
                continue;
            }
        }
        match format {
            Format::Full => out.push_str(&full(report, sources, colour)),
            Format::Short => out.push_str(&short(report, sources)),
            Format::Json => out.push_str(&json(report, sources)),
        }
    }
    if left > 0 {
        out.push_str(&format!(
            "and {left} more error{}\n",
            if left == 1 { "" } else { "s" }
        ));
    }
    out
}

static FORMAT: AtomicU8 = AtomicU8::new(0);
static COLOUR: AtomicU8 = AtomicU8::new(0);

/// Takes `--error-format=` and `--color=` out of a command line, up to a `--`, and keeps them for
/// every later [`emit`] of this process.
pub fn take_options(args: &mut Vec<String>) -> Result<(), String> {
    let mut i = 0;
    while i < args.len() && args[i] != "--" {
        if let Some(value) = args[i].strip_prefix("--error-format=") {
            let format = Format::parse(value).ok_or_else(|| {
                format!("unknown value `{value}` for `--error-format=` (use full, short, json)")
            })?;
            FORMAT.store(format as u8, Ordering::Relaxed);
        } else if let Some(value) = args[i].strip_prefix("--color=") {
            let colour = Colour::parse(value).ok_or_else(|| {
                format!("unknown value `{value}` for `--color=` (use auto, always, never)")
            })?;
            COLOUR.store(colour as u8, Ordering::Relaxed);
        } else {
            i += 1;
            continue;
        }
        args.remove(i);
    }
    Ok(())
}

fn format() -> Format {
    [Format::Full, Format::Short, Format::Json][usize::from(FORMAT.load(Ordering::Relaxed))]
}

fn colour() -> Colour {
    [Colour::Auto, Colour::Always, Colour::Never][usize::from(COLOUR.load(Ordering::Relaxed))]
}

/// The options that were taken, to pass on to another compiler process.
pub fn option_args() -> Vec<&'static str> {
    let format = match format() {
        Format::Full => None,
        Format::Short => Some("--error-format=short"),
        Format::Json => Some("--error-format=json"),
    };
    let colour = match colour() {
        Colour::Auto => None,
        Colour::Always => Some("--color=always"),
        Colour::Never => Some("--color=never"),
    };
    format.into_iter().chain(colour).collect()
}

/// The compiler's diagnostics as text. `name` is what `--> ` shows for a module.
pub fn describe(
    program: &Program,
    diagnostics: &[&Diagnostic],
    format: Format,
    colour: bool,
) -> String {
    let mut sources = Sources::new();
    let mut files = std::collections::HashMap::new();
    let mut label = |module: ModuleId, span: Span, text: &str| {
        let file = *files.entry(module).or_insert_with(|| {
            let m = program.module(module);
            let package = &program.package(m.package).name;
            let path = match &m.disk {
                Some(path) => {
                    let path = path.display().to_string();
                    path.strip_prefix("./").unwrap_or(&path).to_string()
                }
                None if package == "std" || package == "core" => builtin_path(package, &m.path),
                None => m.path.clone(),
            };
            sources.add(path, &m.src)
        });
        Label {
            file,
            span,
            text: text.to_string(),
        }
    };
    let reports: Vec<Report> = diagnostics
        .iter()
        .map(|d| {
            let mut place = |l: &package::Label| label(l.module, l.span, &l.text);
            let primary = Some(place(&d.primary));
            let secondary = d.secondary.iter().map(&mut place).collect();
            let notes = d
                .notes
                .iter()
                .map(|n| Note {
                    message: n.text.clone(),
                    labels: n.label.iter().map(&mut place).collect(),
                })
                .collect();
            let fix = d.fix.as_ref().map(|f| Fix {
                title: f.title.clone(),
                edits: f
                    .edits
                    .iter()
                    .map(|e| label(e.module, e.span, &e.text))
                    .collect(),
            });
            Report {
                severity: match d.severity {
                    package::Severity::Error => Severity::Error,
                    package::Severity::Warning => Severity::Warning,
                    package::Severity::Note => Severity::Note,
                },
                code: d.code.map(|c| c.to_string()),
                message: d.message.clone(),
                primary,
                secondary,
                notes,
                fix,
            }
        })
        .collect();
    render(&reports, &sources, format, colour)
}

/// Prints diagnostics to standard error as the command line asked.
pub fn emit<'d>(program: &Program, diagnostics: impl IntoIterator<Item = &'d Diagnostic>) {
    let diagnostics: Vec<_> = diagnostics.into_iter().collect();
    if diagnostics.is_empty() {
        return;
    }
    let colour = format() == Format::Full && colour().on_stderr();
    eprint!("{}", describe(program, &diagnostics, format(), colour));
}

/// What [`emit`] would print, without colour, for printing later.
pub fn stored<'d>(
    program: &Program,
    diagnostics: impl IntoIterator<Item = &'d Diagnostic>,
) -> String {
    let diagnostics: Vec<_> = diagnostics.into_iter().collect();
    if diagnostics.is_empty() {
        return String::new();
    }
    describe(program, &diagnostics, format(), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(src: &str, needle: &str, text: &str) -> Label {
        let start = src.find(needle).unwrap() as u32;
        Label {
            file: 0,
            span: Span::new(start, start + needle.len() as u32),
            text: text.to_string(),
        }
    }

    fn error(message: &str, primary: Label) -> Report {
        let mut r = Report::new(Severity::Error, message);
        r.primary = Some(primary);
        r
    }

    fn show(src: &str, report: &Report) -> String {
        let mut sources = Sources::new();
        sources.add("mix.pel", src);
        full(report, &sources, false)
    }

    #[test]
    fn excerpt_with_a_note_in_another_file() {
        let src = "\n\n\n\n\n\n\n\n\n\n\n\n\n    log(\"clipped\")\n";
        let log = "\n\n\n\n\n\n\n    lines.push(msg)\n";
        let mut sources = Sources::new();
        sources.add("mix.pel", src);
        sources.add("log.pel", log);
        let mut r = error(
            "`mix` is `@noalloc` but can allocate",
            at(src, "log(\"clipped\")", "calls `log`"),
        );
        r.code = Some("E0601".to_string());
        let mut push = at(log, "lines.push(msg)", "");
        push.file = 1;
        r.notes.push(Note {
            message: "`log` calls `list.push`, which can grow the list".to_string(),
            labels: vec![push],
        });
        assert_eq!(
            full(&r, &sources, false),
            "error[E0601]: `mix` is `@noalloc` but can allocate\n\
             \x20 --> mix.pel:14:5\n\
             \x20  |\n\
             14 |     log(\"clipped\")\n\
             \x20  |     ^^^^^^^^^^^^^^ calls `log`\n\
             \x20  |\n\
             note: `log` calls `list.push`, which can grow the list\n\
             \x20 --> log.pel:8:5\n\
             \x20  |\n\
             \x208 |     lines.push(msg)\n\
             \x20  |     ^^^^^^^^^^^^^^^\n\
             \x20  |\n"
        );
    }

    #[test]
    fn two_places_share_an_excerpt() {
        let src = "let t = s\nf()\nprint(s)\n";
        let mut r = error("`s` was moved", at(src, "s)", ""));
        r.primary.as_mut().unwrap().span.end -= 1;
        r.secondary.push(Label {
            file: 0,
            span: Span::new(8, 9),
            text: "moved here".to_string(),
        });
        assert_eq!(
            show(src, &r),
            "error: `s` was moved\n --> mix.pel:3:7\n  |\n1 | let t = s\n  |         - moved here\n\
             2 | f()\n3 | print(s)\n  |       ^\n  |\n"
        );
    }

    #[test]
    fn tabs_wide_characters_and_crlf() {
        let src = "\tlet 名 = x\r\n";
        let out = show(src, &error("m", at(src, "x", "")));
        assert!(out.contains("1 |     let 名 = x\n"), "{out}");
        assert!(out.contains("  |              ^\n"), "{out}");
        assert!(out.contains("mix.pel:1:10"), "{out}");
    }

    #[test]
    fn end_of_file_and_spans_over_lines() {
        let src = "f(\n  a,\n  b,\n)";
        let mut r = error("m", at(src, src, "here"));
        assert_eq!(
            show(src, &r),
            "error: m\n --> mix.pel:1:1\n  |\n1 | f(\n  | ^^\n...\n4 | )\n  | ^ here\n  |\n"
        );
        r.primary.as_mut().unwrap().span = Span::new(99, 99);
        assert!(show(src, &r).contains("4 | )\n  |  ^ here\n"));
    }

    #[test]
    fn long_lines_are_cut_around_the_mark() {
        let src = format!("{}oops{}", "a".repeat(300), "b".repeat(300));
        let out = show(&src, &error("m", at(&src, "oops", "")));
        let line = out.lines().find(|l| l.starts_with("1 |")).unwrap();
        assert_eq!(line.len(), "1 | ".len() + MAX_WIDTH + 6);
        let under = out.lines().find(|l| l.contains('^')).unwrap();
        assert_eq!(under.find('^'), line.find("oops"));
    }

    #[test]
    fn control_characters_do_not_reach_the_terminal() {
        let src = "x = \"\x1b[2J\"";
        assert!(!show(src, &error("m", at(src, "x", ""))).contains('\x1b'));
    }

    #[test]
    fn short_and_json() {
        let src = "a\nbb\n";
        let mut sources = Sources::new();
        sources.add("dir/a.pel", src);
        let mut r = error("no `b`", at(src, "bb", ""));
        r.code = Some("E0201".to_string());
        assert_eq!(short(&r, &sources), "dir/a.pel:2:1: error[E0201]: no `b`\n");
        let line = json(&r, &sources);
        assert_eq!(line.matches('\n').count(), 1);
        let value = Json::parse(line.trim_end()).unwrap();
        let label = &value.get("labels").and_then(Json::arr).unwrap()[0];
        assert_eq!(label.get("endColumn").and_then(Json::int), Some(3));
        assert_eq!(value.get("code").and_then(Json::str), Some("E0201"));
    }

    #[test]
    fn only_so_many_errors() {
        let mut sources = Sources::new();
        sources.add("a.pel", "x");
        let reports: Vec<_> = (0..25).map(|_| error("m", at("x", "x", ""))).collect();
        let out = render(&reports, &sources, Format::Full, false);
        assert_eq!(out.matches("error: m").count(), MAX_ERRORS);
        assert!(out.ends_with("and 5 more errors\n"));
        let short = render(&reports, &sources, Format::Short, false);
        assert_eq!(short.lines().count(), 25);
    }

    #[test]
    fn built_in_paths() {
        assert_eq!(
            builtin_path("std", "collections.deque"),
            "<std>/collections/deque.pel"
        );
        assert_eq!(builtin_path("core", "core.lists"), "<core>/lists.pel");
    }

    #[test]
    fn any_span_renders() {
        let src = "ab\té名\r\n\n  cd\n";
        let mut sources = Sources::new();
        sources.add("a.pel", src);
        sources.add("empty.pel", "");
        for file in 0..2 {
            for start in 0..20 {
                for end in 0..20 {
                    let label = Label {
                        file,
                        span: Span { start, end },
                        text: "t".to_string(),
                    };
                    let r = error("m", label);
                    full(&r, &sources, true);
                    short(&r, &sources);
                    json(&r, &sources);
                }
            }
        }
    }
}
