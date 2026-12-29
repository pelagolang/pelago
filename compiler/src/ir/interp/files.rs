//! The parts of `std.fs` that natively are system calls of their own: the interpreter does them for the
//! program. The operations of `rtOsFs` are 27 (times and permissions), 28 (set the permission bits),
//! 29 (hard link), 30 (lock and unlock an open file) and 31 (delete a folder and what is in it).

use super::{os_errno, Machine, OS_ACCES, OS_BAD, OS_NOENT};
use std::time::SystemTime;

/// What `std.fs` reads as "the system does not say".
const NO_TIME: i64 = -9_223_372_036_854_775_807;

fn failed(e: &std::io::Error) -> i64 {
    match e.kind() {
        std::io::ErrorKind::NotFound => OS_NOENT,
        std::io::ErrorKind::PermissionDenied => OS_ACCES,
        _ => -os_errno(e),
    }
}

/// Seconds and nanoseconds since 1970.
fn since_epoch(t: std::io::Result<SystemTime>) -> [i64; 2] {
    let Ok(t) = t else { return [NO_TIME, 0] };
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => [d.as_secs() as i64, i64::from(d.subsec_nanos())],
        Err(e) => {
            let d = e.duration();
            let (s, n) = (d.as_secs() as i64, i64::from(d.subsec_nanos()));
            if n == 0 {
                [-s, 0]
            } else {
                [-s - 1, 1_000_000_000 - n]
            }
        }
    }
}

impl Machine<'_> {
    /// The zero-terminated path at `at`, as the program means it.
    fn path_at(&self, at: usize) -> Result<std::path::PathBuf, String> {
        let mut end = at;
        while self.mem.get(end).is_some_and(|&b| b != 0) {
            end += 1;
        }
        self.check(at, end - at + 1)?;
        Ok(self
            .os
            .resolve(&String::from_utf8_lossy(&self.mem[at..end])))
    }

    pub(super) fn file_op(&mut self, op: i64, block: i64, aux: i64) -> Result<i64, String> {
        if op == 30 {
            return Ok(self.lock_op(aux));
        }
        if self.read_only_files && op != 27 {
            return Err(Self::no_writing());
        }
        let path = self.path_at(block as usize)?;
        Ok(match op {
            27 => {
                let meta = match std::fs::metadata(&path) {
                    Ok(m) => m,
                    Err(e) => return Ok(failed(&e)),
                };
                #[cfg(unix)]
                let (mode, read_only) = {
                    use std::os::unix::fs::PermissionsExt;
                    let mode = i64::from(meta.permissions().mode() & 0o7777);
                    (mode, mode & 0o222 == 0)
                };
                #[cfg(not(unix))]
                let (mode, read_only) = (0, meta.permissions().readonly());
                let [ms, mn] = since_epoch(meta.modified());
                let [a_s, an] = since_epoch(meta.accessed());
                let [bs, bn] = since_epoch(meta.created());
                let words = [mode, i64::from(read_only), ms, mn, a_s, an, bs, bn];
                let out = aux as usize;
                self.check(out, 64)?;
                for (i, w) in words.iter().enumerate() {
                    self.mem[out + 8 * i..out + 8 * i + 8].copy_from_slice(&w.to_le_bytes());
                }
                0
            }
            28 => set_mode(&path, aux).map_or_else(|e| failed(&e), |()| 0),
            29 => {
                let link = self.path_at(aux as usize)?;
                std::fs::hard_link(path, link).map_or_else(|e| failed(&e), |()| 0)
            }
            // Rust's version walks through open directories and follows no link, as the native one does.
            31 => std::fs::remove_dir_all(path).map_or_else(|e| failed(&e), |()| 0),
            _ => OS_BAD,
        })
    }

    /// `fd * 8 + how`: 0 unlock, 1 shared, 2 exclusive, 3 and 4 the same without waiting (1: held).
    fn lock_op(&mut self, aux: i64) -> i64 {
        let at = usize::try_from(aux / 8 - 3).unwrap_or(usize::MAX);
        let Some(Some(f)) = self.os.files.get(at) else {
            return OS_BAD;
        };
        let held = |r: Result<(), std::fs::TryLockError>| match r {
            Ok(()) => 0,
            Err(std::fs::TryLockError::WouldBlock) => 1,
            Err(std::fs::TryLockError::Error(e)) => failed(&e),
        };
        let done = |r: std::io::Result<()>| r.map_or_else(|e| failed(&e), |()| 0);
        match aux % 8 {
            0 => done(f.unlock()),
            1 => done(f.lock_shared()),
            2 => done(f.lock()),
            3 => held(f.try_lock_shared()),
            4 => held(f.try_lock()),
            _ => OS_BAD,
        }
    }
}

#[cfg(unix)]
fn set_mode(path: &std::path::Path, mode: i64) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode as u32))
}

#[cfg(not(unix))]
fn set_mode(path: &std::path::Path, mode: i64) -> std::io::Result<()> {
    let mut p = std::fs::metadata(path)?.permissions();
    p.set_readonly(mode & 0o200 == 0);
    std::fs::set_permissions(path, p)
}
