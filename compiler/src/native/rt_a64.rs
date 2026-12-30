//! The runtime for AArch64, written as machine code like `rt.rs` is for x86-64:
//! process start, output, the stop routine, the allocator and the routines the generator calls
//! (`memcpy`, `fmod`). The behaviour is the same as the x86-64 runtime's; see `rt.rs` for the
//! state layout (`STATE_SIZE` bytes at the start of `.data`).
//!
//! Internal calling convention: arguments in `x0` to `x7`, result in `x0` (`d0` for floats). A
//! routine may change `x0` to `x17` and the flags; it keeps `x19` to `x28`, `x29` and the stack
//! pointer. The system call numbers are the generic Linux ones (`write` 64, `exit_group` 94,
//! `mmap` 222, ...), not the x86-64 ones.
//!
//! On Windows the same routines call `kernel32` through the import table (`win_call`). Those calls
//! may change `x0` to `x17`, `v0` to `v7` and the flags and keep `x19` and up, which is what this
//! runtime promises already; `x18` is the system's and is never touched. Windows and macOS have no
//! `mremap`, so a large block reserves address space for eight times its length and grows inside it
//! (Windows commits the pages as they are needed); Windows also reserves and commits its stack at once
//! (it is only touched as it is used) with a guard page 256 KiB above its base.
//!
//! State words (see `rt.rs`): 144 the base of our stack (0: the system's), 152 the top of the stack
//! the Windows fault handler runs on (0: none), 160 scratch for `VirtualProtect` and `GetConsoleMode`.

use super::a64::*;
use super::elf::Blob;
use super::rt::{
    CHUNK_BYTES, CHUNK_TABLE, CHUNK_TABLE_ENTRIES, IMP_ADD_VEH, IMP_CLOSE_HANDLE, IMP_COMMAND_LINE,
    IMP_COMPUTER_NAME, IMP_CPU_FEATURE, IMP_CREATE_DIRECTORY, IMP_CREATE_FILE, IMP_CREATE_THREAD,
    IMP_DELETE_FILE, IMP_ENVIRONMENT, IMP_EXIT_PROCESS, IMP_FILE_ATTRIBUTES,
    IMP_FILE_INFO_BY_HANDLE, IMP_FLUSH_FILE_BUFFERS, IMP_GET_CONSOLE_MODE, IMP_GET_CWD,
    IMP_GET_LAST_ERROR, IMP_GET_OUTPUT_CP, IMP_GET_PID, IMP_GET_PROC_ADDRESS, IMP_GET_STD_HANDLE,
    IMP_IOCTL, IMP_LOAD_LIBRARY, IMP_MOVE_FILE, IMP_MULTI_BYTE, IMP_PERF_COUNTER,
    IMP_PERF_FREQUENCY, IMP_READ_CONSOLE, IMP_READ_FILE, IMP_REMOVE_DIRECTORY, IMP_RTL_GEN_RANDOM,
    IMP_SET_CWD, IMP_SET_FILE_INFO, IMP_SET_FILE_POINTER, IMP_SET_OUTPUT_CP, IMP_SLEEP,
    IMP_SYMLINK, IMP_VIRTUAL_ALLOC, IMP_VIRTUAL_FREE, IMP_VIRTUAL_PROTECT, IMP_WALL_TIME,
    IMP_WIDE_CHAR, IMP_WRITE_FILE, REGION_BYTES, REGION_MAX, REGION_MIN, SPAN_HINT, SPAN_TABLE,
    THREAD_WORD, WAIT_ON_ADDRESS,
};
use super::{CThreads, Os, Uses};
use crate::ir::OsKind;

use super::rt::OUT_ERROR;
pub use super::rt::STATE_SIZE;

const PRINT_BUF: i64 = 64 * 1024;
const CHUNK: i64 = 1 << 20;
const STACK: i64 = 1 << 30;
/// The top of the stack that is never advised to use huge pages (Linux).
const STACK_SMALL: i64 = 2 << 20;
/// The stack on Windows: reserved and committed in one go, 256 MiB.
const STACK_WIN: i64 = 1 << 28;
/// Windows: a `PAGE_GUARD` page this far above the base of our stack. The first touch clears the flag
/// and raises an exception that the system can still deliver on the committed room below, which an
/// inaccessible zone would not allow (the frame of the exception is built at the stack pointer).
const GUARD_WIN: i64 = 256 * 1024;
/// Windows: where the thread block keeps StackBase, StackLimit, DeallocationStack and the guaranteed bytes, in
/// the reverse of that order, with the width of each.
const TEB_STACK: [(i32, u8); 4] = [(0x1748, 4), (0x1478, 8), (0x10, 8), (0x8, 8)];
/// What `tasks.pel` reserves below a stack (`RT_GUARD`): the room in which an overflow is reported.
const STACK_BELOW: i64 = 16384;
/// The stack the Windows fault handler runs on.
const HANDLER_STACK_WIN: i64 = 64 * 1024;
/// The lowest 1 MiB of our stack is mapped inaccessible, so running into it is a fault.
const GUARD: i64 = 1 << 20;
/// Faults this far below the base count as stack overflow too (a frame can step over a guard).
const SLACK: i64 = 1 << 20;
const ALT_STACK: i64 = 32 * 1024;
const SMALL_MAX: i64 = 64 * 1024;
const LARGE_CLASS: i64 = 255;
/// Mappings at least this big ask for huge pages.
const HUGE_MIN: i64 = 4 << 20;

/// The system calls the runtime makes.
#[derive(Clone, Copy)]
enum Sys {
    Ioctl,
    Write,
    Exit,
    Sigaltstack,
    Sigaction,
    Munmap,
    Mremap,
    Mmap,
    Mprotect,
    Madvise,
    Read,
    Open,
    Close,
    ClockGettime,
    Nanosleep,
    /// `clone` and `futex`, and `exit` of one thread (Linux only).
    Clone,
    Futex,
    ThreadExit,
    /// macOS: `__ulock_wake` (`Futex` is `__ulock_wait` there, `ThreadExit` `bsdthread_terminate`).
    UlockWake,
    Getrandom,
    /// Waiting for a descriptor: `ppoll` on Linux, `poll` on macOS.
    Poll,
    Faccessat,
    Unlinkat,
    Mkdirat,
    Renameat,
    Fstatat,
    Getdents64,
    Rmdir,
    Select,
    /// `getcwd`, `chdir`, `getpid` and `uname` (Linux only: macOS has no `getcwd` call, and `OsKind::Fs` answers
    /// -3 there for these operations).
    Getcwd,
    Chdir,
    Getpid,
    Uname,
    /// `fcntl` (macOS: `F_GETPATH` gives the current directory) and `sysctl` (macOS: the host name).
    Fcntl,
    Sysctl,
    Symlinkat,
    Readlinkat,
    Lseek,
    Fsync,
    Ftruncate,
}

/// The call numbers: the generic Linux ones, and the BSD ones of macOS (`mremap` and `madvise`
/// hints for huge pages are Linux only).
fn number(os: Os, call: Sys) -> i64 {
    let (linux, mac) = match call {
        Sys::Ioctl => (29, 54),
        Sys::Write => (64, 4),
        Sys::Exit => (94, 1),
        Sys::Sigaltstack => (132, 53),
        Sys::Sigaction => (134, 46),
        Sys::Munmap => (215, 73),
        Sys::Mremap => (216, 0),
        Sys::Mmap => (222, 197),
        Sys::Mprotect => (226, 74),
        Sys::Madvise => (233, 75),
        // `openat` on Linux (there is no `open`), `open` on macOS.
        Sys::Read => (63, 3),
        Sys::Open => (56, 5),
        Sys::Close => (57, 6),
        // macOS has no such call (its clocks are in the commpage); `OsKind::Clock` answers -3 there.
        Sys::ClockGettime => (113, 0),
        // `nanosleep`; macOS sleeps with `select` instead (below), Windows answers -3 for now.
        Sys::Nanosleep => (101, 0),
        // Threads: `clone` and `futex` on Linux; on macOS only the last two numbers are used (Windows has its own).
        Sys::Clone => (220, 360),
        Sys::Futex => (98, 515),
        Sys::ThreadExit => (93, 361),
        Sys::UlockWake => (0, 516),
        // `getrandom` on Linux, `getentropy` on macOS (the buffer and at most 256 bytes).
        Sys::Getrandom => (278, 500),
        Sys::Poll => (73, 230),
        // The file-system calls: the `*at` forms on Linux, the plain forms on macOS (Windows has its own routines).
        // macOS has no `*at` forms in use here: the plain `access`, `unlink`, `mkdir`, `rename`, `stat64`, and
        // `getdirentries64`, `rmdir`, and `select` (a sleep with a timeout and no descriptors).
        Sys::Faccessat => (48, 33),
        Sys::Unlinkat => (35, 10),
        Sys::Mkdirat => (34, 136),
        Sys::Renameat => (38, 128),
        Sys::Fstatat => (79, 338),
        Sys::Getdents64 => (61, 344),
        Sys::Rmdir => (0, 137),
        Sys::Select => (0, 93),
        Sys::Getcwd => (17, 0),
        Sys::Chdir => (49, 12),
        Sys::Getpid => (172, 20),
        Sys::Uname => (160, 0),
        Sys::Fcntl => (25, 92),
        Sys::Sysctl => (0, 202),
        // `symlinkat` and `readlinkat` on Linux; the plain `symlink` and `readlink` on macOS.
        Sys::Symlinkat => (36, 57),
        Sys::Readlinkat => (78, 58),
        Sys::Lseek => (62, 199),
        Sys::Fsync => (82, 95),
        Sys::Ftruncate => (46, 201),
    };
    if os == Os::MacOs {
        mac
    } else {
        linux
    }
}

/// The entry points of the runtime.
#[derive(Clone)]
pub struct Runtime {
    /// What the system routines allocate and free with: on Windows with threads the locked entries, since two
    /// threads can be in those routines at once; elsewhere the routines themselves.
    pub os_alloc: Label,
    pub os_free: Label,
    /// `rtWrite(fd = x0, ptr = x1, len = x2)`: writes everything, waiting while the descriptor would block, or
    /// gives up on an error, which it keeps at `OUT_ERROR` when the descriptor is standard output.
    pub write_fd: Label,
    /// `rtPrint(ptr = x0, len = x1)`: appends to the output buffer.
    pub print: Label,
    /// `rtStop(ptr = x0, len = x1)`: prints `stopped: <message>` to standard error and exits with status 1.
    pub stop: Label,
    /// `rtStopAt(ptr = x0, len = x1, location = x2)`: `rtStop` that also says where (a location, `Span::at`: the
    /// file number over the line; 0 for nowhere): `file:line: stopped: <message>`.
    pub stop_at: Label,
    /// `rtAlloc(size = x0) -> x0`: zeroed memory, 16-byte aligned; stops when out of memory.
    pub alloc: Label,
    /// `rtFree(ptr = x0)`: accepts null.
    pub free: Label,
    /// `rtRealloc(ptr = x0, size = x1) -> x0`
    pub realloc: Label,
    /// The entry points the generated code calls for `print`, `alloc`, `free` and `realloc`: the routines above,
    /// taken under the runtime's lock once a thread has been started (`rtThreadStart`), else just jumped to.
    /// Where no thread is started (not Linux, or no `ThreadStart`) they are the routines themselves.
    pub print_x: Label,
    pub alloc_x: Label,
    pub free_x: Label,
    pub realloc_x: Label,
    /// `rtExit(status = x0)`
    pub exit: Label,
    /// `rtWriteU64(fd = x0, value = x1)`: decimal digits.
    pub write_u64: Label,
    /// `rtMemcpy(dst = x0, src = x1, len = x2)`: the areas do not overlap.
    pub memcpy: Label,
    /// `rtFmod(x = d0, y = d1) -> d0`: C's `fmod`, exactly.
    pub fmod: Label,
    /// `rtCtxInit(base = x0, size = x1, code = x2, env = x3) -> x0`: a context on that stack that starts by
    /// calling `code(env)`; the result is what `rtCtxSwitch` takes.
    pub ctx_init: Label,
    /// `rtCtxSwitch(save = x0, to = x1)`: saves `x19` to `x30` on this stack, stores the stack pointer
    /// at `save`, and continues the context `to`.
    pub ctx_switch: Label,
    /// In a shared library, the lock an exported function takes and releases (see `rt.rs`).
    pub library: Option<(Label, Label)>,
    /// The operating system memory calls, by `OsKind` order (reserve, commit, release, remap, advise):
    /// arguments in `x0` to `x2`, the result in `x0` (an address or 0, or a negative error).
    pub os: [Label; OsKind::ALL.len()],
}

fn state(a: &mut Asm, r: Reg, off: u32) {
    a.lea_sect(r, Sect::Data, off);
}

/// A system call. Linux: number in `x8`, result in `x0` (-4095 to -1 for an error). macOS: number in
/// `x16`, `svc #0x80`, an error is the carry flag with a positive error number in `x0`, turned here into
/// the Linux form; macOS also overwrites `x1`, so nothing may be kept there across a call.
fn sys(a: &mut Asm, os: Os, call: Sys) {
    let nr = number(os, call);
    if os == Os::MacOs {
        let ok = a.new_label();
        a.mov_ri(X16, nr);
        a.svc_imm(0x80);
        a.b_cond(Cond::Lo, ok); // carry clear
        a.neg(X0, X0);
        a.bind(ok);
    } else {
        a.mov_ri(X8, nr);
        a.svc();
    }
}

/// The body of `OsKind::CpuBits`.
fn cpu_bits(a: &mut Asm, os: Os, ask: bool) {
    let done = a.new_label();
    let missing = a.new_label();
    if ask && os == Os::Linux {
        a.mrs_isar0(X9);
        // The fields for atomics (2 is LSE), CRC32 and the dot product.
        for (lsb, least) in [(20, 2), (16, 1), (44, 1)] {
            a.ubfx(X10, X9, lsb, 4);
            a.cmp_ri(X10, least);
            a.b_cond(Cond::Lo, missing);
        }
    }
    if ask && os == Os::Windows {
        // `PF_ARM_V81_ATOMIC`, `PF_ARM_V8_CRC32` and `PF_ARM_V82_DP` for `IsProcessorFeaturePresent`.
        a.stp_pre(FP, LR, SP, -16);
        for (feature, last) in [(34, false), (31, false), (43, true)] {
            a.mov_ri(X0, feature);
            win_call(a, IMP_CPU_FEATURE);
            let has = a.new_label();
            a.cbnz(X0, has);
            a.ldp_post(FP, LR, SP, 16);
            a.b(missing);
            a.bind(has);
            if last {
                a.ldp_post(FP, LR, SP, 16);
            }
        }
    }
    a.mov_ri(X0, -1);
    a.b(done);
    a.bind(missing);
    a.mov_ri(X0, !(1 << 61));
    a.bind(done);
    a.ret();
}

/// Calls the imported Windows function `import` (an index into `rt::IMPORTS`) with the arguments in
/// `x0` to `x7`. The link register is lost: the caller keeps its own.
fn win_call(a: &mut Asm, import: usize) {
    a.lea_sect(X16, Sect::Idata, super::pe::iat_slot(import));
    a.ldr(X16, X16, 0, 8);
    a.blr(X16);
}

/// Windows and macOS, when the program reads the state: the chunk being left (`x10` points at its bump position, the
/// word after is its end) gets an entry in the chunk table: its base and where carving stopped, so that `core/trim.pel`
/// can tell a chunk whose every block is free. The table is taken from the system the first time. `x0`, `x10` and
/// `x19` to `x22` are kept; `x9` and `x11` to `x15` are lost.
fn emit_retire_chunk(a: &mut Asm, os: Os) {
    let (done, have) = (a.new_label(), a.new_label());
    a.ldr(X11, X10, 8, 8); // the end of the chunk being left, 0 for the first chunk
    a.cbz(X11, done);
    state(a, X12, CHUNK_TABLE);
    a.ldr(X13, X12, 0, 8);
    a.cbnz(X13, have);
    a.stp_pre(X0, X10, SP, -16);
    a.mov_ri(X1, 4096 * 16);
    map_x1(a, os, 0x22);
    a.mov_rr(X13, X0);
    a.ldp_post(X0, X10, SP, 16);
    failed(a, os, X13, done);
    state(a, X12, CHUNK_TABLE);
    a.str(X13, X12, 0, 8);
    a.bind(have);
    a.ldr(X14, X12, 8, 8); // the count
    a.cmp_ri(X14, CHUNK_TABLE_ENTRIES as u32);
    a.b_cond(Cond::Hs, done);
    a.lsl_ri(X15, X14, 4);
    a.add_rr(X15, X15, X13); // this entry
    a.ldr(X11, X10, 8, 8);
    a.mov_ri(X9, CHUNK_BYTES);
    a.sub_rr(X11, X11, X9); // the base of the chunk being left
    a.str(X11, X15, 0, 8);
    a.ldr(X11, X10, 0, 8); // where carving stopped
    a.str(X11, X15, 8, 8);
    a.add_ri(X14, X14, 1);
    a.str(X14, X12, 8, 8);
    a.bind(done);
}

/// Fresh zeroed read-write memory (`mmap(0, len, PROT_READ | PROT_WRITE, flags, -1, 0)` on Linux,
/// `VirtualAlloc` on Windows) of the length in `x1`; the address, or an error value that [`failed`]
/// recognises, in `x0`.
fn map_x1(a: &mut Asm, os: Os, flags: i64) {
    if os == Os::Windows {
        a.mov_ri(X0, 0);
        a.mov_ri(X2, 0x3000); // commit and reserve
        a.mov_ri(X3, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC);
        return;
    }
    // macOS: MAP_PRIVATE is 2, MAP_ANON 0x1000, MAP_NORESERVE 0x40.
    let flags = match (os, flags) {
        (Os::MacOs, 0x22) => 0x1002,
        (Os::MacOs, 0x4022) => 0x1042,
        _ => flags,
    };
    a.mov_ri(X0, 0);
    a.mov_ri(X2, 3);
    a.mov_ri(X3, flags);
    a.mov_ri(X4, -1);
    a.mov_ri(X5, 0);
    sys(a, os, Sys::Mmap);
}

fn mmap(a: &mut Asm, os: Os, len: i64, flags: i64) {
    a.mov_ri(X1, len);
    map_x1(a, os, flags);
}

/// Jumps to `to` when `r` holds the failure of a mapping call: an error value of a system call
/// (-4095 to -1), or null on Windows.
fn failed(a: &mut Asm, os: Os, r: Reg, to: Label) {
    if os == Os::Windows {
        a.cbz(r, to);
        return;
    }
    a.mov_ri(X15, -4095);
    a.cmp_rr(r, X15);
    a.b_cond(Cond::Hs, to);
}

/// Zeroes `[from, to)`, both multiples of 16 (clobbers `from`).
fn zero_range(a: &mut Asm, from: Reg, to: Reg) {
    let (top, done) = (a.new_label(), a.new_label());
    a.bind(top);
    a.cmp_rr(from, to);
    a.b_cond(Cond::Hs, done);
    a.stp(XZR, XZR, from, 0);
    a.add_ri(from, from, 16);
    a.b(top);
    a.bind(done);
}

/// Pushes a frame that keeps `x19` to `x22` (and the link register) and pops it again.
fn enter(a: &mut Asm) {
    a.stp_pre(FP, LR, SP, -48);
    a.mov_from_sp(FP);
    a.stp(X19, X20, SP, 16);
    a.stp(X21, X22, SP, 32);
}

fn leave(a: &mut Asm) {
    a.ldp(X19, X20, SP, 16);
    a.ldp(X21, X22, SP, 32);
    a.ldp_post(FP, LR, SP, 48);
}

/// Linux, with threads: a thread's block (`tpidr_el0` points to it), kept at the top of its stack and for the main
/// thread in `.data`: the block's own address, the thread's change of the live-block count, then per class 32
/// bytes (head of the cache's list, how many it holds, the block size) from offset 32. As in `rt.rs`.
const TB_SIZE: usize = super::rt::TB_SIZE;
/// A thread's cache keeps this many freed blocks per class; at the limit half of them go back to the shared lists.
const CACHE_LIMIT: u32 = 64;
const CACHE_FLUSH: u32 = 32;

/// Emits the class of the payload size in `x0` (at most `REGION_MAX`) into `dst`: 16-byte classes up to 256
/// bytes, then four per doubling. Clobbers `x10` to `x13`; keeps `x0`. Ends at `done` (bound by the caller).
fn emit_class(a: &mut Asm, dst: Reg, big: Label, done: Label) {
    let (grow, grown) = (a.new_label(), a.new_label());
    a.cmp_ri(X0, 256);
    a.b_cond(Cond::Hi, big);
    // Up to 256 bytes: class (n + 15) / 16 - 1, at least 0.
    a.add_ri(X10, X0, 15);
    a.lsr_ri(X10, X10, 4);
    a.mov_ri(X11, 1);
    a.cmp_rr(X10, X11);
    a.csel(X10, X11, X10, Cond::Lo);
    a.sub_ri(dst, X10, 1);
    a.b(done);
    // Above: with m = n - 1 and e = the position of its top bit, class 4 * e - 16 + the next two bits.
    a.bind(big);
    a.sub_ri(X10, X0, 1);
    a.mov_ri(X11, 8);
    a.mov_ri(X12, 512);
    a.bind(grow);
    a.cmp_rr(X10, X12);
    a.b_cond(Cond::Lo, grown);
    a.add_ri(X11, X11, 1);
    a.add_rr(X12, X12, X12);
    a.b(grow);
    a.bind(grown);
    a.sub_ri(X13, X11, 2);
    a.lsrv(X10, X10, X13);
    a.and_ri(X10, X10, 3);
    a.lsl_ri(dst, X11, 2);
    a.sub_ri(dst, dst, 16);
    a.add_rr(dst, dst, X10);
}

/// The Linux small-block allocator for `rtAlloc` (payload size in `x0`, `x19` = size + 16, `x19` to
/// `x22` saved by the caller), the same design as the x86-64 one in `rt.rs`: 16-byte classes up to 256
/// bytes, then four per doubling up to `REGION_MAX`, 64 KiB spans carved from one reserved region, no
/// header. Class entries (free list, bump pointer, bump limit, block size) sit at the start of the
/// region; the span table follows at `SPAN_TABLE`. Ends with the epilogue and `ret`; larger sizes jump to
/// `large`. `x20` the class, `x21` its entry, `x22` the block, `x9` the region base.
fn emit_region_alloc(a: &mut Asm, large: Label, oom: Label, trim: bool) {
    let (big, classed, have_region, retry, bump, zero, done, refill) = (
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
    );
    let (small_bs, have_bs, reginit, try_map, shrink, mapped) = (
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
    );
    a.mov_ri(X9, REGION_MAX as i64);
    a.cmp_rr(X0, X9);
    a.b_cond(Cond::Hi, large);
    emit_class(a, X20, big, classed);

    a.bind(classed);
    state(a, X10, 0);
    a.ldr(X9, X10, 0, 8); // the region's base, 0 before the first allocation
    a.cbnz(X9, have_region);
    a.bl(reginit);
    a.mov_rr(X9, X0);
    a.bind(have_region);
    a.lsl_ri(X21, X20, 5);
    a.add_rr(X21, X21, X9); // this class's entry
    a.bind(retry);
    a.ldr(X11, X21, 0, 8);
    a.cbz(X11, bump);
    // Reuse: unlink, then clear the whole block.
    a.ldr(X12, X11, 0, 8);
    a.str(X12, X21, 0, 8);
    a.ldr(X13, X21, 24, 8);
    a.mov_rr(X22, X11);
    a.add_rr(X14, X11, X13);
    a.mov_rr(X15, X11);
    a.bind(zero);
    a.stp(XZR, XZR, X15, 0);
    a.add_ri(X15, X15, 16);
    a.cmp_rr(X15, X14);
    a.b_cond(Cond::Lo, zero);
    a.b(done);
    // Fresh: carve from the current span (zero already); a class that has no span yet has block size 0.
    a.bind(bump);
    a.ldr(X22, X21, 8, 8);
    a.ldr(X13, X21, 24, 8);
    a.cbz(X13, refill);
    a.add_rr(X14, X22, X13);
    a.ldr(X15, X21, 16, 8);
    a.cmp_rr(X14, X15);
    a.b_cond(Cond::Hi, refill);
    a.str(X14, X21, 8, 8);
    a.bind(done);
    a.mov_rr(X0, X22);
    state(a, X10, 112);
    a.ldr(X11, X10, 0, 8);
    a.add_ri(X11, X11, 1);
    a.str(X11, X10, 0, 8);
    leave(a);
    a.ret();

    // Take the next 64 KiB span for this class: block size 16 * (k + 1) below class 16, else
    // (5 + (k & 3)) << (6 + ((k - 16) >> 2)). `x9` stays the region base.
    a.bind(refill);
    a.cmp_ri(X20, 16);
    a.b_cond(Cond::Lo, small_bs);
    a.sub_ri(X10, X20, 16);
    a.and_ri(X11, X10, 3);
    a.add_ri(X11, X11, 5);
    a.lsr_ri(X10, X10, 2);
    a.add_ri(X10, X10, 6);
    a.lslv(X13, X11, X10);
    a.b(have_bs);
    a.bind(small_bs);
    a.add_ri(X13, X20, 1);
    a.lsl_ri(X13, X13, 4);
    a.bind(have_bs);
    a.str(X13, X21, 24, 8);
    let have_span = a.new_label();
    if trim {
        // A span that `std.os.trimMemory` gave back (table byte 255) is taken before a fresh one. The word at
        // `SPAN_HINT` is 1 + the lowest index that may hold one, 0 when none does; its pages read as zero.
        let (fresh, scan, miss, found) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.ldr(X12, X9, SPAN_HINT, 8);
        a.cbz(X12, fresh);
        state(a, X10, 0);
        a.ldr(X14, X10, 16, 8);
        a.sub_rr(X14, X14, X9);
        a.lsr_ri(X14, X14, 16); // the spans handed out so far
        a.sub_ri(X11, X12, 1);
        a.bind(scan);
        a.cmp_rr(X11, X14);
        a.b_cond(Cond::Hs, miss);
        a.add_rr(X15, X9, X11);
        a.ldr(X15, X15, SPAN_TABLE, 1);
        a.cmp_ri(X15, 255);
        a.b_cond(Cond::Eq, found);
        a.add_ri(X11, X11, 1);
        a.b(scan);
        a.bind(miss);
        a.str(XZR, X9, SPAN_HINT, 8);
        a.b(fresh);
        a.bind(found);
        a.add_ri(X12, X11, 2);
        a.str(X12, X9, SPAN_HINT, 8);
        a.lsl_ri(X11, X11, 16);
        a.add_rr(X11, X11, X9);
        a.mov_ri(X15, 65536);
        a.b(have_span);
        a.bind(fresh);
    }
    state(a, X10, 0);
    a.ldr(X11, X10, 16, 8); // the next unused span
    a.ldr(X12, X10, 8, 8);
    a.add_rr(X12, X12, X9); // end of the region
    a.mov_ri(X15, 65536);
    a.add_rr(X14, X11, X15);
    a.cmp_rr(X14, X12);
    a.b_cond(Cond::Hi, oom);
    a.str(X14, X10, 16, 8);
    a.bind(have_span);
    a.sub_rr(X12, X11, X9);
    a.lsr_ri(X12, X12, 16);
    a.add_rr(X12, X12, X9);
    a.str(X20, X12, SPAN_TABLE, 1); // the span's class
    a.mov_rr(X22, X11);
    a.udiv(X14, X15, X13);
    a.mul(X14, X14, X13);
    a.add_rr(X14, X14, X22);
    a.str(X14, X21, 16, 8);
    a.str(X22, X21, 8, 8);
    a.b(retry);

    // First allocation: reserve the region (halving the request until the system agrees), tell the
    // kernel not to back it with huge pages, and set the state. Returns the base in `x0`.
    a.bind(reginit);
    a.mov_ri(X1, REGION_BYTES);
    a.bind(try_map);
    map_x1(a, Os::Linux, 0x4022);
    failed(a, Os::Linux, X0, shrink);
    a.b(mapped);
    a.bind(shrink);
    a.lsr_ri(X1, X1, 1);
    a.mov_ri(X15, REGION_MIN as i64);
    a.cmp_rr(X1, X15);
    a.b_cond(Cond::Hs, try_map);
    a.b(oom);
    a.bind(mapped);
    a.mov_rr(X6, X0);
    a.mov_ri(X2, 15); // MADV_NOHUGEPAGE
    sys(a, Os::Linux, Sys::Madvise);
    state(a, X10, 0);
    a.str(X6, X10, 0, 8);
    a.str(X1, X10, 8, 8);
    a.lsr_ri(X11, X1, 16);
    a.add_imm(X11, X11, (SPAN_TABLE + 65535) as i64);
    a.and_ri(X11, X11, !65535u64);
    a.add_rr(X11, X11, X6);
    a.str(X11, X10, 16, 8); // the first span follows the tables
    a.mov_rr(X0, X6);
    a.ret();
}

