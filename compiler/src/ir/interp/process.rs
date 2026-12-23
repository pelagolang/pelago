//! Running other programs for `std.process`. The interpreter makes no system calls for the program it
//! runs, so it starts them itself: the library asks through `rtOsFs` with the operations 20 to 23 (natively
//! those numbers are unknown there, which is how the library tells the two apart).

use super::{os_errno, Machine, OS_ACCES, OS_BAD, OS_NOENT};
use std::fs::File;
use std::io::Write;
use std::process::{Command, Stdio};

/// What a stream is led to (`std.process` names the same numbers).
const SAME: i64 = 0;
const PIPE: i64 = 1;
const NOTHING: i64 = 2;
const OUTPUT: i64 = 3;
const FILE: i64 = 4;

/// Added to the number of the signal that ended a program.
const SIGNALLED: i64 = 1 << 40;

fn failed(e: &std::io::Error) -> i64 {
    match e.kind() {
        std::io::ErrorKind::NotFound => OS_NOENT,
        std::io::ErrorKind::PermissionDenied => OS_ACCES,
        _ => -os_errno(e),
    }
}

#[cfg(unix)]
fn as_file(end: impl Into<std::os::fd::OwnedFd>) -> File {
    File::from(end.into())
}

#[cfg(windows)]
fn as_file(end: impl Into<std::os::windows::io::OwnedHandle>) -> File {
    File::from(end.into())
}

/// A file that is gone when its last handle closes: captured output, or the input given as text.
fn scratch(text: &[u8]) -> std::io::Result<File> {
    use std::io::Seek;
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = std::time::UNIX_EPOCH
        .elapsed()
        .map_or(0, |d| d.as_nanos() as u64);
    let path = std::env::temp_dir().join(format!("pelago-run-{}-{now}-{n}", std::process::id()));
    let mut o = File::options();
    o.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Shared for reading, writing and deleting; deleted on close.
        o.share_mode(7).custom_flags(0x0400_0000);
    }
    let mut f = o.open(&path)?;
    #[cfg(not(windows))]
    std::fs::remove_file(&path)?;
    f.write_all(text)?;
    f.rewind()?;
    Ok(f)
}

/// The request as `std.process` wrote it: zero-terminated texts, then the input, whose length comes first.
struct Spec<'a>(&'a [u8]);

impl Spec<'_> {
    fn text(&mut self) -> Option<String> {
        let n = self.0.iter().position(|&b| b == 0)?;
        let t = String::from_utf8_lossy(&self.0[..n]).into_owned();
        self.0 = &self.0[n + 1..];
        Some(t)
    }

    fn number(&mut self) -> Option<i64> {
        self.text()?.parse().ok()
    }

    fn list(&mut self) -> Option<Vec<String>> {
        let n = self.number()?;
        (0..n).map(|_| self.text()).collect()
    }
}

