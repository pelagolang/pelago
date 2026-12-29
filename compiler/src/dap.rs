//! `pelago dap`: a debug adapter (Debug Adapter Protocol, over standard input and output) that runs
//! a program in the IR interpreter and lets an editor set breakpoints, step, read the call stack and
//! look at the variables of the innermost function.
//!
//! The program is compiled unoptimised with source variables kept (`lower_debug`). The interpreter
//! runs on a thread of its own and calls a hook at every new source line; the hook stops there when a
//! breakpoint or a step says so, tells the adapter, and waits for the answer of the editor.
//!
//! Limits of this first version: variables of the innermost frame only, no `evaluate`, no
//! conditional breakpoints, and tasks (other contexts) are not shown as threads.

use crate::ir::{DebugHook, OsEnv, StopInfo};
use crate::lsp::json::{num, obj, text, Json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

enum Event {
    Client(Json),
    /// The program stopped: why, and what the debugger shows.
    Stopped(&'static str, StopInfo),
    /// The program ended: the exit status, a message when it stopped with an error, all its output.
    Finished(i32, Option<String>, String, String),
    /// Standard input ended.
    ClientGone,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Resume {
    Continue,
    Next,
    StepIn,
    StepOut,
    Terminate,
}

/// What the hook is waiting for.
#[derive(Clone, Copy)]
enum Mode {
    /// Run until a breakpoint.
    Run,
    /// Stop on the first line of the user's code.
    Entry,
    /// Stop at the next line at this depth or less.
    Over(usize),
    /// Stop at the next line.
    In,
    /// Stop at the next line at less than this depth.
    Out(usize),
}

struct Hook {
    breakpoints: Arc<Mutex<HashSet<(u32, u32)>>>,
    /// The file numbers (see `Module::files`) of the user's own modules.
    user_files: HashSet<u32>,
    mode: Mode,
    tx: Sender<Event>,
    resume: Receiver<Resume>,
}

impl DebugHook for Hook {
    fn on_line(
        &mut self,
        file: u32,
        line: u32,
        depth: usize,
        snap: &mut dyn FnMut() -> StopInfo,
    ) -> bool {
        if !self.user_files.contains(&file) {
            return true;
        }
        let at_breakpoint = self
            .breakpoints
            .lock()
            .map(|b| b.contains(&(file, line)))
            .unwrap_or(false);
        let reason = match self.mode {
            _ if at_breakpoint => "breakpoint",
            Mode::Entry => "entry",
            Mode::In => "step",
            Mode::Over(d) if depth <= d => "step",
            Mode::Out(d) if depth < d => "step",
            _ => return true,
        };
        if self.tx.send(Event::Stopped(reason, snap())).is_err() {
            return false;
        }
        match self.resume.recv() {
            Ok(Resume::Continue) => self.mode = Mode::Run,
            Ok(Resume::Next) => self.mode = Mode::Over(depth),
            Ok(Resume::StepIn) => self.mode = Mode::In,
            Ok(Resume::StepOut) => self.mode = Mode::Out(depth),
            Ok(Resume::Terminate) | Err(_) => return false,
        }
        true
    }
}

struct Session {
    out: std::io::Stdout,
    seq: i64,
    root: Option<PathBuf>,
    /// File number to module path, and the other way (from `Module::files`).
    files: Vec<String>,
    breakpoints: Arc<Mutex<HashSet<(u32, u32)>>>,
    /// Breakpoints asked for before the program was compiled: module path, line.
    pending: Vec<(String, u32)>,
    resume: Option<Sender<Resume>>,
    stack: StopInfo,
    printed: usize,
    stop_on_entry: bool,
    compiled: Option<Compiled>,
    running: bool,
}

struct Compiled {
    module: crate::ir::Module,
    user_files: HashSet<u32>,
    argv: Vec<String>,
}

fn module_of_path(root: &Path, file: &Path) -> Option<String> {
    if root.is_dir() {
        let rel = file.strip_prefix(root).ok()?.with_extension("");
        Some(
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("."),
        )
    } else {
        root.file_stem().map(|s| s.to_string_lossy().into_owned())
    }
}

fn path_of_module(root: &Path, module: &str) -> PathBuf {
    if root.is_dir() {
        root.join(format!("{}.pel", module.replace('.', "/")))
    } else {
        root.to_path_buf()
    }
}

impl Session {
    fn send(&mut self, msg: Json) {
        let _ = crate::lsp::write_frame(&mut self.out, &msg);
    }

    fn next_seq(&mut self) -> i64 {
        self.seq += 1;
        self.seq
    }

    fn respond(&mut self, req: &Json, body: Option<Json>) {
        let seq = self.next_seq();
        let mut f = vec![
            ("seq", num(seq as f64)),
            ("type", text("response")),
            ("request_seq", req.get("seq").cloned().unwrap_or(Json::Null)),
            ("success", Json::Bool(true)),
            ("command", req.get("command").cloned().unwrap_or(Json::Null)),
        ];
        if let Some(b) = body {
            f.push(("body", b));
        }
        self.send(obj(f));
    }

    fn fail(&mut self, req: &Json, message: &str) {
        let seq = self.next_seq();
        self.send(obj(vec![
            ("seq", num(seq as f64)),
            ("type", text("response")),
            ("request_seq", req.get("seq").cloned().unwrap_or(Json::Null)),
            ("success", Json::Bool(false)),
            ("command", req.get("command").cloned().unwrap_or(Json::Null)),
            ("message", text(message)),
        ]));
    }

    fn event(&mut self, name: &str, body: Json) {
        let seq = self.next_seq();
        self.send(obj(vec![
            ("seq", num(seq as f64)),
            ("type", text("event")),
            ("event", text(name)),
            ("body", body),
        ]));
    }

    fn console(&mut self, category: &str, s: &str) {
        if !s.is_empty() {
            self.event(
                "output",
                obj(vec![("category", text(category)), ("output", text(s))]),
            );
        }
    }

    /// Compiles the program the launch request names; the message of the first problem on failure.
    fn compile(&mut self, args: &Json) -> Result<(), String> {
        let program_path = args
            .get("program")
            .and_then(Json::str)
            .ok_or("launch needs a \"program\": a .pel file or a directory")?;
        let root = PathBuf::from(program_path);
        let mut program = crate::package::Program::with_core();
        let want_test = args.get("test").and_then(Json::str).map(str::to_string);
        let mut cases = Vec::new();
        let loaded = if want_test.is_some() {
            program.add_package_from_path_mapped(&root, |files| {
                let (files, found) = crate::testing::rewrite(files);
                cases = found;
                files
            })
        } else {
            program.add_package_from_path(&root)
        };
        let pid = loaded?;
        let resolved = crate::resolve::resolve(&program);
        let typed = crate::typecheck::check(&program, &resolved);
        let mut diags = typed.diagnostics.clone();
        diags.extend(crate::values::check(&program, &resolved, &typed));
        let mut problems = String::new();
        for d in diags.iter().filter(|d| d.is_error()) {
            let module = program.module(d.module());
            let index = crate::span::LineIndex::new(&module.src);
            let (line, col) = index.line_col(&module.src, d.span().start);
            problems.push_str(&format!(
                "{}:{line}:{col}: {}: {}\n",
                module.path,
                d.head(),
                d.message
            ));
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let lowered = crate::lower::lower_debug(&program, &resolved, &typed);
        for d in lowered.diagnostics.iter().filter(|d| d.is_error()) {
            let module = program.module(d.module());
            problems.push_str(&format!("{}: {}: {}\n", module.path, d.head(), d.message));
        }
        if !problems.is_empty() {
            return Err(problems);
        }
        let module = lowered.module;
        let user_paths: HashSet<&str> = program
            .modules
            .iter()
            .filter(|m| m.package == pid)
            .map(|m| m.path.as_str())
            .collect();
        let user_files: HashSet<u32> = module
            .files
            .iter()
            .enumerate()
            .filter(|(_, f)| user_paths.contains(f.as_str()))
            .map(|(i, _)| i as u32 + 1)
            .collect();
        let mut argv = vec![program_path.to_string()];
        if let Some(label) = &want_test {
            let case = cases
                .iter()
                .find(|c| c.label() == *label)
                .ok_or_else(|| format!("no test named `{label}`"))?;
            argv = vec!["test".to_string(), case.func[3..].to_string()];
        } else if let Some(a) = args.get("args").and_then(Json::arr) {
            argv.extend(a.iter().filter_map(Json::str).map(str::to_string));
        }
        self.files = module.files.clone();
        self.root = Some(root);
        self.compiled = Some(Compiled {
            module,
            user_files,
            argv,
        });
        // Breakpoints set before the program existed.
        let pending = std::mem::take(&mut self.pending);
        for (module, line) in pending {
            self.add_breakpoint(&module, line);
        }
        Ok(())
    }

    fn add_breakpoint(&mut self, module: &str, line: u32) {
        if let Some(i) = self.files.iter().position(|f| f == module) {
            if let Ok(mut b) = self.breakpoints.lock() {
                b.insert((i as u32 + 1, line));
            }
        }
    }

    fn handle(&mut self, req: &Json, tx: &Sender<Event>) -> bool {
        let command = req.get("command").and_then(Json::str).unwrap_or("");
        let args = req.get("arguments").cloned().unwrap_or(Json::Null);
        match command {
            "initialize" => {
                self.respond(
                    req,
                    Some(obj(vec![
                        ("supportsConfigurationDoneRequest", Json::Bool(true)),
                        ("supportsTerminateRequest", Json::Bool(true)),
                    ])),
                );
                self.event("initialized", obj(vec![]));
            }
            "launch" => {
                self.stop_on_entry = args
                    .get("stopOnEntry")
                    .is_some_and(|b| *b == Json::Bool(true));
                match self.compile(&args) {
                    Ok(()) => self.respond(req, None),
                    Err(msg) => {
                        self.console("stderr", &msg);
                        self.fail(req, &msg);
                    }
                }
            }
            "setBreakpoints" => {
                let path = args
                    .get("source")
                    .and_then(|s| s.get("path"))
                    .and_then(Json::str)
                    .unwrap_or("");
                let lines: Vec<u32> = args
                    .get("breakpoints")
                    .and_then(Json::arr)
                    .map(|a| {
                        a.iter()
                            .filter_map(|b| b.get("line").and_then(Json::int))
                            .map(|l| l as u32)
                            .collect()
                    })
                    .unwrap_or_default();
                // The module of the file: needs the root, known after `launch`; before that the
                // breakpoints wait.
                let module = self
                    .root
                    .as_ref()
                    .and_then(|r| module_of_path(r, Path::new(path)))
                    .or_else(|| {
                        Path::new(path)
                            .file_stem()
                            .map(|s| s.to_string_lossy().into_owned())
                    });
                if let Some(m) = module {
                    // Replace the breakpoints of this file.
                    if let Some(i) = self.files.iter().position(|f| *f == m) {
                        if let Ok(mut b) = self.breakpoints.lock() {
                            b.retain(|(f, _)| *f != i as u32 + 1);
                        }
                    }
                    self.pending.retain(|(pm, _)| *pm != m);
                    for l in &lines {
                        if self.files.is_empty() {
                            self.pending.push((m.clone(), *l));
                        } else {
                            self.add_breakpoint(&m, *l);
                        }
                    }
                }
                let list = lines
                    .iter()
                    .map(|l| {
                        obj(vec![
                            ("verified", Json::Bool(true)),
                            ("line", num(*l as f64)),
                        ])
                    })
                    .collect();
                self.respond(req, Some(obj(vec![("breakpoints", Json::Arr(list))])));
            }
            "setExceptionBreakpoints" => self.respond(req, Some(obj(vec![]))),
            "configurationDone" => {
                self.respond(req, None);
                self.start(tx);
            }
            "threads" => {
                let t = obj(vec![("id", num(1.0)), ("name", text("main"))]);
                self.respond(req, Some(obj(vec![("threads", Json::Arr(vec![t]))])));
            }
            "stackTrace" => {
                let frames: Vec<Json> = self
                    .stack
                    .frames
                    .iter()
                    .enumerate()
                    .map(|(i, (name, at))| {
                        let name = name.trim_end_matches("$user").to_string();
                        let mut f = vec![("id", num(i as f64)), ("name", text(name))];
                        match at {
                            Some((module, line)) => {
                                f.push(("line", num(*line as f64)));
                                f.push(("column", num(1.0)));
                                if let Some(root) = &self.root {
                                    let user = self.compiled.as_ref().is_some_and(|c| {
                                        self.files
                                            .iter()
                                            .position(|x| x == module)
                                            .is_some_and(|k| c.user_files.contains(&(k as u32 + 1)))
                                    });
                                    if user {
                                        let p = path_of_module(root, module);
                                        f.push((
                                            "source",
                                            obj(vec![
                                                ("name", text(module.clone())),
                                                ("path", text(p.to_string_lossy().into_owned())),
                                            ]),
                                        ));
                                    }
                                }
                            }
                            None => {
                                f.push(("line", num(0.0)));
                                f.push(("column", num(0.0)));
                            }
                        }
                        obj(f)
                    })
                    .collect();
                let total = frames.len();
                self.respond(
                    req,
                    Some(obj(vec![
                        ("stackFrames", Json::Arr(frames)),
                        ("totalFrames", num(total as f64)),
                    ])),
                );
            }
            "scopes" => {
                let frame = args.get("frameId").and_then(Json::int).unwrap_or(0);
                // Only the innermost frame has its variables.
                let scopes = if frame == 0 {
                    vec![obj(vec![
                        ("name", text("Locals")),
                        ("variablesReference", num(1.0)),
                        ("expensive", Json::Bool(false)),
                    ])]
                } else {
                    Vec::new()
                };
                self.respond(req, Some(obj(vec![("scopes", Json::Arr(scopes))])));
            }
            "variables" => {
                let vars: Vec<Json> = self
                    .stack
                    .vars
                    .iter()
                    .map(|v| {
                        obj(vec![
                            ("name", text(v.name.clone())),
                            ("value", text(v.value.clone())),
                            ("type", text(v.ty.clone())),
                            ("variablesReference", num(0.0)),
                        ])
                    })
                    .collect();
                self.respond(req, Some(obj(vec![("variables", Json::Arr(vars))])));
            }
            "continue" | "next" | "stepIn" | "stepOut" => {
                let r = match command {
                    "continue" => Resume::Continue,
                    "next" => Resume::Next,
                    "stepIn" => Resume::StepIn,
                    _ => Resume::StepOut,
                };
                self.respond(
                    req,
                    if command == "continue" {
                        Some(obj(vec![("allThreadsContinued", Json::Bool(true))]))
                    } else {
                        None
                    },
                );
                if let Some(tx) = &self.resume {
                    let _ = tx.send(r);
                }
            }
            "pause" => self.fail(req, "pause is not supported yet"),
            "evaluate" => self.fail(req, "evaluate is not supported yet"),
            "terminate" | "disconnect" => {
                self.respond(req, None);
                if let Some(tx) = self.resume.take() {
                    let _ = tx.send(Resume::Terminate);
                }
                return false;
            }
            _ => self.fail(req, &format!("unsupported request `{command}`")),
        }
        true
    }

    /// Starts the program on a thread of its own.
    fn start(&mut self, events: &Sender<Event>) {
        let Some(c) = self.compiled.take() else {
            return;
        };
        let (rtx, rrx) = channel::<Resume>();
        self.resume = Some(rtx);
        self.running = true;
        let hook = Hook {
            breakpoints: self.breakpoints.clone(),
            user_files: c.user_files,
            mode: if self.stop_on_entry {
                Mode::Entry
            } else {
                Mode::Run
            },
            tx: events.clone(),
            resume: rrx,
        };
        let events = events.clone();
        let module = c.module;
        let argv = c.argv;
        std::thread::Builder::new()
            // The interpreter recurses; give it room.
            .stack_size(256 * 1024 * 1024)
            .spawn(move || {
                let env = OsEnv {
                    argv,
                    ..Default::default()
                };
                let out = crate::ir::run_debug(&module, "main", &[], env, Box::new(hook));
                let error = out.result.as_ref().err().cloned();
                let _ = events.send(Event::Finished(out.status, error, out.output, out.err));
            })
            .ok();
    }
}

/// Runs the adapter on standard input and output; the exit code.
pub fn run_stdio() -> i32 {
    let (tx, rx) = channel::<Event>();
    {
        let tx = tx.clone();
        std::thread::spawn(move || {
            let stdin = std::io::stdin();
            let mut input = stdin.lock();
            while let Some(body) = crate::lsp::read_frame(&mut input) {
                if let Ok(msg) = Json::parse(&body) {
                    if tx.send(Event::Client(msg)).is_err() {
                        return;
                    }
                }
            }
            let _ = tx.send(Event::ClientGone);
        });
    }
    let mut s = Session {
        out: std::io::stdout(),
        seq: 0,
        root: None,
        files: Vec::new(),
        breakpoints: Arc::new(Mutex::new(HashSet::new())),
        pending: Vec::new(),
        resume: None,
        stack: StopInfo::default(),
        printed: 0,
        stop_on_entry: false,
        compiled: None,
        running: false,
    };
    while let Ok(ev) = rx.recv() {
        match ev {
            Event::Client(req) => {
                if req.get("type").and_then(Json::str) == Some("request") && !s.handle(&req, &tx) {
                    return 0;
                }
            }
            Event::Stopped(reason, info) => {
                let new = info.output.get(s.printed..).unwrap_or("").to_string();
                s.printed = info.output.len();
                s.stack = info;
                s.console("stdout", &new);
                s.event(
                    "stopped",
                    obj(vec![
                        ("reason", text(reason)),
                        ("threadId", num(1.0)),
                        ("allThreadsStopped", Json::Bool(true)),
                    ]),
                );
            }
            Event::Finished(status, error, output, err) => {
                let new = output.get(s.printed..).unwrap_or("").to_string();
                s.console("stdout", &new);
                s.console("stderr", &err);
                if let Some(e) = error {
                    if status == 0 && !e.contains("the debugger ended the run") {
                        s.console("stderr", &format!("{e}\n"));
                    }
                }
                s.running = false;
                s.event("exited", obj(vec![("exitCode", num(status as f64))]));
                s.event("terminated", obj(vec![]));
            }
            Event::ClientGone => return 0,
        }
    }
    0
}