/// Emits `_start` (at offset 0 of the code) and the routines. `main` is called with no arguments;
/// its result is ignored. With `leak_check`, the live-block count is checked after `main` returns:
/// a leak prints `leaked N allocation(s)` to standard error and exits with status 3.
pub fn emit(
    a: &mut Asm,
    ro: &mut Blob,
    data: &mut Blob,
    main: Label,
    leak_check: bool,
    os: Os,
) -> Runtime {
    emit_for(a, ro, data, main, leak_check, os, Uses::ALL, &[])
}

/// Like [`emit`], with only the routines `uses` names (the labels of the others are never bound, so
/// nothing may call them).
#[allow(clippy::too_many_arguments)]
pub fn emit_for(
    a: &mut Asm,
    ro: &mut Blob,
    data: &mut Blob,
    main: Label,
    leak_check: bool,
    os: Os,
    uses: Uses,
    files: &[String],
) -> Runtime {
    // `realloc` allocates and frees; `print` and `realloc` copy.
    let alloc_used = uses.alloc || uses.realloc;
    let free_used = uses.free || uses.realloc;
    let copy_used = uses.memcpy || uses.print || uses.realloc || uses.os;
    let win = os == Os::Windows;
    let mac = os == Os::MacOs;
    // Windows and macOS have no `mremap`: a large block reserves eight times its length of address space
    // (a power of two) and grows inside it; the header word 1 holds the used length with the base-2
    // logarithm of the reservation in its low six bits.
    let rsv = win || mac;
    let state_at = data.add_zero(STATE_SIZE, 16);
    assert_eq!(state_at, 0, "the runtime state must come first in .data");
    // The locked entry points exist on Linux, for a program that starts threads.
    let threads = os == Os::Linux && uses.threads;
    // Windows has threads too, with the same lock around the shared routines but no per-thread caches.
    let locks = uses.threads;
    let (l_print, l_alloc, l_free, l_realloc) =
        (a.new_label(), a.new_label(), a.new_label(), a.new_label());
    let library = uses.library.then(|| (a.new_label(), a.new_label()));
    let mut os_calls = [(); OsKind::ALL.len()].map(|_| a.new_label());
    // The library's lock is called like the system calls.
    if let Some((enter, leave)) = library {
        os_calls[os_index(OsKind::LibraryEnter)] = enter;
        os_calls[os_index(OsKind::LibraryLeave)] = leave;
    }
    os_calls[os_index(OsKind::StackSyscall)] = os_calls[os_index(OsKind::Syscall)];
    let mut rt = Runtime {
        os_alloc: a.new_label(),
        os_free: a.new_label(),
        write_fd: a.new_label(),
        print: l_print,
        stop: a.new_label(),
        stop_at: a.new_label(),
        alloc: l_alloc,
        free: l_free,
        realloc: l_realloc,
        print_x: if locks { a.new_label() } else { l_print },
        alloc_x: if locks { a.new_label() } else { l_alloc },
        free_x: if locks { a.new_label() } else { l_free },
        realloc_x: if locks { a.new_label() } else { l_realloc },
        exit: a.new_label(),
        write_u64: a.new_label(),
        memcpy: a.new_label(),
        fmod: a.new_label(),
        ctx_init: a.new_label(),
        ctx_switch: a.new_label(),
        library,
        os: os_calls,
    };
    (rt.os_alloc, rt.os_free) = if os == Os::Windows && uses.threads {
        (rt.alloc_x, rt.free_x)
    } else {
        (rt.alloc, rt.free)
    };
    let flush = a.new_label();
    let (lock_l, flush_all, flush_some) = (a.new_label(), a.new_label(), a.new_label());
    // macOS with the C library's threads: the `pthread` key of a thread's block, and whether it has been made.
    let mac_key = (mac && uses.c_threads.is_some()).then(|| data.add_zero(16, 8));
    let main_tb = if threads {
        data.add_zero(TB_SIZE, 16)
    } else {
        0
    };
    let fault = a.new_label();
    let tramp = a.new_label();
    let oom = a.new_label();
    let msg_stopped = ro.add(b"stopped: ", 1);
    // The names of the files that a stop can name, one length byte and the name each, in file-number order (an
    // empty name for a file no stop names).
    let files_at = if files.iter().any(|f| !f.is_empty()) {
        let mut table = Vec::new();
        for f in files {
            let n = f.len().min(255);
            table.push(n as u8);
            table.extend_from_slice(&f.as_bytes()[..n]);
        }
        Some(ro.add(&table, 1))
    } else {
        None
    };
    let (msg_colon, msg_colsp) = (ro.add(b":", 1), ro.add(b": ", 1));
    let msg_overflow = ro.add(b"stack overflow", 1);
    let msg_invalid = ro.add(b"invalid memory access", 1);
    let msg_nl = ro.add(b"\n", 1);
    let msg_oom = if alloc_used {
        ro.add(b"out of memory", 1)
    } else {
        0
    };
    let (msg_leak1, msg_leak2) = if leak_check {
        (ro.add(b"leaked ", 1), ro.add(b" allocation(s)\n", 1))
    } else {
        (0, 0)
    };

    // The main thread's `tpidr_el0`, for a program that C may call on threads of its own.
    let main_tp = (threads && uses.callbacks).then(|| data.add_zero(8, 8));
    // ---- _start ------------------------------------------------------------------------------------
    // The registers a C caller expects back, in the order a library's initialiser saves them.
    let saved = [(X19, X20), (X21, X22), (X23, X24), (X25, X26), (X27, X28)];
    if uses.library {
        // The loader calls this like `main(argc, argv, envp)` when the library is loaded, and it returns.
        // Windows calls `DllMain(module, reason, reserved)`, also when a thread comes or goes: only the
        // loading (reason 1) sets up.
        if win {
            let attach = a.new_label();
            a.mov_ri(X9, 1);
            a.cmp_rr(X1, X9);
            a.b_cond(Cond::Eq, attach);
            a.mov_ri(X0, 1);
            a.ret();
            a.bind(attach);
        }
        a.stp_pre(FP, LR, SP, -96);
        for (k, (r, s)) in saved.into_iter().enumerate() {
            a.stp(r, s, SP, 16 + 16 * k as i32);
        }
        // The arguments, as the loader passes them (`argc`, `argv`, `envp`).
        if !win {
            a.sub_ri(X9, X1, 8);
            state(a, X10, 168);
            a.str(X9, X10, 0, 8);
        }
    } else if os == Os::Linux {
        // The kernel's start block (argument count, arguments, environment) is where the stack starts.
        a.mov_from_sp(X9);
        state(a, X10, 168);
        a.str(X9, X10, 0, 8);
    } else if os == Os::MacOs {
        // `dyld` calls the entry like `main(argc, argv, envp)`: x0 the count, x1 the argument pointers, with the
        // environment's pointers right after their zero. The block the runtime reads (count, arguments, zero,
        // environment, zero) is the same shape, so it starts one slot before `argv`, where the kernel's stack
        // keeps the count; it is written again so the block does not depend on that.
        a.sub_ri(X9, X1, 8);
        a.str(X0, X9, 0, 8);
        state(a, X10, 168);
        a.str(X9, X10, 0, 8);
    }
    a.mov_rr(FP, XZR);
    // A big stack of our own, taken lazily, so deep recursion works like it does in the
    // interpreter; if the mapping fails, the stack the system gave us stays.
    let keep = a.new_label();
    let stack = if win { STACK_WIN } else { STACK };
    if uses.library {
        // The host's stack stays.
        a.b(keep);
    }
    mmap(a, os, stack, 0x4022); // Linux: private, anonymous, no reservation
    failed(a, os, X0, keep);
    a.mov_rr(X19, X0);
    if os == Os::Linux {
        // Big frames (a 40 MB array in a local) fault in 2 MiB at a time when the kernel agrees. The
        // top 2 MiB stay on small pages, so a small program does not fault in a huge page at start.
        a.mov_ri(X1, STACK - STACK_SMALL);
        a.mov_ri(X2, 14); // MADV_HUGEPAGE
        sys(a, os, Sys::Madvise);
    }
    state(a, X9, 144);
    a.str(X19, X9, 0, 8);
    a.mov_ri(X9, stack);
    a.add_rr(X9, X19, X9);
    a.mov_to_sp(X9);
    a.bind(keep);
    a.mov_from_sp(X9);
    a.and_ri(X9, X9, !15);
    a.mov_to_sp(X9);
    // A concurrent library has no buffer to share: each `print` writes, under the lock.
    if uses.print && !uses.concurrent {
        // The output buffer; without one, `print` writes straight through.
        mmap(a, os, PRINT_BUF, 0x22);
        let ok = a.new_label();
        failed(a, os, X0, ok);
        a.mov_ri(X0, 0);
        a.bind(ok);
        state(a, X9, 128);
        a.str(X0, X9, 0, 8);
        // A person watching a terminal sees each print at once: no buffer there.
        let piped = a.new_label();
        if win {
            a.mov_ri(X0, -11);
            win_call(a, IMP_GET_STD_HANDLE);
            state(a, X1, 160);
            win_call(a, IMP_GET_CONSOLE_MODE);
            a.uxt(X0, X0, 32); // a BOOL
            a.cbz(X0, piped);
        } else {
            a.sub_ri(SP, SP, 80);
            a.mov_ri(X0, 1);
            a.mov_ri(X1, if mac { 0x4048_7413 } else { 0x5401 }); // TIOCGETA, TCGETS
            a.mov_from_sp(X2);
            sys(a, os, Sys::Ioctl);
            a.add_ri(SP, SP, 80);
            a.cbnz(X0, piped);
        }
        state(a, X9, 128);
        a.str(XZR, X9, 0, 8);
        a.bind(piped);
    }

    if win && (uses.print || uses.os) {
        // As on x86-64: a console shows the program's UTF-8 as text for the run.
        win_call(a, IMP_GET_OUTPUT_CP);
        state(a, X9, 248);
        a.str(X0, X9, 0, 4);
        a.mov_ri(X0, 65001); // CP_UTF8
        win_call(a, IMP_SET_OUTPUT_CP);
    }
    // Guard against running off the stack, and report stray addresses as stops.
    let noguard = a.new_label();
    state(a, X9, 144);
    a.ldr(X0, X9, 0, 8);
    a.cbz(X0, noguard);
    if win {
        a.add_imm(X0, X0, GUARD_WIN);
        a.mov_ri(X1, 4096);
        a.mov_ri(X2, 0x104); // read and write, guard page
        state(a, X3, 160);
        win_call(a, IMP_VIRTUAL_PROTECT);
    } else {
        a.mov_ri(X1, GUARD);
        a.mov_ri(X2, 0);
        sys(a, os, Sys::Mprotect);
    }
    a.bind(noguard);
    // A stack of its own for the handler: the faulting one may be the one that ran out.
    let nosig = a.new_label();
    if win {
        mmap(a, os, HANDLER_STACK_WIN, 0);
        let none = a.new_label();
        failed(a, os, X0, none);
        a.mov_ri(X9, HANDLER_STACK_WIN);
        a.add_rr(X0, X0, X9);
        state(a, X9, 152);
        a.str(X0, X9, 0, 8);
        a.bind(none);
        a.mov_ri(X0, 1); // call this handler first
        a.lea_label(X1, fault);
        win_call(a, IMP_ADD_VEH);
    } else if mac {
        mmap(a, os, ALT_STACK, 0x22);
        failed(a, os, X0, nosig);
        a.sub_ri(SP, SP, 64);
        a.str(X0, SP, 0, 8); // stack_t { sp, size, flags }
        a.mov_ri(X9, ALT_STACK);
        a.str(X9, SP, 8, 8);
        a.str(XZR, SP, 16, 8);
        a.mov_from_sp(X0);
        a.mov_ri(X1, 0);
        sys(a, os, Sys::Sigaltstack);
        // struct __sigaction { handler, trampoline, mask: u32, flags: u32 }. The kernel calls the
        // trampoline with the handler and the signal's details; it calls the handler on the alternate
        // stack, with siginfo.
        a.lea_label(X9, fault);
        a.str(X9, SP, 32, 8);
        a.lea_label(X9, tramp);
        a.str(X9, SP, 40, 8);
        a.mov_ri(X9, 0x41i64 << 32); // mask 0; SA_ONSTACK | SA_SIGINFO
        a.str(X9, SP, 48, 8);
        for sig in [11, 10] {
            // SIGSEGV, SIGBUS
            a.mov_ri(X0, sig);
            a.add_ri(X1, SP, 32);
            a.mov_ri(X2, 0);
            sys(a, os, Sys::Sigaction);
        }
        a.add_ri(SP, SP, 64);
    } else {
        mmap(a, os, ALT_STACK, 0x22);
        failed(a, os, X0, nosig);
        a.sub_ri(SP, SP, 64);
        a.str(X0, SP, 0, 8); // stack_t { sp, flags, size }
        a.str(XZR, SP, 8, 8);
        a.mov_ri(X9, ALT_STACK);
        a.str(X9, SP, 16, 8);
        a.mov_from_sp(X0);
        a.mov_ri(X1, 0);
        sys(a, os, Sys::Sigaltstack);
        // struct sigaction { handler, flags, (restorer,) mask }: on the alternate stack, with siginfo.
        // The words after the flags stay zero, which suits the layout with and without a restorer.
        a.lea_label(X9, fault);
        a.str(X9, SP, 32, 8);
        a.mov_ri(X9, 0x0800_0004); // SA_ONSTACK | SA_SIGINFO
        a.str(X9, SP, 40, 8);
        a.str(XZR, SP, 48, 8);
        a.str(XZR, SP, 56, 8);
        for sig in [11, 7] {
            a.mov_ri(X0, sig);
            a.add_ri(X1, SP, 32);
            a.mov_ri(X2, 0);
            a.mov_ri(X3, 8);
            sys(a, os, Sys::Sigaction);
        }
        a.add_ri(SP, SP, 64);
    }
    a.bind(nosig);
    if uses.library {
        if uses.concurrent {
            // As on x86-64: locked from now on, then what the library sets up in Pelago.
            state(a, X9, 176);
            a.mov_ri(X10, 1);
            a.str(X10, X9, 0, 8);
            a.bl(main);
        }
        for (k, (r, s)) in saved.into_iter().enumerate() {
            a.ldp(r, s, SP, 16 + 16 * k as i32);
        }
        a.ldp_post(FP, LR, SP, 96);
        if win {
            a.mov_ri(X0, 1);
        }
        a.ret();
    } else {
        if uses.callbacks && !win {
            // The heap and the output buffer are locked from the start: C may call back on any thread.
            state(a, X9, 176);
            a.mov_ri(X10, 1);
            a.str(X10, X9, 0, 8);
        }
        if let Some(word) = main_tp {
            a.word(0xD53B_D040 | u32::from(X9.0)); // mrs x9, tpidr_el0
            a.lea_sect(X10, Sect::Data, word);
            a.str(X9, X10, 0, 8);
        }
        a.bl(main);
    }
    let clean = a.new_label();
    if leak_check {
        if threads {
            let none = a.new_label();
            state(a, X9, 176);
            a.ldr(X10, X9, 0, 8);
            a.cbz(X10, none);
            a.bl(flush_all);
            a.bind(none);
        }
        state(a, X9, 112);
        a.ldr(X19, X9, 0, 8);
        a.cbz(X19, clean);
        a.mov_ri(X0, 2);
        a.lea_sect(X1, Sect::Rodata, msg_leak1);
        a.mov_ri(X2, 7);
        a.bl(rt.write_fd);
        a.mov_ri(X0, 2);
        a.mov_rr(X1, X19);
        a.bl(rt.write_u64);
        a.mov_ri(X0, 2);
        a.lea_sect(X1, Sect::Rodata, msg_leak2);
        a.mov_ri(X2, 15);
        a.bl(rt.write_fd);
        a.mov_ri(X0, 3);
        a.bl(rt.exit);
    }
    a.bind(clean);
    a.mov_ri(X0, 0);
    a.bl(rt.exit);

    // ---- rtExit -----------------------------------------------------------------------------------
    a.bind(rt.exit);
    a.mov_rr(X19, X0);
    if uses.print {
        a.bl(flush);
        // Output was lost: the program may not report success.
        let kept = a.new_label();
        a.cbnz(X19, kept);
        state(a, X9, OUT_ERROR);
        a.ldr(X9, X9, 0, 8);
        a.cbz(X9, kept);
        a.mov_ri(X19, 1);
        a.bind(kept);
    }
    if win && (uses.print || uses.os) {
        let none = a.new_label();
        state(a, X9, 248);
        a.ldr(X0, X9, 0, 4);
        a.cbz(X0, none);
        win_call(a, IMP_SET_OUTPUT_CP);
        a.bind(none);
    }
    a.mov_rr(X0, X19);
    if let Some(slot) = uses.c_exit {
        // The C library's `exit` flushes its streams (the stack is already 16-byte aligned here).
        a.lea_sect(X16, Sect::Idata, slot);
        a.ldr(X16, X16, 0, 8);
        a.blr(X16);
    }
    if win {
        win_call(a, IMP_EXIT_PROCESS);
    } else {
        sys(a, os, Sys::Exit);
    }
    a.brk();

    if let Some((enter, leave)) = rt.library {
        // The owner (the thread pointer, 0 when free) and how deep it is.
        let words = data.add_zero(16, 8);
        let (retry, wait, inside, done) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.bind(enter);
        // Who is calling: the thread pointer (`mrs x9, tpidr_el0`), or on Windows the thread's id in
        // the block `x18` points at.
        let who = |a: &mut Asm| {
            if win {
                a.ldr(X9, Reg(18), 0x48, 8);
            } else if mac {
                a.word(0xD53B_D069); // mrs x9, tpidrro_el0
                a.lsr_ri(X9, X9, 3); // the low bits are not the thread's
            } else {
                a.word(0xD53B_D049);
            }
        };
        who(a);
        state(a, X10, words);
        a.ldr(X11, X10, 0, 8);
        a.cmp_rr(X11, X9);
        a.b_cond(Cond::Eq, inside);
        a.bind(retry);
        a.ldaxr(X12, X10);
        a.cbnz(X12, wait);
        a.stlxr(X13, X9, X10);
        a.cbnz(X13, retry);
        a.b(inside);
        a.bind(wait);
        a.clrex();
        if win {
            a.stp_pre(FP, LR, SP, -16);
            a.mov_ri(X0, 0);
            win_call(a, super::rt::IMP_SLEEP);
            a.ldp_post(FP, LR, SP, 16);
        } else if mac {
            a.mov_ri(X0, 0);
            a.mov_ri(X16, -59); // swtch_pri
            a.word(0xD400_1001); // svc #0x80
        } else {
            a.mov_ri(X8, 124); // sched_yield
            a.word(0xD400_0001); // svc #0
        }
        who(a);
        state(a, X10, words);
        a.b(retry);
        a.bind(inside);
        a.ldr(X11, X10, 8, 8);
        a.add_ri(X11, X11, 1);
        a.str(X11, X10, 8, 8);
        a.ret();

        a.bind(leave);
        state(a, X10, words);
        a.ldr(X11, X10, 8, 8);
        a.sub_ri(X11, X11, 1);
        a.str(X11, X10, 8, 8);
        a.cbnz(X11, done);
        if uses.print {
            a.stp_pre(FP, LR, SP, -16);
            a.bl(flush);
            a.ldp_post(FP, LR, SP, 16);
            state(a, X10, words);
        }
        a.dmb_ish();
        a.str(XZR, X10, 0, 8);
        a.bind(done);
        a.ret();
    }
    if uses.print {
        // ---- rtFlush ----------------------------------------------------------------------------------
        // Writes what the output buffer holds. Ends in `rtWrite` or a `ret`.
        a.bind(flush);
        {
            let none = a.new_label();
            state(a, X9, 128);
            a.ldr(X1, X9, 0, 8);
            a.ldr(X2, X9, 8, 8);
            a.cbz(X1, none);
            a.cbz(X2, none);
            a.str(XZR, X9, 8, 8);
            a.mov_ri(X0, 1);
            a.b(rt.write_fd);
            a.bind(none);
            a.ret();
        }

        // ---- rtPrint ----------------------------------------------------------------------------------
        // Buffered standard output: copy into the buffer; when it does not fit, write the buffer out
        // first; text that is bigger than the whole buffer is written directly.
        a.bind(rt.print);
        {
            let (direct, copy, big) = (a.new_label(), a.new_label(), a.new_label());
            state(a, X9, 128);
            a.ldr(X10, X9, 0, 8);
            a.cbz(X10, direct);
            a.ldr(X11, X9, 8, 8);
            a.mov_ri(X12, PRINT_BUF);
            a.sub_rr(X12, X12, X11);
            a.cmp_rr(X1, X12);
            a.b_cond(Cond::Ls, copy);
            // Full: write out what is there, then start again.
            a.stp_pre(X0, X1, SP, -32);
            a.str(LR, SP, 16, 8);
            a.mov_ri(X0, 1);
            a.mov_rr(X1, X10);
            a.mov_rr(X2, X11);
            a.bl(rt.write_fd);
            a.ldr(LR, SP, 16, 8);
            a.ldp_post(X0, X1, SP, 32);
            state(a, X9, 128);
            a.str(XZR, X9, 8, 8);
            a.ldr(X10, X9, 0, 8);
            a.mov_ri(X11, 0);
            a.mov_ri(X12, PRINT_BUF);
            a.cmp_rr(X1, X12);
            a.b_cond(Cond::Hi, big);
            a.bind(copy);
            a.add_rr(X13, X10, X11);
            a.add_rr(X14, X11, X1);
            a.str(X14, X9, 8, 8);
            a.mov_rr(X2, X1);
            a.mov_rr(X1, X0);
            a.mov_rr(X0, X13);
            a.b(rt.memcpy);
            a.bind(direct);
            a.bind(big);
            a.mov_rr(X2, X1);
            a.mov_rr(X1, X0);
            a.mov_ri(X0, 1);
            a.b(rt.write_fd);
        }
    }

    // ---- rtWrite ----------------------------------------------------------------------------------
    a.bind(rt.write_fd);
    if win {
        // GetStdHandle once, then WriteFile until everything is written. x19 the handle, x20 the
        // pointer, x21 the count; the count `WriteFile` reports goes to the word at `sp`.
        let (wloop, wdone, std_out, have) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        enter(a);
        a.sub_ri(SP, SP, 16);
        a.mov_rr(X20, X1);
        a.mov_rr(X21, X2);
        a.mov_rr(X22, X0);
        a.cmp_ri(X0, 1);
        a.b_cond(Cond::Eq, std_out);
        a.mov_ri(X0, -12); // standard error
        a.b(have);
        a.bind(std_out);
        a.mov_ri(X0, -11); // standard output
        a.bind(have);
        win_call(a, IMP_GET_STD_HANDLE);
        a.mov_rr(X19, X0);
        a.bind(wloop);
        a.cbz(X21, wdone);
        a.mov_rr(X0, X19);
        a.mov_rr(X1, X20);
        a.mov_rr(X2, X21);
        a.mov_from_sp(X3);
        a.mov_ri(X4, 0); // no overlapped I/O
        win_call(a, IMP_WRITE_FILE);
        let failed = a.new_label();
        a.uxt(X0, X0, 32); // a BOOL
        a.cbz(X0, failed);
        a.ldr(X9, SP, 0, 4);
        a.cbz(X9, failed);
        a.add_rr(X20, X20, X9);
        a.sub_rr(X21, X21, X9);
        a.b(wloop);
        a.bind(failed);
        if uses.print {
            a.cmp_ri(X22, 1);
            a.b_cond(Cond::Ne, wdone);
            state(a, X9, OUT_ERROR);
            a.mov_ri(X10, -3);
            a.str(X10, X9, 0, 8);
        }
        a.bind(wdone);
        a.add_ri(SP, SP, 16);
        leave(a);
        a.ret();
    } else {
        let (wloop, wdone) = (a.new_label(), a.new_label());
        a.mov_rr(X9, X0);
        a.bind(wloop);
        a.cbz(X2, wdone);
        a.mov_rr(X0, X9);
        a.mov_rr(X10, X1); // macOS overwrites x1
        sys(a, os, Sys::Write);
        a.mov_rr(X1, X10);
        a.adds_ri(XZR, X0, 4); // interrupted (-4): try again
        a.b_cond(Cond::Eq, wloop);
        let (failed, block) = (a.new_label(), a.new_label());
        // The descriptor would block (EAGAIN: 11 on Linux, 35 on macOS).
        a.adds_ri(XZR, X0, if os == Os::MacOs { 35 } else { 11 });
        a.b_cond(Cond::Eq, block);
        a.cmp_ri(X0, 0);
        a.b_cond(Cond::Le, failed);
        a.add_rr(X1, X1, X0);
        a.sub_rr(X2, X2, X0);
        a.b(wloop);
        // Wait for `{fd, POLLOUT}` (`ppoll` on Linux, `poll` on macOS), then write again.
        a.bind(block);
        a.stp_pre(X1, X2, SP, -32);
        a.mov_ri(X10, 4 << 32);
        a.orr_rr(X10, X10, X9);
        a.str(X10, SP, 16, 8);
        a.str(X9, SP, 24, 8);
        a.mov_from_sp(X0);
        a.add_ri(X0, X0, 16);
        a.mov_ri(X1, 1);
        a.mov_ri(X2, if os == Os::MacOs { -1 } else { 0 });
        a.mov_ri(X3, 0);
        sys(a, os, Sys::Poll);
        a.ldr(X9, SP, 24, 8);
        a.ldp_post(X1, X2, SP, 32);
        a.b(wloop);
        a.bind(failed);
        if uses.print {
            // Keep the first error of standard output (nothing written counts as an I/O error, -5).
            let store = a.new_label();
            a.cmp_ri(X9, 1);
            a.b_cond(Cond::Ne, wdone);
            a.cbnz(X0, store);
            a.mov_ri(X0, -5);
            a.bind(store);
            state(a, X10, OUT_ERROR);
            a.str(X0, X10, 0, 8);
        }
        a.bind(wdone);
        a.ret();
    }

    if leak_check || uses.write_u64 || files_at.is_some() {
        // ---- rtWriteU64 ------------------------------------------------------------------------------
        a.bind(rt.write_u64);
        {
            a.sub_ri(SP, SP, 48);
            a.str(LR, SP, 32, 8);
            a.mov_rr(X9, X1);
            a.add_ri(X10, SP, 32);
            a.mov_ri(X11, 10);
            let digit = a.new_label();
            a.bind(digit);
            a.udiv(X12, X9, X11);
            a.msub(X13, X12, X11, X9);
            a.add_ri(X13, X13, 48);
            a.sub_ri(X10, X10, 1);
            a.str(X13, X10, 0, 1);
            a.mov_rr(X9, X12);
            a.cbnz(X9, digit);
            a.mov_rr(X1, X10);
            a.add_ri(X2, SP, 32);
            a.sub_rr(X2, X2, X10);
            a.bl(rt.write_fd);
            a.ldr(LR, SP, 32, 8);
            a.add_ri(SP, SP, 48);
            a.ret();
        }
    }

    if copy_used {
        // ---- rtMemcpy ---------------------------------------------------------------------------------
        a.bind(rt.memcpy);
        {
            let (blocks, pairs, bytes, done, tail) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            a.bind(blocks);
            a.cmp_ri(X2, 32);
            a.b_cond(Cond::Lo, pairs);
            a.ldp(X3, X4, X1, 0);
            a.ldp(X5, X6, X1, 16);
            a.stp(X3, X4, X0, 0);
            a.stp(X5, X6, X0, 16);
            a.add_ri(X0, X0, 32);
            a.add_ri(X1, X1, 32);
            a.sub_ri(X2, X2, 32);
            a.b(blocks);
            a.bind(pairs);
            a.cmp_ri(X2, 16);
            a.b_cond(Cond::Lo, tail);
            a.ldp(X3, X4, X1, 0);
            a.stp(X3, X4, X0, 0);
            a.add_ri(X0, X0, 16);
            a.add_ri(X1, X1, 16);
            a.sub_ri(X2, X2, 16);
            a.bind(tail);
            a.mov_ri(X5, 0);
            a.bind(bytes);
            a.cmp_rr(X5, X2);
            a.b_cond(Cond::Hs, done);
            a.ldr_idx(X3, X1, X5, 1, false);
            a.str_idx(X3, X0, X5, 1, false);
            a.add_ri(X5, X5, 1);
            a.b(bytes);
            a.bind(done);
            a.ret();
        }
    }

    // ---- rtStop -----------------------------------------------------------------------------------
    a.bind(rt.stop);
    a.mov_ri(X2, 0);
    a.bind(rt.stop_at);
    a.mov_rr(X19, X0);
    a.mov_rr(X20, X1);
    a.mov_rr(X21, X2);
    if uses.print {
        a.bl(flush); // what the program printed comes first
    }
    if let Some(files_at) = files_at {
        // `file:line: ` first, when the stop knows where it happened: the file's name is the n-th entry of the
        // table (a length byte, then the name), the line is the low 20 bits of the location.
        let (skip, scan, found) = (a.new_label(), a.new_label(), a.new_label());
        a.cbz(X21, skip);
        a.lsr_ri(X9, X21, 20);
        a.lea_sect(X1, Sect::Rodata, files_at);
        a.bind(scan);
        a.subs_ri(X9, X9, 1);
        a.b_cond(Cond::Eq, found);
        a.ldr(X10, X1, 0, 1);
        a.add_rr(X1, X1, X10);
        a.add_ri(X1, X1, 1);
        a.b(scan);
        a.bind(found);
        a.ldr(X2, X1, 0, 1);
        a.add_ri(X1, X1, 1);
        a.mov_ri(X0, 2);
        a.bl(rt.write_fd);
        a.mov_ri(X0, 2);
        a.lea_sect(X1, Sect::Rodata, msg_colon);
        a.mov_ri(X2, 1);
        a.bl(rt.write_fd);
        a.mov_ri(X0, 2);
        a.ubfx(X1, X21, 0, 20);
        a.bl(rt.write_u64);
        a.mov_ri(X0, 2);
        a.lea_sect(X1, Sect::Rodata, msg_colsp);
        a.mov_ri(X2, 2);
        a.bl(rt.write_fd);
        a.bind(skip);
    }
    a.mov_ri(X0, 2);
    a.lea_sect(X1, Sect::Rodata, msg_stopped);
    a.mov_ri(X2, 9);
    a.bl(rt.write_fd);
    a.mov_ri(X0, 2);
    a.mov_rr(X1, X19);
    a.mov_rr(X2, X20);
    a.bl(rt.write_fd);
    a.mov_ri(X0, 2);
    a.lea_sect(X1, Sect::Rodata, msg_nl);
    a.mov_ri(X2, 1);
    a.bl(rt.write_fd);
    a.mov_ri(X0, 1);
    a.bl(rt.exit);

    // ---- the fault handler -------------------------------------------------------------------------
    // `x0` is the signal, `x1` the siginfo.
    {
        let (overflow, invalid, check) = (a.new_label(), a.new_label(), a.new_label());
        a.bind(fault);
        if win {
            // `x0` the exception pointers: the record's code, and for an access violation the
            // address at +0x28. Anything else is passed on (CONTINUE_SEARCH, 0).
            let (pass, tripped) = (a.new_label(), a.new_label());
            a.ldr(X9, X0, 0, 8);
            a.ldr(X10, X9, 0, 4);
            a.mov_ri(X11, 0x8000_0001); // guard page violation
            a.cmp_rr(X10, X11);
            a.b_cond(Cond::Eq, tripped);
            a.mov_ri(X11, 0xC000_00FD); // stack overflow
            a.cmp_rr(X10, X11);
            a.b_cond(Cond::Eq, overflow);
            a.mov_ri(X11, 0xC000_0005); // access violation
            a.cmp_rr(X10, X11);
            a.b_cond(Cond::Eq, check);
            a.bind(pass);
            a.mov_ri(X0, 0);
            a.ret();
            // Our stack's guard page: an overflow when the address is in the stack, else not ours.
            a.bind(tripped);
            a.ldr(X9, X9, 0x28, 8);
            state(a, X10, 144);
            a.ldr(X11, X10, 0, 8);
            a.cbz(X11, pass);
            a.sub_rr(X9, X9, X11);
            a.mov_ri(X12, STACK_WIN);
            a.cmp_rr(X9, X12);
            a.b_cond(Cond::Lo, overflow);
            a.b(pass);
            a.bind(check);
            a.ldr(X9, X9, 0x28, 8);
        } else {
            // siginfo: the faulting address is at +16 (Linux) or +24 (macOS).
            a.ldr(X9, X1, if mac { 24 } else { 16 }, 8);
            // A task's stack and a thread's are not the one below: an address near the stack pointer of
            // the faulting code (in the `ucontext` in `x2`) is the end of whichever stack it ran on.
            if mac {
                // `uc_mcontext` points at the registers; `sp` follows `x0` to `x28`, `fp` and `lr`.
                a.ldr(X11, X2, 48, 8);
                a.ldr(X11, X11, 264, 8);
            } else {
                a.ldr(X11, X2, 432, 8);
            }
            a.sub_rr(X11, X9, X11);
            a.add_ri(X11, X11, SLACK as u32);
            a.mov_ri(X12, 2 * SLACK);
            a.cmp_rr(X11, X12);
            a.b_cond(Cond::Lo, overflow);
        }
        state(a, X10, 144);
        a.ldr(X11, X10, 0, 8);
        a.cbz(X11, invalid);
        a.sub_rr(X9, X9, X11);
        a.add_ri(X9, X9, SLACK as u32);
        a.mov_ri(X12, SLACK + GUARD);
        a.cmp_rr(X9, X12);
        a.b_cond(Cond::Lo, overflow);
        a.bind(invalid);
        if win {
            // The fault may have come from the end of our stack: leave it.
            let keep = a.new_label();
            state(a, X10, 152);
            a.ldr(X11, X10, 0, 8);
            a.cbz(X11, keep);
            a.mov_to_sp(X11);
            // The thread block still names the stack that faulted, a task's perhaps: what runs from
            // here on (the system's stack probes on the way out) has to find this one.
            a.str(X11, Reg(18), 0x8, 8);
            a.mov_ri(X12, HANDLER_STACK_WIN);
            a.sub_rr(X11, X11, X12);
            a.str(X11, Reg(18), 0x10, 8);
            a.str(X11, Reg(18), 0x1478, 8);
            a.bind(keep);
        }
        a.lea_sect(X0, Sect::Rodata, msg_invalid);
        a.mov_ri(X1, 21);
        a.bl(rt.stop);
        a.bind(overflow);
        if win {
            let keep = a.new_label();
            state(a, X10, 152);
            a.ldr(X11, X10, 0, 8);
            a.cbz(X11, keep);
            a.mov_to_sp(X11);
            // The thread block still names the stack that faulted, a task's perhaps: what runs from
            // here on (the system's stack probes on the way out) has to find this one.
            a.str(X11, Reg(18), 0x8, 8);
            a.mov_ri(X12, HANDLER_STACK_WIN);
            a.sub_rr(X11, X11, X12);
            a.str(X11, Reg(18), 0x10, 8);
            a.str(X11, Reg(18), 0x1478, 8);
            a.bind(keep);
        }
        a.lea_sect(X0, Sect::Rodata, msg_overflow);
        a.mov_ri(X1, 14);
        a.bl(rt.stop);
    }

    // ---- the signal trampoline (macOS) -------------------------------------------------------------
    // The kernel calls it with the handler in `x0`, then the style of the call, the signal, the siginfo
    // and the context; the handler gets the last three. It never returns (it ends in `stop`).
    if mac {
        a.bind(tramp);
        a.mov_rr(X9, X0);
        a.mov_rr(X0, X2);
        a.mov_rr(X1, X3);
        a.mov_rr(X2, X4);
        a.blr(X9);
        a.brk();
    }

    if alloc_used {
        // ---- out of memory -----------------------------------------------------------------------------
        a.bind(oom);
        a.lea_sect(X0, Sect::Rodata, msg_oom);
        a.mov_ri(X1, 13);
        a.bl(rt.stop);

        // ---- rtAlloc ----------------------------------------------------------------------------------
        // x19 header plus payload, x20 class, x21 block size, x22 the block.
        a.bind(rt.alloc);
        enter(a);
        a.add_ri(X19, X0, 16);
        let (large, have, size_loop, fresh, retry, carve, out) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        if os == Os::Linux {
            emit_region_alloc(a, large, oom, uses.state);
        } else {
            a.mov_ri(X9, SMALL_MAX);
            a.cmp_rr(X19, X9);
            a.b_cond(Cond::Hi, large);
            a.mov_ri(X20, 0);
            a.mov_ri(X21, 32);
            a.bind(size_loop);
            a.cmp_rr(X21, X19);
            a.b_cond(Cond::Hs, have);
            a.add_rr(X21, X21, X21);
            a.add_ri(X20, X20, 1);
            a.b(size_loop);
            a.bind(have);
            state(a, X10, 0);
            a.add_rr_sh(X10, X10, X20, Shift::Lsl, 3);
            a.ldr(X11, X10, 0, 8); // head of this class's free list
            a.cbz(X11, fresh);
            // Reuse: unlink, then clear the payload.
            a.ldr(X12, X11, 16, 8);
            a.str(X12, X10, 0, 8);
            a.mov_rr(X22, X11);
            a.add_ri(X13, X11, 16);
            a.add_rr(X14, X11, X21);
            zero_range(a, X13, X14);
            a.b(out);
            // Fresh: carve from the current chunk (already zero), asking for a new chunk when it is used up.
            a.bind(fresh);
            a.bind(retry);
            state(a, X10, 96);
            a.ldr(X22, X10, 0, 8);
            a.add_rr(X12, X22, X21);
            a.ldr(X13, X10, 8, 8);
            a.cmp_rr(X12, X13);
            a.b_cond(Cond::Ls, carve);
            mmap(a, os, CHUNK, 0x22);
            failed(a, os, X0, oom);
            state(a, X10, 96);
            if uses.state {
                emit_retire_chunk(a, os);
            }
            a.str(X0, X10, 0, 8);
            a.mov_ri(X9, CHUNK);
            a.add_rr(X9, X0, X9);
            a.str(X9, X10, 8, 8);
            a.b(retry);
            a.bind(carve);
            a.str(X12, X10, 0, 8);
            a.str(X20, X22, 0, 8); // header: the class
            a.b(out);
        }
        // Large: its own mapping, rounded to whole pages; the header keeps the length.
        a.bind(large);
        a.add_ri(X21, X19, 4095);
        a.and_ri(X21, X21, !4095);
        // The block freed last, if it is big enough and not more than twice as big, is reused (cleared)
        // instead of a new mapping with its page faults.
        let mapnew = a.new_label();
        state(a, X10, 120);
        a.ldr(X11, X10, 0, 8);
        a.cbz(X11, mapnew);
        a.ldr(X12, X11, 8, 8);
        if rsv {
            a.and_ri(X12, X12, !4095);
        }
        a.cmp_rr(X12, X21);
        a.b_cond(Cond::Lo, mapnew);
        a.add_rr(X13, X21, X21);
        a.cmp_rr(X12, X13);
        a.b_cond(Cond::Hi, mapnew);
        a.str(XZR, X10, 0, 8);
        a.mov_rr(X22, X11);
        a.add_ri(X13, X11, 16);
        a.add_rr(X14, X11, X12);
        zero_range(a, X13, X14);
        a.b(out);
        a.bind(mapnew);
        if rsv {
            // x20 the logarithm of the reservation: the length rounded up to a power of two, times eight.
            a.sub_ri(X13, X21, 1);
            a.clz(X13, X13);
            a.mov_ri(X9, 64);
            a.sub_rr(X13, X9, X13);
            a.add_ri(X20, X13, 3);
            a.cmp_ri(X20, 60);
            a.b_cond(Cond::Hi, oom);
            a.mov_ri(X9, 1);
            a.lslv(X12, X9, X20);
            if win {
                // Reserve it all, commit the part in use.
                a.mov_ri(X0, 0);
                a.mov_rr(X1, X12);
                a.mov_ri(X2, 0x2000);
                a.mov_ri(X3, 1);
                win_call(a, IMP_VIRTUAL_ALLOC);
                a.cbz(X0, oom);
                a.mov_rr(X22, X0);
                a.mov_rr(X1, X21);
                a.mov_ri(X2, 0x1000);
                a.mov_ri(X3, 4);
                win_call(a, IMP_VIRTUAL_ALLOC);
                a.cbz(X0, oom);
            } else {
                // Untouched pages cost nothing, so the whole reservation is mapped read-write.
                a.mov_rr(X1, X12);
                map_x1(a, os, 0x4022);
                failed(a, os, X0, oom);
                a.mov_rr(X22, X0);
            }
            a.mov_ri(X9, LARGE_CLASS);
            a.str(X9, X22, 0, 8);
            a.orr_rr(X9, X21, X20);
            a.str(X9, X22, 8, 8);
        } else {
            a.mov_rr(X1, X21);
            map_x1(a, os, 0x22);
            failed(a, os, X0, oom);
            a.mov_rr(X22, X0);
            advise_huge(a, os, X22, X21);
            a.mov_ri(X9, LARGE_CLASS);
            a.str(X9, X22, 0, 8);
            a.str(X21, X22, 8, 8);
        }
        a.bind(out);
        a.add_ri(X0, X22, 16);
        state(a, X10, 112);
        a.ldr(X9, X10, 0, 8);
        a.add_ri(X9, X9, 1);
        a.str(X9, X10, 0, 8);
        leave(a);
        a.ret();
    }

    if uses.os {
        emit_os(
            a,
            &rt,
            os,
            flush,
            uses.print,
            alloc_used && free_used,
            threads.then_some((main_tb as usize, flush_all)),
            uses.threads,
            uses.c_threads,
            mac_key,
            uses.io,
            uses.lse,
        );
        if uses.os && !uses.library {
            // A program that also has `@export` functions takes no library lock (see `has_callbacks`).
            a.bind(rt.os[os_index(OsKind::LibraryEnter)]);
            a.bind(rt.os[os_index(OsKind::LibraryLeave)]);
            a.ret();
        }
        if uses.os {
            // callback_leave(): a thread that C made may end without a word, so it keeps no cached blocks.
            a.bind(rt.os[os_index(OsKind::CallbackLeave)]);
            if let Some(word) = main_tp {
                let main_thread = a.new_label();
                a.word(0xD53B_D040 | u32::from(X9.0)); // mrs x9, tpidr_el0
                a.lea_sect(X10, Sect::Data, word);
                a.ldr(X10, X10, 0, 8);
                a.cmp_rr(X9, X10);
                a.b_cond(Cond::Eq, main_thread);
                a.b(flush_all);
                a.bind(main_thread);
            }
            a.ret();
        }
        if locks && !threads {
            emit_locked_entries(
                a,
                [
                    (uses.print, rt.print_x, rt.print, None),
                    (alloc_used, rt.alloc_x, rt.alloc, None),
                    (free_used, rt.free_x, rt.free, None),
                    (uses.realloc, rt.realloc_x, rt.realloc, None),
                ],
            );
        }
        if threads {
            let (alloc_mt, free_mt) = (a.new_label(), a.new_label());
            emit_locked_entries(
                a,
                [
                    (uses.print, rt.print_x, rt.print, None),
                    (alloc_used, rt.alloc_x, rt.alloc, Some(alloc_mt)),
                    (free_used, rt.free_x, rt.free, Some(free_mt)),
                    (uses.realloc, rt.realloc_x, rt.realloc, None),
                ],
            );
            emit_thread_caches(
                a,
                &rt,
                (alloc_used, alloc_mt),
                (free_used, free_mt),
                (lock_l, flush_all, flush_some),
                uses.c_threads.is_some(),
            );
        }
    }

    if uses.ctx {
        // ---- rtCtxSwitch / rtCtxInit --------------------------------------------------------------
        // A saved context is a stack pointer with 96 bytes above it: x19 to x28, x29, x30 (the return address).
        a.bind(rt.ctx_switch);
        a.stp_pre(X19, X20, SP, -96);
        a.stp(X21, X22, SP, 16);
        a.stp(X23, X24, SP, 32);
        a.stp(X25, X26, SP, 48);
        a.stp(X27, X28, SP, 64);
        a.stp(FP, LR, SP, 80);
        // Windows: the thread block's words about the stack belong to the context (see `rt.rs`), below the
        // registers in the order guarantee, DeallocationStack, StackLimit, StackBase. `x18` is the block.
        if win {
            a.sub_ri(SP, SP, 32);
            for (k, (at, size)) in TEB_STACK.iter().enumerate() {
                a.ldr(X9, Reg(18), *at, *size);
                a.str(X9, SP, 8 * k as i32, 8);
            }
        }
        a.mov_from_sp(X9);
        a.str(X9, X0, 0, 8);
        a.mov_to_sp(X1);
        if win {
            for (k, (at, size)) in TEB_STACK.iter().enumerate() {
                a.ldr(X9, SP, 8 * k as i32, 8);
                a.str(X9, Reg(18), *at, *size);
            }
            a.add_ri(SP, SP, 32);
        }
        a.ldp(FP, LR, SP, 80);
        a.ldp(X27, X28, SP, 64);
        a.ldp(X25, X26, SP, 48);
        a.ldp(X23, X24, SP, 32);
        a.ldp(X21, X22, SP, 16);
        a.ldp_post(X19, X20, SP, 96);
        a.ret();

        let ctramp = a.new_label();
        a.bind(rt.ctx_init);
        a.add_rr(X9, X0, X1);
        a.mov_ri(X10, -16);
        a.and_rr(X9, X9, X10);
        if win {
            // The word 16 bytes below the top, as on x86-64 (see `rt.rs`).
            let (whole, known) = (a.new_label(), a.new_label());
            a.sub_ri(X9, X9, 16);
            a.ldr(X11, X9, 0, 8);
            a.and_ri(X10, X11, 4094);
            a.cbnz(X10, whole);
            a.cmp_rr(X11, X0);
            a.b_cond(Cond::Ls, whole);
            a.cmp_rr(X11, X9);
            a.b_cond(Cond::Hs, whole);
            a.and_ri(X10, X11, 1);
            a.cbz(X10, known);
            a.sub_ri(X11, X11, 1);
            a.str(X11, X9, 0, 8);
            a.stp_pre(X0, X1, SP, -64);
            a.stp(X2, X3, SP, 16);
            a.stp(X9, X11, SP, 32);
            a.stp(FP, LR, SP, 48);
            a.mov_ri(X10, 4096);
            a.sub_rr(X0, X11, X10);
            a.mov_ri(X1, 4096);
            a.mov_ri(X2, 0x104); // read and write, guard page
            state(a, X3, 160);
            win_call(a, IMP_VIRTUAL_PROTECT);
            a.ldp(FP, LR, SP, 48);
            a.ldp(X9, X11, SP, 32);
            a.ldp(X2, X3, SP, 16);
            a.ldp_post(X0, X1, SP, 64);
            a.b(known);
            a.bind(whole);
            a.mov_rr(X11, X0);
            a.bind(known);
        }
        a.sub_ri(X9, X9, 96);
        for k in 0..6 {
            a.stp(XZR, XZR, X9, 16 * k);
        }
        a.str(X3, X9, 0, 8); // x19: the environment
        a.str(X2, X9, 8, 8); // x20: the code
        a.lea_label(X10, ctramp);
        a.str(X10, X9, 88, 8); // x30: where the first switch returns
        if win {
            // Guarantee, DeallocationStack, StackLimit, StackBase.
            a.sub_ri(X9, X9, 32);
            a.mov_ri(X10, STACK_BELOW);
            a.str(X10, X9, 0, 8);
            a.sub_rr(X12, X0, X10);
            a.str(X12, X9, 8, 8);
            a.str(X11, X9, 16, 8);
            a.add_rr(X12, X0, X1);
            a.str(X12, X9, 24, 8);
        }
        a.mov_rr(X0, X9);
        a.ret();
        a.bind(ctramp);
        a.mov_rr(X0, X19);
        a.blr(X20);
        a.brk();
    }

    if free_used {
        // ---- rtFree -----------------------------------------------------------------------------------
        a.bind(rt.free);
        {
            let (fdone, flarge, unmap) = (a.new_label(), a.new_label(), a.new_label());
            a.cbz(X0, fdone);
            if os == Os::Linux {
                // A block inside the region: its span's class says which free list takes it back.
                let outside = a.new_label();
                state(a, X12, 0);
                a.ldr(X13, X12, 0, 8);
                a.sub_rr(X14, X0, X13);
                a.ldr(X15, X12, 8, 8);
                a.cmp_rr(X14, X15);
                a.b_cond(Cond::Hs, outside);
                a.lsr_ri(X14, X14, 16);
                a.add_rr(X14, X14, X13);
                a.ldr(X14, X14, SPAN_TABLE, 1);
                a.lsl_ri(X14, X14, 5);
                a.add_rr(X14, X14, X13);
                a.ldr(X15, X14, 0, 8);
                a.str(X15, X0, 0, 8);
                a.str(X0, X14, 0, 8);
                state(a, X12, 112);
                a.ldr(X13, X12, 0, 8);
                a.sub_ri(X13, X13, 1);
                a.str(X13, X12, 0, 8);
                a.ret();
                a.bind(outside);
                a.sub_ri(X10, X0, 16);
                state(a, X12, 112);
                a.ldr(X13, X12, 0, 8);
                a.sub_ri(X13, X13, 1);
                a.str(X13, X12, 0, 8);
                a.b(flarge);
            } else {
                a.sub_ri(X10, X0, 16);
                a.ldr(X11, X10, 0, 8);
                state(a, X12, 112);
                a.ldr(X13, X12, 0, 8);
                a.sub_ri(X13, X13, 1);
                a.str(X13, X12, 0, 8);
                a.cmp_ri(X11, LARGE_CLASS as u32);
                a.b_cond(Cond::Eq, flarge);
                state(a, X12, 0);
                a.add_rr_sh(X12, X12, X11, Shift::Lsl, 3);
                a.ldr(X13, X12, 0, 8);
                a.str(X13, X10, 16, 8);
                a.str(X10, X12, 0, 8);
            }
            a.bind(fdone);
            a.ret();
            // Keep one large block for the next large allocation; unmap when the slot is taken.
            a.bind(flarge);
            state(a, X12, 120);
            a.ldr(X13, X12, 0, 8);
            a.cbnz(X13, unmap);
            a.str(X10, X12, 0, 8);
            a.ret();
            a.bind(unmap);
            if win {
                // VirtualFree(block, 0, MEM_RELEASE); the call loses the link register.
                a.stp_pre(FP, LR, SP, -16);
                a.mov_rr(X0, X10);
                a.mov_ri(X1, 0);
                a.mov_ri(X2, 0x8000);
                win_call(a, IMP_VIRTUAL_FREE);
                a.ldp_post(FP, LR, SP, 16);
            } else {
                a.ldr(X1, X10, 8, 8);
                if mac {
                    // The length is the reservation: 1 << (the logarithm in the low six bits).
                    a.and_ri(X3, X1, 63);
                    a.mov_ri(X1, 1);
                    a.lslv(X1, X1, X3);
                }
                a.mov_rr(X0, X10);
                sys(a, os, Sys::Munmap);
            }
            a.ret();
        }
    }

    if uses.realloc {
        // ---- rtRealloc --------------------------------------------------------------------------------
        // A large block moves with `mremap`: the kernel moves the pages, nothing is copied and the new
        // tail is zero. Anything else gets a new block, the smaller of the two sizes copied, and the old
        // block freed. x19 old block, x20 new size, x21 new block or length, x22 the remapped block.
        a.bind(rt.realloc);
        {
            let (generic, rdone, rclass, rcopy, rskip) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            enter(a);
            a.mov_rr(X19, X0);
            a.mov_rr(X20, X1);
            a.cbz(X19, generic);
            a.sub_ri(X10, X19, 16);
            if os == Os::Linux {
                // A block inside the region is moved by the generic path.
                state(a, X12, 0);
                a.ldr(X13, X12, 0, 8);
                a.sub_rr(X14, X19, X13);
                a.ldr(X15, X12, 8, 8);
                a.cmp_rr(X14, X15);
                a.b_cond(Cond::Lo, generic);
            } else {
                a.ldr(X11, X10, 0, 8);
                a.cmp_ri(X11, LARGE_CLASS as u32);
                a.b_cond(Cond::Ne, generic);
            }
            if rsv {
                // Growth inside the reservation: the pages are already there (macOS) or are committed now
                // (Windows), and the new tail is still zero. Shrinking and outgrowing the reservation copy.
                a.add_imm(X12, X20, 16 + 4095);
                a.and_ri(X12, X12, !4095);
                a.ldr(X13, X10, 8, 8);
                a.and_ri(X14, X13, !4095); // used length
                a.cmp_rr(X12, X14);
                a.b_cond(Cond::Eq, rdone);
                a.b_cond(Cond::Lo, generic);
                a.and_ri(X15, X13, 63);
                a.mov_ri(X9, 1);
                a.lslv(X9, X9, X15); // reservation
                a.cmp_rr(X12, X9);
                a.b_cond(Cond::Hi, generic);
                a.orr_rr(X21, X12, X15); // the new header word
                a.mov_rr(X22, X10);
                if win {
                    a.add_rr(X0, X10, X14);
                    a.sub_rr(X1, X12, X14);
                    a.mov_ri(X2, 0x1000);
                    a.mov_ri(X3, 4);
                    win_call(a, IMP_VIRTUAL_ALLOC);
                    a.cbz(X0, oom);
                }
                a.str(X21, X22, 8, 8);
                a.b(rdone);
            } else {
                // New mapping length: header plus payload, whole pages.
                a.add_imm(X12, X20, 16 + 4095);
                a.and_ri(X12, X12, !4095);
                a.ldr(X13, X10, 8, 8); // old length
                a.cmp_rr(X12, X13);
                a.b_cond(Cond::Eq, rdone); // same pages: the block stays
                a.mov_rr(X21, X12);
                a.mov_rr(X0, X10);
                a.mov_rr(X1, X13);
                a.mov_rr(X2, X12);
                a.mov_ri(X3, 1); // may move
                sys(a, os, Sys::Mremap);
                failed(a, os, X0, oom);
                a.str(X21, X0, 8, 8);
                a.mov_rr(X22, X0);
                advise_huge(a, os, X22, X21);
                a.add_ri(X19, X22, 16);
                a.b(rdone);
            }
            // Generic: allocate, copy what fits, free the old block.
            a.bind(generic);
            a.mov_rr(X0, X20);
            a.bl(rt.alloc);
            a.mov_rr(X21, X0);
            a.cbz(X19, rskip);
            // Bytes the old block can give: the rest of its class, or its mapping.
            if os == Os::Linux {
                // What the old block holds: its class's block size, or its mapping less the header.
                state(a, X10, 0);
                a.ldr(X13, X10, 0, 8);
                a.sub_rr(X14, X19, X13);
                a.ldr(X15, X10, 8, 8);
                a.cmp_rr(X14, X15);
                a.b_cond(Cond::Hs, rclass);
                a.lsr_ri(X14, X14, 16);
                a.add_rr(X14, X14, X13);
                a.ldr(X14, X14, SPAN_TABLE, 1);
                a.lsl_ri(X14, X14, 5);
                a.add_rr(X14, X14, X13);
                a.ldr(X12, X14, 24, 8);
                a.b(rcopy);
                a.bind(rclass);
                a.ldr(X12, X19, -8, 8);
                a.sub_ri(X12, X12, 16);
                a.bind(rcopy);
            } else {
                a.ldr(X11, X19, -16, 8);
                a.cmp_ri(X11, LARGE_CLASS as u32);
                a.b_cond(Cond::Ne, rclass);
                a.ldr(X12, X19, -8, 8);
                if rsv {
                    a.and_ri(X12, X12, !4095);
                }
                a.b(rcopy);
                a.bind(rclass);
                a.mov_ri(X12, 32);
                a.lslv(X12, X12, X11);
                a.bind(rcopy);
                a.sub_ri(X12, X12, 16);
            }
            a.cmp_rr(X12, X20);
            a.csel(X2, X12, X20, Cond::Ls);
            a.mov_rr(X0, X21);
            a.mov_rr(X1, X19);
            a.bl(rt.memcpy);
            a.mov_rr(X0, X19);
            a.bl(rt.free);
            a.bind(rskip);
            a.mov_rr(X19, X21);
            a.bind(rdone);
            a.mov_rr(X0, X19);
            leave(a);
            a.ret();
        }
    }

    if uses.fmod {
        // ---- rtFmod -----------------------------------------------------------------------------------
        // C's `fmod` for doubles, bit by bit (the algorithm of musl): the result is exact. x9 the bits
        // of x, x10 the bits of y, x11 and x12 their exponents, x13 the sign of x.
        a.bind(rt.fmod);
        {
            let (nanres, cont, retx, xnorm, xdone, ynorm, ydone) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            let (top, after, skip, skip2, denorm, fin, zero) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            a.fmov_to_gp(true, X9, V(0));
            a.fmov_to_gp(true, X10, V(1));
            a.ubfx(X11, X9, 52, 11);
            a.ubfx(X12, X10, 52, 11);
            a.lsr_ri(X13, X9, 63);
            // y is zero or NaN, or x is infinite or NaN: the result is NaN.
            a.lsl_ri(X14, X10, 1);
            a.cbz(X14, nanres);
            a.mov_ri(X15, 0xFFE0_0000_0000_0000u64 as i64);
            a.cmp_rr(X14, X15);
            a.b_cond(Cond::Hi, nanres);
            a.cmp_ri(X11, 0x7FF);
            a.b_cond(Cond::Eq, nanres);
            // |x| < |y|: x itself; |x| == |y|: a zero with the sign of x.
            a.lsl_ri(X15, X9, 1);
            a.cmp_rr(X15, X14);
            a.b_cond(Cond::Hi, cont);
            a.b_cond(Cond::Ne, retx);
            a.b(zero);
            a.bind(retx);
            a.ret();
            a.bind(cont);
            // Make both operands a 53-bit integer with the exponent kept apart.
            a.cbnz(X11, xnorm);
            a.lsl_ri(X14, X9, 12);
            a.clz(X14, X14);
            a.neg(X11, X14);
            a.add_ri(X14, X14, 1);
            a.lslv(X9, X9, X14);
            a.b(xdone);
            a.bind(xnorm);
            a.and_ri(X9, X9, 0x000F_FFFF_FFFF_FFFF);
            a.orr_ri(X9, X9, 1 << 52);
            a.bind(xdone);
            a.cbnz(X12, ynorm);
            a.lsl_ri(X14, X10, 12);
            a.clz(X14, X14);
            a.neg(X12, X14);
            a.add_ri(X14, X14, 1);
            a.lslv(X10, X10, X14);
            a.b(ydone);
            a.bind(ynorm);
            a.and_ri(X10, X10, 0x000F_FFFF_FFFF_FFFF);
            a.orr_ri(X10, X10, 1 << 52);
            a.bind(ydone);
            // x mod y, one bit of the exponent difference at a time.
            a.bind(top);
            a.cmp_rr(X11, X12);
            a.b_cond(Cond::Le, after);
            a.cmp_rr(X9, X10);
            a.b_cond(Cond::Lo, skip);
            a.b_cond(Cond::Eq, zero);
            a.sub_rr(X9, X9, X10);
            a.bind(skip);
            a.lsl_ri(X9, X9, 1);
            a.sub_ri(X11, X11, 1);
            a.b(top);
            a.bind(after);
            a.cmp_rr(X9, X10);
            a.b_cond(Cond::Lo, skip2);
            a.b_cond(Cond::Eq, zero);
            a.sub_rr(X9, X9, X10);
            a.bind(skip2);
            // Shift the leading one back to bit 52.
            a.clz(X14, X9);
            a.sub_ri(X14, X14, 11);
            a.lslv(X9, X9, X14);
            a.sub_rr(X11, X11, X14);
            // Scale the result: a normal number, or a subnormal one.
            a.cmp_ri(X11, 0);
            a.b_cond(Cond::Le, denorm);
            a.and_ri(X9, X9, 0x000F_FFFF_FFFF_FFFF);
            a.lsl_ri(X14, X11, 52);
            a.orr_rr(X9, X9, X14);
            a.b(fin);
            a.bind(denorm);
            a.neg(X14, X11);
            a.add_ri(X14, X14, 1);
            a.lsrv(X9, X9, X14);
            a.bind(fin);
            a.lsl_ri(X13, X13, 63);
            a.orr_rr(X9, X9, X13);
            a.fmov_from_gp(true, V(0), X9);
            a.ret();
            a.bind(zero);
            a.lsl_ri(X13, X13, 63);
            a.fmov_from_gp(true, V(0), X13);
            a.ret();
            a.bind(nanres);
            a.fmul(true, V(0), V(0), V(1));
            a.fdiv(true, V(0), V(0), V(0));
            a.ret();
        }
    }
    rt
}

