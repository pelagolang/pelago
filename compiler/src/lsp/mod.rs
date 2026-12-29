//! `pelago lsp`: a language server speaking the Language Server Protocol on standard input and
//! output. No external crates: [`json`] reads and writes the messages.
//!
//! What it offers: diagnostics from every compiler stage, hover (the type or signature), go to
//! definition, find references, rename, signature help, the document outline, completion (names, and members after a dot;
//! not scope-exact), and semantic tokens (the colours of
//! `highlight.rs`, refined by what the name resolver knows).
//!
//! The server holds the text of the open documents and re-checks the whole package of a document when
//! something changed (the checker has no incremental mode yet). The package is the workspace folder
//! when the document is inside it, otherwise the single file. Under a `deps/map.yaml` it is instead
//! the workspace member (or installed package) that holds the document, checked with what that
//! member imports, just as `pelago check` of the member's folder would.

pub mod analysis;
pub mod docs;
pub mod json;
#[cfg(test)]
mod tests;

use crate::deps::{dependents, members_below, project_of, Tree};
use crate::package::ModuleId;
use crate::span::Span;
use analysis::{
    analyze, path_to_uri, uri_to_path, Analysis, Dependencies, LineMap, SourceFile,
    TOKEN_MODIFIERS, TOKEN_TYPES,
};
use json::{num, obj, text, Json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The files read from disk: module path and text.
type DiskFiles = Rc<Vec<(String, String)>>;

/// One package as it is about to be checked.
struct Package {
    /// The package's folder, or the uri of a lone file.
    key: String,
    name: String,
    files: Vec<SourceFile>,
    deps: Dependencies,
    /// Why the dependencies could not be read (`deps/` out of date, say).
    problem: Option<String>,
}

impl Package {
    /// A hash of everything the check reads.
    fn fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for f in self.files.iter().chain(self.deps.files.iter().flatten()) {
            f.uri.hash(&mut h);
            f.module.hash(&mut h);
            f.text.hash(&mut h);
        }
        self.deps.tree.hash(&mut h);
        self.problem.hash(&mut h);
        h.finish()
    }
}

/// A finished check: the package's key, what was wrong with its dependencies, and the result.
#[derive(Clone)]
struct Checked {
    key: String,
    problem: Option<String>,
    analysis: Rc<Analysis>,
}

pub struct Server {
    root: Option<PathBuf>,
    /// Open documents by normalised uri: the uri the client used and the text.
    docs: HashMap<String, (String, String)>,
    /// The check of each document's package for the documents as they are now (dropped on every
    /// edit).
    cache: HashMap<String, Checked>,
    /// The latest checks, newest last: a check is found again by its package and a fingerprint
    /// of every file's text, so opening, closing and undoing back to a text already checked
    /// costs nothing.
    history: Vec<(u64, Checked)>,
    /// The `.pel` files under each package folder as read from disk (module, text). Read once
    /// per edit, not once per request; dropped whenever the documents change.
    disk: std::cell::RefCell<HashMap<PathBuf, DiskFiles>>,
    /// The uris that currently have diagnostics shown, each with the key of its package.
    /// The broken promises of each package, with the analysis they were judged on.
    promises: HashMap<String, (Rc<Analysis>, Vec<crate::package::Diagnostic>)>,
    published: HashMap<String, String>,
    /// Can the client watch files for us?
    watches_files: bool,
    shutting_down: bool,
    pub exited: bool,
    /// When set, an edit does not re-check the package at once: the document is marked as
    /// waiting and [`Server::flush`] checks later, once the edits stop coming.
    pub debounce: bool,
    /// The uris whose diagnostics wait for the package check.
    pending: Vec<String>,
}

impl Default for Server {
    fn default() -> Self {
        Self::new()
    }
}

/// How many checks the server keeps (the last few states of a package, or of a few packages).
const CACHE_SIZE: usize = 8;

fn norm(uri: &str) -> String {
    uri_to_path(uri).map_or_else(|| uri.to_string(), |p| path_to_uri(&p))
}

fn reply(id: &Json, result: Json) -> Json {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        ("result", result),
    ])
}

fn failure(id: &Json, code: i64, message: &str) -> Json {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", id.clone()),
        (
            "error",
            obj(vec![("code", num(code as f64)), ("message", text(message))]),
        ),
    ])
}

fn call_item_json(map: &LineMap, uri: &str, item: &analysis::CallItem) -> Json {
    obj(vec![
        ("name", text(item.name.clone())),
        ("kind", num(item.kind)),
        ("uri", text_json(uri)),
        (
            "range",
            range_json(map, item.range.start as usize, item.range.end as usize),
        ),
        (
            "selectionRange",
            range_json(
                map,
                item.name_span.start as usize,
                item.name_span.end as usize,
            ),
        ),
    ])
}

/// Where a module's text can be opened, when it is a file of the workspace.
fn location_json(a: &Analysis, module: ModuleId, span: Span) -> Option<Json> {
    let (uri, _) = a
        .modules
        .iter()
        .chain(&a.external)
        .find(|(_, m)| *m == module)?;
    let map = LineMap::new(&a.program.module(module).src);
    Some(obj(vec![
        ("uri", text(uri.clone())),
        (
            "range",
            range_json(&map, span.start as usize, span.end as usize),
        ),
    ]))
}

/// The labels and notes of `d`: places go to `relatedInformation`, the rest to further lines of
/// the message, as do places that are no file (the built-in library).
fn diagnostic_json(a: &Analysis, map: &LineMap, d: &crate::package::Diagnostic) -> Json {
    let mut message = d.message.clone();
    if !d.primary.text.is_empty() {
        message.push('\n');
        message.push_str(&d.primary.text);
    }
    let mut related = Vec::new();
    let labels = d.secondary.iter().map(|l| (l.text.as_str(), Some(l)));
    let notes = d.notes.iter().map(|n| (n.text.as_str(), n.label.as_ref()));
    for (words, label) in labels.chain(notes) {
        match label.and_then(|l| location_json(a, l.module, l.span)) {
            Some(location) => {
                related.push(obj(vec![("location", location), ("message", text(words))]))
            }
            None => {
                message.push('\n');
                message.push_str(words);
            }
        }
    }
    let mut fields = vec![
        (
            "range",
            range_json(map, d.span().start as usize, d.span().end as usize),
        ),
        ("severity", num(if !d.is_error() { 2 } else { 1 })),
        ("source", text("pelago")),
        ("message", text(message)),
    ];
    if !related.is_empty() {
        fields.push(("relatedInformation", Json::Arr(related)));
    }
    if d.code == Some(crate::codes::Code::Deprecated) {
        // `DiagnosticTag.Deprecated`: editors strike the name through.
        fields.push(("tags", Json::Arr(vec![num(2)])));
    }
    if let Some(code) = d.code {
        fields.extend(code_fields(code));
    }
    obj(fields)
}

