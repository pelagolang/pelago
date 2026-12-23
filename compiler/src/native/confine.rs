//! What the operating system itself refuses a sandboxed run (`run --sandbox`): a second layer under the
//! interpreter's own rules, for the day the interpreter has a bug. It is applied by the child to itself
//! and cannot be taken back.
//!
//! - **Linux (x86-64, AArch64):** a system-call filter (seccomp) with an allow list. While the program is
//!   compiled, files can only be opened for reading; while it runs, not at all. Nothing can be started,
//!   and there is no network. A call that is not on the list fails with "not permitted".
//! - **macOS:** the system's sandbox, from when the program starts to run: no files, no network, no new
//!   processes.
//! - **Windows:** no new processes, no code made at run time, and a low integrity level, so that the
//!   process cannot change the user's files or registry. Windows still lets it read files and use the
//!   network.
//!
//! Where the system offers none of this (an old or restricted kernel), the run goes on without it and
//! [`apply`] says so.

/// When the filter is applied.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    /// Before the program is compiled: the compiler reads source files.
    Compile,
    /// Before the program runs: it opens nothing.
    Run,
}

/// Takes away from this process what the program has no use for. Whether the system did.
pub fn apply(stage: Stage) -> bool {
    imp::apply(stage)
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
mod imp {
    use super::Stage;

    #[repr(C)]
    struct Insn {
        code: u16,
        jt: u8,
        jf: u8,
        k: u32,
    }

    #[repr(C)]
    struct Program {
        len: u16,
        filter: *const Insn,
    }

    extern "C" {
        fn prctl(option: i32, a: u64, b: u64, c: u64, d: u64) -> i32;
        fn syscall(number: i64, ...) -> i64;
    }

    const PR_SET_NO_NEW_PRIVS: i32 = 38;
    const SET_MODE_FILTER: u64 = 1;
    const FILTER_FLAG_TSYNC: u64 = 1;

    const LD_ABS: u16 = 0x20;
    const JEQ: u16 = 0x15;
    const JSET: u16 = 0x45;
    const RET: u16 = 0x06;

    const ALLOW: u32 = 0x7fff_0000;
    const KILL: u32 = 0x8000_0000;
    const ERRNO: u32 = 0x0005_0000;
    const EPERM: u32 = 1;
    const ENOSYS: u32 = 38;

    /// Offsets in the data a filter looks at: the number, the architecture, the low half of argument `n`.
    const NR: u32 = 0;
    const ARCH: u32 = 4;
    const fn arg(n: u32) -> u32 {
        16 + 8 * n
    }

    /// `O_WRONLY | O_RDWR | O_CREAT | O_TRUNC`, the same on both architectures.
    const WRITING: u32 = 1 | 2 | 0o100 | 0o1000;
    const CLONE_THREAD: u32 = 0x1_0000;

    #[cfg(target_arch = "x86_64")]
    mod nr {
        pub const ARCH: u32 = 0xc000_003e;
        pub const SECCOMP: i64 = 317;
        pub const CLONE: u32 = 56;
        pub const CLONE3: u32 = 435;
        pub const OPENAT: u32 = 257;
        pub const OPEN: Option<u32> = Some(2);
        /// read, write, close, fstat, poll, lseek, mmap, mprotect, munmap, brk, rt_sigaction,
        /// rt_sigprocmask, rt_sigreturn, readv, writev, sched_yield, mremap, madvise, nanosleep,
        /// getpid, exit, uname, sysinfo, sigaltstack, prctl, arch_prctl, gettid, futex,
        /// sched_getaffinity, set_tid_address, restart_syscall, clock_gettime, clock_getres,
        /// clock_nanosleep, exit_group, tgkill, newfstatat, set_robust_list, ppoll, prlimit64,
        /// seccomp (which can only take more away), getrandom, statx, rseq
        pub const ALWAYS: &[u32] = &[
            0, 1, 3, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 19, 20, 24, 25, 28, 35, 39, 60, 63, 99,
            131, 157, 158, 186, 202, 204, 218, 219, 228, 229, 230, 231, 234, 262, 273, 271, 302,
            317, 318, 332, 334,
        ];
        /// stat, lstat, access, getcwd, readlink, getdents64, readlinkat, faccessat, faccessat2
        pub const COMPILING: &[u32] = &[4, 6, 21, 79, 89, 217, 267, 269, 439];
    }

    #[cfg(target_arch = "aarch64")]
    mod nr {
        pub const ARCH: u32 = 0xc000_00b7;
        pub const SECCOMP: i64 = 277;
        pub const CLONE: u32 = 220;
        pub const CLONE3: u32 = 435;
        pub const OPENAT: u32 = 56;
        pub const OPEN: Option<u32> = None;
        /// close, lseek, read, write, readv, writev, ppoll, newfstatat, fstat, exit, exit_group,
        /// set_tid_address, futex, set_robust_list, nanosleep, clock_gettime, clock_getres,
        /// clock_nanosleep, sched_getaffinity, sched_yield, restart_syscall, tgkill, sigaltstack,
        /// rt_sigaction, rt_sigprocmask, rt_sigreturn, uname, prctl, getpid, gettid, sysinfo, brk,
        /// munmap, mremap, mmap, mprotect, madvise, prlimit64, seccomp (which can only take more away),
        /// getrandom, statx, rseq
        pub const ALWAYS: &[u32] = &[
            57, 62, 63, 64, 65, 66, 73, 79, 80, 93, 94, 96, 98, 99, 101, 113, 114, 115, 123, 124,
            128, 131, 132, 134, 135, 139, 160, 167, 172, 178, 179, 214, 215, 216, 222, 226, 233,
            261, 277, 278, 291, 293,
        ];
        /// getcwd, faccessat, getdents64, readlinkat, faccessat2
        pub const COMPILING: &[u32] = &[17, 48, 61, 78, 439];
    }

    fn insn(code: u16, k: u32) -> Insn {
        Insn {
            code,
            jt: 0,
            jf: 0,
            k,
        }
    }

    fn when(code: u16, k: u32, jt: u8, jf: u8) -> Insn {
        Insn { code, jt, jf, k }
    }

    /// For call `call`: allowed when the bits `bits` of argument `n` are all clear (`clear`), or when
    /// one of them is set (not `clear`).
    fn by_argument(out: &mut Vec<Insn>, call: u32, n: u32, bits: u32, clear: bool) {
        out.push(when(JEQ, call, 0, 4));
        out.push(insn(LD_ABS, arg(n)));
        let (yes, no) = if clear { (1, 0) } else { (0, 1) };
        out.push(when(JSET, bits, yes, no));
        out.push(insn(RET, ALLOW));
        out.push(insn(RET, ERRNO | EPERM));
    }

    fn filter(stage: Stage) -> Vec<Insn> {
        let mut f = vec![
            insn(LD_ABS, ARCH),
            when(JEQ, nr::ARCH, 1, 0),
            insn(RET, KILL),
            insn(LD_ABS, NR),
        ];
        // Threads, never processes. `clone3` hides its flags from a filter; "no such call" makes the
        // C library use `clone`.
        f.push(when(JEQ, nr::CLONE3, 0, 1));
        f.push(insn(RET, ERRNO | ENOSYS));
        by_argument(&mut f, nr::CLONE, 0, CLONE_THREAD, false);
        let mut allowed = nr::ALWAYS.to_vec();
        if stage == Stage::Compile {
            allowed.extend_from_slice(nr::COMPILING);
            by_argument(&mut f, nr::OPENAT, 2, WRITING, true);
            if let Some(open) = nr::OPEN {
                by_argument(&mut f, open, 1, WRITING, true);
            }
        }
        for call in allowed {
            f.push(when(JEQ, call, 0, 1));
            f.push(insn(RET, ALLOW));
        }
        f.push(insn(RET, ERRNO | EPERM));
        f
    }

    pub fn apply(stage: Stage) -> bool {
        let f = filter(stage);
        let program = Program {
            len: f.len() as u16,
            filter: f.as_ptr(),
        };
        // SAFETY: the program points at `f`, which the kernel copies during the call.
        unsafe {
            prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                && syscall(
                    nr::SECCOMP,
                    SET_MODE_FILTER,
                    FILTER_FLAG_TSYNC,
                    &program as *const Program,
                ) == 0
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::Stage;
    use std::ffi::c_char;

    extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> i32;
    }

    pub fn apply(stage: Stage) -> bool {
        // A process can enter the sandbox once, so it does when the rules are strictest.
        if stage == Stage::Compile {
            return true;
        }
        let profile = c"(version 1)(allow default)(deny network*)(deny file-read*)(deny file-write*)(deny process-exec*)(deny process-fork)";
        let mut error = std::ptr::null_mut();
        // SAFETY: a zero-terminated profile and a place for the message, which is left to the process's end.
        unsafe { sandbox_init(profile.as_ptr(), 0, &mut error) == 0 }
    }
}

#[cfg(windows)]
mod imp {
    use super::Stage;
    use std::ffi::c_void;

    #[repr(C)]
    struct Label {
        sid: *mut c_void,
        attributes: u32,
    }

    extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetProcessMitigationPolicy(policy: i32, value: *const u32, size: usize) -> i32;
        fn CloseHandle(handle: isize) -> i32;
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn OpenProcessToken(process: isize, access: u32, token: *mut isize) -> i32;
        fn ConvertStringSidToSidW(text: *const u16, sid: *mut *mut c_void) -> i32;
        fn SetTokenInformation(token: isize, class: i32, info: *const Label, size: u32) -> i32;
        fn GetLengthSid(sid: *mut c_void) -> u32;
    }

    const DYNAMIC_CODE: i32 = 2;
    const CHILD_PROCESS: i32 = 13;
    const TOKEN_QUERY: u32 = 8;
    const TOKEN_ADJUST_DEFAULT: u32 = 0x80;
    const TOKEN_INTEGRITY_LEVEL: i32 = 25;
    const GROUP_INTEGRITY: u32 = 0x20;

    fn lower_integrity() -> bool {
        // The low mandatory level.
        let text: Vec<u16> = "S-1-16-4096\0".encode_utf16().collect();
        // SAFETY: plain calls on this process's own token; the identifier stays for the process's life.
        unsafe {
            let mut token = 0isize;
            let access = TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
            if OpenProcessToken(GetCurrentProcess(), access, &mut token) == 0 {
                return false;
            }
            let mut sid = std::ptr::null_mut();
            let mut done = false;
            if ConvertStringSidToSidW(text.as_ptr(), &mut sid) != 0 {
                let label = Label {
                    sid,
                    attributes: GROUP_INTEGRITY,
                };
                let size = std::mem::size_of::<Label>() as u32 + GetLengthSid(sid);
                done = SetTokenInformation(token, TOKEN_INTEGRITY_LEVEL, &label, size) != 0;
            }
            CloseHandle(token);
            done
        }
    }

    pub fn apply(stage: Stage) -> bool {
        if stage == Stage::Compile {
            return true;
        }
        let on = 1u32;
        // SAFETY: each policy is one 32-bit word of flags, whose first bit turns it on.
        let policies = unsafe {
            let children = SetProcessMitigationPolicy(CHILD_PROCESS, &on, 4) != 0;
            let code = SetProcessMitigationPolicy(DYNAMIC_CODE, &on, 4) != 0;
            children && code
        };
        lower_integrity() && policies
    }
}

#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ),
    target_os = "macos",
    windows
)))]
mod imp {
    pub fn apply(_: super::Stage) -> bool {
        false
    }
}

/// For tests (`PELAGO_SANDBOX_PROBE=<file>` in a sandboxed child): tries what the filter is there to
/// refuse and says what happened.
pub fn probe(file: &str) -> String {
    let word = |ok: bool| if ok { "allowed" } else { "refused" };
    let read = std::fs::File::open(file).is_ok();
    let write = std::fs::write(format!("{file}.new"), "x").is_ok();
    let spawn = std::env::current_exe()
        .and_then(|exe| std::process::Command::new(exe).arg("keywords").output())
        .is_ok();
    let network = std::net::TcpListener::bind("127.0.0.1:0").is_ok();
    let thread = std::thread::Builder::new()
        .spawn(|| 1)
        .is_ok_and(|t| t.join().is_ok());
    format!(
        "read={} write={} spawn={} network={} thread={}",
        word(read),
        word(write),
        word(spawn),
        word(network),
        word(thread)
    )
}
