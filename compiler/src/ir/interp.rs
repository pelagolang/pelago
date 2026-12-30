//! A small interpreter for the IR (IR2). It runs a function and returns its result or the message of a
//! stop. Lowering is tested by running programs through it, and it will later run `meta` code.
//!
//! Integers are kept as bits masked to their width; operations that care about signedness (division,
//! comparison, shifts, checked arithmetic) read them as signed or unsigned.

mod files;
mod process;
mod signal;

use super::*;
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Val {
    /// The bits of an integer, masked to its width.
    Int(u128),
    Float(f64),
    Bool(bool),
    /// An address: a numbered cell of interpreter memory.
    Ptr(usize),
    /// The two lanes of a `v2i64`.
    Vec([u64; 2]),
    Unit,
}

/// The Linux error number for a failed host operation, so a program sees the same numbers on every host (the
/// native Linux and macOS back ends return the system's own, which agree for these). Kinds with no number
/// here give the host's, or 5 (`EIO`) where the host has none.
fn os_errno(e: &std::io::Error) -> i64 {
    use std::io::ErrorKind as K;
    match e.kind() {
        K::NotFound => 2,
        K::PermissionDenied => 13,
        K::AlreadyExists => 17,
        K::NotADirectory => 20,
        K::IsADirectory => 21,
        K::InvalidInput => 22,
        K::StorageFull => 28,
        K::DirectoryNotEmpty => 39,
        K::BrokenPipe => 32,
        K::Interrupted => 4,
        K::WouldBlock => 11,
        K::TimedOut => 110,
        _ if cfg!(unix) => e.raw_os_error().map_or(5, i64::from),
        _ => 5,
    }
}

impl Val {
    /// An integer read as signed, for the given width.
    pub fn signed(self, bits: u32) -> i128 {
        match self {
            Val::Int(n) => sign_extend(n, bits),
            _ => 0,
        }
    }

    pub fn as_i64(self) -> i64 {
        self.signed(64) as i64
    }

    pub fn int(n: i64) -> Val {
        Val::Int(mask(n as i128 as u128, 64))
    }
}

fn mask(n: u128, bits: u32) -> u128 {
    if bits >= 128 {
        n
    } else {
        n & ((1u128 << bits) - 1)
    }
}

fn sign_extend(n: u128, bits: u32) -> i128 {
    let n = mask(n, bits);
    if bits < 128 && n >> (bits - 1) & 1 == 1 {
        (n | !((1u128 << bits) - 1)) as i128
    } else {
        n as i128
    }
}

fn bits_of(t: IrTy) -> u32 {
    match t {
        IrTy::Int(b) => b as u32,
        IrTy::Bool => 1,
        _ => 64,
    }
}

/// Function addresses are numbers far outside memory, so a stray load cannot hit one.
const FUNC_BASE: usize = 1 << 40;
const STACK_SIZE: usize = 8 << 20;
/// Deep chains (a list of ten thousand boxes) recurse once per node; the host thread that runs the
/// machine gets a big stack for it (address space only: pages are used as the recursion goes). A debug build
/// takes about 10 KiB a level, so a hundred thousand levels need most of a GiB, and more on AArch64.
const HOST_STACK: usize = if cfg!(windows) { 3 << 29 } else { 1 << 31 };
const MAX_DEPTH: u32 = 200_000;
/// Stack left for the error path when the stack check stops a run.
const STACK_MARGIN: usize = 1 << 20;

/// The address above which a thread of `size` bytes of stack, called from here, must stay.
#[inline(never)]
fn host_limit(size: usize) -> usize {
    let here = 0u8;
    (&here as *const u8 as usize).saturating_sub(size.saturating_sub(STACK_MARGIN))
}
/// A context started by `CtxInit` runs on a host thread of its own; it gets a smaller host stack and call depth.
const CTX_HOST_STACK: usize = 64 << 20;
const CTX_MAX_DEPTH: u32 = 20_000;
/// Context handles are numbers like function addresses: far outside memory, 16 apart.
const CTX_BASE: usize = 1 << 41;
/// Starts the message of the error that unwinds a context thread after the run has ended.
const SHUTDOWN: &str = "\0shutdown";
/// The stop that `os_exit` makes; the status is in `OsState::exit`.
const EXIT: &str = "\0exit";

/// Contexts (`CtxInit`, `CtxSwitch`) are host threads that pass a baton: exactly one runs at a time, so
/// the machine is never used by two threads at once and the order is fixed by the program.
struct Baton {
    /// The context allowed to run (0 is the one `main` started in).
    current: usize,
    /// The first failure of any context; every waiting context returns it.
    fail: Option<String>,
    done: bool,
}

struct Ctxs {
    baton: std::sync::Mutex<Baton>,
    cv: std::sync::Condvar,
}

struct CtxInfo {
    lo: usize,
    hi: usize,
    code: usize,
    env: Val,
    started: bool,
}

/// The machine's address, passed to a context thread. Only the thread holding the baton uses it.
struct MachinePtr(usize);

/// What the program sees of the operating system: the stand-in for `OsOp`.
struct OsState {
    argv: Vec<String>,
    env: Vec<String>,
    stdin: Vec<u8>,
    stdin_pos: usize,
    /// Read standard input from the real process when the program asks (the command line), instead of from
    /// `stdin`.
    live_stdin: bool,
    /// What was written to file descriptor 2.
    err: Vec<u8>,
    exit: Option<i32>,
    /// The start-up block, made the first time `os_argv` is used.
    block: usize,
    /// Files opened by `os_open`: descriptor `3 + i` is `files[i]` (a closed one is `None`).
    files: Vec<Option<std::fs::File>>,
    /// Programs started by `std.process`: handle `1 + i` is `children[i]` (a finished one is `None`).
    children: Vec<Option<std::process::Child>>,
    /// The entries of a directory opened for reading, by descriptor: (name, type) and how many were handed
    /// out by `Dents`.
    dirs: std::collections::HashMap<i64, (Vec<(String, u8)>, usize)>,
    /// The program's current directory once it has changed it. The real one is left alone, because the
    /// interpreter can run inside a process that other programs share (the tests); relative paths are
    /// resolved against this in `Open` and `Fs`.
    cwd: Option<std::path::PathBuf>,
}

impl OsState {
    /// `path` as the program means it: relative to its own current directory.
    fn resolve(&self, path: &str) -> std::path::PathBuf {
        match &self.cwd {
            Some(dir) => dir.join(path),
            None => std::path::PathBuf::from(path),
        }
    }
}

/// The process the interpreter pretends to be in: its arguments (the first is the program's name), its
/// environment and what standard input holds.
#[derive(Clone, Default, Debug)]
pub struct OsEnv {
    /// Hash what a run's time could depend on (see `Outcome::path`), for constant-time tests.
    pub record_path: bool,
    pub argv: Vec<String>,
    pub env: Vec<String>,
    pub stdin: Vec<u8>,
    /// Take standard input from the real process, a read at a time, rather than from `stdin`.
    pub live_stdin: bool,
    /// Run as untrusted code (`pelago run --sandbox`).
    pub sandbox: Option<Sandbox>,
    /// Refuse whatever would change the file system; reading stays allowed.
    pub read_only_files: bool,
    /// Count the calls between functions (see `Outcome::calls`), for a profile.
    pub count_calls: bool,
}

/// What a sandboxed run may use. It may not touch files, and it gets no more than this. Time and the amount
/// of output are limited from outside, by the process that started this one.
#[derive(Clone, Copy, Debug)]
pub struct Sandbox {
    /// Instructions before the run stops with `out of fuel`; `None` for no limit.
    pub fuel: Option<u64>,
    /// Bytes of program memory. Freed blocks are not reused here, so every allocation counts.
    pub memory: usize,
    /// Write output as the program makes it; `false` for compile-time code, whose output is not shown.
    pub live_output: bool,
}

/// Output a sandboxed run holds before writing it out.
const LIVE_BUFFER: usize = 64 << 10;
/// Tasks a sandboxed run may start: each keeps a host thread until the run ends.
const SANDBOX_TASKS: usize = 4096;

/// The memory cap for compile-time code when it is restricted, 0 when it is not.
static COMPILE_TIME_MEMORY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Makes all later compile-time code (`meta`) in this process run as sandboxed: no files, and no more than
/// `memory` bytes. The sandbox calls it before it looks at a program, since `meta` runs while compiling.
pub fn restrict_compile_time(memory: usize) {
    COMPILE_TIME_MEMORY.store(memory.max(1), std::sync::atomic::Ordering::Relaxed);
}

/// A local variable as a debugger shows it.
#[derive(Clone, Debug)]
pub struct DebugValue {
    pub name: String,
    pub ty: String,
    pub value: String,
}

/// What a debugger is told when a run stops at a line.
#[derive(Clone, Debug, Default)]
pub struct StopInfo {
    /// The running functions, innermost first: the name and the file and line it is at.
    pub frames: Vec<(String, Option<(String, u32)>)>,
    /// The variables of the innermost function that are in scope at the line.
    pub vars: Vec<DebugValue>,
    /// Everything the program has written to standard output so far.
    pub output: String,
}

/// Watches a run, line by line (see [`run_debug`]).
pub trait DebugHook: Send {
    /// Called when execution reaches a new source line: its file number (from 1; see `Module::files`),
    /// the line and the call depth. To stop, call `snap` and wait as long as needed; return `false` to
    /// end the run.
    fn on_line(
        &mut self,
        file: u32,
        line: u32,
        depth: usize,
        snap: &mut dyn FnMut() -> StopInfo,
    ) -> bool;
}

/// The error a debug run ends with when the debugger says stop.
const DEBUG_END: &str = "the debugger ended the run";

#[inline(never)]
fn debug_end() -> String {
    DEBUG_END.to_string()
}

/// A running function, for the call stack a debugger shows.
struct DebugFrame {
    func: usize,
    at: Option<(u32, u32)>,
}