/// The code of a diagnostic, and the page about it, which editors make a link of.
fn code_fields(code: crate::codes::Code) -> [(&'static str, Json); 2] {
    let href = format!("https://pelagolang.github.io/en-US/docs/reference/errors/{code}");
    [
        ("code", text(code.as_str())),
        ("codeDescription", obj(vec![("href", text(href))])),
    ]
}

fn range_json(map: &LineMap, start: usize, end: usize) -> Json {
    let (l1, c1) = map.position(start);
    let (l2, c2) = map.position(end);
    obj(vec![
        (
            "start",
            obj(vec![("line", num(l1)), ("character", num(c1))]),
        ),
        ("end", obj(vec![("line", num(l2)), ("character", num(c2))])),
    ])
}

impl Server {
    pub fn new() -> Server {
        Server {
            root: None,
            docs: HashMap::new(),
            cache: HashMap::new(),
            history: Vec::new(),
            disk: Default::default(),
            published: HashMap::new(),
            promises: HashMap::new(),
            watches_files: false,
            shutting_down: false,
            exited: false,
            debounce: false,
            pending: Vec::new(),
        }
    }

    /// Handles one incoming message; gives the messages to send back.
    pub fn handle(&mut self, msg: &Json) -> Vec<Json> {
        let method = msg.get("method").and_then(Json::str).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or(Json::Null);
        let id = msg.get("id");
        let mut out = Vec::new();
        match (method, id) {
            ("initialize", Some(id)) => {
                self.root = params
                    .get("rootUri")
                    .and_then(Json::str)
                    .or_else(|| {
                        params
                            .get("workspaceFolders")
                            .and_then(Json::arr)
                            .and_then(|f| f.first())
                            .and_then(|f| f.get("uri"))
                            .and_then(Json::str)
                    })
                    .and_then(uri_to_path);
                self.watches_files = params
                    .get("capabilities")
                    .and_then(|c| c.get("workspace"))
                    .and_then(|c| c.get("didChangeWatchedFiles"))
                    .and_then(|c| c.get("dynamicRegistration"))
                    .is_some_and(|b| *b == Json::Bool(true));
                out.push(reply(id, self.capabilities()));
            }
            // `islet install` rewrites these behind the editor's back.
            ("initialized", _) if self.watches_files => out.push(watch_dependencies()),
            ("workspace/didChangeWatchedFiles", _) => {
                self.invalidate();
                out.extend(self.diagnostics_for_open(None));
            }
            ("shutdown", Some(id)) => {
                self.shutting_down = true;
                out.push(reply(id, Json::Null));
            }
            ("exit", _) => self.exited = true,
            ("textDocument/didOpen", _) => {
                let doc = params.get("textDocument");
                let uri = doc.and_then(|d| d.get("uri")).and_then(Json::str);
                let src = doc.and_then(|d| d.get("text")).and_then(Json::str);
                if let (Some(uri), Some(src)) = (uri, src) {
                    self.docs
                        .insert(norm(uri), (uri.to_string(), src.to_string()));
                    self.invalidate();
                    self.judge_promises(uri);
                    out.extend(self.diagnostics_for_open(Some(uri)));
                }
            }
            ("textDocument/didSave", _) => {
                if let Some(uri) = params
                    .get("textDocument")
                    .and_then(|d| d.get("uri"))
                    .and_then(Json::str)
                {
                    self.judge_promises(uri);
                    out.extend(self.diagnostics_for_open(Some(uri)));
                }
            }
            ("textDocument/didChange", _) => {
                let uri = params
                    .get("textDocument")
                    .and_then(|d| d.get("uri"))
                    .and_then(Json::str);
                // Full-text sync: the last change holds the whole text.
                let src = params
                    .get("contentChanges")
                    .and_then(Json::arr)
                    .and_then(|c| c.last())
                    .and_then(|c| c.get("text"))
                    .and_then(Json::str);
                if let (Some(uri), Some(src)) = (uri, src) {
                    self.docs
                        .insert(norm(uri), (uri.to_string(), src.to_string()));
                    self.invalidate();
                    if self.debounce {
                        // Syntax errors of this file are cheap: show them now. The whole
                        // package is checked in `flush`, when the edits stop.
                        out.extend(self.syntax_diagnostics(uri));
                        if !self.pending.contains(&norm(uri)) {
                            self.pending.push(norm(uri));
                        }
                    } else {
                        out.extend(self.diagnostics_for_open(Some(uri)));
                    }
                }
            }
            ("textDocument/didClose", _) => {
                if let Some(uri) = params
                    .get("textDocument")
                    .and_then(|d| d.get("uri"))
                    .and_then(Json::str)
                {
                    self.docs.remove(&norm(uri));
                    self.invalidate();
                    out.extend(self.diagnostics_for_open(Some(uri)));
                }
            }
            ("workspace/symbol", Some(id)) => {
                let query = params.get("query").and_then(Json::str).unwrap_or("");
                out.push(reply(id, self.workspace_symbols(query)));
            }
            (m, Some(id)) if m.starts_with("textDocument/") || m.starts_with("callHierarchy/") => {
                let started = std::time::Instant::now();
                // A bug in one query must not end the server: the editor would show its
                // "loading" tooltip until it restarted us. The request fails, the server lives.
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    self.request(m, &params)
                }));
                let took = started.elapsed();
                if took > std::time::Duration::from_secs(1) {
                    eprintln!("pelago lsp: {m} took {:.1} s", took.as_secs_f64());
                }
                let Ok(r) = r else {
                    self.invalidate();
                    out.push(failure(
                        id,
                        -32603,
                        "the language server failed on this request",
                    ));
                    return out;
                };
                out.push(match r {
                    // The client shows the message of the error to the user.
                    Some(v) if v.get("renameRefused").is_some() => failure(
                        id,
                        -32803,
                        v.get("renameRefused").and_then(Json::str).unwrap_or(""),
                    ),
                    Some(v) => reply(id, v),
                    None => reply(id, Json::Null),
                });
            }
            (_, Some(id)) if !method.is_empty() => {
                out.push(failure(id, -32601, "method not found"));
            }
            _ => {}
        }
        out
    }

    /// The answer to `workspace/symbol`: the package of any open document is searched.
    fn workspace_symbols(&mut self, query: &str) -> Json {
        let mut uris: Vec<String> = self.docs.values().map(|(u, _)| u.clone()).collect();
        uris.sort();
        let Some(a) = uris.iter().find_map(|u| self.analysis_for(u)) else {
            return Json::Arr(Vec::new());
        };
        let mut out = Vec::new();
        for f in a.workspace_symbols(query, 200) {
            let Some((u, _)) = a.modules.iter().find(|(_, x)| *x == f.module) else {
                continue;
            };
            let shown = self.docs.get(u).map_or(u.clone(), |(orig, _)| orig.clone());
            let map = LineMap::new(&a.program.module(f.module).src);
            let mut fields = vec![
                ("name", text(f.name)),
                ("kind", num(f.kind)),
                (
                    "location",
                    obj(vec![
                        ("uri", text_json(&shown)),
                        (
                            "range",
                            range_json(&map, f.span.start as usize, f.span.end as usize),
                        ),
                    ]),
                ),
            ];
            if let Some(c) = f.container {
                fields.push(("containerName", text(c)));
            }
            out.push(obj(fields));
        }
        Json::Arr(out)
    }

    /// Drops the checked packages and the files read from disk: the documents changed.
    fn invalidate(&mut self) {
        self.cache.clear();
        self.disk.borrow_mut().clear();
    }

    /// Is a package check waiting for the edits to stop?
    pub fn has_pending(&self) -> bool {
        !self.pending.is_empty()
    }

    /// Checks the packages of the edited documents and gives their diagnostics.
    pub fn flush(&mut self) -> Vec<Json> {
        let mut out = Vec::new();
        let pending = std::mem::take(&mut self.pending);
        if pending.is_empty() {
            return out;
        }
        // Another open package may import the edited one, so every open one is looked at again.
        // Documents of one package share one check (the cache holds it).
        out.extend(self.diagnostics_for_open(pending.first().map(String::as_str)));
        out
    }

    /// The lexer and parser errors of one open document, without checking the package. Empty when
    /// the file has none (the diagnostics already shown stay until the package check).
    fn syntax_diagnostics(&mut self, uri: &str) -> Vec<Json> {
        let Some(src) = self.text_of(uri) else {
            return Vec::new();
        };
        let (out, lex) =
            crate::parser::parse_and_check_with(&src, crate::parser::ParseOptions::compile());
        let map = LineMap::new(&src);
        let spans = lex
            .iter()
            .map(|e| (e.kind.code(), e.span, e.kind.message().to_string()))
            .chain(
                out.errors
                    .iter()
                    .map(|e| (e.code, e.span, e.message.clone())),
            );
        let list: Vec<Json> = spans
            .map(|(code, span, message)| {
                let mut fields = vec![
                    (
                        "range",
                        range_json(&map, span.start as usize, span.end as usize),
                    ),
                    ("severity", num(1)),
                    ("source", text("pelago")),
                    ("message", text(message)),
                ];
                fields.extend(code_fields(code));
                obj(fields)
            })
            .collect();
        if list.is_empty() {
            return Vec::new();
        }
        let shown = self
            .docs
            .get(&norm(uri))
            .map_or(uri.to_string(), |(orig, _)| orig.clone());
        let key = self.published.get(&norm(uri)).cloned().unwrap_or_default();
        self.published.insert(norm(uri), key);
        vec![publish(&shown, list)]
    }

    fn capabilities(&self) -> Json {
        let strs = |xs: &[&str]| Json::Arr(xs.iter().map(|x| text(*x)).collect());
        obj(vec![
            (
                "capabilities",
                obj(vec![
                    (
                        "textDocumentSync",
                        obj(vec![
                            ("openClose", Json::Bool(true)),
                            ("change", num(1)),
                            ("save", Json::Bool(true)),
                        ]),
                    ),
                    ("hoverProvider", Json::Bool(true)),
                    ("definitionProvider", Json::Bool(true)),
                    ("referencesProvider", Json::Bool(true)),
                    ("documentFormattingProvider", Json::Bool(true)),
                    (
                        "codeActionProvider",
                        obj(vec![(
                            "codeActionKinds",
                            strs(&[
                                "quickfix",
                                "refactor.extract",
                                "refactor.inline",
                                "source.organizeImports",
                                "source.fixAll",
                            ]),
                        )]),
                    ),
                    (
                        "renameProvider",
                        obj(vec![("prepareProvider", Json::Bool(true))]),
                    ),
                    (
                        "signatureHelpProvider",
                        obj(vec![("triggerCharacters", strs(&["(", ","]))]),
                    ),
                    ("documentSymbolProvider", Json::Bool(true)),
                    ("documentHighlightProvider", Json::Bool(true)),
                    ("workspaceSymbolProvider", Json::Bool(true)),
                    ("foldingRangeProvider", Json::Bool(true)),
                    ("selectionRangeProvider", Json::Bool(true)),
                    ("callHierarchyProvider", Json::Bool(true)),
                    (
                        "codeLensProvider",
                        obj(vec![("resolveProvider", Json::Bool(false))]),
                    ),
                    ("typeDefinitionProvider", Json::Bool(true)),
                    ("implementationProvider", Json::Bool(true)),
                    ("inlayHintProvider", Json::Bool(true)),
                    ("documentRangeFormattingProvider", Json::Bool(true)),
                    (
                        "completionProvider",
                        obj(vec![("triggerCharacters", strs(&["."]))]),
                    ),
                    (
                        "semanticTokensProvider",
                        obj(vec![
                            (
                                "legend",
                                obj(vec![
                                    ("tokenTypes", strs(TOKEN_TYPES)),
                                    ("tokenModifiers", strs(TOKEN_MODIFIERS)),
                                ]),
                            ),
                            ("full", Json::Bool(true)),
                        ]),
                    ),
                ]),
            ),
            (
                "serverInfo",
                obj(vec![
                    ("name", text("pelago")),
                    ("version", text(env!("CARGO_PKG_VERSION"))),
                ]),
            ),
        ])
    }

    // ---- Building the analysis ---------------------------------------------------------------

    /// The text of a file: the open document, or the file on disk.
    fn text_of(&self, uri: &str) -> Option<String> {
        if let Some((_, t)) = self.docs.get(&norm(uri)) {
            return Some(t.clone());
        }
        std::fs::read_to_string(uri_to_path(uri)?).ok()
    }

    /// The checked package that holds `uri`.
    fn analysis_for(&mut self, uri: &str) -> Option<Rc<Analysis>> {
        Some(self.checked(uri)?.analysis)
    }

    fn checked(&mut self, uri: &str) -> Option<Checked> {
        // The cache is asked before the files are gathered: a request that follows an earlier one
        // (hover after semantic colours, say) must not read the whole workspace again.
        let n = norm(uri);
        if let Some(c) = self.cache.get(&n) {
            return Some(c.clone());
        }
        let package = self.package_of(uri)?;
        let fp = package.fingerprint();
        let found = self
            .history
            .iter()
            .position(|(f, c)| c.key == package.key && *f == fp);
        let checked = match found {
            // Most recently used last.
            Some(i) => self.history.remove(i).1,
            None => Checked {
                analysis: Rc::new(analyze(&package.name, &package.files, &package.deps)),
                key: package.key,
                problem: package.problem,
            },
        };
        self.history.push((fp, checked.clone()));
        if self.history.len() > CACHE_SIZE {
            self.history.remove(0);
        }
        self.cache.insert(n, checked.clone());
        Some(checked)
    }

    /// Lowers and optimises the package of `uri` to judge its `@leaf`, `@checkfree` and `@inline_always`
    /// promises. That costs more than a check, so it happens when a file is opened or saved, not while typing;
    /// the answer holds for as long as the analysis it was made from.
    fn judge_promises(&mut self, uri: &str) {
        let Some(c) = self.checked(uri) else { return };
        let a = c.analysis;
        if a.diags.iter().any(|d| d.is_error()) {
            return;
        }
        let found = crate::promises::check(&a.program, &a.resolved, &a.typed);
        self.promises.insert(c.key, (a, found));
    }

    /// The `.pel` files of the package in `dir`, without those below `skip`: the open documents
    /// over what is on disk.
    fn sources(&self, dir: &Path, skip: &[PathBuf]) -> Vec<SourceFile> {
        let found = self
            .disk
            .borrow_mut()
            .entry(dir.to_path_buf())
            .or_insert_with(|| {
                let mut found: Vec<(String, String)> = Vec::new();
                let _ = crate::package::collect_files(dir, dir, &mut found);
                Rc::new(found)
            })
            .clone();
        let skipped = |p: &Path| skip.iter().any(|s| p.starts_with(s));
        let mut files: Vec<SourceFile> = found
            .iter()
            .filter_map(|(module, text)| {
                let path = dir.join(format!("{}.pel", module.replace('.', "/")));
                (!skipped(&path)).then(|| SourceFile {
                    uri: path_to_uri(&path),
                    module: module.clone(),
                    text: text.clone(),
                })
            })
            .collect();
        // Open documents replace what is on disk (and may be new files).
        for (u, (_, t)) in &self.docs {
            let Some(p) = uri_to_path(u) else { continue };
            let Ok(rel) = p.strip_prefix(dir) else {
                continue;
            };
            if p.extension().and_then(|e| e.to_str()) != Some("pel") || skipped(&p) {
                continue;
            }
            // An installed package is not part of the project around it.
            let installed = p.ancestors().take_while(|a| *a != dir).any(|a| {
                a.file_name().is_some_and(|n| n == "deps") && a.join("map.yaml").is_file()
            });
            if installed {
                continue;
            }
            let module = rel
                .with_extension("")
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join(".");
            match files.iter_mut().find(|f| f.module == module) {
                Some(f) => f.text = t.clone(),
                None => files.push(SourceFile {
                    uri: u.clone(),
                    module,
                    text: t.clone(),
                }),
            }
        }
        files.sort_by(|a, b| a.module.cmp(&b.module));
        files
    }

    /// The package in the folder `dir`, with what it imports.
    fn folder_package(&self, dir: &Path, skip: &[PathBuf]) -> Package {
        let mut deps = Dependencies::default();
        let mut problem = None;
        match Tree::read(dir) {
            Ok(tree) => deps.tree = tree,
            Err(e) => problem = Some(e),
        }
        if let Some(tree) = &deps.tree {
            for p in &tree.packages {
                if !p.dir.is_dir() {
                    problem = Some(format!(
                        "{} is missing ({}); run `islet install`",
                        p.target,
                        p.dir.display()
                    ));
                }
                deps.files.push(self.sources(&p.dir, &[]));
            }
        }
        Package {
            key: dir.to_string_lossy().into_owned(),
            name: dir
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("main")
                .to_string(),
            files: self.sources(dir, skip),
            deps,
            problem,
        }
    }

    /// The package that holds `uri`: the member of a `deps/map.yaml`, else the workspace folder,
    /// else the file alone.
    fn package_of(&self, uri: &str) -> Option<Package> {
        let path = uri_to_path(uri)?;
        let mut problem = None;
        match path.parent().map(project_of) {
            Some(Ok(Some(project))) => {
                return Some(self.folder_package(&project.dir, &project.nested));
            }
            Some(Err(e)) => problem = Some(e),
            _ => {}
        }
        let mut package = match &self.root {
            Some(root) if path.starts_with(root) => self.folder_package(root, &members_below(root)),
            _ => {
                let stem = path.file_stem()?.to_str()?.to_string();
                let src = self.text_of(uri)?;
                Package {
                    key: norm(uri),
                    name: stem.clone(),
                    files: vec![SourceFile {
                        uri: norm(uri),
                        module: stem,
                        text: src,
                    }],
                    deps: Dependencies::default(),
                    problem: None,
                }
            }
        };
        package.problem = problem.or(package.problem);
        Some(package)
    }

    /// The edits of each file that rename the name at `off` to `new`: in the package that declares
    /// it and in every workspace member that imports that package.
    fn rename(
        &mut self,
        a: &Analysis,
        m: ModuleId,
        off: usize,
        new: &str,
    ) -> Result<Vec<(String, Vec<Json>)>, String> {
        // Refuses a bad name, or one that is not ours to change.
        a.rename(m, off, new)?;
        let refused = || "this name cannot be renamed".to_string();
        let (file, span) = a.definition(m, off).ok_or_else(refused)?;
        let declared = a
            .modules
            .iter()
            .chain(&a.external)
            .find(|(_, x)| *x == file)
            .map(|(u, _)| u.clone())
            .ok_or_else(refused)?;
        let local = a.is_local(m, off);
        let path = uri_to_path(&declared).ok_or_else(refused)?;
        let project = match path.parent().map(project_of) {
            Some(found) => found?,
            None => None,
        };
        let mut packages = vec![self.package_of(&declared).ok_or_else(refused)?];
        if let Some(project) = project.filter(|_| !local) {
            for user in dependents(&project.dir)? {
                packages.push(self.folder_package(&user.dir, &user.nested));
            }
        }
        let mut edits: BTreeMap<String, BTreeSet<(usize, usize)>> = BTreeMap::new();
        let mut sources: HashMap<String, String> = HashMap::new();
        let mut checks = Vec::new();
        for package in packages {
            if let Some(why) = &package.problem {
                return Err(why.clone());
            }
            let checked = analyze(&package.name, &package.files, &package.deps);
            let find = |list: &[(String, ModuleId)]| {
                list.iter().find(|(u, _)| *u == declared).map(|(_, x)| *x)
            };
            let Some(at) = find(&checked.modules).or_else(|| find(&checked.external)) else {
                continue;
            };
            // Each package changes its own files; the one that declares the name, its
            // declaration too.
            let own = find(&checked.modules).is_some();
            for (f, s) in checked.references(at, span.start as usize, own) {
                let Some((u, _)) = checked.modules.iter().find(|(_, x)| *x == f) else {
                    continue;
                };
                sources
                    .entry(u.clone())
                    .or_insert_with(|| checked.program.module(f).src.clone());
                edits
                    .entry(u.clone())
                    .or_default()
                    .insert((s.start as usize, s.end as usize));
            }
            checks.push((package, checked));
        }
        for (package, before) in checks {
            rename_breaks(package, &before, &edits, new)?;
        }
        Ok(edits
            .into_iter()
            .map(|(u, spans)| {
                let lm = LineMap::new(&sources[&u]);
                let list = spans
                    .into_iter()
                    .map(|(s, e)| {
                        obj(vec![
                            ("range", range_json(&lm, s, e)),
                            ("newText", text(new)),
                        ])
                    })
                    .collect();
                let shown = self
                    .docs
                    .get(&u)
                    .map_or(u.clone(), |(orig, _)| orig.clone());
                (shown, list)
            })
            .collect())
    }

    // ---- Diagnostics -------------------------------------------------------------------------------

    /// The diagnostics of the package of `first`, then of every other package with an open
    /// document.
    fn diagnostics_for_open(&mut self, first: Option<&str>) -> Vec<Json> {
        let mut uris: Vec<String> = self.docs.keys().cloned().collect();
        uris.sort();
        let mut done: HashSet<String> = HashSet::new();
        let mut out = Vec::new();
        for uri in first.map(str::to_string).into_iter().chain(uris) {
            let Some(c) = self.checked(&uri) else {
                continue;
            };
            if done.insert(c.key) {
                out.extend(self.diagnostics_for(&uri));
            }
        }
        out
    }

    /// Sends the diagnostics of the package that holds `uri`, and clears those of it that went
    /// away.
    fn diagnostics_for(&mut self, uri: &str) -> Vec<Json> {
        let mut out = Vec::new();
        let mut now: HashSet<String> = HashSet::new();
        let mut key = None;
        let mut shown_analysis = None;
        if let Some(Checked {
            key: k,
            problem,
            analysis: a,
        }) = self.checked(uri)
        {
            let broken: &[_] = match self.promises.get(&k) {
                Some((from, found)) if Rc::ptr_eq(from, &a) => found,
                _ => &[],
            };
            key = Some(k);
            shown_analysis = Some(a.clone());
            for (u, m) in &a.modules {
                let src = &a.program.module(*m).src;
                let map = LineMap::new(src);
                let list: Vec<Json> = a
                    .diags
                    .iter()
                    .chain(broken)
                    .filter(|d| d.module() == *m)
                    .map(|d| diagnostic_json(&a, &map, d))
                    .collect();
                // Unused imports are not compile errors, so they only show in the editor.
                let mut list = list;
                if let Some(why) = problem.as_ref().filter(|_| self.docs.contains_key(u)) {
                    list.insert(
                        0,
                        obj(vec![
                            ("range", range_json(&map, 0, 0)),
                            ("severity", num(1)),
                            ("source", text("pelago")),
                            ("message", text(why.clone())),
                        ]),
                    );
                }
                list.extend(a.unused_imports(*m).iter().map(|f| {
                    obj(vec![
                        (
                            "range",
                            range_json(&map, f.trigger.start as usize, f.trigger.end as usize),
                        ),
                        ("severity", num(4)),
                        ("tags", Json::Arr(vec![num(1)])),
                        ("source", text("pelago")),
                        ("code", text("unused-import")),
                        ("message", text("unused import")),
                    ])
                }));
                if !list.is_empty() {
                    now.insert(u.clone());
                }
                if !list.is_empty() || self.published.contains_key(u) {
                    let shown = self.docs.get(u).map_or(u.clone(), |(orig, _)| orig.clone());
                    out.push(publish(&shown, list));
                }
            }
        }
        // Errors in what the package imports show too, without those files being open.
        if let Some(a) = &shown_analysis {
            for (u, m) in &a.external {
                let src = &a.program.module(*m).src;
                let map = LineMap::new(src);
                let list: Vec<Json> = a
                    .diags
                    .iter()
                    .filter(|d| d.module() == *m && d.is_error())
                    .map(|d| diagnostic_json(a, &map, d))
                    .collect();
                if !list.is_empty() {
                    now.insert(u.clone());
                    let shown = self.docs.get(u).map_or(u.clone(), |(orig, _)| orig.clone());
                    out.push(publish(&shown, list));
                }
            }
        }
        // The document itself was closed or its package is gone: clear what is left. What other
        // packages show stays.
        let stale: Vec<String> = self
            .published
            .iter()
            .filter(|(u, k)| {
                !now.contains(*u) && (Some(*k) == key.as_ref() || k.is_empty() || *u == &norm(uri))
            })
            .map(|(u, _)| u.clone())
            .collect();
        for u in stale {
            self.published.remove(&u);
            if !out.iter().any(|m| {
                m.get("params")
                    .and_then(|p| p.get("uri"))
                    .and_then(Json::str)
                    == Some(&u)
            }) {
                out.push(publish(&u, Vec::new()));
            }
        }
        for u in now {
            self.published.insert(u, key.clone().unwrap_or_default());
        }
        out
    }

    // ---- Requests --------------------------------------------------------------------------------

    fn request(&mut self, method: &str, params: &Json) -> Option<Json> {
        // The call hierarchy hands back the item it gave out instead of a document.
        let uri = params
            .get("textDocument")
            .or_else(|| params.get("item"))
            .and_then(|d| d.get("uri"))
            .and_then(Json::str)?
            .to_string();
        let a = self.analysis_for(&uri)?;
        let n = norm(&uri);
        let m = a.modules.iter().find(|(u, _)| *u == n)?.1;
        let src = a.program.module(m).src.clone();
        let map = LineMap::new(&src);
        let off = || {
            let pos = params
                .get("position")
                .or_else(|| params.get("item")?.get("selectionRange")?.get("start"))?;
            Some(map.offset(
                pos.get("line")?.int()? as u32,
                pos.get("character")?.int()? as u32,
            ))
        };
        let location = |fm: crate::package::ModuleId, s: crate::span::Span| -> Option<Json> {
            let shown = match a.modules.iter().find(|(_, x)| *x == fm) {
                Some((u, _)) => self.docs.get(u).map_or(u.clone(), |(orig, _)| orig.clone()),
                // An imported package's file, or a library module, whose source is written to a
                // cache folder so the editor can open it.
                None => match a.external.iter().find(|(_, x)| *x == fm) {
                    Some((u, _)) => u.clone(),
                    None => library_uri(&a.program, fm)?,
                },
            };
            let text = &a.program.module(fm).src;
            let lm = LineMap::new(text);
            Some(obj(vec![
                ("uri", text_json(&shown)),
                ("range", range_json(&lm, s.start as usize, s.end as usize)),
            ]))
        };
        match method {
            "textDocument/hover" => {
                let (info, span) = a.hover(m, off()?)?;
                Some(obj(vec![
                    (
                        "contents",
                        obj(vec![("kind", text("markdown")), ("value", text(info))]),
                    ),
                    (
                        "range",
                        range_json(&map, span.start as usize, span.end as usize),
                    ),
                ]))
            }
            "textDocument/definition" => {
                let (fm, s) = a.definition(m, off()?)?;
                location(fm, s)
            }
            "textDocument/references" => {
                let with_decl = params
                    .get("context")
                    .and_then(|c| c.get("includeDeclaration"))
                    .is_some_and(|b| *b == Json::Bool(true));
                let refs = a.references(m, off()?, with_decl);
                Some(Json::Arr(
                    refs.into_iter()
                        .filter_map(|(f, s)| location(f, s))
                        .collect(),
                ))
            }
            "textDocument/prepareRename" => {
                let (name, span) = a.prepare_rename(m, off()?)?;
                Some(obj(vec![
                    (
                        "range",
                        range_json(&map, span.start as usize, span.end as usize),
                    ),
                    ("placeholder", text(name)),
                ]))
            }
            "textDocument/rename" => {
                let new = params.get("newName").and_then(Json::str)?;
                let by_file = match self.rename(&a, m, off()?, new) {
                    Ok(f) => f,
                    Err(msg) => return Some(rename_refused(&msg)),
                };
                Some(obj(vec![(
                    "changes",
                    Json::Obj(
                        by_file
                            .into_iter()
                            .map(|(u, l)| (u, Json::Arr(l)))
                            .collect(),
                    ),
                )]))
            }

            "textDocument/signatureHelp" => {
                let (label, params_at, active) = a.signature_help(m, off()?)?;
                // Label offsets are in UTF-16 units; labels here are ASCII except for type names.
                let units = |b: usize| label[..b].encode_utf16().count() as f64;
                let plist: Vec<Json> = params_at
                    .iter()
                    .map(|(s, e)| {
                        obj(vec![(
                            "label",
                            Json::Arr(vec![Json::Num(units(*s)), Json::Num(units(*e))]),
                        )])
                    })
                    .collect();
                Some(obj(vec![
                    (
                        "signatures",
                        Json::Arr(vec![obj(vec![
                            ("label", text(label)),
                            ("parameters", Json::Arr(plist)),
                            ("activeParameter", num(active as f64)),
                        ])]),
                    ),
                    ("activeSignature", num(0.0)),
                    ("activeParameter", num(active as f64)),
                ]))
            }
            "textDocument/documentHighlight" => {
                let hs = a.highlights(m, off()?);
                Some(Json::Arr(
                    hs.into_iter()
                        .map(|(s, decl)| {
                            obj(vec![
                                ("range", range_json(&map, s.start as usize, s.end as usize)),
                                // 2 is a read, 3 a write: the declaration is where it is set.
                                ("kind", num(if decl { 3.0 } else { 2.0 })),
                            ])
                        })
                        .collect(),
                ))
            }
            "textDocument/foldingRange" => Some(Json::Arr(
                a.folding_ranges(m)
                    .into_iter()
                    .map(|(a, b, comment)| {
                        let mut f = vec![("startLine", num(a)), ("endLine", num(b))];
                        if comment {
                            f.push(("kind", text("comment")));
                        }
                        obj(f)
                    })
                    .collect(),
            )),
            "textDocument/selectionRange" => {
                let positions = params.get("positions").and_then(Json::arr)?;
                let mut out = Vec::new();
                for p in positions {
                    let line = p.get("line").and_then(Json::int)? as u32;
                    let ch = p.get("character").and_then(Json::int)? as u32;
                    let chain = a.selection_chain(m, map.offset(line, ch));
                    // A linked list: each range names its parent, outermost last.
                    let mut node = Json::Null;
                    for s in chain.iter().rev() {
                        let mut f =
                            vec![("range", range_json(&map, s.start as usize, s.end as usize))];
                        if node != Json::Null {
                            f.push(("parent", node));
                        }
                        node = obj(f);
                    }
                    out.push(node);
                }
                Some(Json::Arr(out))
            }
            "textDocument/documentSymbol" => {
                fn conv(map: &LineMap, s: &analysis::Symbol) -> Json {
                    let r = range_json(map, s.span.start as usize, s.span.end as usize);
                    obj(vec![
                        ("name", text(s.name.clone())),
                        ("kind", num(s.kind)),
                        ("range", r.clone()),
                        ("selectionRange", r),
                        (
                            "children",
                            Json::Arr(s.children.iter().map(|c| conv(map, c)).collect()),
                        ),
                    ])
                }
                Some(Json::Arr(
                    a.symbols(m).iter().map(|s| conv(&map, s)).collect(),
                ))
            }
            "textDocument/prepareCallHierarchy" => {
                let item = a.call_hierarchy_item(m, off()?)?;
                Some(Json::Arr(vec![call_item_json(&map, &uri, &item)]))
            }
            "callHierarchy/incomingCalls" | "callHierarchy/outgoingCalls" => {
                let incoming = method == "callHierarchy/incomingCalls";
                let calls = if incoming {
                    a.incoming_calls(m, off()?)
                } else {
                    a.outgoing_calls(m, off()?)
                };
                let mut out = Vec::new();
                for (item, spans) in calls {
                    // The item of another file needs that file's uri and text.
                    let (iuri, imap) = match a.modules.iter().find(|(_, x)| *x == item.module) {
                        Some((u, _)) => (
                            self.docs.get(u).map_or(u.clone(), |(orig, _)| orig.clone()),
                            LineMap::new(&a.program.module(item.module).src),
                        ),
                        None => (
                            match a.external.iter().find(|(_, x)| *x == item.module) {
                                Some((u, _)) => u.clone(),
                                None => library_uri(&a.program, item.module)?,
                            },
                            LineMap::new(&a.program.module(item.module).src),
                        ),
                    };
                    // The call sites are in this function when the calls go out, and in the
                    // caller when they come in.
                    let site_map = if incoming { &imap } else { &map };
                    let ranges = Json::Arr(
                        spans
                            .iter()
                            .map(|s| range_json(site_map, s.start as usize, s.end as usize))
                            .collect(),
                    );
                    out.push(obj(vec![
                        (
                            if incoming { "from" } else { "to" },
                            call_item_json(&imap, &iuri, &item),
                        ),
                        ("fromRanges", ranges),
                    ]));
                }
                Some(Json::Arr(out))
            }
            "textDocument/codeLens" => {
                let mut out = Vec::new();
                for t in a.test_blocks(m) {
                    out.push(obj(vec![
                        (
                            "range",
                            range_json(&map, t.span.start as usize, t.span.end as usize),
                        ),
                        (
                            "command",
                            obj(vec![
                                ("title", text("\u{25B6} Run test")),
                                ("command", text("pelago.runTest")),
                                ("arguments", Json::Arr(vec![text_json(&uri), text(t.label)])),
                            ]),
                        ),
                    ]));
                }
                for l in a.lenses(m) {
                    let range = range_json(&map, l.span.start as usize, l.span.end as usize);
                    let (line, ch) = map.position(l.span.start as usize);
                    if l.is_main {
                        out.push(obj(vec![
                            ("range", range.clone()),
                            (
                                "command",
                                obj(vec![
                                    ("title", text("\u{25B6} Run")),
                                    ("command", text("pelago.run")),
                                    ("arguments", Json::Arr(vec![text_json(&uri)])),
                                ]),
                            ),
                        ]));
                    }
                    let title = match l.uses.len() {
                        1 => "1 reference".to_string(),
                        n => format!("{n} references"),
                    };
                    // Clicking opens the editor's references view (the extension converts the
                    // arguments); clients that do not know the command show the text only.
                    let places: Vec<Json> = l
                        .uses
                        .iter()
                        .filter_map(|(f, s)| location(*f, *s))
                        .collect();
                    out.push(obj(vec![
                        ("range", range),
                        (
                            "command",
                            obj(vec![
                                ("title", text(title)),
                                ("command", text("pelago.showReferences")),
                                (
                                    "arguments",
                                    Json::Arr(vec![
                                        text_json(&uri),
                                        obj(vec![("line", num(line)), ("character", num(ch))]),
                                        Json::Arr(places),
                                    ]),
                                ),
                            ]),
                        ),
                    ]));
                }
                Some(Json::Arr(out))
            }
            "textDocument/typeDefinition" => {
                let (fm, s) = a.type_definition(m, off()?)?;
                location(fm, s)
            }
            "textDocument/implementation" => {
                let found = a.implementations(m, off()?);
                Some(Json::Arr(
                    found
                        .into_iter()
                        .filter_map(|(f, s)| location(f, s))
                        .collect(),
                ))
            }
            "textDocument/inlayHint" => {
                let r = params.get("range")?;
                let corner = |k: &str| -> Option<usize> {
                    let p = r.get(k)?;
                    Some(map.offset(
                        p.get("line")?.int()? as u32,
                        p.get("character")?.int()? as u32,
                    ))
                };
                let hints = a.inlay_hints(m, corner("start")?, corner("end")?);
                Some(Json::Arr(
                    hints
                        .into_iter()
                        .map(|h| {
                            let (l, c) = map.position(h.at as usize);
                            let mut f = vec![
                                (
                                    "position",
                                    obj(vec![("line", num(l)), ("character", num(c))]),
                                ),
                                ("label", text(h.label)),
                                ("kind", num(if h.is_type { 1.0 } else { 2.0 })),
                            ];
                            if h.is_type {
                                f.push(("paddingLeft", Json::Bool(false)));
                            } else {
                                f.push(("paddingRight", Json::Bool(true)));
                            }
                            obj(f)
                        })
                        .collect(),
                ))
            }
            "textDocument/rangeFormatting" => {
                // The formatter works on whole files. It runs on the document and the part that
                // changes is offered when it touches the range; a file with errors is left alone.
                let config = uri_to_path(&uri)
                    .and_then(|p| crate::config::Config::find(&p).ok())
                    .map(|c| c.fmt)
                    .unwrap_or_default();
                let formatted = match crate::fmt::format_with(&src, &config) {
                    Ok(f) if f != src => f,
                    _ => return Some(Json::Arr(Vec::new())),
                };
                let r = params.get("range")?;
                let line_of = |k: &str| r.get(k)?.get("line")?.int();
                let (first, last) = (line_of("start")? as usize, line_of("end")? as usize);
                let old: Vec<&str> = src.split_inclusive('\n').collect();
                let new: Vec<&str> = formatted.split_inclusive('\n').collect();
                let mut p = 0;
                while p < old.len() && p < new.len() && old[p] == new[p] {
                    p += 1;
                }
                let mut sfx = 0;
                while sfx < old.len() - p
                    && sfx < new.len() - p
                    && old[old.len() - 1 - sfx] == new[new.len() - 1 - sfx]
                {
                    sfx += 1;
                }
                // The changed lines are old[p..old.len() - sfx]; they must meet the range.
                let end = (old.len() - sfx).max(p + 1);
                if end <= first || p > last {
                    return Some(Json::Arr(Vec::new()));
                }
                let start_off: usize = old[..p].iter().map(|l| l.len()).sum();
                let end_off: usize = old[..old.len() - sfx].iter().map(|l| l.len()).sum();
                let replacement: String = new[p..new.len() - sfx].concat();
                Some(Json::Arr(vec![obj(vec![
                    ("range", range_json(&map, start_off, end_off)),
                    ("newText", text(replacement)),
                ])]))
            }
            "textDocument/formatting" => {
                // One edit that replaces the whole document; none when it is already formatted
                // or has errors (the diagnostics say what is wrong).
                let config = uri_to_path(&uri)
                    .and_then(|p| crate::config::Config::find(&p).ok())
                    .map(|c| c.fmt)
                    .unwrap_or_default();
                let formatted = match crate::fmt::format_with(&src, &config) {
                    Ok(f) if f != src => f,
                    _ => return Some(Json::Arr(Vec::new())),
                };
                Some(Json::Arr(vec![obj(vec![
                    ("range", range_json(&map, 0, src.len())),
                    ("newText", text(formatted)),
                ])]))
            }
            "textDocument/codeAction" => {
                let r = params.get("range")?;
                let at = |k: &str| {
                    let p = r.get(k)?;
                    Some(map.offset(
                        p.get("line")?.int()? as u32,
                        p.get("character")?.int()? as u32,
                    ) as u32)
                };
                let (from, to) = (at("start")?, at("end")?);
                let mut fixes = a.suggestion_fixes(m);
                fixes.extend(a.unused_imports(m));
                let wanted = |kind: &str| {
                    // `only` lists the kinds the client asks for; a kind matches by prefix.
                    params
                        .get("context")
                        .and_then(|c| c.get("only"))
                        .and_then(Json::arr)
                        .is_none_or(|o| {
                            o.iter()
                                .filter_map(Json::str)
                                .any(|k| kind == k || kind.starts_with(&format!("{k}.")))
                        })
                };
                // Whole-file actions: they ignore the range, and never offer overlapping edits.
                let whole = |title: &str, kind: &str, set: &[&analysis::Fix]| -> Option<Json> {
                    let mut set: Vec<&&analysis::Fix> = set.iter().collect();
                    set.sort_by_key(|f| f.edit.start);
                    let mut edits = Vec::new();
                    let mut end = 0u32;
                    for f in set {
                        if f.edit.start < end {
                            continue;
                        }
                        end = f.edit.end;
                        for (sp, t) in &f.also {
                            let add = obj(vec![
                                (
                                    "range",
                                    range_json(&map, sp.start as usize, sp.end as usize),
                                ),
                                ("newText", text(t.clone())),
                            ]);
                            if !edits.contains(&add) {
                                edits.push(add);
                            }
                        }
                        edits.push(obj(vec![
                            (
                                "range",
                                range_json(&map, f.edit.start as usize, f.edit.end as usize),
                            ),
                            ("newText", text(f.new_text.clone())),
                        ]));
                    }
                    // Offered only when asked for (a lightbulb at every cursor would be noise).
                    let asked = params.get("context").and_then(|c| c.get("only")).is_some();
                    if edits.is_empty() || !asked || !wanted(kind) {
                        return None;
                    }
                    Some(obj(vec![
                        ("title", text(title)),
                        ("kind", text(kind)),
                        (
                            "edit",
                            obj(vec![(
                                "changes",
                                obj(vec![(uri.as_str(), Json::Arr(edits))]),
                            )]),
                        ),
                    ]))
                };
                let unused = a.unused_imports(m);
                let mut sources: Vec<Json> = Vec::new();
                sources.extend(whole(
                    "Remove all unused imports",
                    "source.organizeImports",
                    &unused.iter().collect::<Vec<_>>(),
                ));
                sources.extend(whole(
                    "Apply all fixes",
                    "source.fixAll",
                    &fixes.iter().collect::<Vec<_>>(),
                ));
                let refactors: Vec<Json> = a
                    .refactors(m, from as usize, to as usize)
                    .into_iter()
                    .filter(|r| wanted(r.kind))
                    .map(|r| {
                        let edits: Vec<Json> = r
                            .edits
                            .into_iter()
                            .map(|(sp, t)| {
                                obj(vec![
                                    (
                                        "range",
                                        range_json(&map, sp.start as usize, sp.end as usize),
                                    ),
                                    ("newText", text(t)),
                                ])
                            })
                            .collect();
                        obj(vec![
                            ("title", text(r.title)),
                            ("kind", text(r.kind)),
                            (
                                "edit",
                                obj(vec![(
                                    "changes",
                                    obj(vec![(uri.as_str(), Json::Arr(edits))]),
                                )]),
                            ),
                        ])
                    })
                    .collect();
                sources.extend(refactors);
                let quick = if wanted("quickfix") {
                    fixes
                } else {
                    Vec::new()
                };
                Some(Json::Arr(
                    sources
                        .into_iter()
                        .chain(
                            quick
                                .into_iter()
                                .filter(|f| f.trigger.start <= to && from <= f.trigger.end)
                                .map(|f| {
                                    let mut edits: Vec<Json> = f
                                        .also
                                        .iter()
                                        .map(|(sp, t)| {
                                            obj(vec![
                                                (
                                                    "range",
                                                    range_json(
                                                        &map,
                                                        sp.start as usize,
                                                        sp.end as usize,
                                                    ),
                                                ),
                                                ("newText", text(t.clone())),
                                            ])
                                        })
                                        .collect();
                                    let edit = obj(vec![
                                        (
                                            "range",
                                            range_json(
                                                &map,
                                                f.edit.start as usize,
                                                f.edit.end as usize,
                                            ),
                                        ),
                                        ("newText", text(f.new_text)),
                                    ]);
                                    edits.push(edit);
                                    obj(vec![
                                        ("title", text(f.title)),
                                        ("kind", text("quickfix")),
                                        (
                                            "edit",
                                            obj(vec![(
                                                "changes",
                                                obj(vec![(uri.as_str(), Json::Arr(edits))]),
                                            )]),
                                        ),
                                    ])
                                }),
                        )
                        .collect(),
                ))
            }
            "textDocument/completion" => {
                let items = a.completions(m, off()?);
                Some(Json::Arr(
                    items
                        .into_iter()
                        .map(|c| {
                            let label = c.label;
                            let mut fields =
                                vec![("label", text(label.clone())), ("kind", num(c.kind))];
                            if c.deprecated {
                                // Struck through, and after the rest.
                                fields.push(("tags", Json::Arr(vec![num(1)])));
                                fields.push(("sortText", text(format!("~{label}"))));
                            }
                            if !c.detail.is_empty() {
                                fields.push(("detail", text(c.detail)));
                            }
                            if !c.doc.is_empty() {
                                fields.push((
                                    "documentation",
                                    obj(vec![("kind", text("markdown")), ("value", text(c.doc))]),
                                ));
                            }
                            obj(fields)
                        })
                        .collect(),
                ))
            }
            "textDocument/semanticTokens/full" => Some(obj(vec![(
                "data",
                Json::Arr(a.semantic_tokens(m).into_iter().map(num).collect()),
            )])),
            _ => None,
        }
    }
}

