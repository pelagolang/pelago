//! Files put into a program while it is compiled: `meta embedText(..)`, `meta embedBytes(..)` and
//! `meta embedDir(..)`. (Not to be confused with `embed.rs`, which puts Pelago into other programs.)
//!
//! A path is relative to the folder of the file that names it and, after links are followed, stays inside
//! that file's package; `--allow-embed-outside` lifts the second rule for the program's own packages. A
//! package cannot set it. `/` is the only separator and the case must be the one on disk, so a program
//! builds the same on every system.

use std::path::{Component, Path, PathBuf};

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
    pub data: Vec<u8>,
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
                check_case(&at, name).map_err(&no)?;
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
                let bytes = read(&real).map_err(|e| format!("{name}: {e}"))?;
                total += bytes.len() as u64;
                if total > TOTAL_LIMIT {
                    return Err("the folder is over the 1 GiB limit".to_string());
                }
                files.push((name.to_string(), bytes));
                Ok(())
            })
            .map_err(&no)?;
            files.sort_by(|a, b| a.0.cmp(&b.0));
            table(&files)
        }
        Kind::Bytes | Kind::Text => {
            if !full.is_file() {
                return Err(no("this is not a regular file".to_string()));
            }
            let bytes = read(&full).map_err(&no)?;
            if kind == Kind::Text {
                if let Err(e) = std::str::from_utf8(&bytes) {
                    return Err(format!(
                        "`{path}` is not UTF-8 (byte {}); use `embedBytes`",
                        e.valid_up_to()
                    ));
                }
            }
            bytes
        }
    };
    Ok(Embedded { kind, data })
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    let meta = std::fs::metadata(path).map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("this is not a regular file".to_string());
    }
    let limit = "the file is over the 256 MiB limit";
    if meta.len() > FILE_LIMIT {
        return Err(limit.to_string());
    }
    std::fs::read(path).map_err(|e| e.to_string())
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
fn table(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let head = 8 + files.len() * 32;
    let mut path_at = head;
    let mut data_at = head + files.iter().map(|f| f.0.len()).sum::<usize>();
    let mut out = (files.len() as u64).to_le_bytes().to_vec();
    for (name, bytes) in files {
        data_at = data_at.next_multiple_of(16);
        for n in [path_at, name.len(), data_at, bytes.len()] {
            out.extend_from_slice(&(n as u64).to_le_bytes());
        }
        path_at += name.len();
        data_at += bytes.len();
    }
    for (name, _) in files {
        out.extend_from_slice(name.as_bytes());
    }
    for (_, bytes) in files {
        out.resize(out.len().next_multiple_of(16), 0);
        out.extend_from_slice(bytes);
    }
    out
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
                Ok(e) => hash(&e.data),
                Err(why) => hash(why.as_bytes()),
            }
        }
    }
}
