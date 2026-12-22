//! Runs a program in a child process of its own and reports what happened as data: the bytes it wrote
//! to standard output and error, how it ended, and how long it took.
//!
//! This is the interface for code under test (a script, a test runner, an AI loop): the program cannot
//! corrupt or end the compiler, a crash is a [`Status`] and not a dead host, and the limits are the
//! operating system's (wall clock, CPU time, address space, output size). The image is mapped here, in
//! the parent, before the fork, so the child does nothing but connect its streams and jump to the entry:
//! no allocation and no lock between `fork` and the program, which is what makes forking from a process
//! with other threads safe.
//!
//! On Linux the program is loaded into this process and forked (`outcome_fork.rs`); on every host a built
//! executable can be run as a child ([`run_exe`]).

const SIGKILL: i32 = 9;

#[cfg(target_os = "linux")]
pub use super::outcome_fork::{run_captured, run_entry, run_entry_with};

/// What the operating system is asked to enforce. `None` means no limit of that kind.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Wall-clock time in milliseconds; the child is killed when it runs out.
    pub wall_ms: Option<u64>,
    /// CPU time in seconds (`RLIMIT_CPU`).
    pub cpu_secs: Option<u64>,
    /// Address space in bytes (`RLIMIT_AS`). The program's allocator reserves a large region and
    /// shrinks it until the system agrees, so this works as a memory cap.
    pub address_space: Option<u64>,
    /// Bytes of output (both streams together) before the child is killed.
    pub max_output: usize,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            wall_ms: Some(10_000),
            cpu_secs: None,
            address_space: None,
            max_output: 16 << 20,
        }
    }
}

/// How the program ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// `exit` with this status (a stop is status 1, a leak 3).
    Exited(i32),
    /// Ended by a signal the program did not handle (for example 9 after the limits killed it).
    Signaled(i32),
    /// Killed because the wall-clock limit passed.
    TimedOut,
    /// Killed because it wrote more than `max_output` bytes.
    OutputLimit,
}

#[derive(Clone, Debug)]
pub struct Outcome {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub status: Status,
    pub millis: u64,
}

impl Outcome {
    /// The outcome as a JSON object: `status`, `code`, `signal`, `stdout`, `stderr`, `millis`.
    pub fn to_json(&self) -> String {
        let (status, code, signal) = match self.status {
            Status::Exited(c) => ("exited", c, 0),
            Status::Signaled(s) => ("signaled", 0, s),
            Status::TimedOut => ("timed_out", 0, SIGKILL),
            Status::OutputLimit => ("output_limit", 0, SIGKILL),
        };
        format!(
            "{{\"status\":\"{status}\",\"code\":{code},\"signal\":{signal},\"stdout\":{},\"stderr\":{},\"millis\":{}}}",
            json_string(&self.stdout),
            json_string(&self.stderr),
            self.millis
        )
    }
}

fn json_string(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Runs the built executable at `path` as a child process and reports what happened. Works on every host:
/// the wall-clock and output limits are enforced here (the child is killed), CPU time and memory by the
/// system where it has a way (resource limits on Unix, a job object on Windows).
pub fn run_exe(
    path: &std::path::Path,
    args: &[String],
    limits: &Limits,
) -> Result<Outcome, String> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    let mut cmd = Command::new(path);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    limits_for_child(&mut cmd, limits);
    let started = Instant::now();
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start the program: {e}"))?;
    #[cfg(windows)]
    let _job = windows_job::confine(&child, limits);
    let total = Arc::new(AtomicUsize::new(0));
    let mut readers = Vec::new();
    let mut streams: Vec<Arc<Mutex<Vec<u8>>>> = Vec::new();
    for pipe in [
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
    ] {
        let sink = Arc::new(Mutex::new(Vec::new()));
        streams.push(sink.clone());
        let total = total.clone();
        let max = limits.max_output;
        readers.push(std::thread::spawn(move || {
            let Some(mut p) = pipe else { return };
            let mut buf = [0u8; 8192];
            while let Ok(n) = p.read(&mut buf) {
                if n == 0 {
                    break;
                }
                let before = total.fetch_add(n, Ordering::SeqCst);
                if let Ok(mut v) = sink.lock() {
                    let room = max.saturating_sub(before).min(n);
                    v.extend_from_slice(&buf[..room]);
                }
            }
        }));
    }
    let deadline = limits.wall_ms.map(|ms| started + Duration::from_millis(ms));
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break exit_status(st),
            Ok(None) => {}
            Err(e) => return Err(format!("cannot wait for the program: {e}")),
        }
        if total.load(Ordering::SeqCst) > limits.max_output {
            let _ = child.kill();
            let _ = child.wait();
            break Status::OutputLimit;
        }
        if deadline.is_some_and(|d| Instant::now() >= d) {
            let _ = child.kill();
            let _ = child.wait();
            break Status::TimedOut;
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    for r in readers {
        let _ = r.join();
    }
    let take = |s: &Arc<Mutex<Vec<u8>>>| s.lock().map(|v| v.clone()).unwrap_or_default();
    Ok(Outcome {
        stdout: take(&streams[0]),
        stderr: take(&streams[1]),
        status,
        millis: started.elapsed().as_millis() as u64,
    })
}

fn exit_status(st: std::process::ExitStatus) -> Status {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = st.signal() {
            return Status::Signaled(sig);
        }
    }
    let code = st.code().unwrap_or(1);
    // A Windows crash is an NTSTATUS (0xC0000005 for an access violation): a signal, not an exit.
    if cfg!(windows) && (code as u32) >= 0xC000_0000 {
        return Status::Signaled(code);
    }
    Status::Exited(code)
}

