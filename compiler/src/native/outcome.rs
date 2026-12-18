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
//! Linux only (the loader is); other hosts get an error and keep using `pelago run`.

use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::time::{Duration, Instant};

extern "C" {
    fn fork() -> i32;
    fn pipe(fds: *mut i32) -> i32;
    fn dup2(old: i32, new: i32) -> i32;
    fn close(fd: i32) -> i32;
    fn read(fd: i32, buf: *mut c_void, n: usize) -> isize;
    fn waitpid(pid: i32, status: *mut i32, options: i32) -> i32;
    fn kill(pid: i32, sig: i32) -> i32;
    fn _exit(code: i32) -> !;
    fn poll(fds: *mut PollFd, n: u64, timeout_ms: i32) -> i32;
    fn setrlimit(resource: i32, lim: *const RLimit) -> i32;
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

#[repr(C)]
struct RLimit {
    cur: u64,
    max: u64,
}

const POLLIN: i16 = 1;
const SIGKILL: i32 = 9;
const RLIMIT_CPU: i32 = 0;
const RLIMIT_AS: i32 = 9;
const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;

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

/// Runs `image`, built for the window `base` (see `load::reserve`), in a child process.
pub fn run_captured(image: &[u8], base: u64, limits: &Limits) -> Result<Outcome, String> {
    let entry = super::load::map(image, Some(base)).inspect_err(|_| super::load::release(base))?;
    let result = fork_and_wait(entry, limits, || {});
    super::load::release(base);
    result
}

/// Runs the code at `entry` (already mapped in this process) in a child process. The caller owns the
/// window and gives it back afterwards.
pub fn run_entry(entry: usize, limits: &Limits) -> Result<Outcome, String> {
    fork_and_wait(entry, limits, || {})
}

/// Like [`run_entry`]; `before` runs in the child just before the program starts (the tiered runtime
/// starts its watching thread there: a fork keeps only the thread that forked).
pub fn run_entry_with(
    entry: usize,
    limits: &Limits,
    before: impl FnOnce(),
) -> Result<Outcome, String> {
    fork_and_wait(entry, limits, before)
}

fn fork_and_wait(entry: usize, limits: &Limits, before: impl FnOnce()) -> Result<Outcome, String> {
    let mut out_p = [0i32; 2];
    let mut err_p = [0i32; 2];
    // SAFETY: plain system calls on descriptors this function owns; the child touches nothing but
    // them and the mapped image (see the module docs).
    unsafe {
        if pipe(out_p.as_mut_ptr()) != 0 {
            return Err("cannot make a pipe".into());
        }
        if pipe(err_p.as_mut_ptr()) != 0 {
            close(out_p[0]);
            close(out_p[1]);
            return Err("cannot make a pipe".into());
        }
        // Opened here: the child may not allocate. The child's copy is closed there, ours below.
        let devnull = std::fs::File::open("/dev/null");
        let null = devnull.as_ref().map_or(-1, |f| f.as_raw_fd());
        let started = Instant::now();
        let pid = fork();
        if pid < 0 {
            for fd in [out_p[0], out_p[1], err_p[0], err_p[1]] {
                close(fd);
            }
            return Err("cannot start a child process".into());
        }
        if pid == 0 {
            // The child: standard input is empty, output and error are the pipes.
            if null >= 0 {
                dup2(null, 0);
                close(null);
            }
            dup2(out_p[1], 1);
            dup2(err_p[1], 2);
            for fd in [out_p[0], out_p[1], err_p[0], err_p[1]] {
                close(fd);
            }
            if let Some(s) = limits.cpu_secs {
                let l = RLimit { cur: s, max: s };
                setrlimit(RLIMIT_CPU, &l);
            }
            if let Some(b) = limits.address_space {
                let l = RLimit { cur: b, max: b };
                setrlimit(RLIMIT_AS, &l);
            }
            before();
            let main: extern "C" fn() -> ! = std::mem::transmute(entry);
            main();
        }
        close(out_p[1]);
        close(err_p[1]);
        for fd in [out_p[0], err_p[0]] {
            fcntl(fd, F_SETFD, FD_CLOEXEC);
        }
        let mut buf = vec![0u8; 64 << 10];
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let mut open_fds = [true, true];
        let mut forced = None;
        while open_fds[0] || open_fds[1] {
            let left = match limits.wall_ms {
                Some(ms) => {
                    let spent = started.elapsed();
                    if spent >= Duration::from_millis(ms) {
                        forced = Some(Status::TimedOut);
                        break;
                    }
                    (Duration::from_millis(ms) - spent).as_millis().min(1 << 30) as i32 + 1
                }
                None => -1,
            };
            let mut fds = [
                PollFd {
                    fd: if open_fds[0] { out_p[0] } else { -1 },
                    events: POLLIN,
                    revents: 0,
                },
                PollFd {
                    fd: if open_fds[1] { err_p[0] } else { -1 },
                    events: POLLIN,
                    revents: 0,
                },
            ];
            if poll(fds.as_mut_ptr(), 2, left) < 0 {
                continue;
            }
            for (i, f) in fds.iter().enumerate() {
                if f.revents == 0 {
                    continue;
                }
                let n = read(f.fd, buf.as_mut_ptr() as *mut c_void, buf.len());
                if n <= 0 {
                    open_fds[i] = false;
                } else {
                    let dst = if i == 0 { &mut stdout } else { &mut stderr };
                    dst.extend_from_slice(&buf[..n as usize]);
                }
            }
            if stdout.len() + stderr.len() > limits.max_output {
                forced = Some(Status::OutputLimit);
                break;
            }
        }
        if forced.is_some() {
            kill(pid, SIGKILL);
        }
        close(out_p[0]);
        close(err_p[0]);
        let mut st = 0i32;
        while waitpid(pid, &mut st, 0) < 0 {}
        let status = forced.unwrap_or(if st & 0x7f == 0 {
            Status::Exited((st >> 8) & 0xff)
        } else {
            Status::Signaled(st & 0x7f)
        });
        Ok(Outcome {
            stdout,
            stderr,
            status,
            millis: started.elapsed().as_millis() as u64,
        })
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
}