/// A refused rename: a sentinel the dispatcher turns into a JSON-RPC error.
/// The file the source of a library module is written to (once), so that go to definition can
/// open it. The folder is per compiler version; the files are only for reading.
fn library_uri(program: &crate::package::Program, m: crate::package::ModuleId) -> Option<String> {
    let module = program.module(m);
    if module.synthetic {
        return None;
    }
    let package = program.package(module.package);
    let mut path = std::env::temp_dir()
        .join("pelago-lsp")
        .join(env!("CARGO_PKG_VERSION"))
        .join(&package.name);
    for part in module.path.split('.') {
        path.push(part);
    }
    path.set_extension("pel");
    if !path.exists() {
        std::fs::create_dir_all(path.parent()?).ok()?;
        std::fs::write(&path, &module.src).ok()?;
    }
    Some(path_to_uri(&path))
}

/// Asks the client to report changes of the files `islet install` writes.
fn watch_dependencies() -> Json {
    let watchers = ["**/deps/map.yaml", "**/islet.lock"]
        .iter()
        .map(|g| obj(vec![("globPattern", text(*g))]))
        .collect();
    let registration = obj(vec![
        ("id", text("pelago-dependencies")),
        ("method", text("workspace/didChangeWatchedFiles")),
        (
            "registerOptions",
            obj(vec![("watchers", Json::Arr(watchers))]),
        ),
    ]);
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("id", text("pelago-watch")),
        ("method", text("client/registerCapability")),
        (
            "params",
            obj(vec![("registrations", Json::Arr(vec![registration]))]),
        ),
    ])
}