struct Machine<'m> {
    m: &'m Module,
    mem: Vec<u8>,
    /// Where each piece of static data starts.
    data_at: Vec<usize>,
    /// The stack lives in `stack_base..stack_base + STACK_SIZE`; `sp` is its top.
    stack_base: usize,
    sp: usize,
    heap_base: usize,
    /// Heap blocks by start address: size and whether still alive.
    heap: BTreeMap<usize, (usize, bool)>,
    /// The block `OsKind::ThreadWord` gives (0 until the first call).
    thread_word: usize,
    /// The bases `os_reserve` gave.
    reserved: Vec<usize>,
    out: Vec<u8>,
    os: OsState,
    steps: u64,
    max_steps: u64,
    read_only_files: bool,
    sandbox: Option<Sandbox>,
    depth: u32,
    max_depth: u32,
    /// The lowest address of the host thread's stack the interpreter may use (0: no limit). The depth limit
    /// alone is not enough: how much stack a call takes depends on the build (a debug build on another
    /// architecture has much larger frames), so a deep recursion is also stopped by where the stack is.
    host_lo: usize,
    trace: Vec<String>,
    /// Where the stop that is unwinding happened (the innermost place that knew), once it has.
    stop_at: Span,
    record_path: bool,
    path: u64,
    /// The part of memory slots are taken from (`sp` moves inside it).
    stack_lo: usize,
    stack_hi: usize,
    ctxs: Vec<CtxInfo>,
    /// The context running now.
    me: usize,
    baton: std::sync::Arc<Ctxs>,
    threads: Vec<std::thread::JoinHandle<()>>,
    hook: Option<Box<dyn DebugHook>>,
    frames: Vec<DebugFrame>,
    /// With `OsEnv::count_calls`: times each function (by its address) called each other one.
    calls: Option<std::collections::HashMap<(usize, u32), u64>>,
}

/// What a run gave: the result (or the message of a stop), the text written, and the bytes of heap
/// memory never freed.
#[derive(Debug)]
pub struct Outcome {
    pub result: Result<Val, String>,
    pub output: String,
    /// What was written to standard error with `os_write`.
    pub err: String,
    /// The exit status: 0, or what `os_exit` was given.
    pub status: i32,
    pub leaked: usize,
    /// Instructions executed: the metric for the optimiser.
    pub steps: u64,
    /// With `OsEnv::record_path`: a hash of every branch taken, every address read, written or copied and
    /// every operand of a division, in order. Two runs that differ only in a secret must give the same
    /// one. Otherwise 0.
    pub path: u64,
    /// With `OsEnv::count_calls`: caller, callee and how often, for every call by name that ran.
    pub calls: Vec<crate::profile::Call>,
    /// When the run stopped with an error: the functions that were running, innermost first (at most 12).
    pub trace: Vec<String>,
    /// When the run stopped with an error: the file and line of the instruction that stopped it, when the
    /// IR knew (see `Span::at`).
    pub stop_at: Option<(String, u32)>,
}

/// Runs the function called `name`. `Err` holds the message of a stop.
pub fn run(m: &Module, name: &str, args: &[Val]) -> Result<Val, String> {
    run_full(m, name, args).result
}

pub fn run_full(m: &Module, name: &str, args: &[Val]) -> Outcome {
    run_inner(m, name, args, DEFAULT_STEPS, None, OsEnv::default(), None).0
}

/// Like [`run_full`], as a process with the given arguments, environment and standard input.
pub fn run_os(m: &Module, name: &str, args: &[Val], os: OsEnv) -> Outcome {
    run_inner(m, name, args, DEFAULT_STEPS, None, os, None).0
}

/// Like [`run_os`], with a hook that sees every new source line. The module should come from
/// `lower_debug` and stay unoptimised, so that lines and variables are there.
pub fn run_debug(
    m: &Module,
    name: &str,
    args: &[Val],
    os: OsEnv,
    hook: Box<dyn DebugHook>,
) -> Outcome {
    run_inner(m, name, args, DEFAULT_STEPS * 50, None, os, Some(hook)).0
}

/// A run that also keeps what is left in memory, for compile-time code (`meta`).
pub struct Capture {
    pub outcome: Outcome,
    /// All of memory when the run ended.
    pub image: Vec<u8>,
    /// Where the result block was (when one was asked for).
    pub ret_addr: usize,
}

/// Runs `name` with a step budget. With `ret_size`, a block of that many bytes is allocated first
/// and its address is the only argument (the function writes its result there, as functions
/// returning memory values do); the block does not count as a leak.
pub fn run_capture(m: &Module, name: &str, ret_size: Option<usize>, max_steps: u64) -> Capture {
    let memory = COMPILE_TIME_MEMORY.load(std::sync::atomic::Ordering::Relaxed);
    let os = OsEnv {
        sandbox: (memory > 0).then_some(Sandbox {
            fuel: Some(max_steps),
            memory,
            live_output: false,
        }),
        // Compiling a program must not change the machine it is compiled on.
        read_only_files: true,
        ..OsEnv::default()
    };
    let (outcome, image, ret_addr) = run_inner(m, name, &[], max_steps, ret_size, os, None);
    Capture {
        outcome,
        image,
        ret_addr,
    }
}

const DEFAULT_STEPS: u64 = 200_000_000;

fn run_inner(
    m: &Module,
    name: &str,
    args: &[Val],
    max_steps: u64,
    ret_size: Option<usize>,
    os: OsEnv,
    hook: Option<Box<dyn DebugHook>>,
) -> (Outcome, Vec<u8>, usize) {
    let Some(i) = m.funcs.iter().position(|f| f.name == name) else {
        return (
            Outcome {
                result: Err(format!("no function `{name}`")),
                output: String::new(),
                err: String::new(),
                status: 0,
                leaked: 0,
                steps: 0,
                path: 0,
                calls: Vec::new(),
                trace: Vec::new(),
                stop_at: None,
            },
            Vec::new(),
            0,
        );
    };
    let mut mem = vec![0u8; 16];
    let mut data_at = Vec::new();
    for (i, block) in m.data.iter().enumerate() {
        // Only a module lowered for a build leaves files on disk, and nothing interprets one; read them all the same.
        let d = match m.on_disk.get(&(i as u32)).map(|f| f.read()) {
            Some(Ok(bytes)) => bytes,
            _ => std::borrow::Cow::Borrowed(block.as_slice()),
        };
        while !mem.len().is_multiple_of(16) {
            mem.push(0);
        }
        data_at.push(mem.len());
        mem.extend_from_slice(&d);
    }
    while !mem.len().is_multiple_of(16) {
        mem.push(0);
    }
    let stack_base = mem.len();
    mem.resize(stack_base + STACK_SIZE, 0);
    let heap_base = mem.len();
    let mut mc = Machine {
        m,
        mem,
        data_at,
        stack_base,
        sp: stack_base,
        heap_base,
        heap: BTreeMap::new(),
        thread_word: 0,
        reserved: Vec::new(),
        out: Vec::new(),
        os: OsState {
            argv: os.argv,
            env: os.env,
            stdin: os.stdin,
            stdin_pos: 0,
            live_stdin: os.live_stdin,
            err: Vec::new(),
            exit: None,
            block: 0,
            files: Vec::new(),
            children: Vec::new(),
            dirs: std::collections::HashMap::new(),
            cwd: None,
        },
        steps: 0,
        max_steps: os.sandbox.map_or(max_steps, |s| s.fuel.unwrap_or(u64::MAX)),
        sandbox: os.sandbox,
        read_only_files: os.read_only_files,
        depth: 0,
        max_depth: MAX_DEPTH,
        host_lo: 0,
        trace: Vec::new(),
        stop_at: Span::default(),
        record_path: os.record_path,
        path: 0,
        stack_lo: stack_base,
        stack_hi: stack_base + STACK_SIZE,
        ctxs: vec![CtxInfo {
            lo: 0,
            hi: 0,
            code: 0,
            env: Val::Unit,
            started: true,
        }],
        me: 0,
        hook,
        frames: Vec::new(),
        calls: os.count_calls.then(Default::default),
        baton: std::sync::Arc::new(Ctxs {
            baton: std::sync::Mutex::new(Baton {
                current: 0,
                fail: None,
                done: false,
            }),
            cv: std::sync::Condvar::new(),
        }),
        threads: Vec::new(),
    };
    let mut call_args: Vec<Val> = args.to_vec();
    let mut ret_addr = 0;
    if let Some(n) = ret_size {
        ret_addr = mc.alloc(n.max(1));
        call_args = vec![Val::Ptr(ret_addr)];
    }
    let result = std::thread::scope(|s| {
        std::thread::Builder::new()
            .stack_size(HOST_STACK)
            .spawn_scoped(s, || {
                mc.host_lo = host_limit(HOST_STACK);
                let r = mc.start(i, &call_args);
                mc.flush_live();
                mc.shutdown();
                r
            })
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("the interpreter crashed".to_string()))
            })
            .unwrap_or_else(|_| Err("cannot start the interpreter thread".to_string()))
    });
    if ret_size.is_some() {
        if let Some(b) = mc.heap.get_mut(&ret_addr) {
            b.1 = false;
        }
    }
    let mut result = result;
    let mut status = 0;
    if matches!(&result, Err(m) if m == EXIT) {
        status = mc.os.exit.unwrap_or(0);
        result = Ok(Val::Unit);
    }
    // A reservation is address space, not an allocation: the language heap keeps its own to the end.
    for own in [mc.os.block, mc.thread_word]
        .into_iter()
        .chain(std::mem::take(&mut mc.reserved))
    {
        if own != 0 {
            if let Some(b) = mc.heap.get_mut(&own) {
                b.1 = false;
            }
        }
    }
    // `os_exit` ends the process at once: nothing is dropped, so nothing counts as a leak.
    let leaked: usize = mc
        .heap
        .values()
        .filter(|(_, live)| *live && mc.os.exit.is_none())
        .map(|(s, _)| *s)
        .sum();
    // The counts are by the caller's address, which names it again here.
    let calls = mc.calls.take().map_or_else(Vec::new, |counts| {
        let names: std::collections::HashMap<usize, &str> = m
            .funcs
            .iter()
            .map(|f| (f as *const Func as usize, f.name.as_str()))
            .collect();
        counts
            .into_iter()
            .filter_map(|((from, to), times)| {
                let caller = names.get(&from)?.to_string();
                Some((caller, m.funcs[to as usize].name.clone(), times))
            })
            .collect()
    });
    let outcome = Outcome {
        result,
        status,
        err: String::from_utf8_lossy(&mc.os.err).into_owned(),
        output: String::from_utf8_lossy(&mc.out).into_owned(),
        leaked,
        steps: mc.steps,
        path: mc.path,
        calls,
        trace: std::mem::take(&mut mc.trace),
        stop_at: mc
            .stop_at
            .place()
            .and_then(|(f, l)| m.files.get(f as usize - 1).map(|name| (name.clone(), l))),
    };
    let image = if ret_size.is_some() {
        std::mem::take(&mut mc.mem)
    } else {
        Vec::new()
    };
    (outcome, image, ret_addr)
}

