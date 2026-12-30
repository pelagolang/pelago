//! Links C object files and static libraries into the executable, inside the compiler.
//!
//! A program names them with `@link`: a name ending in `.o`, `.obj`, `.a` or `.lib`, or a bare name for which a
//! `--lib-path` directory holds only a static library. A program with none runs nothing here.
//!
//! * [`elf`], [`coff`], [`macho`] read one object into the common model ([`Object`]); [`ar`] splits archives.
//! * This module pulls what the program needs, drops unreached sections, lays the rest out as four blobs
//!   (code, constants, data, zeroed) and applies the relocations once the addresses are known.
//! * A C library function that an object calls is imported from the system's C library as the program's own
//!   foreign functions are; `memcpy`, `memset`, `memmove`, `memcmp` and the Windows stack probes are our own
//!   ([`routines`]), so a self-contained object still gives an executable that loads no library.
//!
//! Anything not understood is an error that names it; nothing is skipped silently.

pub mod ar;
pub mod coff;
pub mod elf;
pub mod macho;
pub mod routines;

use crate::ir::{ForeignFn, Module, Op};
use crate::native::x86::SectAddrs;
use crate::native::{Arch, Os};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

/// Marks a foreign function whose library is linked into the program: `static:<path>` replaces its name.
pub const STATIC: &str = "static:";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Text,
    Rodata,
    Data,
    Bss,
    /// Thread-local storage: refused when reached.
    Tls,
    /// Start-up or shut-down code (`.init_array`, `.CRT$X*`): refused when its object is used.
    Init,
}

#[derive(Debug)]
pub struct Section {
    pub name: String,
    pub kind: Kind,
    pub align: u64,
    pub size: u64,
    /// Empty for zeroed sections.
    pub bytes: Vec<u8>,
    pub relocs: Vec<Reloc>,
    /// The COMDAT group: of several with one key, only the first is kept.
    pub group: Option<String>,
    /// Sections that live exactly when this one does (the rest of its group).
    pub with: Vec<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bind {
    Local,
    Global,
    Weak,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Def {
    Undefined,
    In { section: usize, value: u64 },
    Common { size: u64, align: u64 },
    Absolute(u64),
}

#[derive(Debug)]
pub struct Symbol {
    pub name: String,
    pub bind: Bind,
    pub def: Def,
}

/// What a relocation writes; `S` is the target, `A` the addend, `P` the address of the field.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum How {
    /// `S + A`, 8 bytes.
    Abs64,
    /// `S + A`, 4 bytes, zero extended.
    Abs32,
    /// `S + A`, 4 bytes, sign extended.
    Abs32S,
    /// `S + A - P`, 4 bytes.
    Rel32,
    /// `S + A - P`, 8 bytes.
    Rel64,
    /// `S + A - image base`, 4 bytes (COFF).
    Rva32,
    /// `G + A - P`: the address of a table word that holds `S`.
    GotRel32,
    /// AArch64 `b`/`bl`.
    Branch26,
    /// AArch64 `adrp`.
    Page21,
    /// The low 12 bits of `S + A` in an `add` or a load/store whose offset is scaled by `1 << scale`.
    Lo12 {
        scale: u8,
    },
    GotPage21,
    GotLo12,
}

#[derive(Debug)]
pub struct Reloc {
    pub offset: u64,
    /// Index into the object's symbols.
    pub symbol: usize,
    pub how: How,
    pub addend: i64,
}

/// One object file.
#[derive(Debug, Default)]
pub struct Object {
    pub name: String,
    pub sections: Vec<Section>,
    pub symbols: Vec<Symbol>,
}

/// What one input file (or archive member) holds.
#[derive(Debug)]
pub enum Input {
    Object(Object),
    /// A short record of a Windows import library: `symbol` is exported by `dll`.
    Import {
        dll: String,
        symbol: String,
    },
}

/// The objects of one C input (an object file, or every member of an archive) as members for a static library,
/// each with the global names it defines.
pub fn members(path: &str, os: Os, arch: Arch) -> Result<Vec<crate::native::obj::Member>, String> {
    let data = std::fs::read(path).map_err(|e| format!("cannot read `{path}`: {e}"))?;
    let file = Path::new(path)
        .file_name()
        .map_or_else(|| path.to_string(), |n| n.to_string_lossy().into_owned());
    let parts: Vec<(String, &[u8])> = match ar::is_archive(&data) {
        true => ar::members(&data).map_err(|e| format!("`{path}`: {e}"))?,
        false => vec![(file, &data[..])],
    };
    let mut out = Vec::new();
    for (name, bytes) in parts {
        let defines = match read(&name, bytes, os, arch).map_err(|e| format!("`{path}`: {e}"))? {
            Input::Object(o) => o
                .symbols
                .into_iter()
                .filter(|s| s.bind != Bind::Local && s.def != Def::Undefined)
                .map(|s| match os {
                    // The reader drops the underscore that Mach-O puts before a C name.
                    Os::MacOs => format!("_{}", s.name),
                    _ => s.name,
                })
                .collect(),
            Input::Import { symbol, .. } => vec![format!("__imp_{symbol}"), symbol],
        };
        out.push(crate::native::obj::Member {
            name,
            bytes: bytes.to_vec(),
            hole: None,
            defines,
        });
    }
    Ok(out)
}

// ---- Reading bytes ------------------------------------------------------------------------------------

/// Bounds-checked little-endian reads: a damaged file is an error, never a panic.
#[derive(Clone, Copy)]
pub struct Bytes<'a>(pub &'a [u8]);