/// Would the package still check after the edits? `Err` names the first new error.
fn rename_breaks(
    mut package: Package,
    before: &Analysis,
    edits: &BTreeMap<String, BTreeSet<(usize, usize)>>,
    new: &str,
) -> Result<(), String> {
    let files = package
        .files
        .iter_mut()
        .chain(package.deps.files.iter_mut().flatten());
    for f in files {
        let Some(spans) = edits.get(&f.uri) else {
            continue;
        };
        // Back to front, so the earlier offsets stay valid.
        for &(s, e) in spans.iter().rev() {
            if e <= f.text.len() && f.text.is_char_boundary(s) && f.text.is_char_boundary(e) {
                f.text.replace_range(s..e, new);
            }
        }
    }
    let after = analyze(&package.name, &package.files, &package.deps);
    let mut old: Vec<&str> = before
        .diags
        .iter()
        .filter(|d| d.is_error())
        .map(|d| d.message.as_str())
        .collect();
    for d in after.diags.iter().filter(|d| d.is_error()) {
        match old.iter().position(|m| *m == d.message) {
            Some(i) => {
                old.swap_remove(i);
            }
            None => return Err(format!("renaming to `{new}` would cause: {}", d.message)),
        }
    }
    Ok(())
}

fn rename_refused(msg: &str) -> Json {
    obj(vec![("renameRefused", text(msg))])
}

