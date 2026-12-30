//! Files put into a program while it is compiled: `meta embedText(..)`, `meta embedBytes(..)` and
//! `meta embedDir(..)`. (Not to be confused with `embed.rs`, which puts Pelago into other programs.)
//!
//! A path is relative to the folder of the file that names it and, after links are followed, stays inside
//! that file's package; `--allow-embed-outside` lifts the second rule for the program's own packages. A
//! package cannot set it. `/` is the only separator and the case must be the one on disk, so a program
//! builds the same on every system.

use std::borrow::Cow;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

use crate::package::{ModuleId, Program};

/// The most one file may hold.
pub const FILE_LIMIT: u64 = 256 << 20;
/// The most all the files of a program may hold together: code and data stay within reach of each other.
pub const TOTAL_LIMIT: u64 = 1 << 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Bytes,
    Dir,
}

impl Kind {
    pub fn of(name: &str) -> Option<Kind> {
        match name {
            "embedText" => Some(Kind::Text),
            "embedBytes" => Some(Kind::Bytes),
            "embedDir" => Some(Kind::Dir),
            _ => None,
        }
    }
}

/// What is baked into the program.
pub struct Embedded {
    pub kind: Kind,
    /// The file's bytes; for a folder, the table described at [`table`].
    pub data: std::sync::Arc<Data>,
}

/// From this size a file stays on disk until something needs its bytes, so that a build which only copies it into the
/// executable never holds it in memory.
const STAYS_ON_DISK: u64 = 64 << 10;
const CHUNK: usize = 64 << 10;

/// The bytes of one embed, in parts.
#[derive(Debug, PartialEq, Eq, Hash)]
pub struct Data {
    parts: Vec<Part>,
}

#[derive(Debug, PartialEq, Eq, Hash)]
enum Part {
    Mem(Vec<u8>),
    File(Source),
}

impl Part {
    fn len(&self) -> u64 {
        match self {
            Part::Mem(b) => b.len() as u64,
            Part::File(s) => s.stamp.len,
        }
    }
}

/// A file left on disk, with what it looked like when it was checked.
#[derive(Debug, PartialEq, Eq, Hash)]
struct Source {
    path: PathBuf,
    stamp: Stamp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Stamp {
    len: u64,
    modified: Option<SystemTime>,
    /// Device and inode, where the system has them: a file put in another's place is another file.
    id: (u64, u64),
}

impl Stamp {
    fn of(meta: &std::fs::Metadata) -> Stamp {
        #[cfg(unix)]
        let id = {
            use std::os::unix::fs::MetadataExt;
            (meta.dev(), meta.ino())
        };
        #[cfg(not(unix))]
        let id = (0, 0);
        Stamp {
            len: meta.len(),
            modified: meta.modified().ok(),
            id,
        }
    }
}

impl Source {
    fn open(&self) -> Result<std::fs::File, String> {
        let shown = self.path.display();
        let file = std::fs::File::open(&self.path).map_err(|e| format!("`{shown}`: {e}"))?;
        let now = file.metadata().map_err(|e| format!("`{shown}`: {e}"))?;
        if Stamp::of(&now) != self.stamp {
            return Err(changed(&self.path));
        }
        Ok(file)
    }

    /// Hands the file to `out` piece by piece, and fails unless it is exactly as long as when it was checked.
    fn chunks(&self, out: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        let mut file = self.open()?.take(self.stamp.len);
        let mut buf = vec![0; CHUNK];
        let mut seen = 0;
        loop {
            let n = file
                .read(&mut buf)
                .map_err(|e| format!("`{}`: {e}", self.path.display()))?;
            if n == 0 {
                break;
            }
            seen += n as u64;
            out(&buf[..n])?;
        }
        if seen != self.stamp.len {
            return Err(changed(&self.path));
        }
        Ok(())
    }
}

fn changed(path: &Path) -> String {
    format!("`{}` changed while the program was built", path.display())
}

impl Data {
    pub fn len(&self) -> u64 {
        self.parts.iter().map(Part::len).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether some of it is still on disk.
    pub fn on_disk(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::File(_)))
    }