/// Windows: `WriteFile` or `ReadFile` on descriptor `x0` (0, 1, 2: the standard handles; others are handles
/// from `open`), buffer `x1`, count `x2`, the frame already entered. The count transferred, or -3; a read
/// from a pipe whose writer is gone (error 109) is the end of the input, 0.
fn win_std_io(a: &mut Asm, import: usize, read: bool) {
    let (raw, have, fail, out) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
    a.sub_ri(SP, SP, 16);
    a.mov_rr(X20, X1);
    a.mov_rr(X21, X2);
    a.mov_rr(X22, X0); // the descriptor
    a.cmp_ri(X0, 3);
    a.b_cond(Cond::Ge, raw);
    a.mov_ri(X9, -10);
    a.sub_rr(X0, X9, X0);
    win_call(a, IMP_GET_STD_HANDLE);
    a.b(have);
    a.bind(raw);
    a.bind(have);
    let console = a.new_label();
    if read {
        // As on x86-64: typed input is read as UTF-16 and converted.
        let plain = a.new_label();
        a.mov_rr(X19, X0);
        a.cbnz(X22, plain);
        a.mov_from_sp(X1);
        win_call(a, IMP_GET_CONSOLE_MODE);
        a.uxt(X0, X0, 32);
        a.cbnz(X0, console);
        a.bind(plain);
        a.mov_rr(X0, X19);
    }
    a.mov_rr(X1, X20);
    a.mov_rr(X2, X21);
    a.mov_from_sp(X3);
    a.mov_ri(X4, 0); // no overlapped I/O
    win_call(a, import);
    a.uxt(X0, X0, 32); // a BOOL
    a.cbz(X0, fail);
    a.ldr(X0, SP, 0, 4);
    a.b(out);
    a.bind(fail);
    if read {
        let eof = a.new_label();
        win_call(a, IMP_GET_LAST_ERROR);
        a.cmp_ri(X0, 109);
        a.b_cond(Cond::Eq, eof);
        a.mov_ri(X0, -3);
        a.b(out);
        a.bind(eof);
        a.mov_ri(X0, 0);
        a.b(out);
        emit_console_read(a, console, out);
    } else {
        a.mov_ri(X0, -3);
    }
    a.bind(out);
    a.add_ri(SP, SP, 16);
    leave(a);
    a.ret();
}