impl Machine<'_> {
    #[cold]
    #[inline(never)]
    fn no_writing() -> String {
        "compile-time code may not change files".to_string()
    }

    #[cold]
    #[inline(never)]
    fn out_of_steps(&self) -> String {
        match self.sandbox {
            Some(_) => "out of fuel".to_string(),
            None => "the step limit was reached".to_string(),
        }
    }

    /// A sandboxed run writes its output as it goes, so that it is there when the run is killed and does
    /// not pile up in memory.
    #[inline(never)]
    fn flush_live(&mut self) {
        if !self.sandbox.is_some_and(|s| s.live_output) {
            return;
        }
        use std::io::Write;
        if !self.out.is_empty() {
            let mut stdout = std::io::stdout();
            let _ = stdout.write_all(&self.out);
            let _ = stdout.flush();
            self.out.clear();
        }
        if !self.os.err.is_empty() {
            let _ = std::io::stderr().write_all(&self.os.err);
            self.os.err.clear();
        }
    }

    fn flush_if_full(&mut self) {
        if self.out.len() + self.os.err.len() >= LIVE_BUFFER {
            self.flush_live();
        }
    }

    /// Whether a sandboxed run still has room for `more` bytes of memory.
    fn fits(&self, more: usize) -> bool {
        self.sandbox
            .is_none_or(|s| self.mem.len().saturating_add(more) <= s.memory)
    }

    /// The error for a foreign call. Kept out of line: the instruction loop's frame is deep in recursion.
    #[cold]
    #[inline(never)]
    fn foreign_refused(&self, id: u32) -> String {
        let name = self
            .m
            .foreign
            .get(id as usize)
            .map_or("?", |g| g.symbol.as_str());
        let what = match self.m.foreign.get(id as usize) {
            Some(g) if g.data => "variable: the interpreter cannot reach it",
            _ => "function: the interpreter cannot call it",
        };
        format!("`{name}` is a foreign {what} (build native code: drop `--interp`)")
    }
    /// A debug run reached an instruction at `place`. When it is a new line of the running function the hook
    /// is told; `false` says the debugger ended the run.
    /// `call` for a debug run: the frame is on the debugger's call stack while it runs.
    #[inline(never)]
    fn call_watched(&mut self, fi: usize, args: &[Val]) -> Result<Val, String> {
        self.frames.push(DebugFrame { func: fi, at: None });
        let r = self.call_inner::<true>(fi, args);
        self.frames.pop();
        if let Err(msg) = &r {
            if self.trace.len() < 12 && msg != SHUTDOWN && msg != EXIT {
                self.trace.push(self.m.funcs[fi].name.clone());
            }
        }
        r
    }

    /// The debug check before an instruction; an error ends the run.
    #[inline(never)]
    fn watch(&mut self, f: &Func, vals: &[Val], span: crate::span::Span) -> bool {
        match span.place() {
            Some(place) => self.line_reached(f, vals, place),
            None => true,
        }
    }

    #[inline(never)]
    fn line_reached(&mut self, f: &Func, vals: &[Val], place: (u32, u32)) -> bool {
        let Some(top) = self.frames.last_mut() else {
            return true;
        };
        if top.at == Some(place) {
            return true;
        }
        top.at = Some(place);
        let Some(mut hook) = self.hook.take() else {
            return true;
        };
        let depth = self.frames.len();
        let go = hook.on_line(place.0, place.1, depth, &mut || {
            self.stop_info(f, vals, place)
        });
        self.hook = Some(hook);
        go
    }

    /// The call stack, the variables in scope and the output so far.
    #[inline(never)]
    fn stop_info(&self, f: &Func, vals: &[Val], place: (u32, u32)) -> StopInfo {
        let file = |p: Option<(u32, u32)>| {
            p.and_then(|(n, l)| {
                self.m
                    .files
                    .get(n as usize - 1)
                    .map(|name| (name.clone(), l))
            })
        };
        let frames = self
            .frames
            .iter()
            .rev()
            .map(|fr| (self.m.funcs[fr.func].name.clone(), file(fr.at)))
            .collect();
        let mut vars: Vec<DebugValue> = Vec::new();
        for v in &f.vars {
            // In scope from the line it is declared on (and in the same file).
            let Some((vf, vl)) = v.from.place() else {
                continue;
            };
            if vf != place.0 || vl > place.1 {
                continue;
            }
            let value = self.show_var(v, vals);
            // A later declaration of the same name hides the earlier one.
            vars.retain(|x| x.name != v.name);
            vars.push(DebugValue {
                name: v.name.clone(),
                ty: v.ty.clone(),
                value,
            });
        }
        StopInfo {
            frames,
            vars,
            output: String::from_utf8_lossy(&self.out).into_owned(),
        }
    }

    #[inline(never)]
    fn read_le(&self, at: usize, bytes: usize) -> Option<u128> {
        let b = self.mem.get(at..at.checked_add(bytes)?)?;
        let mut n = 0u128;
        for (i, x) in b.iter().enumerate() {
            n |= (*x as u128) << (8 * i);
        }
        Some(n)
    }

    #[inline(never)]
    fn show_var(&self, v: &crate::ir::DebugVar, vals: &[Val]) -> String {
        use crate::ir::{DebugKind, DebugLoc};
        let cell = |x: crate::ir::Value| vals.get(x.0 as usize).copied();
        let int = |n: u128, bytes: u8, signed: bool| {
            let bits = 8 * bytes as u32;
            if signed && bits < 128 && n >> (bits - 1) & 1 == 1 {
                format!("{}", (n as i128) - (1i128 << bits))
            } else {
                format!("{n}")
            }
        };
        // The raw bits of the value, from a register-like cell or from memory.
        let raw = |bytes: usize| -> Option<u128> {
            match v.loc {
                DebugLoc::Val(x) => match cell(x)? {
                    Val::Int(n) => Some(n),
                    Val::Bool(b) => Some(b as u128),
                    Val::Float(f) => Some(if bytes == 4 {
                        (f as f32).to_bits() as u128
                    } else {
                        f.to_bits() as u128
                    }),
                    _ => None,
                },
                DebugLoc::Mem(x) => match cell(x)? {
                    Val::Ptr(at) => self.read_le(at, bytes),
                    _ => None,
                },
            }
        };
        let shown = match v.kind {
            DebugKind::Int { bytes, signed } => raw(bytes as usize).map(|n| int(n, bytes, signed)),
            DebugKind::Float { bytes } => raw(bytes as usize).map(|n| {
                if bytes == 4 {
                    f32::from_bits(n as u32).to_string()
                } else {
                    f64::from_bits(n as u64).to_string()
                }
            }),
            DebugKind::Bool => raw(1).map(|n| (n & 0xff != 0).to_string()),
            DebugKind::Char => raw(4)
                .and_then(|n| char::from_u32(n as u32))
                .map(|c| format!("{c:?}")),
            DebugKind::Text => match v.loc {
                DebugLoc::Mem(x) => match cell(x) {
                    Some(Val::Ptr(at)) => {
                        let (p, n) = (self.read_le(at, 8), self.read_le(at + 8, 8));
                        match (p, n) {
                            (Some(p), Some(n)) if n < 1 << 20 => self
                                .mem
                                .get(p as usize..p as usize + (n as usize).min(200))
                                .map(|b| format!("{:?}", String::from_utf8_lossy(b))),
                            _ => None,
                        }
                    }
                    _ => None,
                },
                _ => None,
            },
            DebugKind::Other => None,
        };
        shown.unwrap_or_else(|| format!("<{}>", v.ty))
    }

    /// Where a run starts a function from outside the interpreter loop.
    fn start(&mut self, fi: usize, args: &[Val]) -> Result<Val, String> {
        if self.hook.is_some() {
            self.call_watched(fi, args)
        } else {
            self.call(fi, args)
        }
    }

    fn seen(&mut self, what: u64) {
        if self.record_path {
            self.path = (self.path ^ what)
                .wrapping_mul(0x0100_0000_01b3)
                .rotate_left(17);
        }
    }

    fn call(&mut self, fi: usize, args: &[Val]) -> Result<Val, String> {
        let r = self.call_inner::<false>(fi, args);
        if let Err(msg) = &r {
            if self.trace.len() < 12 && msg != SHUTDOWN && msg != EXIT {
                self.trace.push(self.m.funcs[fi].name.clone());
            }
        }
        r
    }

    /// Remembers where the first stop happened: the innermost instruction knows, the callers it passes through
    /// do not overwrite it.
    #[inline(never)]
    fn note(&mut self, at: Span, msg: &str) {
        if self.stop_at == Span::default() && msg != SHUTDOWN && msg != EXIT {
            self.stop_at = at;
        }
    }

    fn call_inner<const DBG: bool>(&mut self, fi: usize, args: &[Val]) -> Result<Val, String> {
        self.depth += 1;
        let here = 0u8;
        if self.depth > self.max_depth || (&here as *const u8 as usize) < self.host_lo {
            return Err("the stack is full".to_string());
        }
        let f = &self.m.funcs[fi];
        let frame = self.sp;
        let mut vals: Vec<Val> = vec![Val::Unit; f.values.len()];
        let mut block = 0usize;
        // A slot is one piece of the frame: executed again (in a loop), it is zeroed, not allocated anew.
        let mut slot_at: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
        for (p, a) in f.blocks[0].params.iter().zip(args.iter()) {
            vals[p.0 as usize] = *a;
        }
        let result = loop {
            let b = &f.blocks[block];
            for &id in &b.insts {
                self.steps += 1;
                if self.steps > self.max_steps {
                    return Err(self.out_of_steps());
                }
                if self.steps & 0xFFFF == 0 {
                    self.flush_live();
                }
                let inst = &f.insts[id];
                if DBG && !self.watch(f, &vals, inst.span) {
                    return Err(debug_end());
                }
                let v = match &inst.op {
                    Op::Slot(size, align) => {
                        let at = match slot_at.get(&id) {
                            Some(at) => {
                                for b in &mut self.mem[*at..*at + *size as usize] {
                                    *b = 0;
                                }
                                *at
                            }
                            None => {
                                let Val::Ptr(at) = self.exec::<DBG>(f, &vals, &inst.op)? else {
                                    return Err("a slot gave no address".to_string());
                                };
                                slot_at.insert(id, at);
                                at
                            }
                        };
                        let _ = align;
                        Val::Ptr(at)
                    }
                    op => match self.exec::<DBG>(f, &vals, op) {
                        Ok(v) => v,
                        Err(e) => {
                            self.note(inst.span, &e);
                            return Err(e);
                        }
                    },
                };
                if let Some(r) = inst.result {
                    vals[r.0 as usize] = v;
                }
            }
            match b.term.as_ref().ok_or("a block has no terminator")? {
                Term::Jump(t) => block = enter(f, &mut vals, t),
                Term::Branch(c, a, e) => {
                    self.seen(u64::from(vals[c.0 as usize] == Val::Bool(true)));
                    let t = if vals[c.0 as usize] == Val::Bool(true) {
                        a
                    } else {
                        e
                    };
                    block = enter(f, &mut vals, t);
                }
                Term::Return(x) => break x.map_or(Val::Unit, |x| vals[x.0 as usize]),
                Term::Stop(msg, at) => {
                    self.note(*at, msg);
                    return Err(msg.clone());
                }
                Term::Unreachable => return Err("reached unreachable code".to_string()),
            }
        };
        self.sp = frame;
        self.depth -= 1;
        Ok(result)
    }

    // ---- Contexts -------------------------------------------------------------------------------

    // These stay out of line: `exec` recurses once per interpreted call, so its frame must stay small.
    #[inline(never)]
    fn ctx_init(&mut self, lo: usize, size: i64, code: usize, env: Val) -> Result<Val, String> {
        if size < 0
            || lo
                .checked_add(size as usize)
                .is_none_or(|e| e > self.mem.len())
        {
            return Err("a context needs a stack inside memory".to_string());
        }
        if code < FUNC_BASE || code - FUNC_BASE >= self.m.funcs.len() {
            return Err("a context starts at a bad function address".to_string());
        }
        self.ctxs.push(CtxInfo {
            lo,
            hi: lo + size as usize,
            code: code - FUNC_BASE,
            env,
            started: false,
        });
        Ok(Val::Ptr(CTX_BASE + (self.ctxs.len() - 1) * 16))
    }

    #[inline(never)]
    fn ctx_switch(&mut self, save: usize, to: usize) -> Result<(), String> {
        let id = to.wrapping_sub(CTX_BASE) / 16;
        if to < CTX_BASE || !(to - CTX_BASE).is_multiple_of(16) || id >= self.ctxs.len() {
            return Err("switched to something that is not a context".to_string());
        }
        self.check(save, 8)?;
        let me = self.me;
        self.write(save, IrTy::Ptr, Val::Ptr(CTX_BASE + me * 16))?;
        if id != me {
            self.switch_to(id)?;
        }
        Ok(())
    }

    /// Hands the baton to context `id` (starting its thread the first time) and waits to get it back.
    #[inline(never)]
    fn switch_to(&mut self, id: usize) -> Result<(), String> {
        let me = self.me;
        let saved = (
            self.sp,
            self.stack_lo,
            self.stack_hi,
            self.depth,
            self.max_depth,
            self.host_lo,
        );
        let baton = self.baton.clone();
        if !self.ctxs[id].started {
            let started = self.threads.len();
            if self.sandbox.is_some() && started >= SANDBOX_TASKS {
                return Err("too many tasks".to_string());
            }
            self.ctxs[id].started = true;
            let info = &self.ctxs[id];
            let (lo, hi, code, env) = (info.lo, info.hi, info.code, info.env);
            let mp = MachinePtr(self as *mut Machine<'_> as usize);
            let b = baton.clone();
            let h = std::thread::Builder::new()
                .stack_size(CTX_HOST_STACK)
                .spawn(move || {
                    let mp = mp;
                    // The spawner is still using the machine until it hands over the baton below.
                    {
                        let Ok(mut st) = b.baton.lock() else { return };
                        while st.current != id {
                            if st.done || st.fail.is_some() {
                                return;
                            }
                            let Ok(next) = b.cv.wait(st) else { return };
                            st = next;
                        }
                    }
                    // SAFETY: the machine outlives every context thread (`shutdown` joins them), and only
                    // the context holding the baton touches it; the spawner waits below.
                    let mc: &mut Machine<'_> = unsafe { &mut *(mp.0 as *mut Machine<'_>) };
                    mc.me = id;
                    mc.stack_lo = lo;
                    mc.stack_hi = hi;
                    mc.sp = lo;
                    mc.depth = 0;
                    mc.max_depth = CTX_MAX_DEPTH;
                    mc.host_lo = host_limit(CTX_HOST_STACK);
                    let r = mc.start(code, &[env]);
                    let msg = match r {
                        Err(m) => m,
                        Ok(_) => "a context returned; it must switch away instead".to_string(),
                    };
                    if let Ok(mut st) = b.baton.lock() {
                        if st.fail.is_none() {
                            st.fail = Some(msg);
                        }
                    }
                    b.cv.notify_all();
                })
                .map_err(|_| "cannot start a context thread".to_string())?;
            self.threads.push(h);
        }
        baton.baton.lock().map_err(|_| "a context crashed")?.current = id;
        baton.cv.notify_all();
        let mut st = baton.baton.lock().map_err(|_| "a context crashed")?;
        loop {
            if let Some(m) = &st.fail {
                // Only the first context reports the failure; the others unwind without touching the machine.
                return Err(if me == 0 {
                    m.clone()
                } else {
                    SHUTDOWN.to_string()
                });
            }
            if st.done {
                return Err(SHUTDOWN.to_string());
            }
            if st.current == me {
                break;
            }
            st = baton.cv.wait(st).map_err(|_| "a context crashed")?;
        }
        drop(st);
        (
            self.sp,
            self.stack_lo,
            self.stack_hi,
            self.depth,
            self.max_depth,
            self.host_lo,
        ) = saved;
        self.me = me;
        Ok(())
    }

    /// Ends the run: contexts still waiting unwind and their threads are joined.
    fn shutdown(&mut self) {
        if let Ok(mut st) = self.baton.baton.lock() {
            st.done = true;
        }
        self.baton.cv.notify_all();
        for h in std::mem::take(&mut self.threads) {
            let _ = h.join();
        }
    }

    // ---- Memory ---------------------------------------------------------------------------------

    /// Checks that `len` bytes at `addr` may be touched.
    fn check(&self, addr: usize, len: usize) -> Result<(), String> {
        // Touching no bytes cannot fault, even at a null address (an empty list or string has none).
        if len == 0 {
            return Ok(());
        }
        if addr < 16 {
            return Err("used a null address".to_string());
        }
        let end = addr.checked_add(len).ok_or("a bad address")?;
        if end > self.mem.len() {
            return Err("used an address outside memory".to_string());
        }
        if addr >= self.stack_base && addr < self.heap_base {
            if end > self.sp {
                return Err("used the stack of a function that has returned".to_string());
            }
            return Ok(());
        }
        if addr >= self.heap_base {
            return match self.heap.range(..=addr).next_back() {
                Some((start, (size, live))) if addr < start + size.max(&1) || len == 0 => {
                    if !live {
                        Err("used memory after it was freed".to_string())
                    } else if end > start + size {
                        Err("used memory past the end of its block".to_string())
                    } else {
                        Ok(())
                    }
                }
                _ => Err("used an address that is not in any block".to_string()),
            };
        }
        Ok(())
    }

    fn read(&self, ty: IrTy, addr: usize) -> Result<Val, String> {
        let n = ty.size() as usize;
        self.check(addr, n)?;
        let b = &self.mem[addr..addr + n];
        Ok(match ty {
            IrTy::Int(_) => {
                let mut x = 0u128;
                for (i, byte) in b.iter().enumerate() {
                    x |= (*byte as u128) << (8 * i);
                }
                Val::Int(x)
            }
            IrTy::F32 => Val::Float(f32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f64),
            IrTy::F64 => Val::Float(f64::from_le_bytes(b.try_into().unwrap_or([0; 8]))),
            IrTy::Bool => Val::Bool(b[0] != 0),
            IrTy::Ptr => Val::Ptr(u64::from_le_bytes(b.try_into().unwrap_or([0; 8])) as usize),
            IrTy::V2I64 => Val::Vec([
                u64::from_le_bytes(b[0..8].try_into().unwrap_or([0; 8])),
                u64::from_le_bytes(b[8..16].try_into().unwrap_or([0; 8])),
            ]),
            IrTy::Void => Val::Unit,
            IrTy::Lanes { .. } => return Err("a signature type read as a value".to_string()),
        })
    }

    fn write(&mut self, addr: usize, ty: IrTy, v: Val) -> Result<(), String> {
        let n = ty.size() as usize;
        self.check(addr, n)?;
        let bytes: Vec<u8> = match (ty, v) {
            (IrTy::Int(_), Val::Int(x)) => (0..n).map(|i| (x >> (8 * i)) as u8).collect(),
            (IrTy::F32, Val::Float(x)) => (x as f32).to_le_bytes().to_vec(),
            (IrTy::F64, Val::Float(x)) => x.to_le_bytes().to_vec(),
            (IrTy::Bool, Val::Bool(b)) => vec![b as u8],
            (IrTy::Ptr, Val::Ptr(p)) => (p as u64).to_le_bytes().to_vec(),
            (IrTy::Ptr, Val::Int(p)) => (p as u64).to_le_bytes().to_vec(),
            (IrTy::V2I64, Val::Vec(l)) => l.iter().flat_map(|x| x.to_le_bytes()).collect(),
            (IrTy::Void, _) => Vec::new(),
            _ => return Err("stored a value of the wrong kind".to_string()),
        };
        self.mem[addr..addr + n].copy_from_slice(&bytes);
        Ok(())
    }

    fn alloc(&mut self, size: usize) -> usize {
        while !self.mem.len().is_multiple_of(16) {
            self.mem.push(0);
        }
        // A gap before each block catches writes just past the end of the one before.
        let addr = self.mem.len() + 16;
        self.mem.resize(addr + size, 0);
        self.heap.insert(addr, (size, true));
        addr
    }

    /// The OS memory calls on the interpreter's heap: a reservation is a zeroed block, a commit and an
    /// advice change nothing, a remap is a reallocation. The error values are those of the compiled code.
    #[inline(never)]
    fn os_op(&mut self, vals: &[Val], k: OsKind, v: [&Value; 3]) -> Result<Val, String> {
        let g = |x: &Value| vals[x.0 as usize];
        Ok(Val::int(self.os_call(k, g(v[0]), g(v[1]), g(v[2]))?))
    }

    #[inline(never)]
    fn os_call(&mut self, k: OsKind, a: Val, b: Val, c: Val) -> Result<i64, String> {
        const PAGE: i64 = 4096;
        let (a, b, c) = (
            a.signed(64) as i64,
            b.signed(64) as i64,
            c.signed(64) as i64,
        );
        let sized = |n: i64| n > 0 && n % PAGE == 0;
        let known = |s: &Self, p: i64| matches!(s.heap.get(&(p as usize)), Some((_, true)));
        // A commit or an advice may name any page-aligned range inside a reservation (as `mprotect` does).
        let inside = |s: &Self, p: i64, n: i64| {
            s.heap
                .range(..=p as usize)
                .next_back()
                .is_some_and(|(at, (size, live))| *live && p as usize + n as usize <= at + size)
        };
        Ok(match k {
            OsKind::Write
            | OsKind::Read
            | OsKind::Exit
            | OsKind::Argv
            | OsKind::Open
            | OsKind::Close
            | OsKind::Clock
            | OsKind::Fs
            | OsKind::Dents
            | OsKind::Random
            | OsKind::Sleep
            | OsKind::AtomicCas
            | OsKind::AtomicAdd
            | OsKind::AtomicSwap
            | OsKind::ThreadStart
            | OsKind::FutexWait
            | OsKind::FutexWake
            | OsKind::Io => return self.os_layer(k, a, b, c),
            OsKind::Reserve => {
                if !sized(a) {
                    OS_BAD
                } else if a > (1 << 32) || !self.fits(a as usize) {
                    OS_NOMEM
                } else {
                    // A reservation starts on a page.
                    while !(self.mem.len() + 16).is_multiple_of(PAGE as usize) {
                        self.mem.push(0);
                    }
                    let base = self.alloc(a as usize);
                    self.reserved.push(base);
                    base as i64
                }
            }
            // Nothing is resident in the interpreter's memory to give back, and it keeps no state words.
            OsKind::State => 0,
            OsKind::CpuBits => -1,
            // The interpreter has no system calls of its own to make.
            OsKind::Syscall | OsKind::StackSyscall => OS_FAIL,
            // Only a shared library has the lock.
            OsKind::LibraryEnter | OsKind::LibraryLeave | OsKind::CallbackLeave => 0,
            // The one thread's two words: a block made on the first call.
            OsKind::ThreadWord => {
                if self.thread_word == 0 {
                    self.thread_word = self.alloc(16);
                }
                self.thread_word as i64
            }
            OsKind::Commit | OsKind::AdviseNoHuge | OsKind::AdviseHuge | OsKind::Discard => {
                if !sized(b) || a % PAGE != 0 || a <= 0 || !inside(self, a, b) {
                    OS_BAD
                } else {
                    // Discarded pages read as zero.
                    if k == OsKind::Discard {
                        self.mem[a as usize..(a + b) as usize].fill(0);
                    }
                    0
                }
            }
            OsKind::Release => {
                if !sized(b) || !known(self, a) {
                    OS_BAD
                } else {
                    self.free(Val::Ptr(a as usize))?;
                    0
                }
            }
            OsKind::Remap => {
                if !sized(b) || !sized(c) || !known(self, a) {
                    OS_BAD
                } else if c > (1 << 32) || !self.fits(c as usize) {
                    OS_NOMEM
                } else {
                    while !(self.mem.len() + 16).is_multiple_of(PAGE as usize) {
                        self.mem.push(0);
                    }
                    let new = self.alloc(c as usize);
                    let keep = b.min(c) as usize;
                    self.mem.copy_within(a as usize..a as usize + keep, new);
                    self.free(Val::Ptr(a as usize))?;
                    new as i64
                }
            }
        })
    }

    fn free(&mut self, p: Val) -> Result<(), String> {
        let Val::Ptr(addr) = p else {
            return Err("freed a value that is not an address".to_string());
        };
        if addr == 0 {
            return Ok(());
        }
        match self.heap.get_mut(&addr) {
            Some((_, live)) if !*live => Err("freed memory twice".to_string()),
            Some((size, live)) => {
                *live = false;
                let (a, n) = (addr, *size);
                for b in &mut self.mem[a..a + n] {
                    *b = 0xDD;
                }
                Ok(())
            }
            None => Err("freed an address that was not allocated".to_string()),
        }
    }

    /// The interpreter's stand-in for the operating system layer (`OsKind::Write` and the others that talk to
    /// the process rather than to memory). Kept out of `exec`: its frame is on the stack of every interpreted
    /// call, and the stack depth is what a deeply recursive program runs out of first.
    #[inline(never)]
    fn os_layer(&mut self, k: OsKind, a: i64, b: i64, c: i64) -> Result<i64, String> {
        if self.sandbox.is_some() {
            // A list of what is allowed, so that an operation added later is refused until it is judged.
            match k {
                OsKind::Write
                | OsKind::Read
                | OsKind::Exit
                | OsKind::Argv
                | OsKind::Close
                | OsKind::Clock
                | OsKind::Random
                | OsKind::Io
                | OsKind::AtomicCas
                | OsKind::AtomicAdd
                | OsKind::AtomicSwap
                | OsKind::ThreadStart
                | OsKind::FutexWait
                | OsKind::FutexWake => {}
                OsKind::Sleep => self.flush_live(),
                _ => return Err("the sandbox does not allow this (files)".to_string()),
            }
        }
        Ok(match k {
            OsKind::Write => {
                let (p, n) = (b as usize, c.max(0) as usize);
                self.check(p, n)?;
                let bytes = self.mem[p..p + n].to_vec();
                match a {
                    1 => self.out.extend_from_slice(&bytes),
                    2 => self.os.err.extend_from_slice(&bytes),
                    _ => {
                        use std::io::Write;
                        let slot = (a - 3) as usize;
                        match self.os.files.get_mut(slot).and_then(|f| f.as_mut()) {
                            Some(f) if a >= 3 => {
                                return Ok(match f.write_all(&bytes) {
                                    Ok(()) => n as i64,
                                    Err(e) => -os_errno(&e),
                                })
                            }
                            _ => return Ok(-9),
                        }
                    }
                }
                self.flush_if_full();
                n as i64
            }
            OsKind::Read => {
                let (p, n) = (b as usize, c.max(0) as usize);
                self.check(p, n)?;
                if a >= 3 {
                    use std::io::Read;
                    let slot = (a - 3) as usize;
                    let Some(f) = self.os.files.get_mut(slot).and_then(|f| f.as_mut()) else {
                        return Ok(-9);
                    };
                    let mut chunk = vec![0u8; n];
                    return Ok(match f.read(&mut chunk) {
                        Ok(k) => {
                            self.mem[p..p + k].copy_from_slice(&chunk[..k]);
                            k as i64
                        }
                        Err(e) => -os_errno(&e),
                    });
                }
                if a != 0 {
                    return Ok(-9);
                }
                if self.os.live_stdin {
                    use std::io::Read;
                    let mut chunk = vec![0u8; n];
                    return Ok(match std::io::stdin().read(&mut chunk) {
                        Ok(k) => {
                            self.mem[p..p + k].copy_from_slice(&chunk[..k]);
                            k as i64
                        }
                        Err(e) => -os_errno(&e),
                    });
                }
                let left = self.os.stdin.len() - self.os.stdin_pos;
                let k = left.min(n);
                let from = self.os.stdin_pos;
                let chunk = self.os.stdin[from..from + k].to_vec();
                self.mem[p..p + k].copy_from_slice(&chunk);
                self.os.stdin_pos += k;
                k as i64
            }
            OsKind::Open => {
                let mut end = a as usize;
                while self.mem.get(end).is_some_and(|&b| b != 0) {
                    end += 1;
                }
                self.check(a as usize, end - a as usize + 1)?;
                let path = String::from_utf8_lossy(&self.mem[a as usize..end]).into_owned();
                let path = self.os.resolve(&path);
                // Mode 0, or the flag form asking for read access with neither create nor truncate.
                let reads = b == 0 || (b & 0x40 != 0 && (b >> 8) & (3 | 0x40 | 0x200 | 0x400) == 0);
                if self.read_only_files && !reads {
                    return Err(Self::no_writing());
                }
                let mut o = std::fs::OpenOptions::new();
                match b {
                    0 => o.read(true),
                    1 => o.write(true).create(true).truncate(true),
                    _ if b & 0x40 != 0 => {
                        // The flag form of `fs.openWith`: the Linux `open` flags are in bits 8 to 19.
                        let f = (b >> 8) & 0xFFF;
                        let access = f & 3;
                        o.read(access == 0 || access == 2)
                            .write(access == 1 || access == 2)
                            .append(f & 0x400 != 0)
                            .truncate(f & 0x200 != 0);
                        if f & 0x80 != 0 {
                            o.create_new(true)
                        } else {
                            o.create(f & 0x40 != 0)
                        }
                    }
                    _ => o.append(true).create(true),
                };
                // Windows opens a directory (to list it) only with `FILE_FLAG_BACKUP_SEMANTICS`.
                #[cfg(windows)]
                if b == 0 {
                    use std::os::windows::fs::OpenOptionsExt;
                    o.custom_flags(0x0200_0000);
                }
                match o.open(&path) {
                    Ok(f) => {
                        self.os.files.push(Some(f));
                        let fd = self.os.files.len() as i64 + 2;
                        if b == 0 && std::fs::metadata(&path).is_ok_and(|m| m.is_dir()) {
                            let mut entries = Vec::new();
                            if let Ok(rd) = std::fs::read_dir(&path) {
                                for e in rd.flatten() {
                                    let t = match e.file_type() {
                                        Ok(t) if t.is_dir() => 4,
                                        Ok(t) if t.is_file() => 8,
                                        Ok(t) if t.is_symlink() => 10,
                                        _ => 0,
                                    };
                                    entries.push((e.file_name().to_string_lossy().into_owned(), t));
                                }
                            }
                            // The system's two extra entries.
                            entries.push((".".to_string(), 4));
                            entries.push(("..".to_string(), 4));
                            self.os.dirs.insert(fd, (entries, 0));
                        }
                        fd
                    }
                    Err(e) => match e.kind() {
                        std::io::ErrorKind::NotFound => OS_NOENT,
                        std::io::ErrorKind::PermissionDenied => OS_ACCES,
                        _ => -os_errno(&e),
                    },
                }
            }
            OsKind::Close => match a - 3 {
                i if i >= 0 && (i as usize) < self.os.files.len() => {
                    self.os.dirs.remove(&a);
                    if self.os.files[i as usize].take().is_some() {
                        0
                    } else {
                        OS_BAD
                    }
                }
                _ => OS_BAD,
            },
            OsKind::Exit => {
                self.os.exit = Some(a as i32);
                return Err(EXIT.to_string());
            }
            OsKind::Clock => {
                let p = b as usize;
                self.check(p, 16)?;
                let now = match a {
                    0 => std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap_or_default(),
                    1 => {
                        // Measured from the first use, so the value is small and never goes back.
                        static START: std::sync::OnceLock<std::time::Instant> =
                            std::sync::OnceLock::new();
                        START.get_or_init(std::time::Instant::now).elapsed()
                    }
                    _ => return Ok(-2),
                };
                self.mem[p..p + 8].copy_from_slice(&(now.as_secs() as i64).to_le_bytes());
                self.mem[p + 8..p + 16].copy_from_slice(&(now.subsec_nanos() as i64).to_le_bytes());
                0
            }
            OsKind::AtomicCas | OsKind::AtomicAdd | OsKind::AtomicSwap => {
                let p = a as usize;
                self.check(p, 8)?;
                let old = i64::from_le_bytes(self.mem[p..p + 8].try_into().unwrap());
                let new = match k {
                    OsKind::AtomicCas => (old == b).then_some(c),
                    OsKind::AtomicAdd => Some(old.wrapping_add(b)),
                    _ => Some(b),
                };
                if let Some(n) = new {
                    self.mem[p..p + 8].copy_from_slice(&n.to_le_bytes());
                }
                old
            }
            // One task at a time here: no threads, a wait returns at once (the caller looks again), nobody to wake.
            OsKind::ThreadStart => OS_FAIL,
            OsKind::FutexWait | OsKind::FutexWake => 0,
            // (op, fd, arg): the calls on an open descriptor. The standard streams are pipes here: no seek, no
            // terminal, nothing to sync or cut.
            OsKind::Io => {
                use std::io::{Seek, SeekFrom};
                let file = (a >= 0 && b >= 3)
                    .then(|| self.os.files.get(b as usize - 3))
                    .flatten()
                    .and_then(|f| f.as_ref());
                match (a, file) {
                    (3, _) => 0,
                    (0..=2, None) if (0..=2).contains(&b) => -29, // ESPIPE
                    (4, None) if (0..=2).contains(&b) => 0,
                    (5, None) if (0..=2).contains(&b) => -22,
                    (0..=2, Some(mut f)) => {
                        let from = match a {
                            0 if c < 0 => return Ok(-22),
                            0 => SeekFrom::Start(c as u64),
                            1 => SeekFrom::Current(c),
                            _ => SeekFrom::End(c),
                        };
                        match f.seek(from) {
                            Ok(p) => p as i64,
                            Err(e) => -os_errno(&e),
                        }
                    }
                    (4, Some(f)) => match f.sync_all() {
                        Ok(()) => 0,
                        Err(e) => -os_errno(&e),
                    },
                    (5, Some(f)) => match if c < 0 {
                        Err(std::io::Error::from_raw_os_error(22))
                    } else {
                        f.set_len(c as u64)
                    } {
                        Ok(()) => 0,
                        Err(e) => -os_errno(&e),
                    },
                    _ => OS_BAD,
                }
            }
            OsKind::Sleep => {
                if a < 0 || !(0..1_000_000_000).contains(&b) {
                    return Ok(OS_BAD);
                }
                std::thread::sleep(std::time::Duration::new(a as u64, b as u32));
                0
            }
            OsKind::Fs if (20..=23).contains(&a) => return self.process_op(a, b, c),
            OsKind::Fs if (24..=26).contains(&a) => return self.signal_op(a, b, c),
            OsKind::Fs if (27..=31).contains(&a) => return self.file_op(a, b, c),
            OsKind::Fs => {
                // The calls that take no path: the current directory (6), the process id (8) and the system's
                // identification record, whose second field is the host name (9).
                if matches!(a, 6 | 8 | 9) {
                    return Ok(match a {
                        6 => {
                            let dir = match &self.os.cwd {
                                Some(d) => Ok(d.clone()),
                                None => std::env::current_dir(),
                            };
                            match dir {
                                Ok(d) => {
                                    let text = d.to_string_lossy().into_owned();
                                    let n = text.len();
                                    if (c as usize) < n + 1 {
                                        -34 // ERANGE
                                    } else {
                                        self.check(b as usize, n + 1)?;
                                        let p = b as usize;
                                        self.mem[p..p + n].copy_from_slice(text.as_bytes());
                                        self.mem[p + n] = 0;
                                        n as i64
                                    }
                                }
                                Err(e) => -os_errno(&e),
                            }
                        }
                        8 => i64::from(std::process::id()),
                        _ => {
                            self.check(b as usize, 390)?;
                            let name = std::fs::read_to_string("/proc/sys/kernel/hostname")
                                .map(|s| s.trim().to_string())
                                .or_else(|_| std::env::var("HOSTNAME"))
                                .unwrap_or_else(|_| "localhost".to_string());
                            let p = b as usize;
                            self.mem[p..p + 390].fill(0);
                            let n = name.len().min(64);
                            self.mem[p + 65..p + 65 + n].copy_from_slice(&name.as_bytes()[..n]);
                            0
                        }
                    });
                }
                let mut end = b as usize;
                while self.mem.get(end).is_some_and(|&x| x != 0) {
                    end += 1;
                }
                self.check(b as usize, end - b as usize + 1)?;
                let raw = String::from_utf8_lossy(&self.mem[b as usize..end]).into_owned();
                let path = self.os.resolve(&raw).to_string_lossy().into_owned();
                let fail = |e: std::io::Error| match e.kind() {
                    std::io::ErrorKind::NotFound => OS_NOENT,
                    std::io::ErrorKind::PermissionDenied => OS_ACCES,
                    _ => -os_errno(&e),
                };
                // Remove a file or directory, make a directory, rename, or make a link.
                if self.read_only_files && matches!(a, 1..=4 | 10 | 13) {
                    return Err(Self::no_writing());
                }
                let r = match a {
                    0 => std::fs::symlink_metadata(&path).map(|_| ()),
                    1 => std::fs::remove_file(&path),
                    2 => std::fs::remove_dir(&path),
                    3 => std::fs::create_dir(&path),
                    4 => {
                        let mut e2 = c as usize;
                        while self.mem.get(e2).is_some_and(|&x| x != 0) {
                            e2 += 1;
                        }
                        self.check(c as usize, e2 - c as usize + 1)?;
                        let to = String::from_utf8_lossy(&self.mem[c as usize..e2]).into_owned();
                        std::fs::rename(&path, self.os.resolve(&to))
                    }
                    // symlink(target = path, link = aux): the target text is stored as given, the link is a path.
                    10 | 13 => {
                        let mut e2 = c as usize;
                        while self.mem.get(e2).is_some_and(|&x| x != 0) {
                            e2 += 1;
                        }
                        self.check(c as usize, e2 - c as usize + 1)?;
                        let link = String::from_utf8_lossy(&self.mem[c as usize..e2]).into_owned();
                        let link = self.os.resolve(&link);
                        #[cfg(unix)]
                        let made = std::os::unix::fs::symlink(&raw, &link);
                        #[cfg(windows)]
                        let made = {
                            let dir = link
                                .parent()
                                .map(|d| d.join(&raw))
                                .is_some_and(|t| t.is_dir());
                            if dir {
                                std::os::windows::fs::symlink_dir(&raw, &link)
                            } else {
                                std::os::windows::fs::symlink_file(&raw, &link)
                            }
                        };
                        made
                    }
                    // readlink(path, aux = { buffer, size }): the link's text (cut at `size`); its length is the result.
                    11 => {
                        self.check(c as usize, 16)?;
                        let q = c as usize;
                        let buf =
                            i64::from_le_bytes(self.mem[q..q + 8].try_into().unwrap()) as usize;
                        let size = i64::from_le_bytes(self.mem[q + 8..q + 16].try_into().unwrap())
                            as usize;
                        match std::fs::read_link(&path) {
                            Ok(t) => {
                                let text = t.to_string_lossy().into_owned();
                                let n = text.len().min(size);
                                self.check(buf, n)?;
                                self.mem[buf..buf + n].copy_from_slice(&text.as_bytes()[..n]);
                                return Ok(n as i64);
                            }
                            Err(e) => Err(e),
                        }
                    }
                    // chdir: only the program's own idea of the current directory changes.
                    7 => std::fs::canonicalize(&path).and_then(|full| {
                        // Windows gives the `\\?\C:\...` form; the program should see the usual `C:\...`.
                        let full = match full.to_str().and_then(|t| t.strip_prefix(r"\\?\")) {
                            Some(plain) if !plain.starts_with("UNC\\") => {
                                std::path::PathBuf::from(plain)
                            }
                            _ => full,
                        };
                        if full.is_dir() {
                            self.os.cwd = Some(full);
                            Ok(())
                        } else {
                            Err(std::io::Error::from(std::io::ErrorKind::NotADirectory))
                        }
                    }),
                    5 => match std::fs::metadata(&path) {
                        Ok(m) => {
                            self.check(c as usize, 16)?;
                            let kind: i64 = if m.is_file() {
                                1
                            } else if m.is_dir() {
                                2
                            } else {
                                3
                            };
                            let p = c as usize;
                            self.mem[p..p + 8].copy_from_slice(&(m.len() as i64).to_le_bytes());
                            self.mem[p + 8..p + 16].copy_from_slice(&kind.to_le_bytes());
                            Ok(())
                        }
                        Err(e) => Err(e),
                    },
                    _ => return Ok(OS_BAD),
                };
                match r {
                    Ok(()) => 0,
                    Err(e) => fail(e),
                }
            }
            OsKind::Random => {
                use std::io::Read;
                let (p, n) = (a as usize, b);
                if !(1..=256).contains(&n) {
                    return Ok(OS_BAD);
                }
                self.check(p, n as usize)?;
                let mut buf = vec![0u8; n as usize];
                let got = match std::fs::File::open("/dev/urandom")
                    .and_then(|mut f| f.read_exact(&mut buf))
                {
                    Ok(()) => true,
                    // No `/dev/urandom` (Windows): the standard library's hasher keys come from the system.
                    Err(_) => {
                        use std::hash::{BuildHasher, Hasher};
                        for chunk in buf.chunks_mut(8) {
                            let w = std::collections::hash_map::RandomState::new()
                                .build_hasher()
                                .finish()
                                .to_le_bytes();
                            chunk.copy_from_slice(&w[..chunk.len()]);
                        }
                        true
                    }
                };
                if got {
                    self.mem[p..p + n as usize].copy_from_slice(&buf);
                    0
                } else {
                    OS_FAIL
                }
            }
            OsKind::Dents => {
                let (p, n) = (b as usize, c as usize);
                self.check(p, n)?;
                let Some((entries, at)) = self.os.dirs.get_mut(&a) else {
                    return Ok(OS_BAD);
                };
                let mut used = 0;
                while *at < entries.len() {
                    let (name, t) = &entries[*at];
                    let reclen = (19 + name.len() + 1).div_ceil(8) * 8;
                    if used + reclen > n {
                        if used == 0 {
                            return Ok(OS_BAD);
                        }
                        break;
                    }
                    let q = p + used;
                    self.mem[q..q + reclen].fill(0);
                    self.mem[q..q + 8].copy_from_slice(&(*at as u64 + 1).to_le_bytes());
                    self.mem[q + 8..q + 16].copy_from_slice(&((*at as u64) + 1).to_le_bytes());
                    self.mem[q + 16..q + 18].copy_from_slice(&(reclen as u16).to_le_bytes());
                    self.mem[q + 18] = *t;
                    self.mem[q + 19..q + 19 + name.len()].copy_from_slice(name.as_bytes());
                    used += reclen;
                    *at += 1;
                }
                used as i64
            }
            OsKind::Argv => {
                if self.os.block == 0 {
                    let (argv, env) = (self.os.argv.clone(), self.os.env.clone());
                    // macOS puts `executable_path=` behind the environment; `std.os` reads it there.
                    let exe = std::env::current_exe()
                        .map(|p| format!("executable_path={}", p.display()))
                        .unwrap_or_default();
                    let words = 1 + argv.len() + 1 + env.len() + 1 + 2;
                    let text: usize = argv.iter().chain(&env).map(|s| s.len() + 1).sum();
                    let text = text + exe.len() + 1;
                    let base = self.alloc(words * 8 + text);
                    let mut at = base + words * 8;
                    let mut put = |m: &mut Self, slot: usize, s: &str| {
                        m.mem[slot..slot + 8].copy_from_slice(&(at as u64).to_le_bytes());
                        m.mem[at..at + s.len()].copy_from_slice(s.as_bytes());
                        at += s.len() + 1;
                    };
                    self.mem[base..base + 8].copy_from_slice(&(argv.len() as u64).to_le_bytes());
                    for (i, s) in argv.iter().enumerate() {
                        put(self, base + 8 * (1 + i), s);
                    }
                    for (i, s) in env.iter().enumerate() {
                        put(self, base + 8 * (2 + argv.len() + i), s);
                    }
                    put(self, base + 8 * (3 + argv.len() + env.len()), &exe);
                    self.os.block = base;
                }
                self.os.block as i64
            }
            _ => unreachable!("a memory call"),
        })
    }

    fn exec<const DBG: bool>(&mut self, f: &Func, vals: &[Val], op: &Op) -> Result<Val, String> {
        let get = |v: &Value| vals[v.0 as usize];
        let ty = |v: &Value| f.ty(*v);
        let addr = |v: &Val| -> Result<usize, String> {
            match v {
                Val::Ptr(p) => Ok(*p),
                Val::Int(p) => Ok(*p as usize),
                _ => Err("expected an address".to_string()),
            }
        };
        Ok(match op {
            Op::Const(t, c) => match c {
                Const::Int(n) => Val::Int(mask(*n as u128, bits_of(*t))),
                Const::Float(x) => Val::Float(round_to(*t, *x)),
                Const::Bool(b) => Val::Bool(*b),
            },
            Op::Bin(o, a, b) => {
                if matches!(o, BinOp::Div | BinOp::Rem | BinOp::UDiv | BinOp::URem) {
                    self.seen(get(a).signed(64) as u64);
                    self.seen(get(b).signed(64) as u64);
                }
                bin(*o, get(a), get(b), ty(a))?
            }
            Op::Checked(o, signed, a, b) => checked(*o, *signed, get(a), get(b), bits_of(ty(a)))?,
            Op::CheckedIf(o, signed, test, a, b) => {
                let stops = match test {
                    Test::Bool(c, when) => get(c) == Val::Bool(*when),
                    Test::Cmp(o, x, y) => cmp(*o, get(x), get(y), bits_of(ty(x))),
                };
                if stops {
                    checked(*o, *signed, get(a), get(b), bits_of(ty(a)))?
                } else {
                    bin(*o, get(a), get(b), ty(a))?
                }
            }
            Op::Select(c, a, b) => match get(c) {
                Val::Bool(true) => get(a),
                _ => get(b),
            },
            Op::Cmp(o, a, b) => Val::Bool(cmp(*o, get(a), get(b), bits_of(ty(a)))),
            Op::Fma(a, b, c) => match (get(a), get(b), get(c)) {
                (Val::Float(x), Val::Float(y), Val::Float(z)) => {
                    Val::Float(if ty(a) == IrTy::F32 {
                        (x as f32).mul_add(y as f32, z as f32) as f64
                    } else {
                        x.mul_add(y, z)
                    })
                }
                (other, ..) => other,
            },
            Op::Neg(a) => match get(a) {
                Val::Float(x) => Val::Float(-x),
                Val::Int(n) => Val::Int(mask(0u128.wrapping_sub(n), bits_of(ty(a)))),
                other => other,
            },
            Op::FUn(o, a) => match get(a) {
                Val::Float(x) => Val::Float(if ty(a) == IrTy::F32 {
                    o.apply(x as f32 as f64) as f32 as f64
                } else {
                    o.apply(x)
                }),
                other => other,
            },
            Op::Bits(o, a) => match get(a) {
                Val::Int(x) => Val::Int(u128::from(o.apply(x as u64))),
                other => other,
            },
            Op::Not(a) => match get(a) {
                Val::Bool(b) => Val::Bool(!b),
                Val::Int(n) => Val::Int(mask(!n, bits_of(ty(a)))),
                other => other,
            },
            Op::VUn(o, a) => {
                let lanes = |v: Val| match v {
                    Val::Vec(l) => l,
                    _ => [0, 0],
                };
                let int = |v: Val| match v {
                    Val::Int(n) => n as u64,
                    _ => 0,
                };
                match o {
                    VUn::Splat => Val::Vec([int(get(a)); 2]),
                    VUn::Shl(k) => {
                        let l = lanes(get(a));
                        Val::Vec([l[0] << k, l[1] << k])
                    }
                    VUn::UShr(k) => {
                        let l = lanes(get(a));
                        Val::Vec([l[0] >> k, l[1] >> k])
                    }
                    VUn::ReduceAdd => {
                        let l = lanes(get(a));
                        Val::Int(l[0].wrapping_add(l[1]) as u128)
                    }
                }
            }
            // Only `--cpu=x86-64-v3` builds make it, and the command line keeps that from the interpreter.
            Op::VecWide(..) => return Err("a 32-byte vector operation".to_string()),
            Op::VBin(o, a, b) => {
                let (x, y) = (get(a), get(b));
                if let VBin::Build = o {
                    let int = |v: Val| match v {
                        Val::Int(n) => n as u64,
                        _ => 0,
                    };
                    Val::Vec([int(x), int(y)])
                } else {
                    let (Val::Vec(x), Val::Vec(y)) = (x, y) else {
                        return Err(
                            "a vector operation read a value that is not a vector".to_string()
                        );
                    };
                    Val::Vec(o.eval(x, y))
                }
            }
            Op::Cast(k, a, to) => cast(*k, get(a), bits_of(ty(a)), *to),
            Op::Call(callee, args) => {
                if let Some(calls) = &mut self.calls {
                    *calls
                        .entry((f as *const Func as usize, callee.0))
                        .or_insert(0) += 1;
                }
                let argv: Vec<Val> = args.iter().map(get).collect();
                (if DBG {
                    self.call_watched(callee.0 as usize, &argv)
                } else {
                    self.call(callee.0 as usize, &argv)
                })?
            }
            Op::CallPtr(_, _, fptr, args) => {
                let a = addr(&get(fptr))?;
                if a < FUNC_BASE || a - FUNC_BASE >= self.m.funcs.len() {
                    return Err("called a bad function address".to_string());
                }
                let argv: Vec<Val> = args.iter().map(get).collect();
                (if DBG {
                    self.call_watched(a - FUNC_BASE, &argv)
                } else {
                    self.call(a - FUNC_BASE, &argv)
                })?
            }
            Op::FuncAddr(fid) => Val::Ptr(FUNC_BASE + fid.0 as usize),
            Op::DataAddr(i) => Val::Ptr(self.data_at[*i as usize]),
            Op::Slot(size, align) => {
                let align = (*align as usize).max(1);
                let at = self.sp.div_ceil(align) * align;
                let end = at + *size as usize;
                if end > self.stack_hi {
                    return Err("the stack is full".to_string());
                }
                for b in &mut self.mem[at..end] {
                    *b = 0;
                }
                self.sp = end;
                Val::Ptr(at)
            }
            Op::PtrAdd(p, n) => {
                let base = addr(&get(p))? as i128;
                let off = get(n).signed(64);
                Val::Ptr((base + off) as usize)
            }
            Op::MemCopy(d, s, n) => {
                let (d, s) = (addr(&get(d))?, addr(&get(s))?);
                let n = get(n).signed(64) as usize;
                self.seen(d as u64);
                self.seen(s as u64);
                self.seen(n as u64);
                // Copying nothing touches nothing: cloning an empty list copies from and to null.
                if n > 0 {
                    self.check(d, n)?;
                    self.check(s, n)?;
                    self.mem.copy_within(s..s + n, d);
                }
                Val::Unit
            }
            Op::Alloc(n) => {
                let n = get(n).signed(64);
                if !(0..=(1 << 32)).contains(&n) {
                    return Err("allocated a bad size".to_string());
                }
                if !self.fits(n as usize) {
                    return Err("out of memory".to_string());
                }
                Val::Ptr(self.alloc(n as usize))
            }
            Op::Free(p, _) => {
                self.free(get(p))?;
                Val::Unit
            }
            Op::CtxInit(base, size, code, env) => self.ctx_init(
                addr(&get(base))?,
                get(size).signed(64) as i64,
                addr(&get(code))?,
                get(env),
            )?,
            Op::Os(k, a, b, c) => self.os_op(vals, *k, [a, b, c])?,
            Op::Asm(..) => return Err(asm_refused()),
            Op::CallForeign(id, _) | Op::ForeignAddr(id) => return Err(self.foreign_refused(*id)),
            Op::CtxSwitch(save, to) => {
                self.ctx_switch(addr(&get(save))?, addr(&get(to))?)?;
                Val::Unit
            }
            Op::Realloc(p, n) => {
                let n = get(n).signed(64);
                if !(0..=(1 << 32)).contains(&n) {
                    return Err("allocated a bad size".to_string());
                }
                let old = get(p);
                if !self.fits(n as usize) {
                    return Err("out of memory".to_string());
                }
                let new = self.alloc(n as usize);
                if let Val::Ptr(a) = old {
                    if a != 0 {
                        match self.heap.get(&a) {
                            Some((size, true)) => {
                                let keep = (*size).min(n as usize);
                                self.mem.copy_within(a..a + keep, new);
                            }
                            _ => return Err("reallocated memory that is not live".to_string()),
                        }
                    }
                }
                self.free(old)?;
                Val::Ptr(new)
            }
            Op::Load(t, p) => {
                let a = addr(&get(p))?;
                self.seen(a as u64);
                self.read(*t, a)?
            }
            Op::ScanSet(p, t) => {
                let (a, t) = (addr(&get(p))?, addr(&get(t))?);
                self.check(a, 19)?;
                self.check(t, 128)?;
                let m = &self.mem;
                let at = (0..16).find(|&i| {
                    let groups = (0..4).fold(!0u8, |g, k| {
                        let b = usize::from(m[a + i + k]);
                        g & m[t + 32 * k + b % 16] & m[t + 32 * k + 16 + b / 16]
                    });
                    groups != 0
                });
                Val::Int(at.unwrap_or(16) as _)
            }
            Op::Scan(kind, p) => {
                let a = addr(&get(p))?;
                self.check(a, 16)?;
                let at = self.mem[a..a + 16].iter().position(|&b| kind.picks(b));
                Val::Int(at.unwrap_or(16) as _)
            }
            Op::Store(p, x) => {
                let a = addr(&get(p))?;
                self.seen(a as u64);
                let t = ty(x);
                self.write(a, t, get(x))?;
                Val::Unit
            }
            Op::Print(p, n) => {
                let (a, n) = (addr(&get(p))?, get(n).signed(64) as usize);
                self.check(a, n)?;
                let bytes = self.mem[a..a + n].to_vec();
                self.out.extend_from_slice(&bytes);
                self.flush_if_full();
                Val::Unit
            }
        })
    }
}