impl<'a> Bytes<'a> {
    pub fn get(&self, at: u64, len: u64) -> Result<&'a [u8], String> {
        at.checked_add(len)
            .filter(|&end| end <= self.0.len() as u64)
            .map(|end| &self.0[at as usize..end as usize])
            .ok_or_else(|| "the file is cut short or damaged".to_string())
    }
    pub fn u8(&self, at: u64) -> Result<u8, String> {
        Ok(self.get(at, 1)?[0])
    }
    pub fn u16(&self, at: u64) -> Result<u16, String> {
        Ok(u16::from_le_bytes(self.get(at, 2)?.try_into().unwrap()))
    }
    pub fn u32(&self, at: u64) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.get(at, 4)?.try_into().unwrap()))
    }
    pub fn u64(&self, at: u64) -> Result<u64, String> {
        Ok(u64::from_le_bytes(self.get(at, 8)?.try_into().unwrap()))
    }
    /// The bytes from `at` up to a zero.
    pub fn cstr(&self, at: u64) -> Result<String, String> {
        let rest = self.get(at, (self.0.len() as u64).saturating_sub(at))?;
        let end = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
        Ok(String::from_utf8_lossy(&rest[..end]).into_owned())
    }
}

/// The largest section an input may ask for: a damaged size must not exhaust memory.
pub const MAX_SECTION: u64 = 1 << 30;

/// Reads one object or import record for the given target.
pub fn read(name: &str, data: &[u8], os: Os, arch: Arch) -> Result<Input, String> {
    let r = match os {
        Os::Linux => elf::read(data, arch).map(Input::Object),
        Os::Windows => coff::read(data, arch),
        Os::MacOs => macho::read(data).map(Input::Object),
    };
    let mut r = r.map_err(|e| format!("{name}: {e}"))?;
    if let Input::Object(o) = &mut r {
        o.name = name.to_string();
        validate(o).map_err(|e| format!("{name}: {e}"))?;
    }
    Ok(r)
}

/// Every index and offset in the model is in range.
fn validate(o: &Object) -> Result<(), String> {
    let bad = || "the file is damaged".to_string();
    for s in &o.symbols {
        if let Def::In { section, value } = s.def {
            if o.sections.get(section).is_none_or(|x| value > x.size) {
                return Err(bad());
            }
        }
    }
    for s in &o.sections {
        for r in &s.relocs {
            let width = match r.how {
                How::Abs64 | How::Rel64 => 8,
                _ => 4,
            };
            if r.symbol >= o.symbols.len()
                || r.offset
                    .checked_add(width)
                    .is_none_or(|e| e > s.bytes.len() as u64)
            {
                return Err(bad());
            }
        }
    }
    Ok(())
}

// ---- Finding the inputs -------------------------------------------------------------------------------

/// Whether a `@link` name is a file that is linked into the program.
pub fn is_static_file(name: &str) -> bool {
    [".o", ".obj", ".a", ".lib"]
        .iter()
        .any(|e| name.ends_with(e))
}

/// Finds the static inputs of the module's foreign functions and marks them ([`STATIC`]). A file name is looked
/// for in the `--lib-path` directories, then beside the program (`base`). A bare name is static when a
/// `--lib-path` directory holds a static library of that name and no shared one.
pub fn locate(m: &mut Module, os: Os, lib_path: &[String], base: &Path) -> Result<bool, String> {
    let mut any = false;
    for f in &mut m.foreign {
        let Some(lib) = f.lib.as_deref() else {
            continue;
        };
        let found: Option<PathBuf> = if is_static_file(lib) {
            let p = Path::new(lib);
            let tries = lib_path
                .iter()
                .map(|d| Path::new(d).join(p))
                .chain([base.join(p)]);
            let hit = if p.is_absolute() {
                Some(p.to_path_buf())
            } else {
                tries.into_iter().find(|t| t.is_file())
            };
            Some(hit.filter(|h| h.is_file()).ok_or_else(|| {
                format!("`@link(\"{lib}\")`: no such file beside the program or in `--lib-path`")
            })?)
        } else if !lib.contains('.') && !lib.contains('/') {
            let (shared, archives): (String, [String; 2]) = match os {
                Os::Linux => (
                    format!("lib{lib}.so"),
                    [format!("lib{lib}.a"), String::new()],
                ),
                Os::MacOs => (
                    format!("lib{lib}.dylib"),
                    [format!("lib{lib}.a"), String::new()],
                ),
                Os::Windows => (
                    format!("{lib}.dll"),
                    [format!("{lib}.lib"), format!("lib{lib}.a")],
                ),
            };
            lib_path.iter().find_map(|d| {
                let d = Path::new(d);
                if d.join(&shared).exists() {
                    return None;
                }
                archives
                    .iter()
                    .filter(|a| !a.is_empty())
                    .map(|a| d.join(a))
                    .find(|p| p.is_file())
            })
        } else {
            None
        };
        if let Some(p) = found {
            f.lib = Some(format!("{STATIC}{}", p.display()));
            any = true;
        }
    }
    Ok(any)
}

