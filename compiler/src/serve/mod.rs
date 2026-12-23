//! `pelago serve`: a process that stays up and runs compile requests without their start-up cost.
//!
//! Requests arrive on standard input and answers leave on standard output, one JSON object per line.
//! There is no socket and no port, so only the program that started the server can use it, and it is
//! the same on Linux, macOS and Windows.
//!
//! ```text
//! -> {"id":1,"args":["run","hello.pel"],"cwd":"/work","stdin":"","timeout_ms":5000}
//! <- {"id":1,"status":0,"stdout":"hello\n","stderr":"","ms":41,"timed_out":false,"truncated":false}
//! ```
//!
//! `args` is what would follow `pelago` on a command line: `check`, `ir`, `build`, `run` or `test`.
//! `cwd`, `stdin` and `timeout_ms` may be left out. A request that cannot be served is answered with
//! `{"id":…,"error":"…"}`. The server ends when its input ends.
//!
//! The commands end their process to report a result, and `run` turns the process into the program.
//! So the server does not run them itself: it keeps a spare **worker**, a `pelago` that has already
//! loaded the core library and waits for one job. The job goes to the spare, and the next spare
//! starts loading while the job runs. A program that crashes takes only its worker with it, and no
//! request sees what an earlier one did.

use crate::lsp::json::{num, obj, text, Json};
use crate::package::Program;
use std::cell::RefCell;
use std::io::{BufRead, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// The most bytes kept of each output stream of one request.
const MAX_OUTPUT: usize = 8 << 20;

const COMMANDS: [&str; 5] = ["check", "ir", "build", "run", "test"];

static IN_WORKER: AtomicBool = AtomicBool::new(false);

thread_local! {
    static WARM: RefCell<Option<Program>> = const { RefCell::new(None) };
}

/// Whether this process is a worker. A worker compiles itself: handing over to `pelagoc` would
/// start a cold process.
pub fn in_worker() -> bool {
    IN_WORKER.load(Ordering::Relaxed)
}

/// A program with the core library loaded: the one a worker made before its job came, else a new one.
pub fn program_with_core() -> Program {
    WARM.with(|w| w.borrow_mut().take())
        .unwrap_or_else(Program::with_core)
}

/// The worker's side: loads the core, waits for the job and returns its command line. `None` when
/// the server went away without one.
pub fn worker_job() -> Option<Vec<String>> {
    IN_WORKER.store(true, Ordering::Relaxed);
    WARM.with(|w| *w.borrow_mut() = Some(crate::warm::prepare()));
    let job = Json::parse(&read_job_line()?).ok()?;
    if let Some(dir) = job.get("cwd").and_then(Json::str) {
        if let Err(e) = std::env::set_current_dir(dir) {
            eprintln!("pelago: cannot work in `{dir}`: {e}");
            std::process::exit(2);
        }
    }
    let args = job.get("args")?.arr()?;
    args.iter().map(|a| a.str().map(str::to_string)).collect()
}

/// Reads the first line of standard input byte by byte, past no buffer: what follows it belongs to
/// the program that `run` starts, which reads the descriptor itself.
fn read_job_line() -> Option<String> {
    #[cfg(unix)]
    let mut input = {
        use std::os::fd::AsFd;
        std::fs::File::from(std::io::stdin().as_fd().try_clone_to_owned().ok()?)
    };
    #[cfg(windows)]
    let mut input = {
        use std::os::windows::io::AsHandle;
        std::fs::File::from(std::io::stdin().as_handle().try_clone_to_owned().ok()?)
    };
    let mut line = Vec::new();
    let mut byte = [0u8];
    loop {
        match input.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => return String::from_utf8(line).ok(),
            Ok(1) => line.push(byte[0]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            _ => return None,
        }
    }
}

struct Request {
    args: Vec<String>,
    cwd: Option<String>,
    stdin: String,
    timeout: Option<Duration>,
}

fn request(json: &Json) -> Result<Request, String> {
    let args = json
        .get("args")
        .and_then(Json::arr)
        .ok_or("`args` must be a list of strings")?
        .iter()
        .map(|a| a.str().map(str::to_string))
        .collect::<Option<Vec<_>>>()
        .ok_or("`args` must be a list of strings")?;
    match args.first() {
        Some(cmd) if COMMANDS.contains(&cmd.as_str()) => {}
        _ => return Err(format!("`args` must start with {}", COMMANDS.join(", "))),
    }
    let string = |key: &str| match json.get(key) {
        None => Ok(None),
        Some(v) => match v.str() {
            Some(s) => Ok(Some(s.to_string())),
            None => Err(format!("`{key}` must be a string")),
        },
    };
    let timeout = match json.get("timeout_ms") {
        None => None,
        Some(v) => match v.int() {
            Some(ms) if ms > 0 => Some(Duration::from_millis(ms as u64)),
            _ => return Err("`timeout_ms` must be a whole number above zero".to_string()),
        },
    };
    Ok(Request {
        args,
        cwd: string("cwd")?,
        stdin: string("stdin")?.unwrap_or_default(),
        timeout,
    })
}

/// Serves until standard input ends.
pub fn serve() -> i32 {
    let mut spare = spawn_worker().ok();
    let mut out = std::io::stdout().lock();
    for line in std::io::stdin().lock().lines() {
        let Ok(line) = line else {
            break;
        };
        if line.trim().is_empty() {
            continue;
        }
        let parsed = Json::parse(&line);
        let id = parsed
            .as_ref()
            .ok()
            .and_then(|j| j.get("id"))
            .cloned()
            .unwrap_or(Json::Null);
        let answer = match parsed.and_then(|j| request(&j)) {
            Ok(r) => run(&mut spare, &r),
            Err(e) => Err(e),
        };
        let answer = match answer {
            Ok(mut fields) => {
                fields.insert(0, ("id", id));
                obj(fields)
            }
            Err(e) => obj(vec![("id", id), ("error", text(e))]),
        };
        if writeln!(out, "{}", answer.dump())
            .and_then(|()| out.flush())
            .is_err()
        {
            break;
        }
    }
    if let Some(mut child) = spare {
        let _ = child.kill();
        let _ = child.wait();
    }
    0
}

fn spawn_worker() -> std::io::Result<Child> {
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["serve", "--worker"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // A group of its own, so that a timeout also ends what the job started.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    command.spawn()
}

/// Gives the job to the spare worker (starting one if there is none or it has died), starts the
/// next spare and waits for the job.
fn run(spare: &mut Option<Child>, r: &Request) -> Result<Vec<(&'static str, Json)>, String> {
    let start = Instant::now();
    let mut job = vec![("args", Json::Arr(r.args.iter().map(text).collect()))];
    if let Some(dir) = &r.cwd {
        job.push(("cwd", text(dir)));
    }
    let job = obj(job).dump() + "\n";
    let child = match spare.take() {
        Some(mut c) => match c.try_wait() {
            Ok(None) => Some(c),
            _ => None,
        },
        None => None,
    };
    let mut child = match child {
        Some(c) => c,
        None => spawn_worker().map_err(|e| format!("cannot start a worker: {e}"))?,
    };
    let mut input = child.stdin.take().ok_or("the worker has no input")?;
    let stdout = child.stdout.take().map(collect);
    let stderr = child.stderr.take().map(collect);
    let stdin = r.stdin.clone();
    // On a thread: a program that does not read its input must not stop the server.
    std::thread::spawn(move || {
        let _ = input
            .write_all(job.as_bytes())
            .and_then(|()| input.write_all(stdin.as_bytes()));
    });
    *spare = spawn_worker().ok();

    let mut timed_out = false;
    let mut pause = Duration::from_micros(100);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for the worker: {e}")),
        }
        if r.timeout.is_some_and(|t| start.elapsed() >= t) {
            timed_out = true;
            kill_tree(&mut child);
            break child
                .wait()
                .map_err(|e| format!("cannot wait for the worker: {e}"))?;
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(2));
    };
    let (stdout, cut_out) = stdout.map(Stream::finish).unwrap_or_default();
    let (stderr, cut_err) = stderr.map(Stream::finish).unwrap_or_default();
    let code = status.code();
    #[cfg(unix)]
    let code =
        code.or_else(|| std::os::unix::process::ExitStatusExt::signal(&status).map(|s| 128 + s));
    Ok(vec![
        (
            "status",
            match code {
                Some(c) if !timed_out => num(c),
                _ => Json::Null,
            },
        ),
        ("stdout", text(stdout)),
        ("stderr", text(stderr)),
        ("ms", num(start.elapsed().as_millis() as f64)),
        ("timed_out", Json::Bool(timed_out)),
        ("truncated", Json::Bool(cut_out || cut_err)),
    ])
}