fn enter(f: &Func, vals: &mut [Val], t: &Target) -> usize {
    let args: Vec<Val> = t.args.iter().map(|a| vals[a.0 as usize]).collect();
    for (p, a) in f.blocks[t.block.0 as usize].params.iter().zip(args) {
        vals[p.0 as usize] = a;
    }
    t.block.0 as usize
}

/// `add`, `sub` or `mul` that stops on overflow.
fn checked(o: BinOp, signed: bool, x: Val, y: Val, bits: u32) -> Result<Val, String> {
    let (Val::Int(xu), Val::Int(yu)) = (x, y) else {
        return Err("checked arithmetic needs integers".to_string());
    };
    let (lo, hi, xv, yv): (i128, i128, i128, i128) = if signed {
        (
            -(1i128 << (bits - 1)),
            (1i128 << (bits - 1)) - 1,
            sign_extend(xu, bits),
            sign_extend(yu, bits),
        )
    } else {
        (0, (1i128 << bits.min(126)) - 1, xu as i128, yu as i128)
    };
    let r = match o {
        BinOp::Add => xv.checked_add(yv),
        BinOp::Sub => xv.checked_sub(yv),
        _ => xv.checked_mul(yv),
    };
    match r {
        Some(r) if r >= lo && r <= hi => Ok(Val::Int(mask(r as u128, bits))),
        _ => Err("arithmetic overflow".to_string()),
    }
}

