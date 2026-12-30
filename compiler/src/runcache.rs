//! The run cache (`pelago run --cache`): the executable of a program that was run before is kept and run
//! again without checking, lowering or generating code.
//!
//! The key is a 128-bit hash of everything that decides the executable: the compiler (version, and the size
//! and time of its own file), the flags, and the name and source of every module of the loaded program, the
//! libraries included. The program is still read and parsed, so a changed, added or removed file always
//! gives another key; only the work after that is skipped.
//!
//! An entry is executed, so the directory must belong to the user alone: on Unix it is created with mode
//! 0700 and refused when another user owns it or may write to it. Entries are written to a temporary name
//! and renamed, and the oldest are removed beyond [`KEEP`].

use crate::package::Program;
use std::path::{Path, PathBuf};

/// The number of entries kept.
const KEEP: usize = 128;

/// FNV-1a, 128 bits. Not against an adversary: the inputs are the user's own sources.
struct Hash(u128);

impl Hash {
    fn new() -> Hash {
        Hash(0x6c62272e07bb014262b821756295c58d)
    }

    /// Adds one field, with its length, so that neighbouring fields cannot run into each other.
    fn field(&mut self, bytes: &[u8]) {
        for &b in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
            self.0 ^= u128::from(b);
            self.0 = self.0.wrapping_mul(0x0000000001000000000000000000013b);
        }
    }
}

/// The flags that change neither the executable nor how the key should differ.
fn run_only(flag: &str) -> bool {
    matches!(
        flag,
        "--cache" | "--timings" | "--spawn" | "--native" | "--outcome"
    ) || [
        "--timeout-ms=",
        "--cpu-secs=",
        "--memory-mb=",
        "--max-output=",
    ]
    .iter()
    .any(|p| flag.starts_with(p))
}

/// Whether a warning can be stored with an entry and printed again.
pub fn replayed(d: &crate::package::Diagnostic) -> bool {
    use crate::codes::Code;
    matches!(
        d.code,
        Some(Code::Deprecated | Code::DeprecatedComment | Code::UnusedAllow)
    )
}

fn key(program: &Program, flags: &[&str]) -> u128 {
    let mut h = Hash::new();
    compiler(&mut h);
    let mut kept: Vec<&str> = flags.iter().copied().filter(|f| !run_only(f)).collect();
    kept.sort_unstable();
    for f in kept {
        h.field(f.as_bytes());
        // The executable holds the directory in full, so a relative one depends on where `run` is.
        if let Some(dir) = f.strip_prefix("--lib-path=") {
            let full = std::path::absolute(dir).unwrap_or_else(|_| dir.into());
            h.field(full.as_os_str().as_encoded_bytes());
        }
    }
    h.field(
        std::env::var("PELAGO_REG_LIMIT")
            .unwrap_or_default()
            .as_bytes(),
    );
    h.field(program.target.os.as_bytes());
    h.field(program.target.arch.as_bytes());
    for m in &program.modules {
        h.field(program.package(m.package).name.as_bytes());
        h.field(m.path.as_bytes());
        h.field(m.src.as_bytes());
    }
    crate::embedfile::hash_inputs(program, &mut |data| h.field(data));
    // `pelago.yaml` changes which warnings are stored.
    for p in &program.packages {
        for name in &p.allow_deprecated {
            h.field(name.as_bytes());
        }
    }
    h.0
}

/// `PELAGO_CACHE_DIR`, else the user's cache folder for this system.
fn cache_dir() -> Option<PathBuf> {
    let var = |name: &str| {
        std::env::var_os(name)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    if let Some(dir) = var("PELAGO_CACHE_DIR") {
        return Some(dir);
    }
    if cfg!(windows) {
        return var("LOCALAPPDATA").map(|d| d.join("pelago").join("cache"));
    }
    if cfg!(target_os = "macos") {
        return var("HOME").map(|d| d.join("Library/Caches/pelago"));
    }
    var("XDG_CACHE_HOME")
        .or_else(|| var("HOME").map(|d| d.join(".cache")))
        .map(|d| d.join("pelago"))
}

/// Makes the folder when it is missing and says whether only this user can write into it.
fn private_dir(dir: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        extern "C" {
            fn geteuid() -> u32;
        }
        let made = std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir);
        // SAFETY: `geteuid` takes nothing and cannot fail.
        let me = unsafe { geteuid() };
        made.is_ok() && std::fs::metadata(dir).is_ok_and(|m| m.uid() == me && m.mode() & 0o022 == 0)
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).is_ok()
    }
}