/// Whether a foreign function is linked into the program.
pub fn is_static(f: &ForeignFn) -> bool {
    f.lib.as_deref().is_some_and(|l| l.starts_with(STATIC))
}

/// Whether the module has anything to link.
pub fn has_static(m: &Module) -> bool {
    m.foreign.iter().any(is_static)
}

// ---- Resolving ----------------------------------------------------------------------------------------

/// Functions of the C and maths libraries that an object may call: they are imported from the system.
/// A name that is not here, not defined by an input and not declared by the program is an error.
const C_LIBRARY: &str = "abort abs access acos acosh aligned_alloc asctime asin asinh atan atan2 atanh atexit atof \
 atoi atol atoll bsearch calloc cbrt ceil ceilf clearerr clock clock_gettime close copysign cos cosf cosh ctime \
 difftime div dup dup2 erf erfc exit exp exp2 expf expm1 fabs fabsf fclose fdim fdopen feof ferror fflush fgetc \
 fgetpos fgets fileno floor floorf fma fmax fmin fmod fmodf fopen fprintf fputc fputs fread free freopen frexp \
 fscanf fseek fsetpos fstat ftell fwrite getc getchar getenv getpid gettimeofday gmtime hypot ilogb isalnum \
 isalpha isatty isblank iscntrl isdigit isgraph islower isprint ispunct isspace isupper isxdigit labs ldexp \
 ldiv lgamma llabs lldiv llrint llround localeconv localtime log log10 log1p log2 logb logf longjmp lrint \
 lround lseek malloc mblen mbstowcs mbtowc memchr mkdir mktime mmap modf munmap nanosleep nan nearbyint \
 nextafter open perror posix_memalign pow powf printf pthread_cond_broadcast pthread_cond_destroy \
 pthread_cond_init pthread_cond_signal pthread_cond_wait pthread_create pthread_detach pthread_join \
 pthread_mutex_destroy pthread_mutex_init pthread_mutex_lock pthread_mutex_trylock pthread_mutex_unlock \
 pthread_once pthread_self putc putchar puts qsort raise rand read realloc remainder remove remquo rename \
 rewind rint round roundf scalbn scanf setbuf setenv setjmp setlocale setvbuf signal sin sinf sinh snprintf \
 sprintf sqrt sqrtf srand sscanf stat strcat strchr strcmp strcoll strcpy strcspn strdup strerror strftime \
 strlen strncat strncmp strncpy strndup strnlen strpbrk strrchr strspn strstr strtod strtof strtok strtok_r \
 strtol strtold strtoll strtoul strtoull strxfrm sysconf system tan tanf tanh tgamma time tmpfile tmpnam \
 tolower toupper trunc truncf ungetc unlink unsetenv usleep vfprintf vprintf vsnprintf vsprintf vsscanf \
 wcstombs wctomb write __errno_location __error __assert_fail __assert_rtn __ctype_b_loc __ctype_tolower_loc \
 __ctype_toupper_loc __isoc99_sscanf __isoc99_fscanf __isoc23_strtol __isoc23_strtoul __isoc23_strtoll \
 __isoc23_strtoull __isoc23_sscanf __memcpy_chk __memmove_chk __memset_chk __printf_chk __fprintf_chk \
 __snprintf_chk __sprintf_chk __strcpy_chk __strcat_chk __stack_chk_fail __acrt_iob_func __stdio_common_vfprintf \
 __stdio_common_vsprintf __stdio_common_vsscanf _errno _wfopen _open _close _read _write";

/// Variables of the C library. An object reaches one through a table word the loader fills (position-independent
/// code, and all code for macOS); code that expects the variable itself at a fixed place cannot be linked.
const C_VARIABLES: &str =
    "stdin stdout stderr environ errno optarg optind __stdinp __stdoutp __stderrp \
 __stack_chk_guard _environ timezone daylight";