/// The value of a pure operation on known operands, for the optimiser: `None` when the operation
/// would stop, is not pure, or its operands are not all known integers or booleans.
pub(crate) fn fold(op: &Op, f: &Func, get: &dyn Fn(Value) -> Option<Val>) -> Option<Val> {
    let known = |v: &Value| get(*v).filter(|x| matches!(x, Val::Int(_) | Val::Bool(_)));
    let r = match op {
        Op::Const(t, c) => match c {
            Const::Int(n) => Val::Int(mask(*n as u128, bits_of(*t))),
            Const::Bool(b) => Val::Bool(*b),
            Const::Float(_) => return None,
        },
        Op::Bin(o, a, b) => bin(*o, known(a)?, known(b)?, f.ty(*a)).ok()?,
        Op::Checked(o, signed, a, b) => {
            checked(*o, *signed, known(a)?, known(b)?, bits_of(f.ty(*a))).ok()?
        }
        Op::Select(c, a, b) => match known(c)? {
            Val::Bool(true) => known(a)?,
            _ => known(b)?,
        },
        Op::Cmp(o, a, b) => Val::Bool(cmp(*o, known(a)?, known(b)?, bits_of(f.ty(*a)))),
        Op::Neg(a) => match known(a)? {
            Val::Int(n) => Val::Int(mask(0u128.wrapping_sub(n), bits_of(f.ty(*a)))),
            _ => return None,
        },
        Op::Not(a) => match known(a)? {
            Val::Bool(b) => Val::Bool(!b),
            Val::Int(n) => Val::Int(mask(!n, bits_of(f.ty(*a)))),
            _ => return None,
        },
        Op::Cast(k, a, to) if !matches!(k, CastKind::PtrToInt | CastKind::IntToPtr) => {
            let v = cast(*k, known(a)?, bits_of(f.ty(*a)), *to);
            matches!(v, Val::Int(_) | Val::Bool(_)).then_some(v)?
        }
        _ => return None,
    };
    Some(r)
}