/// The console half of [`win_std_io`]'s read: `x19` the handle, `x20` the destination, `x21` how many bytes it
/// takes; ends at `out` with the count. The block is laid out as in `rt.rs` (`emit_console_read`).
fn emit_console_read(a: &mut Asm, entry: Label, out: Label) {
    let (have_block, deliver, whole, copy) =
        (a.new_label(), a.new_label(), a.new_label(), a.new_label());
    let (eof, fail) = (a.new_label(), a.new_label());
    a.bind(entry);
    a.cbz(X21, eof);
    state(a, X9, 256);
    a.ldr(X22, X9, 0, 8);
    a.cbnz(X22, have_block);
    a.mov_ri(X0, 0);
    a.mov_ri(X1, 4096);
    a.mov_ri(X2, 0x3000);
    a.mov_ri(X3, 4);
    win_call(a, IMP_VIRTUAL_ALLOC);
    a.cbz(X0, fail);
    a.mov_rr(X22, X0);
    state(a, X9, 256);
    a.str(X22, X9, 0, 8);
    a.bind(have_block);
    state(a, X9, 256);
    a.ldr(X10, X9, 8, 4);
    a.ldr(X11, X9, 12, 4);
    a.cmp_rr(X11, X10);
    a.b_cond(Cond::Lo, deliver);
    // ReadConsoleW(handle, wide, 128, &count, 0)
    a.mov_rr(X0, X19);
    a.add_ri(X1, X22, 1024);
    a.mov_ri(X2, 128);
    a.add_ri(X3, X22, 2048);
    a.mov_ri(X4, 0);
    win_call(a, IMP_READ_CONSOLE);
    a.uxt(X0, X0, 32);
    a.cbz(X0, fail);
    a.ldr(X9, X22, 2048, 4);
    a.cbz(X9, eof);
    a.ldr(X10, X22, 1024, 2);
    a.cmp_ri(X10, 26);
    a.b_cond(Cond::Eq, eof);
    // A high surrogate at the end: its other half is one more unit.
    a.add_rr(X11, X22, X9);
    a.add_rr(X11, X11, X9);
    a.ldr(X10, X11, 1022, 2);
    a.and_ri(X10, X10, 0xFC00);
    a.mov_ri(X12, 0xD800);
    a.cmp_rr(X10, X12);
    a.b_cond(Cond::Ne, whole);
    a.mov_rr(X0, X19);
    a.add_ri(X1, X11, 1024);
    a.mov_ri(X2, 1);
    a.add_ri(X3, X22, 2052);
    a.mov_ri(X4, 0);
    win_call(a, IMP_READ_CONSOLE);
    a.uxt(X0, X0, 32);
    a.cbz(X0, fail);
    a.ldr(X9, X22, 2048, 4);
    a.ldr(X10, X22, 2052, 4);
    a.add_rr(X9, X9, X10);
    a.str(X9, X22, 2048, 4);
    a.bind(whole);
    // WideCharToMultiByte(CP_UTF8, 0, wide, units, bytes, 1024, 0, 0)
    a.mov_ri(X0, 65001);
    a.mov_ri(X1, 0);
    a.add_ri(X2, X22, 1024);
    a.ldr(X3, X22, 2048, 4);
    a.mov_rr(X4, X22);
    a.mov_ri(X5, 1024);
    a.mov_ri(X6, 0);
    a.mov_ri(X7, 0);
    win_call(a, IMP_WIDE_CHAR);
    a.uxt(X0, X0, 32);
    a.cbz(X0, fail);
    state(a, X9, 256);
    a.str(X0, X9, 8, 4);
    a.str(XZR, X9, 12, 4);
    a.bind(deliver);
    // n = min(len - pos, count); copy from pos, then move pos on.
    state(a, X9, 256);
    a.ldr(X10, X9, 8, 4);
    a.ldr(X11, X9, 12, 4);
    a.sub_rr(X0, X10, X11);
    a.cmp_rr(X0, X21);
    a.csel(X0, X0, X21, Cond::Lo);
    a.add_rr(X12, X11, X0);
    a.str(X12, X9, 12, 4);
    a.add_rr(X12, X22, X11);
    a.mov_ri(X13, 0);
    a.bind(copy);
    a.cmp_rr(X13, X0);
    a.b_cond(Cond::Hs, out);
    a.add_rr(X14, X12, X13);
    a.ldr(X15, X14, 0, 1);
    a.add_rr(X14, X20, X13);
    a.str(X15, X14, 0, 1);
    a.add_ri(X13, X13, 1);
    a.b(copy);
    a.bind(eof);
    a.mov_ri(X0, 0);
    a.b(out);
    a.bind(fail);
    a.mov_ri(X0, -3);
    a.b(out);
}

/// Windows `open(path = x0, mode = x1)` with the frame entered: the zero-terminated UTF-8 path becomes UTF-16
/// in a block of its own, then `CreateFileW` (permissive sharing). The handle, or -4 (not found), -5
/// (denied) or -3. `x19` the path, `x20` the mode, `x21` its length, `x22` the block.
fn win_open(a: &mut Asm, rt: &Runtime) {
    let (sl, sd) = (a.new_label(), a.new_label());
    a.mov_rr(X19, X0);
    a.mov_rr(X20, X1);
    a.mov_ri(X21, 0);
    a.bind(sl);
    a.add_rr(X10, X19, X21);
    a.ldr(X9, X10, 0, 1);
    a.cbz(X9, sd);
    a.add_ri(X21, X21, 1);
    a.b(sl);
    a.bind(sd);
    a.lsl_ri(X0, X21, 1);
    a.add_ri(X0, X0, 2);
    a.bl(rt.os_alloc);
    a.mov_rr(X22, X0);
    a.mov_ri(X0, 65001); // CP_UTF8
    a.mov_ri(X1, 0);
    a.mov_rr(X2, X19);
    a.mov_ri(X3, -1);
    a.mov_rr(X4, X22);
    a.add_ri(X5, X21, 1);
    win_call(a, IMP_MULTI_BYTE);
    let (converted, created, failed, noent, acces, out) = (
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
    );
    a.uxt(X0, X0, 32);
    a.cbnz(X0, converted);
    a.mov_ri(X19, -1);
    a.b(created);
    a.bind(converted);
    let (rd, wr, go, newf) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
    // The flag form (bit 6): the disposition is in bits 0 to 2, the access in the top 32 bits.
    a.tst_ri(X20, 0x40);
    a.b_cond(Cond::Ne, newf);
    a.cbz(X20, rd);
    a.cmp_ri(X20, 1);
    a.b_cond(Cond::Eq, wr);
    a.mov_ri(X1, 4); // FILE_APPEND_DATA
    a.mov_ri(X4, 4); // OPEN_ALWAYS
    a.b(go);
    a.bind(newf);
    a.lsr_ri(X1, X20, 32);
    a.and_ri(X4, X20, 7);
    a.b(go);
    a.bind(wr);
    a.mov_ri(X1, 0x4000_0000); // GENERIC_WRITE
    a.mov_ri(X4, 2); // CREATE_ALWAYS
    a.b(go);
    a.bind(rd);
    a.mov_ri(X1, 0x8000_0000); // GENERIC_READ
    a.mov_ri(X4, 3); // OPEN_EXISTING
    a.bind(go);
    a.mov_rr(X0, X22);
    a.mov_ri(X2, 7); // share read, write, delete
    a.mov_ri(X3, 0);
    a.mov_ri(X5, 0x0200_0080); // FILE_ATTRIBUTE_NORMAL, and BACKUP_SEMANTICS so a directory opens
    a.mov_ri(X6, 0);
    win_call(a, IMP_CREATE_FILE);
    a.mov_rr(X19, X0);
    a.bind(created);
    win_call(a, IMP_GET_LAST_ERROR);
    a.mov_rr(X20, X0);
    a.mov_rr(X0, X22);
    a.bl(rt.os_free);
    a.adds_ri(XZR, X19, 1); // the handle is -1 on failure
    a.b_cond(Cond::Eq, failed);
    a.mov_rr(X0, X19);
    a.b(out);
    a.bind(failed);
    a.cmp_ri(X20, 2);
    a.b_cond(Cond::Eq, noent);
    a.cmp_ri(X20, 3);
    a.b_cond(Cond::Eq, noent);
    a.cmp_ri(X20, 5);
    a.b_cond(Cond::Eq, acces);
    a.mov_ri(X0, -3);
    a.b(out);
    a.bind(noent);
    a.mov_ri(X0, -4);
    a.b(out);
    a.bind(acces);
    a.mov_ri(X0, -5);
    a.bind(out);
    leave(a);
    a.ret();
}

/// `madvise(addr, len, MADV_HUGEPAGE)` for a big mapping; `addr` and `len` registers are kept.
fn advise_huge(a: &mut Asm, os: Os, addr: Reg, len: Reg) {
    let skip = a.new_label();
    a.mov_ri(X9, HUGE_MIN);
    a.cmp_rr(len, X9);
    a.b_cond(Cond::Lo, skip);
    a.mov_rr(X0, addr);
    a.mov_rr(X1, len);
    a.mov_ri(X2, 14);
    sys(a, os, Sys::Madvise);
    a.bind(skip);
}

/// The entry points of the shared routines. One thread (no thread started yet, the flag at 176 is 0): a
/// jump to the routine, the whole cost. Several: a spin lock (a `ldaxr`/`stlxr` loop on the word at 184)
/// held for the routine, one lock for the heap and the output buffer, since both are short. The wrappers
/// touch only `x10` to `x13` and the link register, so every argument reaches the routine as it was.
fn emit_locked_entries(a: &mut Asm, routines: [(bool, Label, Label, Option<Label>); 4]) {
    for (used, outer, inner, fast) in routines {
        if !used {
            continue;
        }
        let (locked, spin, wait, got) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.bind(outer);
        state(a, X10, 176);
        a.ldr(X11, X10, 0, 8);
        a.cbnz(X11, fast.unwrap_or(locked));
        a.b(inner);
        a.bind(locked);
        a.stp_pre(LR, XZR, SP, -16);
        a.add_ri(X10, X10, 8);
        a.mov_ri(X11, 1);
        a.bind(spin);
        a.ldaxr(X12, X10);
        a.cbnz(X12, wait);
        a.stlxr(X13, X11, X10);
        a.cbnz(X13, spin);
        a.b(got);
        a.bind(wait);
        a.word(0xD503_203F); // yield
        a.b(spin);
        a.bind(got);
        a.dmb_ish();
        a.bl(inner);
        state(a, X10, 184);
        a.dmb_ish();
        a.str(XZR, X10, 0, 8);
        a.ldp_post(LR, XZR, SP, 16);
        a.ret();
    }
}

/// `r` = this thread's block (Linux). In a program that makes its own threads `tpidr_el0` points to it. In one
/// whose threads are the C library's, `tpidr_el0` is that library's, and the block is the program's
/// thread-local storage, which starts 16 bytes after it.
fn load_thread_block(a: &mut Asm, r: Reg, c_threads: bool) {
    a.word(0xD53B_D040 | u32::from(r.0)); // mrs r, tpidr_el0
    if c_threads {
        a.add_ri(r, r, 16);
    }
}