impl Machine<'_> {
    /// `rtOsFs(op, block, aux)` for the operations on programs.
    pub(super) fn process_op(&mut self, op: i64, block: i64, aux: i64) -> Result<i64, String> {
        if op == 20 {
            return Ok(1);
        }
        if self.read_only_files {
            return Err("compile-time code may not start programs".to_string());
        }
        if op == 21 {
            return self.start_program(block as usize, aux as usize);
        }
        let at = usize::try_from(aux - 1).unwrap_or(usize::MAX);
        let Some(Some(child)) = self.os.children.get_mut(at) else {
            return Ok(OS_BAD);
        };
        Ok(match op {
            22 => match child.wait() {
                Ok(status) => {
                    self.os.children[at] = None;
                    #[cfg(unix)]
                    {
                        use std::os::unix::process::ExitStatusExt;
                        if let Some(s) = status.signal() {
                            return Ok(SIGNALLED + s as i64);
                        }
                    }
                    status.code().map_or(OS_BAD, |c| i64::from(c as u32))
                }
                Err(e) => failed(&e),
            },
            _ => child.kill().map_or_else(|e| failed(&e), |()| 0),
        })
    }

    /// Reads the request (its length is in the first word at `aux`), starts the program and writes the
    /// handle and this program's three descriptors (-1 for none) back to `aux`.
    fn start_program(&mut self, block: usize, aux: usize) -> Result<i64, String> {
        self.check(aux, 32)?;
        let len = i64::from_le_bytes(self.mem[aux..aux + 8].try_into().unwrap_or_default());
        let len = usize::try_from(len).map_err(|_| "a bad request to start a program")?;
        self.check(block, len)?;
        let bytes = self.mem[block..block + len].to_vec();
        let mut spec = Spec(&bytes);
        let request = (|| {
            let folder = spec.text()?;
            let modes = [spec.number()?, spec.number()?, spec.number()?];
            let argv = spec.list()?;
            let env = spec.list()?;
            Some((folder, modes, argv, env))
        })();
        let Some((folder, modes, argv, env)) = request else {
            return Ok(OS_BAD);
        };
        let text = spec.0;
        let Some((program, args)) = argv.split_first() else {
            return Ok(OS_BAD);
        };
        // What the program has printed comes out before what the new one writes. (A run whose output is
        // collected, as in a test, keeps it: it is not this process that shows it.)
        if self.os.live_stdin && (modes[1] == SAME || modes[2] == SAME) {
            let _ = std::io::stdout().write_all(&self.out);
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().write_all(&self.os.err);
            self.out.clear();
            self.os.err.clear();
        }
        let mut cmd = Command::new(program);
        cmd.args(args).env_clear();
        for v in &env {
            // Windows has hidden variables whose names start with `=`.
            if let Some(i) = v.get(1..).and_then(|r| r.find('=')) {
                cmd.env(&v[..i + 1], &v[i + 2..]);
            }
        }
        if !folder.is_empty() {
            cmd.current_dir(self.os.resolve(&folder));
        } else if let Some(cwd) = &self.os.cwd {
            cmd.current_dir(cwd);
        }
        let mut mine: [Option<File>; 3] = [None, None, None];
        // Where the output went, for `merge`.
        let mut out_copy: Option<File> = None;
        let wired = (|| -> std::io::Result<()> {
            for i in 0..3 {
                let theirs = match modes[i] {
                    PIPE if i == 0 => {
                        let (r, w) = std::io::pipe()?;
                        mine[i] = Some(as_file(w));
                        Stdio::from(r)
                    }
                    PIPE => {
                        let (r, w) = std::io::pipe()?;
                        mine[i] = Some(as_file(r));
                        if i == 1 && modes[2] == OUTPUT {
                            out_copy = Some(as_file(w.try_clone()?));
                        }
                        Stdio::from(w)
                    }
                    FILE => {
                        let f = scratch(if i == 0 { text } else { &[] })?;
                        let theirs = f.try_clone()?;
                        if i > 0 {
                            if i == 1 && modes[2] == OUTPUT {
                                out_copy = Some(f.try_clone()?);
                            }
                            mine[i] = Some(f);
                        }
                        Stdio::from(theirs)
                    }
                    NOTHING => {
                        if i == 1 && modes[2] == OUTPUT {
                            out_copy =
                                Some(File::options().write(true).open(if cfg!(windows) {
                                    "NUL"
                                } else {
                                    "/dev/null"
                                })?);
                        }
                        Stdio::null()
                    }
                    OUTPUT => match out_copy.take() {
                        Some(f) => Stdio::from(f),
                        // Merged into an inherited output.
                        None => Stdio::from(std::io::stdout()),
                    },
                    _ => Stdio::inherit(),
                };
                match i {
                    0 => cmd.stdin(theirs),
                    1 => cmd.stdout(theirs),
                    _ => cmd.stderr(theirs),
                };
            }
            Ok(())
        })();
        if let Err(e) = wired {
            return Ok(failed(&e));
        }
        let child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Ok(failed(&e)),
        };
        // The command still holds the program's ends of the pipes: they must close for the end to be seen.
        drop(cmd);
        self.os.children.push(Some(child));
        let mut words = [self.os.children.len() as i64, -1, -1, -1];
        for (word, file) in words[1..].iter_mut().zip(mine) {
            if let Some(f) = file {
                self.os.files.push(Some(f));
                *word = self.os.files.len() as i64 + 2;
            }
        }
        for (i, w) in words.iter().enumerate() {
            self.mem[aux + 8 * i..aux + 8 * i + 8].copy_from_slice(&w.to_le_bytes());
        }
        Ok(0)
    }
}