fn bin(o: BinOp, a: Val, b: Val, t: IrTy) -> Result<Val, String> {
    let bits = bits_of(t);
    match (a, b) {
        (Val::Int(x), Val::Int(y)) => {
            let (sx, sy) = (sign_extend(x, bits), sign_extend(y, bits));
            let r: u128 = match o {
                BinOp::Add => x.wrapping_add(y),
                BinOp::Sub => x.wrapping_sub(y),
                BinOp::Mul => x.wrapping_mul(y),
                BinOp::Div | BinOp::Rem | BinOp::UDiv | BinOp::URem if y == 0 => {
                    return Err("division by zero".to_string())
                }
                BinOp::Div => sx.wrapping_div(sy) as u128,
                BinOp::Rem => sx.wrapping_rem(sy) as u128,
                BinOp::UDiv => x / y,
                BinOp::URem => x % y,
                BinOp::MulHi if bits <= 64 => ((sx * sy) >> bits) as u128,
                BinOp::UMulHi if bits <= 64 => (x * y) >> bits,
                BinOp::MulHi | BinOp::UMulHi => {
                    return Err("mulhi needs 64 bits or fewer".to_string())
                }
                BinOp::And => x & y,
                BinOp::Or => x | y,
                BinOp::Xor => x ^ y,
                BinOp::Shl | BinOp::Shr | BinOp::UShr if y >= bits as u128 => {
                    return Err("shifted by the width or more".to_string())
                }
                BinOp::Shl => x << y,
                BinOp::Shr => (sx >> y) as u128,
                BinOp::UShr => x >> y,
            };
            Ok(Val::Int(mask(r, bits)))
        }
        (Val::Float(x), Val::Float(y)) => Ok(Val::Float(round_to(
            t,
            match o {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::Div => x / y,
                BinOp::Rem => x % y,
                _ => return Err("not a float operation".to_string()),
            },
        ))),
        _ => Err("operands do not match".to_string()),
    }
}

