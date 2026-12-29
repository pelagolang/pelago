//! The Linux way to run a program for an outcome: map the image here, fork, and run it in the child
//! (see `outcome.rs` for what the outcome is).

use super::outcome::{
    sys::{setrlimit, RLimit},
    Limits, Outcome, Status,
};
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
    fn fcntl(fd: i32, cmd: i32, ...) -> i32;
    fn signal(sig: i32, handler: usize) -> usize;
}

#[repr(C)]
struct PollFd {
    fd: i32,
    events: i16,
    revents: i16,
}

const POLLIN: i16 = 1;
const SIGKILL: i32 = 9;
const SIGCHLD: i32 = 17;
const SIG_DFL: usize = 0;
const RLIMIT_CPU: i32 = 0;
const RLIMIT_AS: i32 = 9;
const F_SETFD: i32 = 2;
const FD_CLOEXEC: i32 = 1;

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
        // A parent that ignores `SIGCHLD` passes that on, and then the system reaps the child itself and
        // there is no status to wait for.
        signal(SIGCHLD, SIG_DFL);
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
        while waitpid(pid, &mut st, 0) < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() != std::io::ErrorKind::Interrupted {
                return Err(format!("cannot wait for the child process: {e}"));
            }
        }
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
