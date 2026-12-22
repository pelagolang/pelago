//! `pelago check`, `ir` and `build` run the `pelagoc` that sits beside them.
//!
//! The one beside `pelago` is used only if it carries the same mark, a hash of the compiler's
//! sources, so a `pelagoc` left over from another build never compiles anything by surprise. With
//! no `pelagoc`, another one, or one that cannot start, `pelago` compiles in its own process. `PATH`
//! is never searched.

use std::path::{Path, PathBuf};
use std::process::Command;

/// What both binaries of one build contain.
pub const MARK: &str = concat!("pelago-build-mark:", env!("PELAGO_STAMP"), ";");

/// Runs `pelagoc` with `args` and returns its exit code, or `None` if this process should compile.
pub fn hand_off(args: &[&str]) -> Option<i32> {
    let pelagoc = sibling()?;
    if !carries_mark(&pelagoc) {
        return None;
    }
    let status = Command::new(pelagoc).args(args).status().ok()?;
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

fn carries_mark(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|bytes| contains(&bytes, MARK.as_bytes()))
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
        std::fs::write(&file, "pelago-build-mark:0000000000000000;").unwrap();
        assert!(!carries_mark(&file));
        let _ = std::fs::remove_file(&file);
        assert!(!carries_mark(&file));
    }
}