fn cmp(o: CmpOp, a: Val, b: Val, bits: u32) -> bool {
    match (a, b) {
        (Val::Int(x), Val::Int(y)) => {
            let (sx, sy) = (sign_extend(x, bits), sign_extend(y, bits));
            match o {
                CmpOp::Eq => x == y,
                CmpOp::Ne => x != y,
                CmpOp::Lt => sx < sy,
                CmpOp::Le => sx <= sy,
                CmpOp::Gt => sx > sy,
                CmpOp::Ge => sx >= sy,
                CmpOp::ULt => x < y,
                CmpOp::ULe => x <= y,
                CmpOp::UGt => x > y,
                CmpOp::UGe => x >= y,
            }
        }
        (Val::Float(x), Val::Float(y)) => match o {
            CmpOp::Eq => x == y,
            CmpOp::Ne => x != y,
            CmpOp::Lt | CmpOp::ULt => x < y,
            CmpOp::Le | CmpOp::ULe => x <= y,
            CmpOp::Gt | CmpOp::UGt => x > y,
            CmpOp::Ge | CmpOp::UGe => x >= y,
        },
        (Val::Ptr(x), Val::Ptr(y)) => match o {
            CmpOp::Eq => x == y,
            CmpOp::Ne => x != y,
            CmpOp::Lt | CmpOp::ULt => x < y,
            CmpOp::Le | CmpOp::ULe => x <= y,
            CmpOp::Gt | CmpOp::UGt => x > y,
            CmpOp::Ge | CmpOp::UGe => x >= y,
        },
        _ => match o {
            CmpOp::Eq => a == b,
            CmpOp::Ne => a != b,
            _ => false,
        },
    }
}