fn is_c_variable(name: &str) -> bool {
    C_VARIABLES.split_ascii_whitespace().any(|n| n == name)
}

/// The formatted input and output functions are inline in the Windows headers: `ucrtbase.dll` exports none of
/// them under these names.
const NOT_ON_WINDOWS: &str =
    "printf fprintf sprintf snprintf vprintf vfprintf vsprintf vsnprintf scanf fscanf sscanf";

fn is_c_library(name: &str, os: Os) -> bool {
    let has = |list: &str| list.split_ascii_whitespace().any(|n| n == name);
    has(C_LIBRARY) && !(os == Os::Windows && has(NOT_ON_WINDOWS))
}

/// Where a symbol ends up.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Place {
    /// (object, section, offset)
    Section(usize, usize, u64),
    /// Offset in the zeroed blob (common symbols).
    Common(String),
    Absolute(u64),
    /// One of our routines: its offset in the code blob.
    Routine(&'static str),
    /// A function of a library: the index of the module's foreign function.
    Import(usize),
    /// An undefined weak symbol.
    Zero,
}

struct Linker {
    objects: Vec<Object>,
    /// Archive members that nothing has asked for yet.
    lazy: Vec<Option<Object>>,
    /// Which lazy member defines a name (the first one wins).
    offered: HashMap<String, usize>,
    /// Global definitions: (object, symbol, weak).
    defs: HashMap<String, (usize, usize, bool)>,
    commons: HashMap<String, (u64, u64)>,
    groups: HashSet<String>,
    dropped: HashSet<(usize, usize)>,
    /// Import library records: symbol to DLL.
    dlls: HashMap<String, String>,
}