/// Where the module cache keeps its `.pmir` files, and the stamp of this compiler that they carry.
/// `None` when there is no private folder for them.
pub fn module_cache() -> Option<(PathBuf, Vec<u8>)> {
    let dir = cache_dir()?.join("mir");
    if !private_dir(&dir) {
        return None;
    }
    let mut h = Hash::new();
    compiler(&mut h);
    Some((dir, h.0.to_le_bytes().to_vec()))
}

/// The version of this compiler, and the size and time of its file: a rebuilt compiler with the same
/// version must not use what the old one made.
fn compiler(h: &mut Hash) {
    h.field(crate::version::version_verbose().as_bytes());
    let exe = std::env::current_exe().and_then(std::fs::metadata);
    if let Ok(m) = exe {
        h.field(&m.len().to_le_bytes());
        let modified = m.modified().ok();
        let age = modified.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok());
        h.field(&age.map_or(0, |d| d.as_nanos()).to_le_bytes());
    }
}

/// The place of one program in the cache.
pub struct Entry {
    path: PathBuf,
    warnings: String,
}

impl Entry {
    /// `None` when there is no private folder to keep entries in; the run then goes on without a cache.
    pub fn new(program: &Program, flags: &[&str]) -> Option<Entry> {
        let dir = cache_dir()?;
        if !private_dir(&dir) {
            eprintln!(
                "note: not using the run cache: `{}` is not a folder of this user alone",
                dir.display()
            );
            return None;
        }
        let suffix = if cfg!(windows) { ".exe" } else { "" };
        let path = dir.join(format!("{:032x}{suffix}", key(program, flags)));
        Some(Entry {
            path,
            warnings: String::new(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// What to print again each time the entry is run.
    pub fn with_warnings(mut self, warnings: String) -> Entry {
        self.warnings = warnings;
        self
    }

    /// The warnings stored beside the executable.
    pub fn warnings(&self) -> String {
        std::fs::read_to_string(self.path.with_extension("warn")).unwrap_or_default()
    }

    pub fn exists(&self) -> bool {
        self.path.is_file()
    }

    /// Writes the executable under a temporary name and renames it, so that no run sees half a file.
    /// `write` puts the executable into the file it is given.
    pub fn store(&self, write: impl FnOnce(&Path) -> Result<(), String>) -> std::io::Result<()> {
        // Before the executable, so that whoever finds that finds its warnings too.
        if !self.warnings.is_empty() {
            std::fs::write(self.path.with_extension("warn"), &self.warnings)?;
        }
        let temp = self
            .path
            .with_extension(format!("{}.tmp", std::process::id()));
        write(&temp).map_err(std::io::Error::other)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o700))?;
        }
        let renamed = std::fs::rename(&temp, &self.path);
        if renamed.is_err() {
            let _ = std::fs::remove_file(&temp);
            // On Windows another run may have put it there and be running it.
            if !self.exists() {
                return renamed;
            }
        }
        if let Some(dir) = self.path.parent() {
            prune(dir, KEEP);
        }
        Ok(())
    }
}

/// Removes the oldest entries beyond `keep`. Only files named like entries are touched.
fn prune(dir: &Path, keep: usize) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<(std::time::SystemTime, PathBuf)> = read
        .flatten()
        .filter(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            let stem = name.strip_suffix(".exe").unwrap_or(&name);
            stem.len() == 32 && stem.bytes().all(|b| b.is_ascii_hexdigit())
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if entries.len() <= keep {
        return;
    }
    entries.sort();
    let extra = entries.len() - keep;
    for (_, path) in entries.into_iter().take(extra) {
        let _ = std::fs::remove_file(path.with_extension("warn"));
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_do_not_run_together() {
        let hash = |fields: &[&str]| {
            let mut h = Hash::new();
            for f in fields {
                h.field(f.as_bytes());
            }
            h.0
        };
        assert_ne!(hash(&["ab", "c"]), hash(&["a", "bc"]));
        assert_ne!(hash(&[""]), hash(&[]));
    }

    #[test]
    fn only_the_oldest_entries_are_removed() {
        let dir = std::env::temp_dir().join(format!("pelago-prune-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..4 {
            let path = dir.join(format!("{i:032x}"));
            std::fs::write(&path, b"x").unwrap();
            let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1000 + i);
            let file = std::fs::File::options().write(true).open(&path).unwrap();
            file.set_modified(when).unwrap();
        }
        std::fs::write(dir.join("notes.txt"), b"x").unwrap();
        prune(&dir, 2);
        let mut left: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        let want = [
            format!("{:032x}", 2),
            format!("{:032x}", 3),
            "notes.txt".into(),
        ];
        assert_eq!(left, want);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