/// A `float32` value is held as an `f64` and rounded to single precision after every operation.
fn round_to(t: IrTy, x: f64) -> f64 {
    if t == IrTy::F32 {
        x as f32 as f64
    } else {
        x
    }
}

/// Float to integer like Rust's `as i64`: truncates, saturates, NaN becomes 0. A narrower target
/// then keeps the low bits of that result (the lowering only converts to 64 bits).
fn float_to_int(x: f64, bits: u32) -> u128 {
    mask(x as i64 as i128 as u128, bits)
}

fn cast(k: CastKind, v: Val, from_bits: u32, to: IrTy) -> Val {
    let tb = bits_of(to);
    match (k, v) {
        (CastKind::ZExt, Val::Int(n)) | (CastKind::Trunc, Val::Int(n)) => Val::Int(mask(n, tb)),
        (CastKind::SExt, Val::Int(n)) => Val::Int(mask(sign_extend(n, from_bits) as u128, tb)),
        (CastKind::IntToFloat, Val::Int(n)) => {
            let i = sign_extend(n, from_bits);
            Val::Float(match to {
                // One rounding straight from the integer, not through `f64`.
                IrTy::F32 => i as f32 as f64,
                _ => i as f64,
            })
        }
        (CastKind::FloatToInt, Val::Float(x)) => Val::Int(float_to_int(x, tb)),
        (CastKind::FloatResize, Val::Float(x)) => Val::Float(round_to(to, x)),
        (CastKind::PtrToInt, Val::Ptr(i)) => Val::Int(i as u128),
        (CastKind::IntToPtr, Val::Int(n)) => Val::Ptr(n as usize),
        (_, other) => other,
    }
}

/// The error for an `asm` block, which only a processor can run.
#[inline(never)]
fn asm_refused() -> String {
    "`asm` needs native code (build native code: drop `--interp`)".to_string()
}