/// With several threads: `rtAlloc` and `rtFree` serve from the thread's own cache of blocks (the block at
/// `tpidr_el0`), and go to the shared heap under the lock only when it cannot; the same design as `rt.rs`.
/// Touch only `x0` to `x15` and the link register.
fn emit_thread_caches(
    a: &mut Asm,
    rt: &Runtime,
    (alloc_used, alloc_mt): (bool, Label),
    (free_used, free_mt): (bool, Label),
    (lock_l, flush_all, flush_some): (Label, Label, Label),
    c_threads: bool,
) {
    // This thread's block, in `x15`.
    let thread_block = |a: &mut Asm| load_thread_block(a, Reg(15), c_threads);
    let unlock = |a: &mut Asm| {
        state(a, X10, 184);
        a.dmb_ish();
        a.str(XZR, X10, 0, 8);
    };
    // The lock: a `ldaxr`/`stlxr` loop on the word at 184. Touches only `x10` to `x13`; the caller keeps its own
    // link register.
    {
        let (spin, wait) = (a.new_label(), a.new_label());
        a.bind(lock_l);
        state(a, X10, 184);
        a.mov_ri(X11, 1);
        a.bind(spin);
        a.ldaxr(X12, X10);
        a.cbnz(X12, wait);
        a.stlxr(X13, X11, X10);
        a.cbnz(X13, spin);
        a.dmb_ish();
        a.ret();
        a.bind(wait);
        a.word(0xD503_203F); // yield
        a.b(spin);
    }
    if alloc_used {
        let (slow, big, classed, zero) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.bind(alloc_mt);
        a.mov_ri(X9, REGION_MAX as i64);
        a.cmp_rr(X0, X9);
        a.b_cond(Cond::Hi, slow);
        emit_class(a, X14, big, classed);
        a.bind(classed);
        thread_block(a);
        a.lsl_ri(X9, X14, 5);
        a.add_rr(X9, X9, X15);
        a.add_ri(X9, X9, 32); // this thread's entry for the class
        a.ldr(X11, X9, 0, 8);
        a.cbz(X11, slow);
        a.ldr(X12, X11, 0, 8);
        a.str(X12, X9, 0, 8);
        a.ldr(X13, X9, 8, 8);
        a.sub_ri(X13, X13, 1);
        a.str(X13, X9, 8, 8);
        a.ldr(X13, X15, 8, 8);
        a.add_ri(X13, X13, 1);
        a.str(X13, X15, 8, 8);
        a.ldr(X13, X9, 16, 8);
        a.mov_rr(X10, X11);
        a.add_rr(X12, X11, X13);
        a.bind(zero);
        a.stp(XZR, XZR, X10, 0);
        a.add_ri(X10, X10, 16);
        a.cmp_rr(X10, X12);
        a.b_cond(Cond::Lo, zero);
        a.mov_rr(X0, X11);
        a.ret();
        a.bind(slow);
        a.stp_pre(LR, XZR, SP, -16);
        a.bl(lock_l);
        a.bl(rt.alloc);
        unlock(a);
        a.ldp_post(LR, XZR, SP, 16);
        a.ret();
    }
    if free_used {
        let (slow, done) = (a.new_label(), a.new_label());
        a.bind(free_mt);
        a.cbz(X0, done);
        state(a, X12, 0);
        a.ldr(X13, X12, 0, 8); // the region's base
        a.sub_rr(X14, X0, X13);
        a.ldr(X15, X12, 8, 8);
        a.cmp_rr(X14, X15);
        a.b_cond(Cond::Hs, slow);
        a.lsr_ri(X14, X14, 16);
        a.add_rr(X14, X14, X13);
        a.ldr(X14, X14, SPAN_TABLE, 1); // the class
        a.lsl_ri(X14, X14, 5);
        thread_block(a);
        a.add_rr(X9, X15, X14);
        a.add_ri(X9, X9, 32);
        a.ldr(X10, X9, 8, 8);
        a.ldr(X11, X9, 0, 8);
        a.str(X11, X0, 0, 8);
        a.str(X0, X9, 0, 8);
        a.add_ri(X10, X10, 1);
        a.str(X10, X9, 8, 8);
        a.add_rr(X11, X13, X14);
        a.ldr(X11, X11, 24, 8); // the class's block size
        a.str(X11, X9, 16, 8);
        a.ldr(X11, X15, 8, 8);
        a.sub_ri(X11, X11, 1);
        a.str(X11, X15, 8, 8);
        a.cmp_ri(X10, CACHE_LIMIT);
        a.b_cond(Cond::Lo, done);
        a.stp_pre(LR, XZR, SP, -16);
        a.bl(flush_some);
        a.ldp_post(LR, XZR, SP, 16);
        a.bind(done);
        a.ret();
        a.bind(slow);
        a.stp_pre(LR, XZR, SP, -16);
        a.bl(lock_l);
        a.bl(rt.free);
        unlock(a);
        a.ldp_post(LR, XZR, SP, 16);
        a.ret();
    }
    // flush_some(x9 = the thread's entry for a class, x14 = that class's offset in the shared table): moves
    // `CACHE_FLUSH` cached blocks to the shared list. The caller keeps its link register.
    {
        let lp = a.new_label();
        a.bind(flush_some);
        a.stp_pre(LR, XZR, SP, -16);
        a.bl(lock_l);
        state(a, X10, 0);
        a.ldr(X10, X10, 0, 8);
        a.add_rr(X10, X10, X14);
        a.mov_ri(X11, i64::from(CACHE_FLUSH));
        a.bind(lp);
        a.ldr(X12, X9, 0, 8);
        a.ldr(X13, X12, 0, 8);
        a.str(X13, X9, 0, 8);
        a.ldr(X15, X10, 0, 8);
        a.str(X15, X12, 0, 8);
        a.str(X12, X10, 0, 8);
        a.sub_ri(X11, X11, 1);
        a.cbnz(X11, lp);
        a.ldr(X12, X9, 8, 8);
        a.sub_ri(X12, X12, CACHE_FLUSH);
        a.str(X12, X9, 8, 8);
        unlock(a);
        a.ldp_post(LR, XZR, SP, 16);
        a.ret();
    }
    // flush_all: the thread's whole cache goes back to the shared lists and its count of live blocks is added to
    // the shared one (a thread's end, and the leak check for the main thread).
    {
        let (cls, next, pop, done) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.bind(flush_all);
        a.stp_pre(LR, XZR, SP, -16);
        a.bl(lock_l);
        thread_block(a);
        a.ldr(X12, X15, 8, 8);
        a.str(XZR, X15, 8, 8);
        state(a, X10, 112);
        a.ldr(X13, X10, 0, 8);
        a.add_rr(X13, X13, X12);
        a.str(X13, X10, 0, 8);
        state(a, X10, 0);
        a.ldr(X10, X10, 0, 8);
        a.cbz(X10, done);
        a.add_ri(X9, X15, 32);
        a.mov_ri(X11, 64);
        a.bind(cls);
        a.ldr(X12, X9, 0, 8);
        a.cbz(X12, next);
        a.bind(pop);
        a.ldr(X13, X12, 0, 8);
        a.ldr(X14, X10, 0, 8);
        a.str(X14, X12, 0, 8);
        a.str(X12, X10, 0, 8);
        a.mov_rr(X12, X13);
        a.cbnz(X12, pop);
        a.str(XZR, X9, 0, 8);
        a.str(XZR, X9, 8, 8);
        a.bind(next);
        a.add_ri(X9, X9, 32);
        a.add_ri(X10, X10, 32);
        a.sub_ri(X11, X11, 1);
        a.cbnz(X11, cls);
        a.bind(done);
        unlock(a);
        a.ldp_post(LR, XZR, SP, 16);
        a.ret();
    }
}

/// Windows threads, the same design as `rt.rs`: `CreateThread` on a routine that moves to the given stack, calls
/// `code(arg)`, then clears and wakes the word at `stack_top - 8`. The waits are `WaitOnAddress` and
/// `WakeByAddress*`, looked up with `GetProcAddress` at the first wait (a short `Sleep` and a re-check without them).
fn emit_win_threads(a: &mut Asm, rt: &Runtime) {
    let (thunk, resolve, failed) = (a.new_label(), a.new_label(), a.new_label());
    // ---- thread_start(code = x0, arg = x1, stack_top = x2) ---------------------------------------------
    a.bind(rt.os[19]);
    a.stp_pre(LR, XZR, SP, -16);
    state(a, X9, 176);
    a.mov_ri(X10, 1);
    a.str(X10, X9, 0, 8); // from now on the heap and the output buffer are locked
    assert!(a.and_ri(X2, X2, !15u64));
    a.sub_ri(X3, X2, 32);
    a.stp(X1, X0, X3, 0); // the argument, the code
    a.str(X10, X3, 24, 8); // the word
    a.mov_ri(X0, 0);
    a.mov_ri(X1, 0);
    a.lea_label(X2, thunk);
    a.mov_ri(X4, 0);
    state(a, X5, 160);
    win_call(a, IMP_CREATE_THREAD);
    a.cbz(X0, failed);
    win_call(a, IMP_CLOSE_HANDLE);
    a.mov_ri(X0, 1);
    a.ldp_post(LR, XZR, SP, 16);
    a.ret();
    a.bind(failed);
    a.mov_ri(X0, -3);
    a.ldp_post(LR, XZR, SP, 16);
    a.ret();

    // ---- the routine the new thread starts in: x0 = the block at the top of its stack ------------------
    let skip = a.new_label();
    a.bind(thunk);
    a.stp_pre(FP, LR, SP, -48);
    a.stp(X19, X20, SP, 16);
    a.stp(X21, X22, SP, 32);
    a.mov_from_sp(X19);
    a.mov_rr(X20, X0);
    a.ldr(X0, X20, 0, 8);
    a.ldr(X9, X20, 8, 8);
    a.add_ri(X21, X20, 24);
    // The thread's two words of its own sit just below the block and are what the TEB points to; the stack starts
    // under them.
    a.sub_ri(X10, X20, 16);
    a.str(XZR, X10, 0, 8);
    a.str(XZR, X10, 8, 8);
    a.str(X10, Reg(18), 0x1678, 8);
    a.mov_to_sp(X10);
    a.blr(X9);
    a.mov_to_sp(X19);
    a.str(XZR, X21, 0, 8);
    state(a, X9, WAIT_ON_ADDRESS);
    a.ldr(X9, X9, 0, 8);
    a.cmp_ri(X9, 0);
    a.b_cond(Cond::Le, skip);
    state(a, X10, WAIT_ON_ADDRESS + 16);
    a.ldr(X10, X10, 0, 8);
    a.mov_rr(X0, X21);
    a.blr(X10);
    a.bind(skip);
    a.ldp(X21, X22, SP, 32);
    a.ldp(X19, X20, SP, 16);
    a.ldp_post(FP, LR, SP, 48);
    a.mov_ri(X0, 0);
    a.ret();

    // ---- resolve: the wait functions into the state, or -1 in the first word ----------------------------
    let (over, rfail, rdone) = (a.new_label(), a.new_label(), a.new_label());
    let strs = [
        &b"kernelbase.dll\0"[..],
        b"WaitOnAddress\0",
        b"WakeByAddressSingle\0",
        b"WakeByAddressAll\0",
    ];
    let name_labels: Vec<Label> = strs.iter().map(|_| a.new_label()).collect();
    a.bind(resolve);
    a.stp_pre(LR, X19, SP, -16);
    a.b(over);
    for (l, s) in name_labels.iter().zip(strs) {
        a.bind(*l);
        let mut bytes = s.to_vec();
        while bytes.len() % 4 != 0 {
            bytes.push(0);
        }
        for c in bytes.chunks(4) {
            a.word(u32::from_le_bytes([c[0], c[1], c[2], c[3]]));
        }
    }
    a.bind(over);
    a.lea_label(X0, name_labels[0]);
    win_call(a, IMP_LOAD_LIBRARY);
    a.cbz(X0, rfail);
    a.mov_rr(X19, X0);
    // The wake functions first and `WaitOnAddress` last: the first word is what the other threads test.
    for (i, l) in name_labels.iter().enumerate().skip(1).rev() {
        a.mov_rr(X0, X19);
        a.lea_label(X1, *l);
        win_call(a, IMP_GET_PROC_ADDRESS);
        a.cbz(X0, rfail);
        state(a, X9, WAIT_ON_ADDRESS + 8 * (i as u32 - 1));
        a.str(X0, X9, 0, 8);
    }
    a.b(rdone);
    a.bind(rfail);
    state(a, X9, WAIT_ON_ADDRESS);
    a.mov_ri(X0, -1);
    a.str(X0, X9, 0, 8);
    a.bind(rdone);
    a.ldp_post(LR, X19, SP, 16);
    a.ret();

    // ---- futex_wait(address = x0, expected = x1, nanoseconds = x2) --------------------------------------
    let (resolved, poll, inf, go, wdone) = (
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
    );
    a.bind(rt.os[20]);
    a.stp_pre(FP, LR, SP, -64);
    a.stp(X19, X20, SP, 16);
    a.str(X21, SP, 32, 8);
    a.mov_rr(X19, X0);
    a.mov_rr(X20, X1);
    a.mov_rr(X21, X2);
    state(a, X9, WAIT_ON_ADDRESS);
    a.ldr(X9, X9, 0, 8);
    a.cbnz(X9, resolved);
    a.bl(resolve);
    state(a, X9, WAIT_ON_ADDRESS);
    a.ldr(X9, X9, 0, 8);
    a.bind(resolved);
    a.add_ri(X10, X9, 1);
    a.cbz(X10, poll); // -1: not found
    a.cmp_ri(X21, 0);
    a.b_cond(Cond::Lt, inf);
    a.mov_ri(X11, 999_999);
    a.add_rr(X10, X21, X11);
    a.mov_ri(X11, 1_000_000);
    a.udiv(X10, X10, X11);
    a.mov_ri(X11, 0xFFFF_FFFE);
    a.cmp_rr(X10, X11);
    a.csel(X10, X11, X10, Cond::Hi);
    a.b(go);
    a.bind(inf);
    a.mov_ri(X10, 0xFFFF_FFFF);
    a.bind(go);
    a.str(X20, SP, 48, 8);
    a.mov_rr(X3, X10);
    a.mov_rr(X0, X19);
    a.mov_from_sp(X1);
    a.add_ri(X1, X1, 48);
    a.mov_ri(X2, 8);
    state(a, X9, WAIT_ON_ADDRESS);
    a.ldr(X9, X9, 0, 8);
    a.blr(X9);
    a.b(wdone);
    // No wait function: look once, sleep a millisecond, and let the caller look again.
    a.bind(poll);
    a.ldr(X9, X19, 0, 8);
    a.cmp_rr(X9, X20);
    a.b_cond(Cond::Ne, wdone);
    a.mov_ri(X0, 1);
    win_call(a, IMP_SLEEP);
    a.bind(wdone);
    a.ldr(X21, SP, 32, 8);
    a.ldp(X19, X20, SP, 16);
    a.ldp_post(FP, LR, SP, 64);
    a.mov_ri(X0, 0);
    a.ret();

    // ---- futex_wake(address = x0, count = x1) ------------------------------------------------------------
    let (one, wgo, none) = (a.new_label(), a.new_label(), a.new_label());
    a.bind(rt.os[21]);
    a.stp_pre(FP, LR, SP, -16);
    state(a, X9, WAIT_ON_ADDRESS);
    a.ldr(X9, X9, 0, 8);
    a.cmp_ri(X9, 0);
    a.b_cond(Cond::Le, none);
    a.cmp_ri(X1, 1);
    a.b_cond(Cond::Eq, one);
    state(a, X10, WAIT_ON_ADDRESS + 16);
    a.b(wgo);
    a.bind(one);
    state(a, X10, WAIT_ON_ADDRESS + 8);
    a.bind(wgo);
    a.ldr(X10, X10, 0, 8);
    a.blr(X10);
    a.bind(none);
    a.ldp_post(FP, LR, SP, 16);
    a.mov_ri(X0, 0);
    a.ret();
}

/// The OS memory calls, in a function of their own: `emit_for` is already a huge
/// frame in debug builds.
#[inline(never)]
/// A call of the imported function whose address is in word `slot` of the loader's table.
fn call_import(a: &mut Asm, slot: u32) {
    a.lea_sect(X16, Sect::Idata, slot);
    a.ldr(X16, X16, 0, 8);
    a.blr(X16);
}

/// `thread_start(code = x0, arg = x1, stack_top = x2)` where the C library makes the threads, as in `rt.rs`:
/// `pthread_create` (then `pthread_detach`) on a routine that moves to the stack the caller gave, runs
/// `code(arg)` there, moves back, and then clears the word at the top of that stack and wakes its waiters. The
/// top of the stack holds, from `stack_top - 48`: the code, the argument, the thread's two words (macOS) and,
/// at `stack_top - 8`, the word. On macOS `mac_key` is the data holding the `pthread` key of the block and, at
/// +8, whether it has been made; a branch to `failed` is left where the key cannot be made.
fn emit_c_thread_start(
    a: &mut Asm,
    os: Os,
    c: CThreads,
    flush_all: Label,
    failed: Label,
    mac_key: Option<u32>,
) {
    let (start, bad, out) = (a.new_label(), a.new_label(), a.new_label());
    a.stp_pre(FP, LR, SP, -48); // at sp+16 the new thread's id, at sp+24 the block
    state(a, X9, 176);
    a.mov_ri(X10, 1);
    a.str(X10, X9, 0, 8); // from now on the heap and the output buffer are locked
    assert!(a.and_ri(X10, X2, !15u64));
    a.sub_ri(X12, X10, 48);
    a.stp(X0, X1, X12, 0);
    a.stp(XZR, XZR, X12, 16);
    a.mov_ri(X13, 1);
    a.str(X13, X12, 40, 8);
    a.str(X12, SP, 24, 8);
    if let Some(key) = mac_key {
        let have = a.new_label();
        a.lea_sect(X9, Sect::Data, key);
        a.ldr(X10, X9, 8, 8);
        a.cbnz(X10, have);
        a.mov_rr(X0, X9);
        a.mov_ri(X1, 0);
        call_import(a, c.key_create);
        a.uxt(X0, X0, 32);
        a.cbnz(X0, bad);
        a.lea_sect(X9, Sect::Data, key);
        a.mov_ri(X10, 1);
        a.str(X10, X9, 8, 8);
        a.bind(have);
    }
    a.mov_from_sp(X0);
    a.add_ri(X0, X0, 16);
    a.mov_ri(X1, 0);
    a.lea_label(X2, start);
    a.ldr(X3, SP, 24, 8);
    call_import(a, c.create);
    a.uxt(X0, X0, 32);
    a.cbnz(X0, bad);
    a.ldr(X0, SP, 16, 8);
    call_import(a, c.detach);
    a.mov_ri(X0, 1);
    a.b(out);
    a.bind(bad);
    a.ldp_post(FP, LR, SP, 48);
    a.b(failed);
    a.bind(out);
    a.ldp_post(FP, LR, SP, 48);
    a.ret();

    // start(block = x0), called by the C library. `x19` and `x20` are preserved by the code it calls.
    a.bind(start);
    a.stp_pre(FP, LR, SP, -96);
    a.stp(X19, X20, SP, 16);
    a.stp(X21, X22, SP, 32);
    a.stp(X23, X24, SP, 48);
    a.stp(X25, X26, SP, 64);
    a.stp(X27, X28, SP, 80);
    a.mov_rr(X19, X0);
    if let Some(key) = mac_key {
        a.lea_sect(X9, Sect::Data, key);
        a.ldr(X0, X9, 0, 8);
        a.mov_rr(X1, X19);
        call_import(a, c.set_specific);
    }
    a.mov_from_sp(X20);
    a.mov_to_sp(X19); // 16-byte aligned: the block is 48 below the aligned top
    a.ldr(X9, X19, 0, 8);
    a.ldr(X0, X19, 8, 8);
    a.blr(X9);
    a.bl(flush_all);
    a.mov_to_sp(X20);
    // Past this store the stack may be freed.
    a.str(XZR, X19, 40, 8);
    if os == Os::MacOs {
        a.mov_ri(X0, 0x0100_0101); // UL_COMPARE_AND_WAIT | ULF_WAKE_ALL | ULF_NO_ERRNO
        a.add_ri(X1, X19, 40);
        a.mov_ri(X2, 0);
        sys(a, os, Sys::UlockWake);
    } else {
        a.add_ri(X0, X19, 40);
        a.mov_ri(X1, 1); // FUTEX_WAKE
        a.mov_ri(X2, i64::from(i32::MAX));
        sys(a, os, Sys::Futex);
    }
    a.ldp(X19, X20, SP, 16);
    a.ldp(X21, X22, SP, 32);
    a.ldp(X23, X24, SP, 48);
    a.ldp(X25, X26, SP, 64);
    a.ldp(X27, X28, SP, 80);
    a.ldp_post(FP, LR, SP, 96);
    a.mov_ri(X0, 0);
    a.ret();
}

/// macOS threads, without `libSystem`. A thread is made by the Mach kernel itself: `thread_start` sends
/// `thread_create_running` to its own task with the new thread's registers (`mach_msg2`, so macOS 13 or later;
/// the older `mach_msg` kills the program). Nothing is registered and no `pthread` exists. The new thread
/// points `tpidrro_el0` at its block (the two thread words are at +16; the block's first word is its own
/// address, which is how the library tells it from the main thread). When the code returns, the word at
/// `stack_top - 8` is cleared and woken, as on Linux, and the thread ends with `bsdthread_terminate`. The waits
/// are `__ulock_wait` and `__ulock_wake` (`UL_COMPARE_AND_WAIT`, 32 bits, with `ULF_NO_ERRNO`; the wait's time
/// is in microseconds, 0 for none).
fn emit_mac_threads(a: &mut Asm, rt: &Runtime, os: Os, c: Option<(CThreads, u32, Label)>) {
    // Mach traps have negative numbers.
    let trap = |a: &mut Asm, n: i64| {
        a.mov_ri(X16, n);
        a.svc_imm(0x80);
    };
    const MSG: i32 = 512; // the request and then the reply; above it the block, the task and the reply port
    const SIZE: i64 = 312; // header, NDR record, flavour, count and 68 words of registers
    let (thunk, failed, done) = (a.new_label(), a.new_label(), a.new_label());
    if let Some((c, key, flush_all)) = c {
        a.bind(rt.os[19]);
        emit_c_thread_start(a, os, c, flush_all, failed, Some(key));
        a.bind(failed);
        a.mov_ri(X0, -3);
        a.ret();
    } else {
        // thread_start(code = x0, arg = x1, stack_top = x2)
        a.bind(rt.os[19]);
        state(a, X9, 176);
        a.mov_ri(X10, 1);
        a.str(X10, X9, 0, 8); // from now on the heap and the output buffer are locked
        assert!(a.and_ri(X10, X2, !15u64));
        a.sub_ri(X12, X10, 64); // the thread's block: itself, the address of its word, its two words, code, argument
        a.str(X12, X12, 0, 8);
        a.sub_ri(X11, X10, 8);
        a.str(X11, X12, 8, 8);
        a.stp(XZR, XZR, X12, 16);
        a.stp(X0, X1, X12, 32);
        a.mov_ri(X13, 1);
        a.str(X13, X11, 0, 8); // the word: 1 while the thread lives
        a.sub_ri(SP, SP, MSG as u32 + 32);
        a.str(X12, SP, MSG, 8);
        a.mov_from_sp(X9);
        a.mov_ri(X10, i64::from(MSG) / 16);
        let zero = a.new_label();
        a.bind(zero);
        a.stp(XZR, XZR, X9, 0);
        a.add_ri(X9, X9, 16);
        a.sub_ri(X10, X10, 1);
        a.cbnz(X10, zero);
        trap(a, -28); // mach_task_self
        a.str(X0, SP, MSG + 8, 8);
        trap(a, -26); // mach_reply_port
        a.str(X0, SP, MSG + 16, 8);
        let word = |a: &mut Asm, off: i32, v: i64| {
            a.mov_ri(X9, v);
            a.str(X9, SP, off, 4);
        };
        word(a, 0, 0x1513); // copy the task port, make a send-once right for the reply
        word(a, 4, SIZE);
        a.ldr(X9, SP, MSG + 8, 8);
        a.str(X9, SP, 8, 4);
        a.ldr(X9, SP, MSG + 16, 8);
        a.str(X9, SP, 12, 4);
        word(a, 20, 3412); // thread_create_running
        word(a, 28, 1); // little-endian
        word(a, 32, 6); // ARM_THREAD_STATE64
        word(a, 36, 68);
        // The registers, from offset 40: x0 = the block, sp = the block (the stack starts under it), pc = the thunk.
        a.ldr(X9, SP, MSG, 8);
        a.str(X9, SP, 40, 8);
        a.str(X9, SP, 40 + 248, 8);
        a.lea_label(X9, thunk);
        a.str(X9, SP, 40 + 256, 8);
        a.mov_from_sp(X0);
        a.mov_ri(X1, 3 | (1 << 33)); // send, receive, a call to a kernel object
        a.mov_ri(X2, 0x1513 | (SIZE << 32));
        a.ldr(X3, SP, MSG + 8, 8);
        a.ldr(X9, SP, MSG + 16, 8);
        a.add_rr_sh(X3, X3, X9, Shift::Lsl, 32);
        a.mov_ri(X4, 3412 << 32);
        a.lsl_ri(X5, X9, 32);
        a.mov_ri(X6, i64::from(MSG));
        a.mov_ri(X7, 0);
        trap(a, -47); // mach_msg2
        a.cbnz(X0, failed);
        a.ldr(X9, SP, 0, 4);
        assert!(a.and_ri(X9, X9, 0x8000_0000));
        a.cbz(X9, failed); // a reply with no port is an error
        a.ldr(X0, SP, MSG + 8, 8);
        a.ldr(X1, SP, 28, 4);
        trap(a, -18); // mach_port_deallocate: the new thread's port
        a.mov_ri(X9, 1);
        a.str(X9, SP, MSG + 24, 8);
        a.b(done);
        a.bind(failed);
        a.mov_ri(X9, -3);
        a.str(X9, SP, MSG + 24, 8);
        a.bind(done);
        a.ldr(X0, SP, MSG + 8, 8);
        a.ldr(X1, SP, MSG + 16, 8);
        a.mov_ri(X2, 1); // the receive right
        a.mov_ri(X3, -1);
        trap(a, -19); // mach_port_mod_refs: the reply port goes
        a.ldr(X0, SP, MSG + 24, 8);
        a.add_ri(SP, SP, MSG as u32 + 32);
        a.ret();

        // The thread's first code: x0 = sp = its block.
        a.bind(thunk);
        a.sub_ri(SP, SP, 16);
        a.str(X0, SP, 0, 8);
        a.mov_ri(X3, 2); // set the thread's own pointer (`tpidrro_el0`) to x0
        trap(a, 0x8000_0000);
        a.ldr(X10, SP, 0, 8);
        a.ldr(X9, X10, 32, 8);
        a.ldr(X0, X10, 40, 8);
        a.blr(X9);
        a.ldr(X10, SP, 0, 8);
        a.ldr(X9, X10, 8, 8);
        // Past this store the stack may be freed: only registers from here on.
        a.str(XZR, X9, 0, 8);
        a.mov_ri(X0, 0x0100_0101); // UL_COMPARE_AND_WAIT | ULF_WAKE_ALL | ULF_NO_ERRNO
        a.mov_rr(X1, X9);
        a.mov_ri(X2, 0);
        sys(a, os, Sys::UlockWake);
        a.mov_ri(X0, 0);
        a.mov_ri(X1, 0);
        a.mov_ri(X2, 0);
        a.mov_ri(X3, 0);
        sys(a, os, Sys::ThreadExit);
        a.brk();
    }

    // futex_wait(address = x0, expected = x1, nanoseconds = x2)
    let (forever, go) = (a.new_label(), a.new_label());
    a.bind(rt.os[20]);
    a.mov_rr(X9, X0);
    a.mov_rr(X10, X1);
    a.mov_ri(X3, 0);
    a.cmp_ri(X2, 0);
    a.b_cond(Cond::Lt, forever);
    a.mov_ri(X11, 1000);
    a.add_ri(X2, X2, 999);
    a.udiv(X3, X2, X11);
    a.cmp_ri(X3, 0);
    a.b_cond(Cond::Ne, go);
    a.mov_ri(X3, 1);
    a.bind(forever);
    a.bind(go);
    a.mov_ri(X0, 0x0100_0001); // UL_COMPARE_AND_WAIT | ULF_NO_ERRNO
    a.mov_rr(X1, X9);
    a.mov_rr(X2, X10);
    sys(a, os, Sys::Futex);
    a.mov_ri(X0, 0);
    a.ret();

    // futex_wake(address = x0, count = x1)
    let one = a.new_label();
    a.bind(rt.os[21]);
    a.mov_rr(X9, X0);
    a.mov_ri(X0, 0x0100_0001);
    a.cmp_ri(X1, 1);
    a.b_cond(Cond::Eq, one);
    a.mov_ri(X0, 0x0100_0101);
    a.bind(one);
    a.mov_rr(X1, X9);
    a.mov_ri(X2, 0);
    sys(a, os, Sys::UlockWake);
    a.mov_ri(X0, 0);
    a.ret();
}

