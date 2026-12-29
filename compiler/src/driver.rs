//! `pelago check`, `ir` and `build` run the `pelagoc` that sits beside them.
//!
//! The one beside `pelago` is used only if it carries the same mark, a hash of the compiler's
//! sources, so a `pelagoc` left over from another build never compiles anything by surprise. With
//! no `pelagoc`, another one, or one that cannot start, `pelago` compiles in its own process. `PATH`
//! is never searched.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What both binaries of one build contain.
pub const MARK: &str = concat!("pelago-build-mark:", env!("PELAGO_STAMP"), ";");

/// Runs `pelagoc` with `args` and returns its exit code, or `None` if this process should compile.
pub fn hand_off(args: &[&str]) -> Option<i32> {
    if crate::serve::in_worker() {
        return None;
    }
    let pelagoc = sibling()?;
    if !carries_mark(&pelagoc) {
        return None;
    }
    let status = Command::new(pelagoc)
        .args(crate::diag::option_args())
        .args(args)
        .status()
        .ok()?;
    #[cfg(unix)]
    if let Some(signal) = std::os::unix::process::ExitStatusExt::signal(&status) {
        return Some(128 + signal);
    }
    Some(status.code().unwrap_or(101))
}

fn sibling() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "pelagoc.exe"
    } else {
        "pelagoc"
    };
    let path = std::env::current_exe().ok()?.with_file_name(name);
    path.is_file().then_some(path)
}

/// Reads the file a piece at a time and stops at the mark, which the Linux linker puts near the start.
/// Reading all of it into new memory cost 4 ms on every hand-off.
fn carries_mark(path: &Path) -> bool {
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let mark = MARK.as_bytes();
    let mut buffer = [0u8; 64 << 10];
    // Bytes carried over from the last piece, in case the mark straddles two.
    let mut kept = 0;
    loop {
        match file.read(&mut buffer[kept..]) {
            Ok(0) => return false,
            Ok(n) => {
                let have = kept + n;
                if contains(&buffer[..have], mark) {
                    return true;
                }
                kept = have.min(mark.len() - 1);
                buffer.copy_within(have - kept..have, 0);
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
}

/// Horspool's search: it skips most of a file of several megabytes, which every hand-off reads.
fn contains(text: &[u8], mark: &[u8]) -> bool {
    let last = mark.len() - 1;
    let mut skip = [mark.len(); 256];
    for (i, &b) in mark[..last].iter().enumerate() {
        skip[b as usize] = last - i;
    }
    let mut at = 0;
    while at + mark.len() <= text.len() {
        if &text[at..at + mark.len()] == mark {
            return true;
        }
        at += skip[text[at + last] as usize];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_with_this_mark_is_accepted() {
        let file = std::env::temp_dir().join(format!("pelago-mark-{}", std::process::id()));
        std::fs::write(&file, format!("abc{MARK}def")).unwrap();
        assert!(carries_mark(&file));
        let mut far = vec![b'x'; (64 << 10) - 5];
        far.extend_from_slice(MARK.as_bytes());
        std::fs::write(&file, far).unwrap();
        assert!(carries_mark(&file), "across two pieces");
        std::fs::write(&file, "pelago-build-mark:0000000000000000;").unwrap();
        assert!(!carries_mark(&file));
        let _ = std::fs::remove_file(&file);
        assert!(!carries_mark(&file));
    }
}