fn text_json(s: &str) -> Json {
    text(s)
}

fn publish(uri: &str, diagnostics: Vec<Json>) -> Json {
    obj(vec![
        ("jsonrpc", text("2.0")),
        ("method", text("textDocument/publishDiagnostics")),
        (
            "params",
            obj(vec![
                ("uri", text(uri)),
                ("diagnostics", Json::Arr(diagnostics)),
            ]),
        ),
    ])
}

// ---- The wire ---------------------------------------------------------------------------------------

/// Reads one message body framed by `Content-Length`. `None` at the end of the input.
pub fn read_frame(input: &mut impl BufRead) -> Option<String> {
    let mut len: Option<usize> = None;
    loop {
        let mut line = String::new();
        if input.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        if let Some(v) = line
            .strip_prefix("Content-Length:")
            .or_else(|| line.strip_prefix("content-length:"))
        {
            len = v.trim().parse().ok();
        }
    }
    let len = len?;
    // Do not trust a huge length from a broken peer.
    if len > 256 * 1024 * 1024 {
        return None;
    }
    let mut body = vec![0u8; len];
    input.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

pub fn write_frame(out: &mut impl Write, msg: &Json) -> std::io::Result<()> {
    let body = msg.dump();
    write!(out, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
    out.flush()
}

/// How long the server waits after the last edit before it checks the package.
const DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(200);

/// Runs the server on standard input and output; the process exit code.
///
/// A thread reads the messages so that edits that arrive while a check runs wait in a queue and
/// are all applied before the next check: a check never runs for text that is already stale.
pub fn run_stdio() -> i32 {
    use std::sync::mpsc::{channel, RecvTimeoutError};
    let (tx, rx) = channel::<String>();
    std::thread::spawn(move || {
        let stdin = std::io::stdin();
        let mut input = stdin.lock();
        while let Some(body) = read_frame(&mut input) {
            if tx.send(body).is_err() {
                break;
            }
        }
    });
    let stdout = std::io::stdout();
    let mut output = stdout.lock();
    let mut server = Server::new();
    server.debounce = true;
    loop {
        let body = if server.has_pending() {
            match rx.recv_timeout(DEBOUNCE) {
                Ok(b) => Some(b),
                Err(RecvTimeoutError::Timeout) => None,
                Err(RecvTimeoutError::Disconnected) => return 1,
            }
        } else {
            match rx.recv() {
                Ok(b) => Some(b),
                Err(_) => return 1,
            }
        };
        let replies = match body {
            None => server.flush(),
            Some(body) => {
                let Ok(msg) = Json::parse(&body) else {
                    continue;
                };
                server.handle(&msg)
            }
        };
        for reply in replies {
            if write_frame(&mut output, &reply).is_err() {
                return 1;
            }
        }
        if server.exited {
            return if server.shutting_down { 0 } else { 1 };
        }
    }
}