fn kill_tree(child: &mut Child) {
    #[cfg(unix)]
    {
        extern "C" {
            fn kill(pid: i32, signal: i32) -> i32;
        }
        // SAFETY: `kill` takes two numbers. The worker leads its own group and has not been waited
        // for, so the number is still its group's.
        unsafe { kill(-(child.id() as i32), 9) };
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/T", "/F", "/PID", &child.id().to_string()])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    let _ = child.kill();
}

/// One output stream of a worker, read on a thread.
struct Stream {
    kept: Arc<Mutex<(Vec<u8>, bool)>>,
    reader: std::thread::JoinHandle<()>,
}

fn collect(mut from: impl Read + Send + 'static) -> Stream {
    let kept = Arc::new(Mutex::new((Vec::new(), false)));
    let into = kept.clone();
    let reader = std::thread::spawn(move || {
        let mut piece = [0u8; 16 << 10];
        while let Ok(n @ 1..) = from.read(&mut piece) {
            let Ok(mut kept) = into.lock() else {
                return;
            };
            let room = n.min(MAX_OUTPUT - kept.0.len());
            kept.0.extend_from_slice(&piece[..room]);
            kept.1 |= room < n;
        }
    });
    Stream { kept, reader }
}

impl Stream {
    /// What was written, and whether some of it was dropped. A process that the job left behind can
    /// hold the pipe open, so the wait for its end is short.
    fn finish(self) -> (String, bool) {
        let deadline = Instant::now() + Duration::from_millis(500);
        while !self.reader.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_micros(100));
        }
        match self.kept.lock() {
            Ok(kept) => (String::from_utf8_lossy(&kept.0).into_owned(), kept.1),
            Err(_) => (String::new(), true),
        }
    }
}
