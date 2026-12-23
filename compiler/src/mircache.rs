//! The module cache: what the optimiser made of each function, kept in one `.pmir` file per module.
//!
//! Most of a build is the passes inside functions (`ir::opt`), and they look at nothing but the function
//! they are given (and which function grows a list, which is part of the key). So the cache is a memory of
//! those passes: the key is the whole function as it goes in, after inlining, and the value the function
//! that came out. Nothing has to be tracked between modules: a change that reaches a function changes what
//! goes in. Keys are compared byte for byte, not by hash, so two functions are never confused.
//!
//! A file holds only what the last build used, so it does not grow. It is private to the user (see
//! [`crate::runcache`]), tied to the exact compiler, and can be deleted at any time. A file that does not
//! read is ignored.

use crate::ir::pmir;
use crate::ir::Func;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

const MAGIC: &[u8] = b"PMIR\x01";

/// The size the folder is held to: the files written longest ago go first.
const KEEP_BYTES: u64 = 1 << 30;

/// The entries of one module.
#[derive(Default)]
struct Module {
    old: HashMap<Vec<u8>, Vec<u8>>,
    used: HashMap<Vec<u8>, Vec<u8>>,
    changed: bool,
}

struct Cache {
    dir: PathBuf,
    /// The compiler that wrote a file; another one's is ignored.
    stamp: Vec<u8>,
    /// What tells this program's files from another's.
    program: String,
    modules: HashMap<String, Module>,
    hits: u32,
    misses: u32,
}

thread_local! {
    static CACHE: RefCell<Option<Cache>> = const { RefCell::new(None) };
}

/// Starts using the cache in `dir` for the program named by `program` (its path).
pub fn begin(dir: PathBuf, stamp: Vec<u8>, program: &str) {
    CACHE.with(|c| {
        *c.borrow_mut() = Some(Cache {
            dir,
            stamp,
            program: program.to_string(),
            modules: HashMap::new(),
            hits: 0,
            misses: 0,
        });
    });
}

/// The module of a function, from its name (`core.list.push<int>` is in `core.list`).
fn module_of(name: &str) -> &str {
    let plain = name.split(['<', '(', '{']).next().unwrap_or(name);
    plain.rfind('.').map_or("main", |dot| &plain[..dot])
}

/// Runs `passes` on `f`, or puts in its place what they made of the same function before.
pub(crate) fn memo(f: &mut Func, context: &[u8], passes: impl FnOnce(&mut Func)) {
    if CACHE.with(|c| c.borrow().is_none()) {
        return passes(f);
    }
    let (body, mut spans) = pmir::write(f);
    let mut key = context.to_vec();
    key.extend_from_slice(&body);
    let module = module_of(&f.name).to_string();
    let found = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let c = c.as_mut()?;
        if !c.modules.contains_key(&module) {
            let loaded = load(&c.file(&module), &c.stamp);
            c.modules.insert(module.clone(), loaded);
        }
        let m = c.modules.get_mut(&module)?;
        let value = m.used.get(&key).or_else(|| m.old.get(&key))?;
        let made = pmir::read(value, &spans)?;
        let value = value.clone();
        m.used.insert(key.clone(), value);
        c.hits += 1;
        Some(made)
    });
    if let Some(mut made) = found {
        made.vars = std::mem::take(&mut f.vars);
        made.c_abi = f.c_abi.take();
        *f = made;
        return;
    }
    passes(f);
    let known = spans.len();
    let value = pmir::write_with(f, &mut spans);
    CACHE.with(|c| {
        if let Some(c) = c.borrow_mut().as_mut() {
            c.misses += 1;
            // A location that was not in the input has no number a later build could read.
            if spans.len() == known {
                if let Some(m) = c.modules.get_mut(&module) {
                    m.used.insert(key, value);
                    m.changed = true;
                }
            }
        }
    });
}

/// Writes the changed files and stops using the cache. Gives how many calls were found and how many not.
pub fn finish() -> (u32, u32) {
    let Some(c) = CACHE.with(|c| c.borrow_mut().take()) else {
        return (0, 0);
    };
    let mut wrote = false;
    for (name, m) in &c.modules {
        if m.changed || m.used.len() != m.old.len() {
            // A cache that cannot be written only means a slower next build.
            let _ = store(&c.file(name), &c.stamp, &m.used);
            wrote = true;
        }
    }
    if wrote {
        prune(&c.dir, KEEP_BYTES);
    }
    (c.hits, c.misses)
}

impl Cache {
    fn file(&self, module: &str) -> PathBuf {
        let mut h = 0x6c62272e07bb014262b821756295c58d_u128;
        for &b in self
            .program
            .as_bytes()
            .iter()
            .chain(&[0])
            .chain(module.as_bytes())
        {
            h = (h ^ u128::from(b)).wrapping_mul(0x0000000001000000000000000000013b);
        }
        self.dir.join(format!("{h:032x}.pmir"))
    }
}

/// Removes the oldest `.pmir` files until those left take at most `keep` bytes.
fn prune(dir: &Path, keep: u64) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = read
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "pmir"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    let mut total = 0;
    for (_, len, path) in files {
        total += len;
        if total > keep {
            let _ = std::fs::remove_file(path);
        }
    }
}

fn load(path: &Path, stamp: &[u8]) -> Module {
    let old = std::fs::read(path)
        .ok()
        .and_then(|bytes| parse(&bytes, stamp))
        .unwrap_or_default();
    Module {
        old,
        ..Module::default()
    }
}

fn parse(mut b: &[u8], stamp: &[u8]) -> Option<HashMap<Vec<u8>, Vec<u8>>> {
    fn field<'a>(b: &mut &'a [u8]) -> Option<&'a [u8]> {
        let (len, rest) = b.split_first_chunk::<4>()?;
        let n = u32::from_le_bytes(*len) as usize;
        if n > rest.len() {
            return None;
        }
        let (head, tail) = rest.split_at(n);
        *b = tail;
        Some(head)
    }
    b = b.strip_prefix(MAGIC)?;
    if field(&mut b)? != stamp {
        return None;
    }
    let mut out = HashMap::new();
    while !b.is_empty() {
        let key = field(&mut b)?.to_vec();
        out.insert(key, field(&mut b)?.to_vec());
    }
    Some(out)
}

fn store(path: &Path, stamp: &[u8], entries: &HashMap<Vec<u8>, Vec<u8>>) -> std::io::Result<()> {
    let mut out = MAGIC.to_vec();
    let field = |out: &mut Vec<u8>, b: &[u8]| {
        out.extend_from_slice(&(b.len() as u32).to_le_bytes());
        out.extend_from_slice(b);
    };
    field(&mut out, stamp);
    let mut keys: Vec<&Vec<u8>> = entries.keys().collect();
    keys.sort_unstable();
    for k in keys {
        field(&mut out, k);
        field(&mut out, &entries[k]);
    }
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temp, out)?;
    std::fs::rename(&temp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_give_their_module() {
        assert_eq!(module_of("core.list.push<a.b>"), "core.list");
        assert_eq!(module_of("main"), "main");
    }

    #[test]
    fn a_damaged_file_is_ignored() {
        let dir = std::env::temp_dir().join(format!("pelago-pmir-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("m.pmir");
        let entries = HashMap::from([(b"key".to_vec(), b"value".to_vec())]);
        store(&path, b"me", &entries).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(parse(&bytes, b"me"), Some(entries));
        assert_eq!(parse(&bytes, b"another compiler"), None);
        for cut in 1..bytes.len() {
            let got = parse(&bytes[..cut], b"me");
            assert!(got.is_none_or(|m| m.is_empty()));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