    /// All the bytes, in memory.
    pub fn read(&self) -> Result<Cow<'_, [u8]>, String> {
        if let [Part::Mem(b)] = self.parts.as_slice() {
            return Ok(Cow::Borrowed(b));
        }
        let mut all = Vec::with_capacity(self.len() as usize);
        self.chunks(&mut |b| {
            all.extend_from_slice(b);
            Ok(())
        })?;
        Ok(Cow::Owned(all))
    }

    fn chunks(&self, out: &mut dyn FnMut(&[u8]) -> Result<(), String>) -> Result<(), String> {
        for part in &self.parts {
            match part {
                Part::Mem(b) => out(b)?,
                Part::File(s) => s.chunks(out)?,
            }
        }
        Ok(())
    }

    /// Writes all of it to `out`. Between files the system copies, without the bytes passing through the compiler.
    pub fn write_to(&self, out: &mut std::fs::File) -> Result<(), String> {
        let io = |e: std::io::Error| e.to_string();
        for part in &self.parts {
            match part {
                Part::Mem(b) => out.write_all(b).map_err(io)?,
                Part::File(s) => {
                    let file = s.open()?;
                    let copied = std::io::copy(&mut (&file).take(s.stamp.len), out).map_err(io)?;
                    let now = file.metadata().map_err(io)?;
                    if copied != s.stamp.len || Stamp::of(&now) != s.stamp {
                        return Err(changed(&s.path));
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether `path` names one of the files this reads from, under whatever name.
    pub fn reads(&self, path: &Path) -> bool {
        let Ok(meta) = std::fs::metadata(path) else {
            return false;
        };
        let id = Stamp::of(&meta).id;
        let real = std::fs::canonicalize(path).ok();
        self.parts.iter().any(|p| match p {
            Part::Mem(_) => false,
            Part::File(s) => (id != (0, 0) && s.stamp.id == id) || Some(&s.path) == real.as_ref(),
        })
    }
}

/// The folder a package may embed from: the nearest one at or above its root that has a manifest.
pub(crate) fn package_folder(root: &Path) -> PathBuf {
    let start = if root.is_dir() {
        root
    } else {
        root.parent().unwrap_or(Path::new(""))
    };
    let start = if start.as_os_str().is_empty() {
        Path::new(".")
    } else {
        start
    };
    let full = std::fs::canonicalize(start).unwrap_or_else(|_| start.to_path_buf());
    full.ancestors()
        .find(|d| d.join("pelago.yaml").is_file() || d.join("islet.yaml").is_file())
        .unwrap_or(&full)
        .to_path_buf()
}

/// Reads what `path`, written in `module`, names. The error is the whole message.
pub fn load(
    program: &Program,
    module: ModuleId,
    kind: Kind,
    path: &str,
) -> Result<Embedded, String> {
    let no = |why: String| format!("cannot embed `{path}`: {why}");
    let m = program.module(module);
    let (Some(disk), pkg) = (&m.disk, program.package(m.package)) else {
        return Err(no("this source was not read from a file".to_string()));
    };
    if path.is_empty() || path.contains('\\') || path.contains(':') || path.starts_with('/') {
        return Err(no(
            "write a relative path with `/` between its parts".to_string()
        ));
    }
    let here = disk.parent().filter(|p| !p.as_os_str().is_empty());
    let mut at = here.unwrap_or(Path::new(".")).to_path_buf();
    for part in Path::new(path).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => at.push(".."),
            Component::Normal(name) => {
                check_case(&at, name).map_err(no)?;
                at.push(name);
            }
            _ => return Err(no("write a relative path".to_string())),
        }
    }
    let full = std::fs::canonicalize(&at).map_err(|_| no("no such file".to_string()))?;
    let outside_ok = program.embed_outside && !pkg.dependency;
    let folder = pkg.folder.clone().filter(|_| !outside_ok);
    let inside = |p: &Path| folder.as_ref().is_none_or(|f| p.starts_with(f));
    let leaves = || {
        let hint = if pkg.dependency {
            ""
        } else {
            " (`--allow-embed-outside` permits it)"
        };
        format!("the path leaves the package{hint}")
    };
    if !inside(&full) {
        return Err(no(leaves()));
    }
    let data = match kind {
        Kind::Dir => {
            if !full.is_dir() {
                return Err(no("this is not a folder".to_string()));
            }
            let mut files = Vec::new();
            let mut total = 0;
            walk(&full, "", &mut vec![full.clone()], &mut |name, file| {
                let real = std::fs::canonicalize(file).map_err(|e| format!("{name}: {e}"))?;
                if !inside(&real) {
                    return Err(format!("{name}: {}", leaves()));
                }
                let part = part(&real).map_err(|e| format!("{name}: {e}"))?;
                total += part.len();
                if total > TOTAL_LIMIT {
                    return Err("the folder is over the 1 GiB limit".to_string());
                }
                files.push((name.to_string(), part));
                Ok(())
            })
            .map_err(no)?;
            files.sort_by(|a, b| a.0.cmp(&b.0));
            table(files)
        }
        Kind::Bytes | Kind::Text => {
            if !full.is_file() {
                return Err(no("this is not a regular file".to_string()));
            }
            let part = part(&full).map_err(no)?;
            if kind == Kind::Text {
                if let Some(at) = not_utf8(&part).map_err(no)? {
                    return Err(format!(
                        "`{path}` is not UTF-8 (byte {at}); use `embedBytes`"
                    ));
                }
            }
            Data { parts: vec![part] }
        }
    };
    let data = std::sync::Arc::new(data);
    Ok(Embedded { kind, data })
}

/// Takes a file in: a small one is read now, a large one only looked at.
fn part(path: &Path) -> Result<Part, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("this is not a regular file".to_string());
    }
    let limit = "the file is over the 256 MiB limit";
    if meta.len() > FILE_LIMIT {
        return Err(limit.to_string());
    }
    let source = Source {
        path: path.to_path_buf(),
        stamp: Stamp::of(&meta),
    };
    if meta.len() >= STAYS_ON_DISK {
        return Ok(Part::File(source));
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    // Not `fs::read`: a file that grows meanwhile must not be read past the size that was checked.
    source.chunks(&mut |b| {
        bytes.extend_from_slice(b);
        Ok(())
    })?;
    Ok(Part::Mem(bytes))
}

/// Where the text stops being UTF-8, if it does.
fn not_utf8(part: &Part) -> Result<Option<u64>, String> {
    let mut good = 0;
    let mut held = Vec::new();
    let mut bad = None;
    let mut check = |b: &[u8]| -> Result<(), String> {
        if bad.is_some() {
            return Ok(());
        }
        held.extend_from_slice(b);
        let valid = match std::str::from_utf8(&held) {
            Ok(_) => held.len(),
            Err(e) => {
                if e.error_len().is_some() {
                    bad = Some(good + e.valid_up_to() as u64);
                }
                e.valid_up_to()
            }
        };
        // A character may be cut in two by the end of a piece: its start waits for the rest.
        good += valid as u64;
        held.drain(..valid);
        Ok(())
    };
    match part {
        Part::Mem(b) => check(b)?,
        Part::File(s) => s.chunks(&mut check)?,
    }
    Ok(bad.or((!held.is_empty()).then_some(good)))
}

/// Refuses a name that exists only because this system does not tell upper case from lower.
fn check_case(dir: &Path, name: &std::ffi::OsStr) -> Result<(), String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Ok(());
    };
    let want = name.to_string_lossy().to_lowercase();
    let mut close = None;
    for e in entries.flatten() {
        let found = e.file_name();
        if found == name {
            return Ok(());
        }
        if found.to_string_lossy().to_lowercase() == want {
            close = Some(found.to_string_lossy().into_owned());
        }
    }
    match close {
        Some(c) => Err(format!("the file is named `{c}`")),
        None => Ok(()),
    }
}