/// The resource-limit call, declared once for the Unix hosts.
#[cfg(unix)]
pub(super) mod sys {
    #[repr(C)]
    pub struct RLimit {
        pub cur: u64,
        pub max: u64,
    }
    extern "C" {
        pub fn setrlimit(resource: i32, lim: *const RLimit) -> i32;
    }
}

/// The limits the system enforces on a child started with `cmd` (Unix: resource limits set between fork
/// and exec; Windows: see `windows_job`, applied after the start).
fn limits_for_child(cmd: &mut std::process::Command, limits: &Limits) {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        use sys::{setrlimit, RLimit};
        // RLIMIT_CPU is 0 on Linux and macOS; RLIMIT_AS is 9 on Linux and not enforced on macOS.
        let (cpu, mem) = (limits.cpu_secs, limits.address_space);
        // SAFETY: only `setrlimit`, which is async-signal-safe, runs between the fork and the exec.
        unsafe {
            cmd.pre_exec(move || {
                if let Some(c) = cpu {
                    setrlimit(0, &RLimit { cur: c, max: c });
                }
                #[cfg(target_os = "linux")]
                if let Some(m) = mem {
                    setrlimit(9, &RLimit { cur: m, max: m });
                }
                #[cfg(not(target_os = "linux"))]
                let _ = mem;
                Ok(())
            });
        }
    }
    #[cfg(not(unix))]
    let _ = (cmd, limits);
}

/// A Windows job object: the child cannot use more memory or CPU time than asked, and dies with the job.
#[cfg(windows)]
mod windows_job {
    use super::Limits;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    #[derive(Default)]
    struct Basic {
        per_process_user_time: i64,
        per_job_user_time: i64,
        flags: u32,
        min_working_set: usize,
        max_working_set: usize,
        active_process_limit: u32,
        affinity: usize,
        priority_class: u32,
        scheduling_class: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct Extended {
        basic: Basic,
        io: [u64; 6],
        process_memory_limit: usize,
        job_memory_limit: usize,
        peak_process_memory: usize,
        peak_job_memory: usize,
    }

    extern "system" {
        fn CreateJobObjectW(attrs: *mut u8, name: *const u16) -> isize;
        fn SetInformationJobObject(job: isize, class: i32, info: *const u8, len: u32) -> i32;
        fn AssignProcessToJobObject(job: isize, process: *mut u8) -> i32;
        fn CloseHandle(h: isize) -> i32;
    }

    const LIMIT_PROCESS_TIME: u32 = 0x2;
    const LIMIT_PROCESS_MEMORY: u32 = 0x100;
    const LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x2000;
    const EXTENDED_LIMIT_INFORMATION: i32 = 9;

    /// Keeps the job open while the child runs; closing it ends the child if it still runs.
    pub struct Job(isize);

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: the handle came from `CreateJobObjectW` and is closed once.
            unsafe { CloseHandle(self.0) };
        }
    }

    pub fn confine(child: &std::process::Child, limits: &Limits) -> Option<Job> {
        let mut info = Extended::default();
        info.basic.flags = LIMIT_KILL_ON_JOB_CLOSE;
        if let Some(s) = limits.cpu_secs {
            info.basic.flags |= LIMIT_PROCESS_TIME;
            info.basic.per_process_user_time = (s as i64).saturating_mul(10_000_000);
        }
        if let Some(m) = limits.address_space {
            info.basic.flags |= LIMIT_PROCESS_MEMORY;
            info.process_memory_limit = m as usize;
        }
        // SAFETY: plain calls with a structure of the size the call is told; the process handle is the child's.
        unsafe {
            let job = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if job == 0 {
                return None;
            }
            let ok = SetInformationJobObject(
                job,
                EXTENDED_LIMIT_INFORMATION,
                &info as *const Extended as *const u8,
                std::mem::size_of::<Extended>() as u32,
            ) != 0
                && AssignProcessToJobObject(job, child.as_raw_handle() as *mut u8) != 0;
            if !ok {
                CloseHandle(job);
                return None;
            }
            Some(Job(job))
        }
    }

    #[cfg(test)]
    #[test]
    fn the_job_structure_has_the_size_windows_expects() {
        assert_eq!(std::mem::size_of::<Extended>(), 144);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_escapes() {
        let o = Outcome {
            stdout: b"a\"b\n".to_vec(),
            stderr: vec![],
            status: Status::Exited(0),
            millis: 1,
        };
        assert!(o.to_json().contains("\"stdout\":\"a\\\"b\\n\""));
    }

    #[test]
    fn an_executable_runs_as_a_child_and_its_output_is_captured() {
        let (path, args) = if cfg!(windows) {
            (
                std::path::PathBuf::from("cmd"),
                vec!["/C".to_string(), "echo hi".to_string()],
            )
        } else {
            (
                std::path::PathBuf::from("sh"),
                vec![
                    "-c".to_string(),
                    "echo hi; echo oops >&2; exit 3".to_string(),
                ],
            )
        };
        let o = run_exe(&path, &args, &Limits::default()).unwrap();
        assert!(String::from_utf8_lossy(&o.stdout).starts_with("hi"));
        if !cfg!(windows) {
            assert_eq!(o.status, Status::Exited(3));
            assert_eq!(o.stderr, b"oops\n");
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_child_that_runs_too_long_is_killed() {
        let limits = Limits {
            wall_ms: Some(200),
            ..Limits::default()
        };
        let o = run_exe(std::path::Path::new("sleep"), &["5".to_string()], &limits).unwrap();
        assert_eq!(o.status, Status::TimedOut);
    }
}