impl Linker {
    fn add(&mut self, o: Object) -> Result<(), String> {
        let at = self.objects.len();
        let mut mine = HashSet::new();
        for (i, s) in o.sections.iter().enumerate() {
            if s.kind == Kind::Init {
                return Err(format!(
                    "{}: `{}` holds code that runs before `main` or after it (constructors), which is not supported yet",
                    o.name, s.name
                ));
            }
            if let Some(g) = &s.group {
                if !mine.contains(g) && !self.groups.insert(g.clone()) {
                    self.dropped.insert((at, i));
                } else {
                    mine.insert(g.clone());
                }
            }
        }
        for (i, s) in o.symbols.iter().enumerate() {
            if s.bind == Bind::Local {
                continue;
            }
            match s.def {
                Def::Undefined => {}
                Def::Common { size, align } => {
                    let c = self.commons.entry(s.name.clone()).or_insert((0, 1));
                    *c = (c.0.max(size), c.1.max(align));
                }
                Def::In { section, .. } if self.dropped.contains(&(at, section)) => {}
                Def::In { .. } | Def::Absolute(_) => {
                    let weak = s.bind == Bind::Weak;
                    match self.defs.get(&s.name) {
                        None => {
                            self.defs.insert(s.name.clone(), (at, i, weak));
                        }
                        Some(&(_, _, true)) if !weak => {
                            self.defs.insert(s.name.clone(), (at, i, weak));
                        }
                        Some(&(first, _, false)) if !weak => {
                            return Err(format!(
                                "`{}` is defined twice: in {} and in {}",
                                s.name, self.objects[first].name, o.name
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }
        self.objects.push(o);
        Ok(())
    }

    fn defined(&self, name: &str) -> bool {
        self.defs.contains_key(name) || self.commons.contains_key(name)
    }

    /// Takes archive members until nothing they define is still wanted.
    fn pull(&mut self, roots: &[String]) -> Result<(), String> {
        let mut wanted: Vec<String> = roots.to_vec();
        let mut scanned = 0;
        loop {
            while scanned < self.objects.len() {
                wanted.extend(
                    self.objects[scanned]
                        .symbols
                        .iter()
                        .filter(|s| s.def == Def::Undefined && s.bind == Bind::Global)
                        .map(|s| s.name.clone()),
                );
                scanned += 1;
            }
            let Some(name) = wanted.pop() else {
                return Ok(());
            };
            if self.defined(&name) {
                continue;
            }
            if let Some(o) = self.offered.get(&name).and_then(|&k| self.lazy[k].take()) {
                self.add(o)?;
            }
        }
    }
}

/// Reads every input the module names.
fn load(m: &Module, os: Os, arch: Arch) -> Result<Linker, String> {
    let mut l = Linker {
        objects: Vec::new(),
        lazy: Vec::new(),
        offered: HashMap::new(),
        defs: HashMap::new(),
        commons: HashMap::new(),
        groups: HashSet::new(),
        dropped: HashSet::new(),
        dlls: HashMap::new(),
    };
    let mut seen = HashSet::new();
    for f in &m.foreign {
        let Some(path) = f.lib.as_deref().and_then(|x| x.strip_prefix(STATIC)) else {
            continue;
        };
        if !seen.insert(path.to_string()) {
            continue;
        }
        let data = std::fs::read(path).map_err(|e| format!("cannot read {path}: {e}"))?;
        if !ar::is_archive(&data) {
            match read(path, &data, os, arch)? {
                Input::Object(o) => l.add(o)?,
                Input::Import { dll, symbol } => {
                    l.dlls.insert(symbol, dll);
                }
            }
            continue;
        }
        for (member, bytes) in ar::members(&data).map_err(|e| format!("{path}: {e}"))? {
            match read(&format!("{path}({member})"), bytes, os, arch)? {
                Input::Import { dll, symbol } => {
                    l.dlls.insert(symbol, dll);
                }
                Input::Object(o) => {
                    let k = l.lazy.len();
                    for s in &o.symbols {
                        if s.bind != Bind::Local && s.def != Def::Undefined {
                            l.offered.entry(s.name.clone()).or_insert(k);
                        }
                    }
                    l.lazy.push(Some(o));
                }
            }
        }
    }
    Ok(l)
}

// ---- Layout -------------------------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Area {
    Text = 0,
    Rodata = 1,
    Data = 2,
    Bss = 3,
}

#[derive(Clone, Copy, Debug)]
enum Target {
    At(Area, u64),
    /// The word the loader fills for the module's foreign function.
    Slot(usize),
    Value(u64),
}

struct Fix {
    area: Area,
    at: u64,
    how: How,
    to: Target,
    addend: i64,
    /// For the message when the field cannot hold the value.
    what: String,
}

/// The linked inputs: four blobs and what is still to be written into them.
pub struct Linked {
    /// The blobs of code, constants and data; the zeroed one has only a size.
    pub blobs: [Vec<u8>; 3],
    pub bss: u64,
    /// The largest alignment a part of each area asks for (at least 16).
    pub align: [u64; 4],
    /// For each foreign function of the module that is linked in: its offset in the code blob. For a variable,
    /// the offset of a word there that holds the distance from itself to the variable.
    pub entry: Vec<Option<u64>>,
    fixes: Vec<Fix>,
}

impl Linked {
    /// The offsets (in the data blob) of the words that hold absolute addresses, which a system that moves the
    /// program in memory has to adjust.
    pub fn rebases(&self) -> Vec<u64> {
        self.fixes
            .iter()
            .filter(|f| f.how == How::Abs64 && matches!(f.to, Target::At(..) | Target::Slot(_)))
            .map(|f| f.at)
            .collect()
    }

    /// The object with a field that holds an absolute address which a moved image could not put right: a 4-byte one
    /// (C built without `-fPIC`), or one in code or in constants, which are not writable. The loader puts a library
    /// where it likes, and only whole words of data are told so.
    pub fn position_dependent(&self) -> Option<&str> {
        let fixed = |f: &&Fix| {
            let absolute = match f.how {
                How::Abs32 | How::Abs32S => true,
                How::Abs64 => f.area != Area::Data,
                _ => false,
            };
            absolute && matches!(f.to, Target::At(..) | Target::Slot(_))
        };
        let first = self.fixes.iter().find(fixed)?;
        first.what.split(": relocation").next()
    }

    /// Writes every relocated field, now that the addresses are known. `base[a]` is where area `a`'s blob starts,
    /// `slot(k)` the address of the loader's word for foreign function `k`, `blobs` the bytes to patch.
    pub fn apply(
        &self,
        base: [u64; 4],
        image_base: u64,
        slot: impl Fn(usize) -> u64,
        blobs: [&mut [u8]; 3],
    ) -> Result<(), String> {
        for f in &self.fixes {
            let p = base[f.area as usize] + f.at;
            let s = match f.to {
                Target::At(a, off) => base[a as usize] + off,
                Target::Slot(k) => slot(k),
                Target::Value(v) => v,
            };
            let v = (s as i64).wrapping_add(f.addend);
            let out = &mut blobs[f.area as usize][f.at as usize..];
            patch(out, f.how, v, p, image_base).map_err(|e| format!("{}: {e}", f.what))?;
        }
        Ok(())
    }
}

fn patch(out: &mut [u8], how: How, v: i64, p: u64, image_base: u64) -> Result<(), String> {
    let far = || "the target is out of this relocation's range".to_string();
    let word = |out: &[u8]| u32::from_le_bytes(out[..4].try_into().unwrap());
    let put = |out: &mut [u8], w: u32| out[..4].copy_from_slice(&w.to_le_bytes());
    let rel = v.wrapping_sub(p as i64);
    match how {
        How::Abs64 => out[..8].copy_from_slice(&v.to_le_bytes()),
        How::Rel64 => out[..8].copy_from_slice(&rel.to_le_bytes()),
        How::Abs32 => put(out, u32::try_from(v).map_err(|_| far())?),
        How::Abs32S => put(out, i32::try_from(v).map_err(|_| far())? as u32),
        How::Rva32 => put(
            out,
            u32::try_from(v.wrapping_sub(image_base as i64)).map_err(|_| far())?,
        ),
        How::Rel32 | How::GotRel32 => put(out, i32::try_from(rel).map_err(|_| far())? as u32),
        How::Branch26 => {
            if !(-(1 << 27)..1 << 27).contains(&rel) || rel & 3 != 0 {
                return Err(far());
            }
            let w = word(out) & 0xFC00_0000;
            put(out, w | ((rel >> 2) as u32 & 0x03FF_FFFF));
        }
        How::Page21 | How::GotPage21 => {
            let pages = (v >> 12) - (p as i64 >> 12);
            if !(-(1 << 20)..1 << 20).contains(&pages) {
                return Err(far());
            }
            let imm = pages as u32 & 0x1F_FFFF;
            let w = word(out) & 0x9F00_001F;
            put(out, w | (imm & 3) << 29 | (imm >> 2) << 5);
        }
        How::Lo12 { scale } => lo12(out, v, scale)?,
        How::GotLo12 => lo12(out, v, 3)?,
    }
    Ok(())
}

fn lo12(out: &mut [u8], v: i64, scale: u8) -> Result<(), String> {
    let low = v as u32 & 0xFFF;
    if low & ((1 << scale) - 1) != 0 {
        return Err("the target is not aligned for this access".to_string());
    }
    let w = u32::from_le_bytes(out[..4].try_into().unwrap()) & !(0xFFF << 10);
    out[..4].copy_from_slice(&(w | (low >> scale) << 10).to_le_bytes());
    Ok(())
}

struct Layout {
    blobs: [Vec<u8>; 3],
    bss: u64,
    align: [u64; 4],
}

impl Layout {
    fn add(&mut self, area: Area, bytes: &[u8], size: u64, align: u64) -> u64 {
        let a = align.max(1);
        let k = area as usize;
        self.align[k] = self.align[k].max(a);
        if area == Area::Bss {
            let at = self.bss.div_ceil(a) * a;
            self.bss = at + size;
            return at;
        }
        let blob = &mut self.blobs[k];
        let at = (blob.len() as u64).div_ceil(a) * a;
        // Padding in code is never run; `int3` or `udf` would do, and zero is `udf` on AArch64.
        blob.resize(at as usize, 0);
        blob.extend_from_slice(bytes);
        blob.resize((at + size) as usize, 0);
        at
    }
}

/// Links the module's static inputs. The module that comes back has, after the program's own foreign functions,
/// one for each library function the inputs call, so that the loader's tables hold them too.
pub fn link(m: &Module, os: Os, arch: Arch) -> Result<(Module, Linked), String> {
    let mut m = m.clone();
    let mut l = load(&m, os, arch)?;
    let used: HashSet<usize> = m
        .funcs
        .iter()
        .flat_map(|f| &f.insts)
        .filter_map(|i| match &i.op {
            Op::CallForeign(k, ..) | Op::ForeignAddr(k) => Some(*k as usize),
            _ => None,
        })
        .collect();
    let roots: Vec<(usize, String)> = m
        .foreign
        .iter()
        .enumerate()
        .filter(|(k, f)| is_static(f) && used.contains(k))
        .map(|(k, f)| (k, f.symbol.clone()))
        .collect();
    l.pull(&roots.iter().map(|r| r.1.clone()).collect::<Vec<_>>())?;

    // What a name means, wherever it is used.
    let resolve = |m: &mut Module,
                   l: &Linker,
                   name: &str,
                   weak: bool,
                   from: &str|
     -> Result<Place, String> {
        if let Some(&(o, s, _)) = l.defs.get(name) {
            return Ok(match l.objects[o].symbols[s].def {
                Def::In { section, value } => Place::Section(o, section, value),
                Def::Absolute(v) => Place::Absolute(v),
                _ => Place::Zero,
            });
        }
        if l.commons.contains_key(name) {
            return Ok(Place::Common(name.to_string()));
        }
        if let Some(r) = routines::name(name) {
            return Ok(Place::Routine(r));
        }
        // Import tables name a function `__imp_x` for the word that holds its address.
        let plain = name.strip_prefix("__imp_").unwrap_or(name);
        if let Some(k) = m
            .foreign
            .iter()
            .position(|f| !is_static(f) && f.symbol == plain)
        {
            return Ok(Place::Import(k));
        }
        let lib = l.dlls.get(plain).cloned();
        if lib.is_some() || is_c_library(plain, os) || is_c_variable(plain) {
            m.foreign.push(ForeignFn {
                lib,
                symbol: plain.to_string(),
                params: Vec::new(),
                locs: Vec::new(),
                ret: crate::ir::IrTy::Void,
                ret_regs: Vec::new(),
                variadic: false,
                data: false,
            });
            return Ok(Place::Import(m.foreign.len() - 1));
        }
        if weak {
            return Ok(Place::Zero);
        }
        Err(format!(
            "undefined symbol `{name}`, used by {from}: no input defines it and it is not a C library function"
        ))
    };

    // Mark what the roots reach, section by section.
    let mut live: Vec<(usize, usize)> = Vec::new();
    let mut marked = HashSet::new();
    let mut names: HashMap<(usize, usize), Place> = HashMap::new();
    let mut commons: Vec<String> = Vec::new();
    let mut needed_routines: Vec<&'static str> = Vec::new();
    let mut todo: Vec<Place> = Vec::new();
    let mut entries: Vec<(usize, Place)> = Vec::new();
    for (k, name) in &roots {
        let p = resolve(&mut m, &l, name, false, "the program")?;
        let found = match p {
            Place::Section(..) => true,
            Place::Routine(_) => !m.foreign[*k].data,
            Place::Common(_) => m.foreign[*k].data,
            _ => false,
        };
        if !found {
            return Err(format!(
                "`{name}` is not defined by {}",
                m.foreign[*k]
                    .lib
                    .as_deref()
                    .unwrap_or("")
                    .trim_start_matches(STATIC)
            ));
        }
        entries.push((*k, p.clone()));
        todo.push(p);
    }
    while let Some(p) = todo.pop() {
        match p {
            Place::Section(o, s, _) => {
                if !marked.insert((o, s)) {
                    continue;
                }
                let sec = &l.objects[o].sections[s];
                if sec.kind == Kind::Tls {
                    return Err(format!(
                        "{}: `{}` is thread-local storage, which is not supported yet",
                        l.objects[o].name, sec.name
                    ));
                }
                live.push((o, s));
                for &w in &sec.with {
                    todo.push(Place::Section(o, w, 0));
                }
                for r in &sec.relocs {
                    let sym = &l.objects[o].symbols[r.symbol];
                    // A local or in-place definition, unless a strong one elsewhere replaces a weak one or the
                    // section belongs to a group that lost.
                    let own = match sym.def {
                        Def::In { section, value } if sym.bind == Bind::Local => {
                            Some(Place::Section(o, section, value))
                        }
                        Def::Absolute(v) if sym.bind == Bind::Local => Some(Place::Absolute(v)),
                        _ => None,
                    };
                    let place = match own {
                        Some(p) => p,
                        None => resolve(
                            &mut m,
                            &l,
                            &sym.name,
                            sym.bind == Bind::Weak,
                            &l.objects[o].name,
                        )?,
                    };
                    names.insert((o, r.symbol), place.clone());
                    todo.push(place);
                }
            }
            Place::Common(n) => {
                if !commons.contains(&n) {
                    commons.push(n);
                }
            }
            Place::Routine(r) if !needed_routines.contains(&r) => needed_routines.push(r),
            _ => {}
        }
    }

    // Lay out in input order, so that the output does not depend on how the marking walked.
    live.sort_unstable();
    commons.sort_unstable();
    needed_routines.sort_unstable();
    let mut lay = Layout {
        blobs: Default::default(),
        bss: 0,
        align: [16; 4],
    };
    let mut at: HashMap<(usize, usize), (Area, u64)> = HashMap::new();
    for &(o, s) in &live {
        let sec = &l.objects[o].sections[s];
        // Constants with absolute addresses in them are data: a moved program has to write to them.
        let area = match sec.kind {
            Kind::Text => Area::Text,
            Kind::Rodata if !sec.relocs.iter().any(|r| r.how == How::Abs64) => Area::Rodata,
            Kind::Bss => Area::Bss,
            _ => Area::Data,
        };
        let off = lay.add(area, &sec.bytes, sec.size, sec.align);
        at.insert((o, s), (area, off));
    }
    let mut common_at = HashMap::new();
    for n in &commons {
        let (size, align) = l.commons[n];
        common_at.insert(n.clone(), lay.add(Area::Bss, &[], size, align));
    }
    let mut routine_at = HashMap::new();
    for r in &needed_routines {
        let code = routines::code(r, os, arch)
            .ok_or_else(|| format!("`{r}` is not available for this target"))?;
        routine_at.insert(*r, lay.add(Area::Text, code, code.len() as u64, 16));
    }

    let mut fixes = Vec::new();
    // The table of addresses that position-independent code reads, and the stubs that reach a library.
    let mut got: HashMap<String, u64> = HashMap::new();
    let mut stubs: HashMap<usize, u64> = HashMap::new();
    for &(o, s) in &live {
        let (area, off) = at[&(o, s)];
        let obj = &l.objects[o];
        for r in &obj.sections[s].relocs {
            let sym = &obj.symbols[r.symbol];
            let what = format!("{}: relocation against `{}`", obj.name, sym.name);
            let place = names[&(o, r.symbol)].clone();
            let wants_got = matches!(r.how, How::GotRel32 | How::GotPage21 | How::GotLo12)
                || sym.name.starts_with("__imp_");
            let mut to = match &place {
                Place::Section(po, ps, value) => match at.get(&(*po, *ps)) {
                    Some(&(a, base)) => Target::At(a, base + value),
                    None => return Err(format!("{what}: its section was discarded")),
                },
                Place::Common(n) => Target::At(Area::Bss, common_at[n]),
                Place::Absolute(v) => Target::Value(*v),
                Place::Routine(n) => Target::At(Area::Text, routine_at[n]),
                Place::Zero => Target::Value(0),
                // The loader's word holds the symbol's address, which is what a table reference reads.
                Place::Import(k) if wants_got => Target::Slot(*k),
                Place::Import(k) if !is_c_variable(&sym.name) => {
                    let stub = *stubs.entry(*k).or_insert_with(|| {
                        let (code, how, first, second) = routines::stub(arch);
                        let here = lay.add(Area::Text, code, code.len() as u64, 16);
                        let second = second.map(|(at, how)| (at, how, 0));
                        for (at, how, addend) in [Some((first.0, how, first.1)), second].into_iter().flatten() {
                            fixes.push(Fix {
                                area: Area::Text,
                                at: here + at,
                                how,
                                to: Target::Slot(*k),
                                addend,
                                what: what.clone(),
                            });
                        }
                        here
                    });
                    Target::At(Area::Text, stub)
                }
                Place::Import(_) => {
                    return Err(format!(
                        "{what}: this needs a C library variable at a fixed place; compile the C with `-fPIC`"
                    ))
                }
            };
            // `__imp_x` for a function we have: a word holding its address, like a table entry.
            if wants_got && !matches!(to, Target::Slot(_)) {
                let key = match &place {
                    Place::Section(a, b, c) => format!("s{a}.{b}.{c}"),
                    other => format!("{other:?}"),
                };
                let word = *got.entry(key).or_insert_with(|| {
                    let word = lay.add(Area::Data, &[0; 8], 8, 8);
                    fixes.push(Fix {
                        area: Area::Data,
                        at: word,
                        how: How::Abs64,
                        to,
                        addend: 0,
                        what: what.clone(),
                    });
                    word
                });
                to = Target::At(Area::Data, word);
            }
            if area == Area::Bss {
                return Err(format!("{what}: a zeroed section cannot be relocated"));
            }
            fixes.push(Fix {
                area,
                at: off + r.offset,
                how: r.how,
                to,
                addend: r.addend,
                what,
            });
        }
    }

    let mut entry = vec![None; m.foreign.len()];
    for (k, p) in entries {
        if m.foreign[k].data {
            // A word of code that says how far away the variable is, which holds wherever the program is put.
            let to = match &p {
                Place::Section(o, s, value) => {
                    at.get(&(*o, *s)).map(|&(a, b)| Target::At(a, b + value))
                }
                Place::Common(n) => Some(Target::At(Area::Bss, common_at[n])),
                _ => None,
            };
            let Some(to) = to else {
                return Err(format!("`{}` is not a variable", m.foreign[k].symbol));
            };
            let word = lay.add(Area::Text, &[0; 8], 8, 8);
            fixes.push(Fix {
                area: Area::Text,
                at: word,
                how: How::Rel64,
                to,
                addend: 0,
                what: m.foreign[k].symbol.clone(),
            });
            entry[k] = Some(word);
            continue;
        }
        entry[k] = Some(match p {
            Place::Section(o, s, value) => match at[&(o, s)] {
                (Area::Text, base) => base + value,
                _ => return Err(format!("`{}` is not a function", m.foreign[k].symbol)),
            },
            Place::Routine(n) => routine_at[n],
            _ => return Err(format!("`{}` is not a function", m.foreign[k].symbol)),
        });
    }
    Ok((
        m,
        Linked {
            blobs: lay.blobs,
            bss: lay.bss,
            align: lay.align,
            entry,
            fixes,
        },
    ))
}

/// Ignored by every reader: debugging, unwinding and tool notes.
pub fn is_noise(name: &str) -> bool {
    [
        ".debug",
        ".zdebug",
        ".note",
        ".comment",
        ".eh_frame",
        ".llvm",
        ".gnu.",
        ".drectve",
        ".pdata",
        ".xdata",
        ".voltbl",
        ".chks64",
        ".sxdata",
    ]
    .iter()
    .any(|p| name.starts_with(p))
}

/// Fields that only `SectAddrs` carries, in area order (the zeroed area follows the data).
pub fn bases(a: SectAddrs, at: [u64; 4]) -> [u64; 4] {
    [
        a.text + at[0],
        a.rodata + at[1],
        a.data + at[2],
        a.data + at[3],
    ]
}