/// Visits every file under `dir` whose name does not start with `.`, with its `/`-separated path.
fn walk(
    dir: &Path,
    prefix: &str,
    above: &mut Vec<PathBuf>,
    visit: &mut dyn FnMut(&str, &Path) -> Result<(), String>,
) -> Result<(), String> {
    let entries = std::fs::read_dir(dir).map_err(|e| format!("{prefix}: {e}"))?;
    let mut found: Vec<_> = entries.flatten().collect();
    found.sort_by_key(|e| e.file_name());
    for e in found {
        let Ok(name) = e.file_name().into_string() else {
            return Err(format!("{prefix}: a file name is not UTF-8"));
        };
        if name.starts_with('.') {
            continue;
        }
        let shown = format!("{prefix}{name}");
        let path = e.path();
        if path.is_dir() {
            let real = std::fs::canonicalize(&path).map_err(|e| format!("{shown}: {e}"))?;
            if above.contains(&real) {
                return Err(format!("{shown}: a link leads back to a folder above it"));
            }
            above.push(real);
            walk(&path, &format!("{shown}/"), above, visit)?;
            above.pop();
        } else {
            visit(&shown, &path)?;
        }
    }
    Ok(())
}

/// A folder as one block without addresses in it, so it needs no relocation: the number of files; for each,
/// where its path starts and how long it is, then the same for its data (all 8-byte little-endian numbers,
/// counted from the start of the block); the paths; then the data, each file starting at a multiple of 16.
/// The files are in the byte order of their paths, which `core.embed` searches.
fn table(files: Vec<(String, Part)>) -> Data {
    let head = 8 + files.len() * 32;
    let mut path_at = head as u64;
    let mut data_at = path_at + files.iter().map(|f| f.0.len() as u64).sum::<u64>();
    let mut mem = (files.len() as u64).to_le_bytes().to_vec();
    for (name, part) in &files {
        data_at = data_at.next_multiple_of(16);
        for n in [path_at, name.len() as u64, data_at, part.len()] {
            mem.extend_from_slice(&n.to_le_bytes());
        }
        path_at += name.len() as u64;
        data_at += part.len();
    }
    for (name, _) in &files {
        mem.extend_from_slice(name.as_bytes());
    }
    let mut parts = Vec::new();
    let mut at = mem.len() as u64;
    for (_, part) in files {
        let start = at.next_multiple_of(16);
        mem.resize(mem.len() + (start - at) as usize, 0);
        at = start + part.len();
        match part {
            Part::Mem(b) => mem.extend_from_slice(&b),
            file => {
                parts.push(Part::Mem(std::mem::take(&mut mem)));
                parts.push(file);
            }
        }
    }
    if !mem.is_empty() {
        parts.push(Part::Mem(mem));
    }
    Data { parts }
}

