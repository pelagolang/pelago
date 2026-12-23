//! `std.signal` in the interpreter, which makes no system calls for the program it runs: the host process
//! takes the signals itself and remembers which arrived. The operations of `rtOsFs` are 24 (listen for a set
//! of kinds), 25 (take one that arrived) and 26 (send one to a process).

use super::{Machine, OS_BAD};
use std::sync::atomic::{AtomicI64, Ordering};

/// The kinds that arrived and are not taken yet, a bit for each (`std.signal`'s order).
static ARRIVED: AtomicI64 = AtomicI64::new(0);

/// What `std.signal` reads as "this system has no such signal".
const UNSUPPORTED: i64 = -38;

#[cfg(unix)]
mod host {
    use super::{ARRIVED, UNSUPPORTED};
    use std::sync::atomic::Ordering;

    /// interrupt, terminate, hangup, user1, user2.
    const NUMBERS: [i32; 5] = if cfg!(target_os = "macos") {
        [2, 15, 1, 30, 31]
    } else {
        [2, 15, 1, 10, 12]
    };

    extern "C" {
        fn signal(number: i32, handler: usize) -> usize;
        fn kill(pid: i32, number: i32) -> i32;
    }

    extern "C" fn arrived(number: i32) {
        if let Some(i) = NUMBERS.iter().position(|&n| n == number) {
            ARRIVED.fetch_or(1 << i, Ordering::SeqCst);
        }
    }

    pub fn listen(wanted: i64) -> i64 {
        for (i, &n) in NUMBERS.iter().enumerate() {
            if wanted & (1 << i) != 0 {
                // SAFETY: the handler only sets a bit of an atomic, which is safe inside a signal handler.
                unsafe { signal(n, arrived as extern "C" fn(i32) as usize) };
            }
        }
        0
    }

    pub fn send(pid: i64, kind: usize) -> i64 {
        let (Ok(pid), Some(&n)) = (i32::try_from(pid), NUMBERS.get(kind)) else {
            return UNSUPPORTED;
        };
        // SAFETY: `kill` takes two numbers and touches no memory.
        if unsafe { kill(pid, n) } == 0 {
            0
        } else {
            -super::super::os_errno(&std::io::Error::last_os_error())
        }
    }
}

#[cfg(windows)]
mod host {
    use super::{ARRIVED, UNSUPPORTED};
    use std::sync::atomic::Ordering;

    extern "system" {
        fn SetConsoleCtrlHandler(handler: extern "system" fn(u32) -> i32, add: i32) -> i32;
    }

    /// Ctrl-C is `interrupt`; Ctrl-Break and closing the window are `terminate`.
    extern "system" fn arrived(event: u32) -> i32 {
        ARRIVED.fetch_or(if event == 0 { 1 } else { 2 }, Ordering::SeqCst);
        1
    }

    pub fn listen(wanted: i64) -> i64 {
        if wanted & !3 != 0 {
            return UNSUPPORTED;
        }
        // SAFETY: the handler only sets a bit of an atomic.
        unsafe { SetConsoleCtrlHandler(arrived, 1) };
        0
    }

    pub fn send(pid: i64, kind: usize) -> i64 {
        if pid != i64::from(std::process::id()) || kind > 1 {
            return UNSUPPORTED;
        }
        ARRIVED.fetch_or(1 << kind, Ordering::SeqCst);
        0
    }
}

impl Machine<'_> {
    pub(super) fn signal_op(&mut self, op: i64, block: i64, aux: i64) -> Result<i64, String> {
        if self.read_only_files {
            return Err("compile-time code may not use signals".to_string());
        }
        Ok(match op {
            24 => host::listen(aux),
            25 => {
                // One arrived kind among those wanted (`aux`): its position plus one, else 0.
                let ready = ARRIVED.load(Ordering::SeqCst) & aux;
                if ready == 0 {
                    0
                } else {
                    let i = ready.trailing_zeros();
                    ARRIVED.fetch_and(!(1 << i), Ordering::SeqCst);
                    i64::from(i) + 1
                }
            }
            26 => host::send(block, usize::try_from(aux).unwrap_or(usize::MAX)),
            _ => OS_BAD,
        })
    }
}