#[allow(clippy::too_many_arguments)]
fn emit_os(
    a: &mut Asm,
    rt: &Runtime,
    os: Os,
    flush: Label,
    print: bool,
    heap: bool,
    threads: Option<(usize, Label)>,
    threads_wanted: bool,
    c_threads: Option<CThreads>,
    mac_key: Option<u32>,
    io: bool,
    lse: bool,
) {
    let win = os == Os::Windows;
    let (main_tb, flush_all) = threads.unwrap_or((0, flush));
    // ---- the OS memory calls ----------------------------------------------
    // Sizes and addresses must be whole pages (else -2). A system error becomes -1 (no memory), -2
    // (invalid argument) or -3. Windows routines keep a frame (the imports lose the link register).
    let (bad, nomem, other, os_error) =
        (a.new_label(), a.new_label(), a.new_label(), a.new_label());
    let mac = os == Os::MacOs;
    let finish = |a: &mut Asm| {
        if win {
            leave(a);
        }
        a.ret();
    };
    let size_ok = |a: &mut Asm, r: Reg, bad: Label| {
        a.cmp_ri(r, 0);
        a.b_cond(Cond::Le, bad);
        assert!(a.tst_ri(r, 4095));
        a.b_cond(Cond::Ne, bad);
    };
    let aligned = |a: &mut Asm, r: Reg, bad: Label| {
        assert!(a.tst_ri(r, 4095));
        a.b_cond(Cond::Ne, bad);
    };
    let start = |a: &mut Asm, l: Label| {
        a.bind(l);
        if win {
            enter(a);
        }
    };
    // reserve(size)
    start(a, rt.os[0]);
    size_ok(a, X0, bad);
    if win {
        a.mov_rr(X1, X0);
        a.mov_ri(X0, 0);
        a.mov_ri(X2, 0x2000); // reserve
        a.mov_ri(X3, 4); // read and write, for the pages a stack grows into (see `rt.rs`)
        win_call(a, IMP_VIRTUAL_ALLOC);
        a.cbz(X0, nomem);
        finish(a);
    } else {
        a.mov_rr(X1, X0);
        a.mov_ri(X0, 0);
        a.mov_ri(X2, 0); // no access
        a.mov_ri(X3, if mac { 0x1042 } else { 0x4022 });
        a.mov_ri(X4, -1);
        a.mov_ri(X5, 0);
        sys(a, os, Sys::Mmap);
        a.b(os_error);
    }
    // commit(addr, size)
    start(a, rt.os[1]);
    aligned(a, X0, bad);
    size_ok(a, X1, bad);
    if win {
        a.mov_ri(X2, 0x1000); // commit
        a.mov_ri(X3, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC);
        a.cbz(X0, other);
        a.mov_ri(X0, 0);
        finish(a);
    } else {
        a.mov_ri(X2, 3);
        sys(a, os, Sys::Mprotect);
        a.b(os_error);
    }
    // release(addr, size)
    start(a, rt.os[2]);
    aligned(a, X0, bad);
    size_ok(a, X1, bad);
    if win {
        a.mov_ri(X1, 0);
        a.mov_ri(X2, 0x8000); // release
        win_call(a, IMP_VIRTUAL_FREE);
        a.cbz(X0, other);
        a.mov_ri(X0, 0);
        finish(a);
    } else {
        sys(a, os, Sys::Munmap);
        a.b(os_error);
    }
    // remap(addr, old, new)
    start(a, rt.os[3]);
    aligned(a, X0, bad);
    size_ok(a, X1, bad);
    size_ok(a, X2, bad);
    if win || mac {
        // No kernel remap: a new block, the smaller size copied, the old one released.
        // x19 the old block, x20 its size, x21 the new size, x22 the new block.
        if !win {
            enter(a);
        }
        let (fail, done) = (a.new_label(), a.new_label());
        a.mov_rr(X19, X0);
        a.mov_rr(X20, X1);
        a.mov_rr(X21, X2);
        a.mov_rr(X1, X21);
        map_x1(a, os, 0x22);
        failed(a, os, X0, fail);
        a.mov_rr(X22, X0);
        a.mov_rr(X1, X19);
        a.mov_rr(X2, X20);
        a.cmp_rr(X2, X21);
        let keep = a.new_label();
        a.b_cond(Cond::Ls, keep);
        a.mov_rr(X2, X21);
        a.bind(keep);
        a.bl(rt.memcpy);
        a.mov_rr(X0, X19);
        if win {
            a.mov_ri(X1, 0);
            a.mov_ri(X2, 0x8000);
            win_call(a, IMP_VIRTUAL_FREE);
        } else {
            a.mov_rr(X1, X20);
            sys(a, os, Sys::Munmap);
        }
        a.mov_rr(X0, X22);
        a.b(done);
        a.bind(fail);
        a.mov_ri(X0, -1);
        a.bind(done);
        leave(a);
        a.ret();
    } else {
        a.mov_ri(X3, 1); // may move
        sys(a, os, Sys::Mremap);
        a.b(os_error);
    }
    // advise_nohuge(addr, size)
    start(a, rt.os[4]);
    aligned(a, X0, bad);
    size_ok(a, X1, bad);
    if win || mac {
        a.mov_ri(X0, 0);
        finish(a);
    } else {
        a.mov_ri(X2, 15); // MADV_NOHUGEPAGE
        sys(a, os, Sys::Madvise);
        a.b(os_error);
    }
    // advise_huge(addr, size)
    start(a, rt.os[26]);
    aligned(a, X0, bad);
    size_ok(a, X1, bad);
    if win || mac {
        a.mov_ri(X0, 0);
        finish(a);
    } else {
        a.mov_ri(X2, 14); // MADV_HUGEPAGE
        sys(a, os, Sys::Madvise);
        a.b(os_error);
    }
    // discard(addr, size): the pages are dead and read as zero afterwards. Linux: `MADV_DONTNEED`. Windows:
    // decommit and commit again. macOS: fresh pages mapped over the range.
    start(a, rt.os[22]);
    aligned(a, X0, bad);
    size_ok(a, X1, bad);
    if win {
        a.mov_rr(X19, X0);
        a.mov_rr(X20, X1);
        a.mov_ri(X2, 0x4000); // decommit
        win_call(a, IMP_VIRTUAL_FREE);
        a.cbz(X0, other);
        a.mov_rr(X0, X19);
        a.mov_rr(X1, X20);
        a.mov_ri(X2, 0x1000); // commit
        a.mov_ri(X3, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC);
        a.cbz(X0, other);
        a.mov_ri(X0, 0);
        finish(a);
    } else if mac {
        a.mov_rr(X9, X0);
        a.mov_ri(X2, 3);
        a.mov_ri(X3, 0x1012); // private, anonymous, fixed
        a.mov_ri(X4, -1);
        a.mov_ri(X5, 0);
        sys(a, os, Sys::Mmap);
        a.cmp_rr(X0, X9);
        a.b_cond(Cond::Ne, os_error);
        a.mov_ri(X0, 0);
        finish(a);
    } else {
        a.mov_ri(X2, 4); // MADV_DONTNEED
        sys(a, os, Sys::Madvise);
        a.b(os_error);
    }
    // state(): the address of the runtime's state words, with the kind of allocator in the low four bits.
    start(a, rt.os[23]);
    state(a, X0, 0);
    a.add_ri(X0, X0, if win || mac { 2 } else { 1 }); // the low bits say which allocator: 1 the region's, 2 the chunks'
    finish(a);
    // ---- the process calls: write(fd, ptr, len), read(fd, ptr, len), exit(status), argv(), open(path, mode),
    // close(fd). Results: a count or descriptor, or a negative error. ---------------------------------------
    // write flushes standard output first, so output keeps its order.
    start(a, rt.os[5]);
    if print {
        if win {
            // `enter` already pushed a frame; keep the arguments in callee-saved registers across the flush.
            a.mov_rr(X19, X0);
            a.mov_rr(X20, X1);
            a.mov_rr(X21, X2);
            a.bl(flush);
            a.mov_rr(X0, X19);
            a.mov_rr(X1, X20);
            a.mov_rr(X2, X21);
        } else {
            a.stp_pre(X0, X1, SP, -32);
            a.stp(X2, LR, SP, 16);
            a.bl(flush);
            a.ldp(X2, LR, SP, 16);
            a.ldp_post(X0, X1, SP, 32);
        }
        // An empty write to standard output, which is how `flush` asks, returns the error of the output
        // that was lost, if any was.
        let fine = a.new_label();
        a.cbnz(X2, fine);
        a.cmp_ri(X0, 1);
        a.b_cond(Cond::Ne, fine);
        state(a, X9, OUT_ERROR);
        a.ldr(X9, X9, 0, 8);
        a.cbz(X9, fine);
        a.mov_rr(X0, X9);
        if win {
            leave(a);
        }
        a.ret();
        a.bind(fine);
    }
    if win {
        win_std_io(a, IMP_WRITE_FILE, false);
        start(a, rt.os[6]);
        win_std_io(a, IMP_READ_FILE, true);
    } else {
        // One call, retried when interrupted (-4).
        for (l, call, first) in [(rt.os[5], Sys::Write, true), (rt.os[6], Sys::Read, false)] {
            if !first {
                a.bind(l);
            }
            let retry = a.new_label();
            a.mov_rr(X9, X0);
            a.mov_rr(X10, X1);
            a.mov_rr(X11, X2);
            a.bind(retry);
            a.mov_rr(X0, X9);
            a.mov_rr(X1, X10);
            a.mov_rr(X2, X11);
            sys(a, os, call);
            a.adds_ri(XZR, X0, 4);
            a.b_cond(Cond::Eq, retry);
            a.ret();
        }
    }
    start(a, rt.os[7]);
    a.b(rt.exit);
    // argv: the start-up block, at offset 168 of the state. Linux saves the kernel's at `_start`. Windows makes one
    // on the first call, the same as x86-64 (`rt.rs`): count -1, the command line in UTF-8 as its one text (`core`'s
    // `rtWinSplit` splits it), a zero, the environment's `NAME=value` texts without the `=C:` ones, a zero; one
    // `VirtualAlloc` holds the header, room for the environment's pointers and the texts. macOS's entry
    // gets `argc` and `argv` from `dyld`, and `_start` builds the block from them.
    start(a, rt.os[8]);
    if win {
        let (out, scan, env_go, env_next, env_done) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        a.stp_pre(X23, X24, SP, -32);
        a.str(X25, SP, 16, 8);
        state(a, X9, 168);
        a.ldr(X0, X9, 0, 8);
        a.cbnz(X0, out);
        win_call(a, IMP_COMMAND_LINE);
        a.mov_rr(X19, X0);
        win_call(a, IMP_ENVIRONMENT);
        a.mov_rr(X20, X0);
        // x21: the environment's length in UTF-16 units, up to and with the second zero of the two that end it.
        a.mov_ri(X21, 0);
        a.bind(scan);
        a.ldr_idx(X9, X20, X21, 2, true);
        a.add_ri(X21, X21, 1);
        a.cbnz(X9, scan);
        a.ldr_idx(X9, X20, X21, 2, true);
        a.cbnz(X9, scan);
        a.add_ri(X21, X21, 1);
        // `WideCharToMultiByte(CP_UTF8, 0, text, units, out, room, 0, 0)`.
        let wide = |a: &mut Asm, text: Reg, units: Option<Reg>| {
            a.mov_ri(X0, 65001);
            a.mov_ri(X1, 0);
            a.mov_rr(X2, text);
            match units {
                Some(u) => a.mov_rr(X3, u),
                None => a.mov_ri(X3, -1),
            }
            a.mov_ri(X6, 0);
            a.mov_ri(X7, 0);
        };
        // x22 and x23: the UTF-8 sizes of the command line (with its zero) and of the environment.
        wide(a, X19, None);
        a.mov_ri(X4, 0);
        a.mov_ri(X5, 0);
        win_call(a, IMP_WIDE_CHAR);
        a.mov_rr(X22, X0);
        wide(a, X20, Some(X21));
        a.mov_ri(X4, 0);
        a.mov_ri(X5, 0);
        win_call(a, IMP_WIDE_CHAR);
        a.mov_rr(X23, X0);
        // x24: where the texts start; x25: the block.
        a.lsr_ri(X24, X23, 1);
        a.add_ri(X24, X24, 2);
        a.lsl_ri(X24, X24, 3);
        a.add_ri(X24, X24, 24);
        a.mov_ri(X0, 0);
        a.add_rr(X1, X24, X22);
        a.add_rr(X1, X1, X23);
        a.mov_ri(X2, 0x3000); // commit and reserve
        a.mov_ri(X3, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC);
        a.mov_rr(X25, X0);
        a.mov_ri(X9, -1);
        a.str(X9, X25, 0, 8);
        a.add_rr(X9, X25, X24);
        a.str(X9, X25, 8, 8);
        a.str(XZR, X25, 16, 8);
        wide(a, X19, None);
        a.add_rr(X4, X25, X24);
        a.mov_rr(X5, X22);
        win_call(a, IMP_WIDE_CHAR);
        wide(a, X20, Some(X21));
        a.add_rr(X4, X25, X24);
        a.add_rr(X4, X4, X22);
        a.mov_rr(X5, X23);
        win_call(a, IMP_WIDE_CHAR);
        // The environment's pointers: x10 walks the texts, x11 is the next slot.
        a.add_rr(X10, X25, X24);
        a.add_rr(X10, X10, X22);
        a.add_ri(X11, X25, 24);
        a.bind(env_go);
        a.ldr(X9, X10, 0, 1);
        a.cbz(X9, env_done);
        a.cmp_ri(X9, 61); // `=`
        a.b_cond(Cond::Eq, env_next);
        a.str(X10, X11, 0, 8);
        a.add_ri(X11, X11, 8);
        a.bind(env_next);
        a.ldr(X9, X10, 0, 1);
        a.add_ri(X10, X10, 1);
        a.cbnz(X9, env_next);
        a.b(env_go);
        a.bind(env_done);
        a.str(XZR, X11, 0, 8);
        state(a, X9, 168);
        a.str(X25, X9, 0, 8);
        a.mov_rr(X0, X25);
        a.bind(out);
        a.ldr(X25, SP, 16, 8);
        a.ldp_post(X23, X24, SP, 32);
        finish(a);
    } else {
        state(a, X9, 168);
        a.ldr(X0, X9, 0, 8);
        a.ret();
    }
    // open(path, mode): mode 0 reads, 1 writes (create, empty), else appends (create).
    start(a, rt.os[9]);
    if win && !heap {
        // No allocator in this program (it never opens a file): nothing to convert the path with.
        a.mov_ri(X0, -3);
        finish(a);
    } else if win {
        win_open(a, rt);
    } else {
        let (rd, wr, go, newf) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.mov_rr(X4, X0);
        // Bit 6 of the mode marks the flag form `fs.openWith` uses: the `open` flags are in bits 8 to 19 (Linux)
        // or 20 to 31 (macOS).
        a.tst_ri(X1, 0x40);
        a.b_cond(Cond::Ne, newf);
        a.cbz(X1, rd);
        a.cmp_ri(X1, 1);
        a.b_cond(Cond::Eq, wr);
        a.mov_ri(X2, if mac { 0x209 } else { 0x441 }); // write only, create, append
        a.b(go);
        a.bind(wr);
        a.mov_ri(X2, if mac { 0x601 } else { 0x241 }); // write only, create, truncate
        a.b(go);
        a.bind(newf);
        a.lsr_ri(X2, X1, if mac { 20 } else { 8 });
        a.and_ri(X2, X2, 0xFFF);
        a.b(go);
        a.bind(rd);
        a.mov_ri(X2, 0);
        a.bind(go);
        // `O_CLOEXEC`: a program started from this one does not get the file.
        a.mov_ri(X9, if mac { 0x100_0000 } else { 0x80000 });
        a.orr_rr(X2, X2, X9);
        if mac {
            a.mov_rr(X0, X4);
            a.mov_rr(X1, X2);
            a.mov_ri(X2, 0o666);
        } else {
            a.mov_ri(X0, -100); // AT_FDCWD
            a.mov_rr(X1, X4);
            a.mov_ri(X3, 0o666);
        }
        sys(a, os, Sys::Open);
        let (done, noent, acces) = (a.new_label(), a.new_label(), a.new_label());
        a.mov_ri(X15, -4095);
        a.cmp_rr(X0, X15);
        a.b_cond(Cond::Lo, done);
        a.mov_ri(X15, -2);
        a.cmp_rr(X0, X15);
        a.b_cond(Cond::Eq, noent);
        a.mov_ri(X15, -13);
        a.cmp_rr(X0, X15);
        a.b_cond(Cond::Eq, acces);
        a.ret(); // any other error: the negative errno stays in `x0`
        a.bind(noent);
        a.mov_ri(X0, -4);
        a.ret();
        a.bind(acces);
        a.mov_ri(X0, -5);
        a.bind(done);
        a.ret();
    }
    // close(fd)
    start(a, rt.os[10]);
    if win {
        win_call(a, IMP_CLOSE_HANDLE);
        let bad_close = a.new_label();
        a.uxt(X0, X0, 32); // a BOOL
        a.cbz(X0, bad_close);
        a.mov_ri(X0, 0);
        finish(a);
        a.bind(bad_close);
        a.mov_ri(X0, -3);
        finish(a);
    } else {
        sys(a, os, Sys::Close);
        a.ret();
    }
    // clock(which, timespec): `clock_gettime` on Linux; on Windows the wall clock from
    // `GetSystemTimePreciseAsFileTime` (100 ns steps since 1601) and the monotonic one from the performance
    // counter; -3 (no clock call yet) on macOS.
    start(a, rt.os[11]);
    if win {
        let (mono, cbad) = (a.new_label(), a.new_label());
        a.mov_rr(X19, X0);
        a.mov_rr(X20, X1);
        a.cbnz(X19, mono);
        a.mov_rr(X0, X20);
        win_call(a, IMP_WALL_TIME);
        a.ldr(X9, X20, 0, 8);
        a.mov_ri(X10, 10_000_000);
        a.udiv(X11, X9, X10);
        a.msub(X12, X11, X10, X9);
        a.mov_ri(X13, 100);
        a.mul(X12, X12, X13);
        a.mov_ri(X13, 11_644_473_600); // seconds from 1601 to 1970
        a.sub_rr(X11, X11, X13);
        a.str(X11, X20, 0, 8);
        a.str(X12, X20, 8, 8);
        a.mov_ri(X0, 0);
        finish(a);
        a.bind(mono);
        a.cmp_ri(X19, 1);
        a.b_cond(Cond::Ne, cbad);
        a.add_ri(X0, X20, 8);
        win_call(a, IMP_PERF_FREQUENCY);
        a.mov_rr(X0, X20);
        win_call(a, IMP_PERF_COUNTER);
        a.ldr(X9, X20, 0, 8);
        a.ldr(X10, X20, 8, 8);
        a.udiv(X11, X9, X10);
        a.msub(X12, X11, X10, X9);
        // The remainder is below the frequency, so `remainder * 10^9 / frequency` is below 10^9.
        a.mov_ri(X13, 1_000_000_000);
        a.mul(X12, X12, X13);
        a.udiv(X12, X12, X10);
        a.str(X11, X20, 0, 8);
        a.str(X12, X20, 8, 8);
        a.mov_ri(X0, 0);
        finish(a);
        a.bind(cbad);
        a.mov_ri(X0, -2);
        finish(a);
    } else if os == Os::MacOs {
        // No `clock_gettime` system call. Wall clock: `gettimeofday` (a timeval: seconds, then microseconds as
        // 32 bits) turned into nanoseconds. Monotonic: the virtual counter (`CNTVCT_EL0`, which user code may
        // read) at the 24 MHz that every Apple chip runs it at, split the same way as on Windows.
        let (mono, cbad) = (a.new_label(), a.new_label());
        a.cbnz(X0, mono);
        a.mov_rr(X9, X1);
        a.mov_rr(X0, X9);
        a.mov_ri(X1, 0);
        a.mov_ri(X2, 0);
        a.str(XZR, X9, 8, 8);
        a.mov_ri(X16, 116);
        a.svc_imm(0x80);
        a.ldr(X10, X9, 8, 4);
        a.mov_ri(X11, 1000);
        a.mul(X10, X10, X11);
        a.str(X10, X9, 8, 8);
        a.mov_ri(X0, 0);
        a.ret();
        a.bind(mono);
        a.cmp_ri(X0, 1);
        a.b_cond(Cond::Ne, cbad);
        a.word(0xD503_3FDF); // isb
        a.word(0xD53B_E049); // mrs x9, cntvct_el0
        a.mov_ri(X10, 24_000_000);
        a.udiv(X11, X9, X10);
        a.msub(X12, X11, X10, X9);
        a.mov_ri(X13, 1_000_000_000);
        a.mul(X12, X12, X13);
        a.udiv(X12, X12, X10);
        a.str(X11, X1, 0, 8);
        a.str(X12, X1, 8, 8);
        a.mov_ri(X0, 0);
        a.ret();
        a.bind(cbad);
        a.mov_ri(X0, -2);
        a.ret();
    } else {
        sys(a, os, Sys::ClockGettime);
        a.ret();
    }
    // sleep(seconds, nanoseconds): `nanosleep` on Linux, from a timespec on the stack; `select` on macOS; -3 on Windows for now.
    start(a, rt.os[15]);
    if win {
        // `Sleep` in whole milliseconds, rounded up and held to 2^31 - 1 (see `rt.rs`).
        let (clamp, go) = (a.new_label(), a.new_label());
        a.mov_ri(X9, 2_000_000);
        a.cmp_rr(X0, X9);
        a.b_cond(Cond::Hi, clamp);
        a.mov_ri(X9, 1000);
        a.mul(X0, X0, X9);
        a.mov_ri(X9, 999_999);
        a.add_rr(X1, X1, X9);
        a.mov_ri(X9, 1_000_000);
        a.udiv(X1, X1, X9);
        a.add_rr(X0, X0, X1);
        a.mov_ri(X9, 0x7FFF_FFFF);
        a.cmp_rr(X0, X9);
        a.b_cond(Cond::Ls, go);
        a.bind(clamp);
        a.mov_ri(X0, 0x7FFF_FFFF);
        a.bind(go);
        win_call(a, IMP_SLEEP);
        a.mov_ri(X0, 0);
        finish(a);
    } else if os == Os::MacOs {
        // `select(0, 0, 0, 0, &timeval)`: no descriptors, so it only waits. Microseconds (nanoseconds / 1000, cut
        // short by under a microsecond; the caller looks at the clock again); an early return is not an error.
        a.sub_ri(SP, SP, 16);
        a.mov_ri(X9, 1000);
        a.udiv(X1, X1, X9);
        a.stp(X0, X1, SP, 0);
        a.mov_ri(X0, 0);
        a.mov_ri(X1, 0);
        a.mov_ri(X2, 0);
        a.mov_ri(X3, 0);
        a.mov_from_sp(X4);
        sys(a, os, Sys::Select);
        a.add_ri(SP, SP, 16);
        a.mov_ri(X0, 0);
        a.ret();
    } else {
        a.sub_ri(SP, SP, 16);
        a.stp(X0, X1, SP, 0);
        a.mov_from_sp(X0);
        a.mov_ri(X1, 0);
        sys(a, os, Sys::Nanosleep);
        a.add_ri(SP, SP, 16);
        a.mov_ri(X0, 0);
        a.ret();
    }
    // fs(op, path, aux): the path calls of `OsKind::Fs` on Linux (the `*at` forms with `AT_FDCWD`); -3 on Windows
    // and macOS. 0, a size and kind written at `aux` for `stat`, or -4 (no such file), -5 (denied), -3 (anything
    // else). `res` turns the kernel's `-errno` into those.
    let res = a.new_label();
    start(a, rt.os[12]);
    if win && !heap {
        // No allocator in this program: nothing to convert the path with. The process id (8) has no path.
        let other = a.new_label();
        a.cmp_ri(X0, 8);
        a.b_cond(Cond::Ne, other);
        win_call(a, IMP_GET_PID);
        a.uxt(X0, X0, 32);
        finish(a);
        a.bind(other);
        a.mov_ri(X0, -3);
        finish(a);
    } else if win {
        let wide = a.new_label();
        let (stat, del, rmd, mkd, ren, fin, fail, ok_exit, bad_op, freeing) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        let after = a.new_label();
        a.b(after);
        // wide(utf8 = x0) -> x0: the UTF-16 copy in a block of its own (never longer than twice the bytes).
        a.bind(wide);
        enter(a);
        let (wl, wd) = (a.new_label(), a.new_label());
        a.mov_rr(X19, X0);
        a.mov_ri(X21, 0);
        a.bind(wl);
        a.add_rr(X10, X19, X21);
        a.ldr(X9, X10, 0, 1);
        a.cbz(X9, wd);
        a.add_ri(X21, X21, 1);
        a.b(wl);
        a.bind(wd);
        a.lsl_ri(X0, X21, 1);
        a.add_ri(X0, X0, 2);
        a.bl(rt.os_alloc);
        a.mov_rr(X22, X0);
        a.mov_ri(X0, 65001); // CP_UTF8
        a.mov_ri(X1, 0);
        a.mov_rr(X2, X19);
        a.mov_ri(X3, -1);
        a.mov_rr(X4, X22);
        a.add_ri(X5, X21, 1);
        win_call(a, IMP_MULTI_BYTE);
        a.mov_rr(X0, X22);
        leave(a);
        a.ret();
        a.bind(after);
        // This routine uses `x23` and `x24` too (the result; the caller's buffer or a handle), and callers keep
        // values there: save them, like the other routines that use more than `enter` does.
        a.sub_ri(SP, SP, 16);
        a.str(X23, SP, 0, 8);
        a.str(X24, SP, 8, 8);
        // Redo the entry: `start` made it before the jump, which skipped over the helper only.
        // x19 the path, x20 the second path (`rename`, `symlink`) or a block, x21 `aux`, x22 the operation, x23 the
        // `stat` record, then the result, x24 the caller's buffer, record or handle.
        a.mov_rr(X22, X0);
        a.mov_rr(X21, X2);
        a.mov_rr(X24, X1);
        a.mov_ri(X19, 0);
        a.mov_ri(X20, 0);
        let (cwd, chd, pid, host, sym, rdl) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        // The operations whose "path" operand is no path (a buffer, a record, a handle, nothing) are not converted:
        // the current directory (6), process id (8), host name (9). Above 13 there is nothing.
        let unsupported = a.new_label();
        for (k, l) in [(6, cwd), (8, pid), (9, host)] {
            a.cmp_ri(X22, k);
            a.b_cond(Cond::Eq, l);
        }
        a.cmp_ri(X22, 13);
        a.b_cond(Cond::Hi, unsupported);
        a.mov_rr(X0, X1);
        a.bl(wide);
        a.mov_rr(X19, X0);
        let (no2, two) = (a.new_label(), a.new_label());
        for k in [4, 10, 13] {
            a.cmp_ri(X22, k);
            a.b_cond(Cond::Eq, two);
        }
        a.b(no2);
        a.bind(two);
        a.mov_rr(X0, X21);
        a.bl(wide);
        a.mov_rr(X20, X0);
        a.bind(no2);
        for (k, l) in [
            (0, stat),
            (5, stat),
            (1, del),
            (2, rmd),
            (3, mkd),
            (4, ren),
            (7, chd),
            (10, sym),
            (13, sym),
            (11, rdl),
        ] {
            a.cmp_ri(X22, k);
            a.b_cond(Cond::Eq, l);
        }
        a.b(bad_op);
        // chdir (7).
        a.bind(chd);
        a.mov_rr(X0, X19);
        win_call(a, IMP_SET_CWD);
        a.b(fin);
        // pid (8).
        a.bind(pid);
        win_call(a, IMP_GET_PID);
        a.uxt(X23, X0, 32);
        a.b(freeing);
        // getcwd (6): the buffer is `x24`, its size `aux`. The directory comes in UTF-16 into a block of its own,
        // then goes to the buffer as UTF-8. The result is the length without the zero, or -34 (too small, ERANGE)
        // as on Linux, so the caller asks again with a bigger buffer.
        let (cwd_small, cwd_conv) = (a.new_label(), a.new_label());
        a.bind(cwd);
        a.lsl_ri(X0, X21, 1);
        a.add_ri(X0, X0, 2);
        a.bl(rt.os_alloc);
        a.mov_rr(X20, X0);
        a.mov_rr(X0, X21);
        a.mov_rr(X1, X20);
        win_call(a, IMP_GET_CWD);
        a.uxt(X0, X0, 32);
        a.cbz(X0, fail);
        a.cmp_rr(X0, X21);
        a.b_cond(Cond::Hs, cwd_small);
        a.bind(cwd_conv);
        a.mov_ri(X0, 65001);
        a.mov_ri(X1, 0);
        a.mov_rr(X2, X20);
        a.mov_ri(X3, -1);
        a.mov_rr(X4, X24);
        a.mov_rr(X5, X21);
        a.mov_ri(X6, 0);
        a.mov_ri(X7, 0);
        win_call(a, IMP_WIDE_CHAR);
        a.uxt(X0, X0, 32);
        a.cbz(X0, cwd_small);
        a.sub_ri(X23, X0, 1);
        a.b(freeing);
        a.bind(cwd_small);
        a.mov_ri(X23, -34);
        a.b(freeing);
        // host name (9): the record is `x24`; `GetComputerNameW` into a block of 256 bytes (the name at the start,
        // its size in characters at 192), then UTF-8 at offset 65 of the record, 64 bytes at most.
        a.bind(host);
        a.mov_ri(X0, 256);
        a.bl(rt.os_alloc);
        a.mov_rr(X20, X0);
        a.mov_ri(X9, 64);
        a.str(X9, X20, 192, 4);
        a.mov_rr(X0, X20);
        a.add_ri(X1, X20, 192);
        win_call(a, IMP_COMPUTER_NAME);
        a.uxt(X0, X0, 32);
        a.cbz(X0, fail);
        a.mov_ri(X0, 65001);
        a.mov_ri(X1, 0);
        a.mov_rr(X2, X20);
        a.mov_ri(X3, -1);
        a.add_ri(X4, X24, 65);
        a.mov_ri(X5, 64);
        a.mov_ri(X6, 0);
        a.mov_ri(X7, 0);
        win_call(a, IMP_WIDE_CHAR);
        a.uxt(X0, X0, 32);
        a.cbz(X0, fail);
        a.b(ok_exit);
        // symlink (10 file, 13 directory): `CreateSymbolicLinkW(link = x20, target = x19, flags)`; flag 2 lets a
        // program without the privilege make links when the system's developer mode is on, 1 is a directory. A
        // target written with `/` is turned into `\`, the form the system stores.
        let (sw, sw_next, sw_done, sw_dir) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.bind(sym);
        a.mov_ri(X9, 0);
        a.bind(sw);
        a.lsl_ri(X10, X9, 1);
        a.add_rr(X10, X19, X10);
        a.ldr(X11, X10, 0, 2);
        a.cbz(X11, sw_done);
        a.cmp_ri(X11, 47);
        a.b_cond(Cond::Ne, sw_next);
        a.mov_ri(X12, 92);
        a.str(X12, X10, 0, 2);
        a.bind(sw_next);
        a.add_ri(X9, X9, 1);
        a.b(sw);
        a.bind(sw_done);
        a.mov_rr(X0, X20);
        a.mov_rr(X1, X19);
        a.mov_ri(X2, 2);
        a.cmp_ri(X22, 13);
        a.b_cond(Cond::Ne, sw_dir);
        a.mov_ri(X2, 3);
        a.bind(sw_dir);
        win_call(a, IMP_SYMLINK);
        // A BOOLEAN: only the low byte means anything.
        a.uxt(X0, X0, 8);
        a.b(fin);
        // readlink (11): open the link itself (`FILE_FLAG_OPEN_REPARSE_POINT`, and `BACKUP_SEMANTICS` for a
        // directory link), `FSCTL_GET_REPARSE_POINT` into a block of 16 KiB, then the print name (the text the user
        // wrote, else the substitute name) as UTF-8 into the caller's buffer; the aux record is { buffer, size }.
        // Not a link: -22 (EINVAL). A text that does not fit: the size (the caller asks again with a bigger buffer).
        let (rl_notlink, rl_have, rl_conv, rl_empty, rl_done) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        a.bind(rdl);
        a.mov_rr(X0, X19);
        a.mov_ri(X1, 0);
        a.mov_ri(X2, 7);
        a.mov_ri(X3, 0);
        a.mov_ri(X4, 3); // OPEN_EXISTING
        a.mov_ri(X5, 0x0220_0000);
        a.mov_ri(X6, 0);
        win_call(a, IMP_CREATE_FILE);
        a.mov_rr(X24, X0);
        a.mov_ri(X9, -1);
        a.cmp_rr(X24, X9);
        a.b_cond(Cond::Eq, fail);
        a.mov_ri(X0, 16400);
        a.bl(rt.os_alloc);
        a.mov_rr(X20, X0);
        a.mov_rr(X0, X24);
        a.mov_ri(X1, 0x9_00A8); // FSCTL_GET_REPARSE_POINT
        a.mov_ri(X2, 0);
        a.mov_ri(X3, 0);
        a.mov_rr(X4, X20);
        a.mov_ri(X5, 16384);
        a.mov_ri(X6, 16384);
        a.add_rr(X6, X20, X6);
        a.mov_ri(X7, 0);
        win_call(a, IMP_IOCTL);
        a.uxt(X23, X0, 32);
        a.cbnz(X23, rl_have);
        // The error first (the close would not change it, but read it before anything else).
        win_call(a, IMP_GET_LAST_ERROR);
        a.uxt(X23, X0, 32);
        a.mov_rr(X0, X24);
        win_call(a, IMP_CLOSE_HANDLE);
        a.mov_ri(X9, 4390); // ERROR_NOT_A_REPARSE_POINT
        a.cmp_rr(X23, X9);
        a.b_cond(Cond::Eq, rl_notlink);
        a.b(fail);
        a.bind(rl_have);
        a.mov_rr(X0, X24);
        win_call(a, IMP_CLOSE_HANDLE);
        a.ldr(X9, X20, 0, 4);
        a.mov_ri(X10, 0xA000_000C);
        a.cmp_rr(X9, X10);
        a.b_cond(Cond::Ne, rl_notlink);
        // x1: the name's byte length, x2: its offset in the path buffer; the print name, or the substitute name
        // when there is no print name.
        a.ldr(X1, X20, 14, 2);
        a.ldr(X2, X20, 12, 2);
        a.cbnz(X1, rl_conv);
        a.ldr(X1, X20, 10, 2);
        a.ldr(X2, X20, 8, 2);
        a.bind(rl_conv);
        a.cbz(X1, rl_empty);
        a.lsr_ri(X3, X1, 1);
        a.add_rr(X2, X2, X20);
        a.add_ri(X2, X2, 20);
        a.mov_ri(X0, 65001);
        a.mov_ri(X1, 0);
        a.ldr(X4, X21, 0, 8);
        a.ldr(X5, X21, 8, 8);
        a.mov_ri(X6, 0);
        a.mov_ri(X7, 0);
        win_call(a, IMP_WIDE_CHAR);
        a.uxt(X23, X0, 32);
        a.cbnz(X23, rl_done);
        a.ldr(X23, X21, 8, 8); // did not fit: the caller's size, so it asks again with more room
        a.b(rl_done);
        a.bind(rl_empty);
        a.mov_ri(X23, 0);
        a.bind(rl_done);
        a.b(freeing);
        a.bind(rl_notlink);
        a.mov_ri(X23, -22);
        a.b(freeing);
        a.bind(stat);
        a.sub_ri(SP, SP, 48);
        a.mov_from_sp(X23);
        a.mov_rr(X0, X19);
        a.mov_ri(X1, 0);
        a.mov_rr(X2, X23);
        win_call(a, IMP_FILE_ATTRIBUTES);
        let (statfail, file, put) = (a.new_label(), a.new_label(), a.new_label());
        a.uxt(X0, X0, 32); // a BOOL
        a.cbz(X0, statfail);
        a.cmp_ri(X22, 0);
        a.b_cond(Cond::Eq, put);
        a.ldr(X9, X23, 28, 4);
        a.lsl_ri(X9, X9, 32);
        a.ldr(X10, X23, 32, 4);
        a.orr_rr(X9, X9, X10);
        a.str(X9, X21, 0, 8);
        a.ldr(X10, X23, 0, 4);
        a.mov_ri(X9, 1);
        a.mov_ri(X11, 0x10);
        a.tst_rr(X10, X11);
        a.b_cond(Cond::Eq, file);
        a.mov_ri(X9, 2);
        a.bind(file);
        a.str(X9, X21, 8, 8);
        a.bind(put);
        a.add_ri(SP, SP, 48);
        a.b(ok_exit);
        a.bind(statfail);
        a.add_ri(SP, SP, 48);
        a.b(fail);
        for (l, imp) in [(del, IMP_DELETE_FILE), (rmd, IMP_REMOVE_DIRECTORY)] {
            a.bind(l);
            a.mov_rr(X0, X19);
            win_call(a, imp);
            a.b(fin);
        }
        a.bind(mkd);
        a.mov_rr(X0, X19);
        a.mov_ri(X1, 0);
        win_call(a, IMP_CREATE_DIRECTORY);
        a.b(fin);
        a.bind(ren);
        a.mov_rr(X0, X19);
        a.mov_rr(X1, X20);
        a.mov_ri(X2, 1); // MOVEFILE_REPLACE_EXISTING
        win_call(a, IMP_MOVE_FILE);
        // A BOOL in `w0`: 0 is a failure.
        a.bind(fin);
        a.uxt(X0, X0, 32);
        a.cbz(X0, fail);
        a.bind(ok_exit);
        a.mov_ri(X23, 0);
        a.b(freeing);
        // The error number, read before anything else can change it.
        a.bind(fail);
        win_call(a, IMP_GET_LAST_ERROR);
        let (nf, den, done) = (a.new_label(), a.new_label(), a.new_label());
        a.mov_ri(X23, -3);
        a.cmp_ri(X0, 2);
        a.b_cond(Cond::Eq, nf);
        a.cmp_ri(X0, 3);
        a.b_cond(Cond::Eq, nf);
        a.cmp_ri(X0, 5);
        a.b_cond(Cond::Eq, den);
        a.cmp_ri(X0, 183); // ERROR_ALREADY_EXISTS
        a.b_cond(Cond::Ne, done);
        a.mov_ri(X23, -17);
        a.b(done);
        a.bind(nf);
        a.mov_ri(X23, -4);
        a.b(done);
        a.bind(den);
        a.mov_ri(X23, -5);
        a.bind(done);
        a.bind(freeing);
        a.mov_rr(X0, X19);
        a.bl(rt.os_free);
        let no_free2 = a.new_label();
        a.cbz(X20, no_free2);
        a.mov_rr(X0, X20);
        a.bl(rt.os_free);
        a.bind(no_free2);
        a.mov_rr(X0, X23);
        a.ldr(X23, SP, 0, 8);
        a.ldr(X24, SP, 8, 8);
        a.add_ri(SP, SP, 16);
        finish(a);
        a.bind(bad_op);
        a.mov_ri(X23, -2);
        a.b(freeing);
        a.bind(unsupported);
        a.mov_ri(X0, -2);
        a.ldr(X23, SP, 0, 8);
        a.ldr(X24, SP, 8, 8);
        a.add_ri(SP, SP, 16);
        finish(a);
    } else {
        let (acc, unl, rmd, mkd, ren, sta, go) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        a.mov_rr(X9, X0); // the operation
        a.mov_rr(X10, X2); // aux
        let (cwd, chd, pid, utsn) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        let (sym, rdl) = (a.new_label(), a.new_label());
        for (k, l) in [
            (0, acc),
            (1, unl),
            (2, rmd),
            (3, mkd),
            (4, ren),
            (5, sta),
            (6, cwd),
            (7, chd),
            (8, pid),
            (9, utsn),
            (10, sym),
            (13, sym),
            (11, rdl),
        ] {
            a.cmp_ri(X9, k);
            a.b_cond(Cond::Eq, l);
        }
        a.mov_ri(X0, -2);
        a.ret();
        // The current directory, process id and host name (macOS has no `getcwd`: it asks for the path of ".")  `getcwd(buffer, size)` and
        // `uname(record)` take the path operand as their first argument; the kernel's length for `getcwd` counts
        // the zero, the result does not.
        a.bind(cwd);
        if mac {
            // macOS has no `getcwd` call: open "." and ask for its path (`fcntl(fd, F_GETPATH, buffer)` wants a
            // buffer of 1024 bytes), then copy it to the caller's buffer if it fits with its zero (else -34, ERANGE, as
            // on Linux, so the caller asks again with a bigger buffer).
            let (lerr, lfail, lstr, lend, lcopy, lcend, lsmall) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            a.sub_ri(SP, SP, 1056);
            a.mov_rr(X11, X1);
            a.mov_rr(X12, X10);
            a.mov_ri(X9, 46);
            a.str(X9, SP, 1024, 1);
            a.mov_ri(X9, 0);
            a.str(X9, SP, 1025, 1);
            a.add_ri(X0, SP, 1024);
            a.mov_ri(X1, 0);
            a.mov_ri(X2, 0);
            sys(a, os, Sys::Open);
            a.cmp_ri(X0, 0);
            a.b_cond(Cond::Lt, lerr);
            a.mov_rr(X13, X0);
            a.mov_ri(X1, 50); // F_GETPATH
            a.mov_from_sp(X2);
            sys(a, os, Sys::Fcntl);
            a.mov_rr(X14, X0);
            a.mov_rr(X0, X13);
            sys(a, os, Sys::Close);
            a.cmp_ri(X14, 0);
            a.b_cond(Cond::Lt, lfail);
            a.mov_ri(X0, 0);
            a.mov_from_sp(X2);
            a.bind(lstr);
            a.add_rr(X3, X2, X0);
            a.ldr(X4, X3, 0, 1);
            a.cbz(X4, lend);
            a.add_ri(X0, X0, 1);
            a.b(lstr);
            a.bind(lend);
            a.cmp_rr(X0, X12);
            a.b_cond(Cond::Hs, lsmall);
            a.mov_ri(X5, 0);
            a.bind(lcopy);
            a.cmp_rr(X5, X0);
            a.b_cond(Cond::Hs, lcend);
            a.add_rr(X3, X2, X5);
            a.ldr(X4, X3, 0, 1);
            a.add_rr(X6, X11, X5);
            a.str(X4, X6, 0, 1);
            a.add_ri(X5, X5, 1);
            a.b(lcopy);
            a.bind(lcend);
            a.mov_ri(X4, 0);
            a.add_rr(X6, X11, X0);
            a.str(X4, X6, 0, 1);
            a.add_ri(SP, SP, 1056);
            a.ret();
            a.bind(lsmall);
            a.add_ri(SP, SP, 1056);
            a.mov_ri(X0, -34);
            a.ret();
            a.bind(lfail);
            a.mov_rr(X0, X14);
            a.bind(lerr);
            a.add_ri(SP, SP, 1056);
            a.b(res);
        } else {
            a.mov_rr(X0, X1);
            a.mov_rr(X1, X10);
            sys(a, os, Sys::Getcwd);
            let neg = a.new_label();
            a.cmp_ri(X0, 0);
            a.b_cond(Cond::Lt, neg);
            a.sub_ri(X0, X0, 1);
            a.bind(neg);
            a.ret();
        }
        a.bind(chd);
        a.mov_rr(X0, X1);
        sys(a, os, Sys::Chdir);
        a.b(res);
        a.bind(pid);
        sys(a, os, Sys::Getpid);
        a.ret();
        a.bind(utsn);
        if mac {
            // `sysctl({ CTL_KERN, KERN_HOSTNAME }, 2, buffer, &size, 0, 0)` into a buffer of 256 bytes, then the first
            // 63 bytes and a zero to offset 65 of the record, where Linux's `uname` puts the node name.
            let (herr, hl, hend) = (a.new_label(), a.new_label(), a.new_label());
            a.sub_ri(SP, SP, 288);
            a.mov_rr(X11, X1);
            a.mov_ri(X9, 1);
            a.str(X9, SP, 0, 4);
            a.mov_ri(X9, 10);
            a.str(X9, SP, 4, 4);
            a.mov_ri(X9, 256);
            a.str(X9, SP, 8, 8);
            a.mov_from_sp(X0);
            a.mov_ri(X1, 2);
            a.add_ri(X2, SP, 16);
            a.add_ri(X3, SP, 8);
            a.mov_ri(X4, 0);
            a.mov_ri(X5, 0);
            sys(a, os, Sys::Sysctl);
            a.cmp_ri(X0, 0);
            a.b_cond(Cond::Lt, herr);
            a.mov_ri(X5, 0);
            a.add_ri(X8, SP, 16);
            a.bind(hl);
            a.cmp_ri(X5, 63);
            a.b_cond(Cond::Hs, hend);
            a.add_rr(X6, X8, X5);
            a.ldr(X4, X6, 0, 1);
            a.cbz(X4, hend);
            a.add_rr(X7, X11, X5);
            a.str(X4, X7, 65, 1);
            a.add_ri(X5, X5, 1);
            a.b(hl);
            a.bind(hend);
            a.mov_ri(X4, 0);
            a.add_rr(X7, X11, X5);
            a.str(X4, X7, 65, 1);
            a.mov_ri(X0, 0);
            a.bind(herr);
            a.add_ri(SP, SP, 288);
            a.b(res);
        } else {
            a.mov_rr(X0, X1);
            sys(a, os, Sys::Uname);
            a.b(res);
        }
        // symlink(target = path, link = aux), readlink(path, aux = { buffer, size }): the length.
        a.bind(sym);
        if mac {
            a.mov_rr(X0, X1);
            a.mov_rr(X1, X10);
        } else {
            a.mov_rr(X0, X1);
            a.mov_ri(X1, -100);
            a.mov_rr(X2, X10);
        }
        sys(a, os, Sys::Symlinkat);
        a.b(res);
        a.bind(rdl);
        if mac {
            a.mov_rr(X0, X1);
            a.ldr(X1, X10, 0, 8);
            a.ldr(X2, X10, 8, 8);
        } else {
            a.mov_rr(X9, X1);
            a.mov_ri(X0, -100);
            a.mov_rr(X1, X9);
            a.ldr(X2, X10, 0, 8);
            a.ldr(X3, X10, 8, 8);
        }
        sys(a, os, Sys::Readlinkat);
        a.b(res);
        // Linux: every call starts with `dirfd = AT_FDCWD` and the path in `x1`. macOS: the plain calls, the path
        // moved to `x0` (the system call overwrites `x1`, so the operation's other argument is set after).
        a.bind(acc);
        if mac {
            a.mov_rr(X0, X1);
            a.mov_ri(X1, 0); // F_OK
        } else {
            a.mov_ri(X0, -100);
            a.mov_ri(X2, 0); // F_OK
            a.mov_ri(X3, 0);
        }
        sys(a, os, Sys::Faccessat);
        a.b(res);
        a.bind(unl);
        if mac {
            a.mov_rr(X0, X1);
        } else {
            a.mov_ri(X0, -100);
            a.mov_ri(X2, 0);
        }
        a.b(go);
        a.bind(rmd);
        if mac {
            a.mov_rr(X0, X1);
            sys(a, os, Sys::Rmdir);
            a.b(res);
        } else {
            a.mov_ri(X0, -100);
            a.mov_ri(X2, 0x200); // AT_REMOVEDIR
        }
        a.bind(go);
        sys(a, os, Sys::Unlinkat);
        a.b(res);
        a.bind(mkd);
        if mac {
            a.mov_rr(X0, X1);
            a.mov_ri(X1, 0o777);
        } else {
            a.mov_ri(X0, -100);
            a.mov_ri(X2, 0o777); // before the umask
        }
        sys(a, os, Sys::Mkdirat);
        a.b(res);
        a.bind(ren);
        if mac {
            a.mov_rr(X0, X1);
            a.mov_rr(X1, X10);
        } else {
            a.mov_ri(X0, -100);
            a.mov_ri(X2, -100);
            a.mov_rr(X3, X10);
        }
        sys(a, os, Sys::Renameat);
        a.b(res);
        // stat: the kernel's record on the stack (Linux: 128 bytes, `st_mode` at 16 and `st_size` at 48; macOS:
        // 144 bytes, a 16-bit `st_mode` at 4 and `st_size` at 96).
        a.bind(sta);
        a.sub_ri(SP, SP, 144);
        if mac {
            a.mov_rr(X0, X1);
            a.mov_from_sp(X1);
        } else {
            a.mov_ri(X0, -100);
            a.add_ri(X2, SP, 0);
            a.mov_ri(X3, 0);
        }
        sys(a, os, Sys::Fstatat);
        let (failed, is_file, is_dir, put) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.cbnz(X0, failed);
        if mac {
            a.ldr(X11, SP, 4, 2);
        } else {
            a.ldr(X11, SP, 16, 4);
        }
        assert!(a.and_ri(X11, X11, 0xF000));
        a.mov_ri(X12, 3);
        a.mov_ri(X13, 0x8000);
        a.cmp_rr(X11, X13);
        a.b_cond(Cond::Eq, is_file);
        a.mov_ri(X13, 0x4000);
        a.cmp_rr(X11, X13);
        a.b_cond(Cond::Eq, is_dir);
        a.b(put);
        a.bind(is_file);
        a.mov_ri(X12, 1);
        a.b(put);
        a.bind(is_dir);
        a.mov_ri(X12, 2);
        a.bind(put);
        a.ldr(X11, SP, if mac { 96 } else { 48 }, 8);
        a.str(X11, X10, 0, 8);
        a.str(X12, X10, 8, 8);
        a.add_ri(SP, SP, 144);
        a.mov_ri(X0, 0);
        a.ret();
        a.bind(failed);
        a.add_ri(SP, SP, 144);
        a.bind(res);
        let (err, noent, acces) = (a.new_label(), a.new_label(), a.new_label());
        a.mov_ri(X15, -4095);
        a.cmp_rr(X0, X15);
        a.b_cond(Cond::Hs, err);
        a.ret();
        a.bind(err);
        a.mov_ri(X15, -2);
        a.cmp_rr(X0, X15);
        a.b_cond(Cond::Eq, noent);
        a.mov_ri(X15, -13);
        a.cmp_rr(X0, X15);
        a.b_cond(Cond::Eq, acces);
        a.ret(); // any other error: the negative errno stays in `x0`
        a.bind(noent);
        a.mov_ri(X0, -4);
        a.ret();
        a.bind(acces);
        a.mov_ri(X0, -5);
        a.ret();
    }
    // dents(fd, buffer, count): `getdents64`; the bytes written, 0 at the end, or the errors of `fs`.
    start(a, rt.os[13]);
    if win {
        // The next batch of the directory handle from `GetFileInformationByHandleEx` (`FileIdBothDirectoryInfo`, 2 KiB
        // at a time) in the shape of Linux's `getdents64` records (see `rt.rs`). `x19` where the output starts,
        // `x20` where it goes next, `x22` the entry being read.
        let (lp, fin, err, exit, zero, nf, den, isdir) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        a.sub_ri(SP, SP, 2064);
        a.mov_rr(X19, X1);
        a.mov_rr(X20, X1);
        a.mov_ri(X1, 10); // FileIdBothDirectoryInfo
        a.mov_from_sp(X2);
        a.mov_ri(X3, 2048);
        win_call(a, IMP_FILE_INFO_BY_HANDLE);
        a.uxt(X0, X0, 32);
        a.cbz(X0, err);
        a.mov_from_sp(X22);
        a.bind(lp);
        a.mov_ri(X0, 65001); // CP_UTF8
        a.mov_ri(X1, 0);
        a.add_ri(X2, X22, 104);
        a.ldr(X3, X22, 60, 4);
        a.lsr_ri(X3, X3, 1);
        a.add_ri(X4, X20, 19);
        a.mov_ri(X5, 1024);
        a.mov_ri(X6, 0);
        a.mov_ri(X7, 0);
        win_call(a, IMP_WIDE_CHAR);
        a.uxt(X0, X0, 32);
        a.add_rr(X9, X20, X0);
        a.str(XZR, X9, 19, 1);
        a.add_ri(X10, X0, 27);
        a.lsr_ri(X10, X10, 3);
        a.lsl_ri(X10, X10, 3);
        a.str(X10, X20, 16, 2);
        a.ldr(X11, X22, 56, 4);
        a.mov_ri(X12, 8); // a file
        assert!(a.tst_ri(X11, 0x10));
        a.b_cond(Cond::Eq, isdir);
        a.mov_ri(X12, 4); // a directory
        a.bind(isdir);
        a.str(X12, X20, 18, 1);
        a.str(XZR, X20, 0, 8);
        a.str(XZR, X20, 8, 8);
        a.add_rr(X20, X20, X10);
        a.ldr(X9, X22, 0, 4);
        a.cbz(X9, fin);
        a.add_rr(X22, X22, X9);
        a.b(lp);
        a.bind(fin);
        a.sub_rr(X0, X20, X19);
        a.b(exit);
        a.bind(err);
        win_call(a, IMP_GET_LAST_ERROR);
        a.uxt(X0, X0, 32);
        a.cmp_ri(X0, 18); // ERROR_NO_MORE_FILES
        a.b_cond(Cond::Eq, zero);
        a.cmp_ri(X0, 2);
        a.b_cond(Cond::Eq, nf);
        a.cmp_ri(X0, 3);
        a.b_cond(Cond::Eq, nf);
        a.cmp_ri(X0, 5);
        a.b_cond(Cond::Eq, den);
        a.mov_ri(X0, -3);
        a.b(exit);
        a.bind(zero);
        a.mov_ri(X0, 0);
        a.b(exit);
        a.bind(nf);
        a.mov_ri(X0, -4);
        a.b(exit);
        a.bind(den);
        a.mov_ri(X0, -5);
        a.bind(exit);
        a.add_ri(SP, SP, 2064);
        finish(a);
    } else if mac {
        // `getdirentries64(fd, buffer, count, &base)`: records of `d_ino`, `d_seekoff`, a 16-bit `d_reclen` at 16, a
        // 16-bit `d_namlen`, `d_type` at 20 and the name from 21. They are rewritten here to Linux's shape (type at
        // 18, name from 19) so `readDir` in `std.fs` is the same on every target. An entry with no inode (removed)
        // becomes `.`, which `readDir` skips.
        let (lp, cp, live, next) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.sub_ri(SP, SP, 16);
        a.mov_rr(X10, X1);
        a.mov_from_sp(X3);
        sys(a, os, Sys::Getdents64);
        a.add_ri(SP, SP, 16);
        a.cmp_ri(X0, 0);
        a.b_cond(Cond::Le, res);
        a.mov_rr(X13, X0);
        a.mov_rr(X11, X10);
        a.add_rr(X12, X10, X0);
        a.bind(lp);
        a.ldr(X14, X11, 0, 8);
        a.ldr(X9, X11, 16, 2); // d_reclen
        a.cbnz(X14, live);
        a.mov_ri(X15, 0x2E); // "."
        a.str(X15, X11, 19, 1);
        a.str(XZR, X11, 20, 1);
        a.mov_ri(X15, 8);
        a.str(X15, X11, 18, 1);
        a.b(next);
        a.bind(live);
        a.ldr(X14, X11, 18, 2); // d_namlen
        a.add_ri(X14, X14, 1); // with the zero
        a.ldr(X15, X11, 20, 1); // d_type
        a.str(X15, X11, 18, 1);
        a.mov_ri(X2, 0);
        a.bind(cp);
        a.add_rr(X3, X11, X2);
        a.ldr(X15, X3, 21, 1);
        a.str(X15, X3, 19, 1);
        a.add_ri(X2, X2, 1);
        a.cmp_rr(X2, X14);
        a.b_cond(Cond::Lo, cp);
        a.bind(next);
        a.add_rr(X11, X11, X9);
        a.cmp_rr(X11, X12);
        a.b_cond(Cond::Lo, lp);
        a.mov_rr(X0, X13);
        a.ret();
    } else {
        sys(a, os, Sys::Getdents64);
        a.b(res);
    }
    // random(buffer, count): `getrandom` on Linux, `getentropy` on macOS, 1 to 256 bytes; `RtlGenRandom` on Windows.
    start(a, rt.os[14]);
    if win {
        let wfail = a.new_label();
        a.cmp_ri(X1, 1);
        a.b_cond(Cond::Lt, bad);
        a.cmp_ri(X1, 256);
        a.b_cond(Cond::Gt, bad);
        win_call(a, IMP_RTL_GEN_RANDOM); // a BOOLEAN in `w0`
        a.uxt(X0, X0, 8);
        a.cbz(X0, wfail);
        a.mov_ri(X0, 0);
        finish(a);
        a.bind(wfail);
        a.mov_ri(X0, -3);
        finish(a);
    } else {
        a.cmp_ri(X1, 1);
        a.b_cond(Cond::Lt, bad);
        a.cmp_ri(X1, 256);
        a.b_cond(Cond::Gt, bad);
        a.mov_rr(X9, X1);
        a.mov_ri(X2, 0);
        sys(a, os, Sys::Getrandom);
        if os == Os::MacOs {
            // 0 or a negative error: anything else than 0 is an error.
            a.ret();
        } else {
            let other = a.new_label();
            a.cmp_rr(X0, X9);
            a.b_cond(Cond::Ne, other);
            a.mov_ri(X0, 0);
            a.ret();
            a.bind(other);
            a.mov_ri(X0, -3);
            a.ret();
        }
    }
    // The atomics (the same on every AArch64 target): `ldaxr`/`stlxr` loops with a full barrier before the
    // return, so each is sequentially consistent. They give the old value in `x0`.
    if lse {
        // The same three with the instructions of `armv8.2`, and the same barrier.
        // cas(address = x0, expected = x1, new = x2)
        a.bind(rt.os[16]);
        a.casal(X1, X2, X0);
        a.dmb_ish();
        a.mov_rr(X0, X1);
        a.ret();
        // add(address = x0, delta = x1)
        a.bind(rt.os[17]);
        a.ldaddal(X1, X0, X0);
        a.dmb_ish();
        a.ret();
        // swap(address = x0, new = x1)
        a.bind(rt.os[18]);
        a.swpal(X1, X0, X0);
        a.dmb_ish();
        a.ret();
    } else {
        // cas(address = x0, expected = x1, new = x2)
        let (cas_loop, cas_miss) = (a.new_label(), a.new_label());
        a.bind(rt.os[16]);
        a.bind(cas_loop);
        a.ldaxr(X9, X0);
        a.cmp_rr(X9, X1);
        a.b_cond(Cond::Ne, cas_miss);
        a.stlxr(X11, X2, X0);
        a.cbnz(X11, cas_loop);
        a.dmb_ish();
        a.mov_rr(X0, X9);
        a.ret();
        a.bind(cas_miss);
        a.clrex();
        a.dmb_ish();
        a.mov_rr(X0, X9);
        a.ret();
        // add(address = x0, delta = x1)
        let add_loop = a.new_label();
        a.bind(rt.os[17]);
        a.bind(add_loop);
        a.ldaxr(X9, X0);
        a.add_rr(X10, X9, X1);
        a.stlxr(X11, X10, X0);
        a.cbnz(X11, add_loop);
        a.dmb_ish();
        a.mov_rr(X0, X9);
        a.ret();
        // swap(address = x0, new = x1)
        let swap_loop = a.new_label();
        a.bind(rt.os[18]);
        a.bind(swap_loop);
        a.ldaxr(X9, X0);
        a.stlxr(X11, X1, X0);
        a.cbnz(X11, swap_loop);
        a.dmb_ish();
        a.mov_rr(X0, X9);
        a.ret();
    }
    // syscall(block = x0): the number and six arguments from the block. macOS reports an error with the carry
    // flag and a positive number; it is given negated, as Linux does. Windows has none to offer.
    a.bind(rt.os[27]);
    if win {
        a.mov_ri(X0, -3);
    } else {
        let number = if mac { X16 } else { X8 };
        a.mov_rr(X9, X0);
        a.ldr(number, X9, 0, 8);
        for (r, at) in [(X0, 8), (X1, 16), (X2, 24), (X3, 32), (X4, 40), (X5, 48)] {
            a.ldr(r, X9, at, 8);
        }
        if mac {
            let ok = a.new_label();
            a.svc_imm(0x80);
            a.b_cond(Cond::Lo, ok); // carry clear
            a.neg(X0, X0);
            a.bind(ok);
        } else {
            a.svc_imm(0);
        }
    }
    a.ret();
    // thread_word(): the address of this thread's two words (`OsKind::ThreadWord`): Linux with threads, the thread's
    // block (`tpidr_el0`) once a thread has started and the main thread's block in `.data` before; Windows, the block
    // the thread routine put in the last thread-local slot of the TEB (`x18 + 0x1678`, `TlsSlots[63]`); anywhere else static words.
    a.bind(rt.os[25]);
    if win {
        let have = a.new_label();
        a.ldr(X0, Reg(18), 0x1678, 8);
        a.cbnz(X0, have);
        state(a, X0, THREAD_WORD);
        a.bind(have);
        a.ret();
    } else if let (Some(c), Some(key)) = (c_threads, mac_key) {
        // A thread made by `thread_start` has its block in a `pthread` key; the main thread has none.
        let (main, out) = (a.new_label(), a.new_label());
        a.stp_pre(FP, LR, SP, -16);
        a.lea_sect(X9, Sect::Data, key);
        a.ldr(X10, X9, 8, 8);
        a.cbz(X10, main); // no thread has been started
        a.ldr(X0, X9, 0, 8);
        call_import(a, c.get_specific);
        a.cbz(X0, main);
        a.add_ri(X0, X0, 16);
        a.b(out);
        a.bind(main);
        state(a, X0, THREAD_WORD);
        a.bind(out);
        a.ldp_post(FP, LR, SP, 16);
        a.ret();
    } else if os == Os::MacOs && threads_wanted {
        // A thread made by `thread_start` points `tpidrro_el0` at its block; the main thread's is not ours (its
        // first word is not its own address), so it uses the static words. The low bits can hold the CPU number.
        let (main, mine) = (a.new_label(), a.new_label());
        a.word(0xD53B_D060 | 9); // mrs x9, tpidrro_el0
        assert!(a.and_ri(X9, X9, !7u64));
        a.cbz(X9, main);
        a.ldr(X10, X9, 0, 8);
        a.cmp_rr(X10, X9);
        a.b_cond(Cond::Eq, mine);
        a.bind(main);
        state(a, X0, THREAD_WORD);
        a.ret();
        a.bind(mine);
        a.add_ri(X0, X9, 16);
        a.ret();
    } else if threads.is_some() && c_threads.is_some() {
        load_thread_block(a, X9, true);
        a.add_ri(X0, X9, 16);
        a.ret();
    } else if threads.is_some() {
        let main = a.new_label();
        state(a, X9, 176);
        a.ldr(X10, X9, 0, 8);
        a.cbz(X10, main);
        a.word(0xD53B_D040 | 9); // mrs x9, tpidr_el0
        a.add_ri(X0, X9, 16);
        a.ret();
        a.bind(main);
        a.lea_sect(X0, Sect::Data, main_tb as u32 + 16);
        a.ret();
    } else {
        state(a, X0, THREAD_WORD);
        a.ret();
    }
    if os == Os::Linux {
        // thread_start(code = x0, arg = x1, stack_top = x2): `clone` sharing the address space, files, handlers
        // and thread group. The top of the stack holds, from `stack_top - 8` down, the thread's word (the kernel
        // writes its id there at once and clears it, waking a futex wait, when the thread has ended: the stack is
        // free to go after that), a pad, the code and the argument; the child loads the argument and the code
        // and calls `code(arg)`, then ends only its own thread (`exit`, not `exit_group`).
        let (parent, failed) = (a.new_label(), a.new_label());
        a.bind(rt.os[19]);
        if threads.is_none() {
            a.b(failed);
        } else if let Some(c) = c_threads {
            emit_c_thread_start(a, os, c, flush_all, failed, None);
        } else {
            // The first thread: the main thread gets a block of its own too (`tpidr_el0` is 0 until now).
            let started = a.new_label();
            state(a, X9, 176);
            a.ldr(X10, X9, 0, 8);
            a.cbnz(X10, started);
            a.lea_sect(X11, Sect::Data, main_tb as u32);
            a.str(X11, X11, 0, 8);
            a.word(0xD51B_D040 | 11); // msr tpidr_el0, x11
            a.bind(started);
            a.mov_ri(X10, 1);
            a.str(X10, X9, 0, 8); // from now on the heap and the output buffer are locked
                                  // The thread's block sits at the top of its stack, below the word the kernel clears; the code and the
                                  // argument go below the block.
            assert!(a.and_ri(X10, X2, !15u64));
            a.sub_ri(X12, X10, 16 + TB_SIZE as u32); // the block
            a.mov_rr(X13, X12);
            a.mov_ri(X14, (TB_SIZE / 16) as i64);
            let zl = a.new_label();
            a.bind(zl);
            a.stp(XZR, XZR, X13, 0);
            a.add_ri(X13, X13, 16);
            a.sub_ri(X14, X14, 1);
            a.cbnz(X14, zl);
            a.str(X12, X12, 0, 8);
            a.sub_ri(X11, X12, 16);
            a.stp(X1, X0, X11, 0);
            a.sub_ri(X2, X10, 8);
            a.mov_rr(X4, X2);
            a.mov_rr(X3, X12);
            a.mov_rr(X1, X11);
            a.mov_ri(X0, 0x3D0F00); // VM, FS, FILES, SIGHAND, THREAD, SYSVSEM, SETTLS, PARENT_SETTID, CHILD_CLEARTID
            sys(a, os, Sys::Clone);
            a.cbnz(X0, parent);
            a.ldp(X0, X9, SP, 0);
            a.blr(X9);
            a.bl(flush_all);
            a.mov_ri(X0, 0);
            sys(a, os, Sys::ThreadExit);
        }
        a.bind(parent);
        a.cmp_ri(X0, 0);
        a.b_cond(Cond::Lt, failed);
        a.ret();
        a.bind(failed);
        a.mov_ri(X0, -3);
        a.ret();
        // futex_wait(address = x0, expected = x1, nanoseconds = x2): `futex` with `FUTEX_WAIT` and a relative
        // timeout (none when negative). Every outcome but a failure to call is 0.
        let (forever, go) = (a.new_label(), a.new_label());
        a.bind(rt.os[20]);
        a.sub_ri(SP, SP, 16);
        a.cmp_ri(X2, 0);
        a.b_cond(Cond::Lt, forever);
        a.mov_ri(X9, 1_000_000_000);
        a.udiv(X10, X2, X9);
        a.msub(X11, X10, X9, X2);
        a.stp(X10, X11, SP, 0);
        a.mov_from_sp(X3);
        a.b(go);
        a.bind(forever);
        a.mov_ri(X3, 0);
        a.bind(go);
        a.mov_rr(X2, X1);
        a.mov_ri(X1, 0); // FUTEX_WAIT (not private: the kernel wakes a thread's word that way)
        a.mov_ri(X4, 0);
        a.mov_ri(X5, 0);
        sys(a, os, Sys::Futex);
        a.add_ri(SP, SP, 16);
        a.mov_ri(X0, 0);
        a.ret();
        // futex_wake(address = x0, count = x1): `FUTEX_WAKE`; gives how many woke.
        a.bind(rt.os[21]);
        a.mov_rr(X2, X1);
        a.mov_ri(X1, 1); // FUTEX_WAKE
        sys(a, os, Sys::Futex);
        a.ret();
    } else {
        if win {
            emit_win_threads(a, rt);
        } else if threads_wanted {
            emit_mac_threads(
                a,
                rt,
                os,
                c_threads.zip(mac_key).map(|(c, key)| (c, key, flush_all)),
            );
        } else {
            for i in [19, 20, 21] {
                a.bind(rt.os[i]);
                a.mov_ri(X0, -3);
                a.ret();
            }
        }
    }
    // cpu_bits(): every ARM64 processor Pelago runs on has all of what x86-64 has to ask about. Under
    // `--cpu=armv8.2`, bit 61 is cleared when the atomics (LSE), CRC32 or the dot product are missing. Every
    // Mac has them.
    a.bind(rt.os[os_index(OsKind::CpuBits)]);
    cpu_bits(a, os, lse);
    if io {
        // io(op, fd, arg): the calls of `OsKind::Io`. 0 to 2 are `lseek` (the op is the `whence`; `SetFilePointerEx` on
        // Windows), 3 asks whether `fd` is a terminal (`ioctl`; `GetConsoleMode`), 4 `fsync` (`FlushFileBuffers`), 5
        // `ftruncate` (`SetFileInformationByHandle`, end-of-file class); anything else -2. 0 or more, or the
        // negative errno (-3 on Windows).
        let (io_seek, io_tty, io_sync, io_cut) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        start(a, rt.os[24]);
        if win {
            let (raw, have, fail, out) =
                (a.new_label(), a.new_label(), a.new_label(), a.new_label());
            a.sub_ri(SP, SP, 16);
            a.mov_rr(X19, X0);
            a.mov_rr(X20, X2);
            a.mov_rr(X0, X1);
            a.cmp_ri(X0, 3);
            a.b_cond(Cond::Ge, raw);
            a.mov_ri(X9, -10);
            a.sub_rr(X0, X9, X0);
            win_call(a, IMP_GET_STD_HANDLE);
            a.bind(raw);
            a.bind(have);
            a.mov_rr(X21, X0);
            a.cmp_ri(X19, 3);
            a.b_cond(Cond::Lo, io_seek);
            a.b_cond(Cond::Eq, io_tty);
            a.cmp_ri(X19, 4);
            a.b_cond(Cond::Eq, io_sync);
            a.cmp_ri(X19, 5);
            a.b_cond(Cond::Eq, io_cut);
            a.mov_ri(X0, -2);
            a.b(out);
            a.bind(io_seek);
            a.mov_rr(X0, X21);
            a.mov_rr(X1, X20);
            a.mov_from_sp(X2);
            a.mov_rr(X3, X19);
            win_call(a, IMP_SET_FILE_POINTER);
            a.uxt(X0, X0, 32); // a BOOL
            a.cbz(X0, fail);
            a.ldr(X0, SP, 0, 8);
            a.b(out);
            a.bind(io_tty);
            let no = a.new_label();
            a.mov_rr(X0, X21);
            a.mov_from_sp(X1);
            win_call(a, IMP_GET_CONSOLE_MODE);
            a.uxt(X0, X0, 32);
            a.cbz(X0, no);
            a.mov_ri(X0, 1);
            a.b(out);
            a.bind(no);
            a.mov_ri(X0, 0);
            a.b(out);
            a.bind(io_sync);
            a.mov_rr(X0, X21);
            win_call(a, IMP_FLUSH_FILE_BUFFERS);
            a.uxt(X0, X0, 32);
            a.cbz(X0, fail);
            a.mov_ri(X0, 0);
            a.b(out);
            a.bind(io_cut);
            a.str(X20, SP, 0, 8);
            a.mov_rr(X0, X21);
            a.mov_ri(X1, 6); // FileEndOfFileInfo
            a.mov_from_sp(X2);
            a.mov_ri(X3, 8);
            win_call(a, IMP_SET_FILE_INFO);
            a.uxt(X0, X0, 32);
            a.cbz(X0, fail);
            a.mov_ri(X0, 0);
            a.b(out);
            a.bind(fail);
            a.mov_ri(X0, -3);
            a.bind(out);
            a.add_ri(SP, SP, 16);
            leave(a);
            a.ret();
        } else {
            a.cmp_ri(X0, 3);
            a.b_cond(Cond::Lo, io_seek);
            a.b_cond(Cond::Eq, io_tty);
            a.cmp_ri(X0, 4);
            a.b_cond(Cond::Eq, io_sync);
            a.cmp_ri(X0, 5);
            a.b_cond(Cond::Eq, io_cut);
            a.mov_ri(X0, -2);
            a.ret();
            a.bind(io_seek);
            a.mov_rr(X9, X0);
            a.mov_rr(X0, X1);
            a.mov_rr(X1, X2);
            a.mov_rr(X2, X9);
            sys(a, os, Sys::Lseek);
            a.ret();
            a.bind(io_tty);
            a.sub_ri(SP, SP, 80);
            a.mov_rr(X0, X1);
            a.mov_ri(X1, if mac { 0x4048_7413 } else { 0x5401 }); // TIOCGETA, TCGETS
            a.mov_from_sp(X2);
            sys(a, os, Sys::Ioctl);
            a.add_ri(SP, SP, 80);
            let no = a.new_label();
            a.cbnz(X0, no);
            a.mov_ri(X0, 1);
            a.ret();
            a.bind(no);
            a.mov_ri(X0, 0);
            a.ret();
            a.bind(io_sync);
            a.mov_rr(X0, X1);
            sys(a, os, Sys::Fsync);
            a.ret();
            a.bind(io_cut);
            a.mov_rr(X0, X1);
            a.mov_rr(X1, X2);
            sys(a, os, Sys::Ftruncate);
            a.ret();
        }
    }
    // The exits.
    a.bind(bad);
    a.mov_ri(X0, -2);
    finish(a);
    a.bind(nomem);
    a.mov_ri(X0, -1);
    finish(a);
    a.bind(other);
    a.mov_ri(X0, -3);
    finish(a);
    a.bind(os_error);
    // Linux and macOS: `x0` is the result, or -errno in the last 4095 values.
    let ok = a.new_label();
    a.mov_ri(X15, -4095);
    a.cmp_rr(X0, X15);
    a.b_cond(Cond::Lo, ok);
    a.mov_ri(X15, -12);
    a.cmp_rr(X0, X15);
    a.b_cond(Cond::Eq, nomem);
    a.mov_ri(X15, -22);
    a.cmp_rr(X0, X15);
    a.b_cond(Cond::Eq, bad);
    a.b(other);
    a.bind(ok);
    a.ret();
}

/// Where a system call's routine is among [`Runtime::os`].
fn os_index(kind: OsKind) -> usize {
    OsKind::ALL.iter().position(|k| *k == kind).unwrap_or(0)
}