/// Feeds `hash` everything a program's embeds could read, so that a cache keyed by the sources also sees a
/// changed file. Every call with a literal path counts, whether or not this target compiles it.
pub(crate) fn hash_inputs(program: &Program, hash: &mut dyn FnMut(&[u8])) {
    for m in &program.modules {
        if m.disk.is_none() || !m.src.contains("embed") {
            continue;
        }
        let tokens = crate::lexer::tokenize(&m.src).tokens;
        let text = |t: &crate::token::Token| &m.src[t.span.start as usize..t.span.end as usize];
        for w in tokens.windows(3) {
            let Some(kind) = Kind::of(text(&w[0])) else {
                continue;
            };
            let quoted = text(&w[2]);
            if text(&w[1]) != "(" || quoted.len() < 2 || !quoted.starts_with('"') {
                continue;
            }
            match load(program, m.id, kind, &quoted[1..quoted.len() - 1]) {
                Ok(e) => {
                    if let Err(why) = e.data.chunks(&mut |b| {
                        hash(b);
                        Ok(())
                    }) {
                        hash(why.as_bytes());
                    }
                }
                Err(why) => hash(why.as_bytes()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_changes_after_the_check_is_not_copied() {
        let dir = std::env::temp_dir().join(format!("pelago-embed-changed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("f");
        for now in [STAYS_ON_DISK + 1, STAYS_ON_DISK - 1] {
            std::fs::write(&path, vec![1; STAYS_ON_DISK as usize]).unwrap();
            let data = Data {
                parts: vec![part(&path).unwrap()],
            };
            assert!(data.on_disk());
            std::fs::write(&path, vec![2; now as usize]).unwrap();
            let mut out = std::fs::File::create(dir.join("out")).unwrap();
            assert!(data.write_to(&mut out).unwrap_err().contains("changed"));
            assert!(data.read().unwrap_err().contains("changed"));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
