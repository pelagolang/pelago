//! The runtime the generated code links against, written as machine code: process start, output,
//! the stop routine, and the allocator.
//!
//! Internal calling convention (System V shaped): arguments in `rdi rsi rdx rcx r8 r9`, result in
//! `rax`. Every routine here preserves `rbx`, `rbp` and `r12` to `r15`.
//!
//! The runtime's state lives at the start of `.data` ([`STATE_SIZE`] bytes):
//!
//! | offset | what |
//! |---|---|
//! | 0, 8, 16 | Linux: the base and size of the allocator's region (0 until the first allocation) and its next unused span |
//! | 0 to 95 | Windows: heads of the twelve free lists (block sizes 32 B to 64 KiB) |
//! | 96, 104 | Windows: next free byte and end of the current chunk |
//! | 112 | live blocks (for the leak check) |
//! | 120 | the one freed large block kept for reuse (0 when none) |
//! | 128 | the output buffer ([`PRINT_BUF`] bytes, mapped at start; 0 when the mapping failed) |
//! | 136 | bytes waiting in the output buffer |
//! | 144 | the base (lowest address) of our own stack, 0 if the system stack is used |
//! | 152 | Windows: the lowest committed address of our stack (it grows downwards on demand) |
//! | 160 | scratch for `VirtualProtect` (Windows) |
//! | 168 | Linux: the kernel's start block (the stack pointer at `_start`: argument count, arguments, environment) |
//! | 176 | 1 once an operating system thread has been started: from then on `alloc`, `free`, `realloc` and `print` run under the lock |
//! | 184 | that lock (0 free, 1 held) |
//! | 192, 200 | Windows and macOS, only in a program that reads the state: the chunk table and how many entries it holds |
//! | 232, 240 | the two words of the main thread's own (`OsKind::ThreadWord`) when the program starts no thread; Windows: of every thread that has no block of its own |
//! | 248 | Windows: the console's output code page as it was at start, put back at exit (0: no console) |
//! | 256 | Windows: the block typed console input is converted in (0 until the first read) |
//! | 264, 268 | Windows: how many UTF-8 bytes that block holds and how many were handed out (4 bytes each) |
//! | 272 | the error of the first failed write to standard output (negative; 0 while none has failed) |
//! | 208, 216, 224 | Windows: `WaitOnAddress`, `WakeByAddressSingle`, `WakeByAddressAll`, looked up at the first wait (0 not yet, -1 not found) |

use super::elf::Blob;
use super::x86::*;
use super::{CThreads, Os, Uses};
use crate::ir::OsKind;

pub const STATE_SIZE: usize = 288;
/// The error of the first write to standard output that failed (negative), 0 while none has.
pub(super) const OUT_ERROR: u32 = 272;
/// Windows and macOS: a table of the chunks the allocator has left (its offset in the state, then the entry count),
/// read by `core/trim.pel`. A program that never asks for the state does not keep it.
pub(super) const CHUNK_TABLE: u32 = 192;
/// Windows: where the three address-wait functions are kept (see the table above).
pub(super) const WAIT_ON_ADDRESS: u32 = 208;
/// The main thread's two words of its own (`OsKind::ThreadWord`) where there are no thread blocks.
pub(super) const THREAD_WORD: u32 = 232;
/// How many chunks the table holds (16 bytes each: the chunk's base and where carving stopped; the table is 64 KiB): about 4 GiB of
/// small blocks; chunks beyond that are never given back.
pub(super) const CHUNK_TABLE_ENTRIES: i32 = 4095;
pub(super) const CHUNK_BYTES: i64 = 1 << 20;
/// Linux, with threads: a thread's block (the word at `fs:0` points to it), kept at the top of its stack and for the
/// main thread in `.data`: the block's own address, the thread's change of the live-block count, then per class
/// 32 bytes (head of the cache's list, how many it holds, the block size) from offset 32.
pub(super) const TB_SIZE: usize = 32 + 64 * 32;
/// A thread's cache keeps this many freed blocks per class; at the limit half of them go back to the shared lists.
const CACHE_LIMIT: i32 = 64;
const CACHE_FLUSH: i32 = 32;
/// Size of the buffer that `print` fills; it is written out when full, at exit and at a stop.
const PRINT_BUF: i64 = 64 * 1024;
const CHUNK: i64 = CHUNK_BYTES;
const STACK: i64 = 1 << 30;
/// The top of the stack that is never advised to use huge pages (Linux).
const STACK_SMALL: i64 = 2 << 20;
/// The stack on Windows is reserved up front and committed on demand.
const STACK_WIN: i64 = 1 << 28;
/// What is committed at start, and how much more each guard page hit commits.
const COMMIT_WIN: i64 = 512 * 1024;

/// The kernel32 functions the Windows image imports, in the order of its import table.
pub const IMPORTS: [&str; 43] = [
    "GetStdHandle",
    "WriteFile",
    "ExitProcess",
    "VirtualAlloc",
    "VirtualFree",
    "AddVectoredExceptionHandler",
    "VirtualProtect",
    "GetConsoleMode",
    "ReadFile",
    "CreateFileW",
    "CloseHandle",
    "MultiByteToWideChar",
    "GetLastError",
    "GetSystemTimePreciseAsFileTime",
    "QueryPerformanceCounter",
    "QueryPerformanceFrequency",
    "GetCommandLineW",
    "GetEnvironmentStringsW",
    "WideCharToMultiByte",
    "GetFileAttributesExW",
    "DeleteFileW",
    "RemoveDirectoryW",
    "CreateDirectoryW",
    "MoveFileExW",
    "GetFileInformationByHandleEx",
    "Sleep",
    "SetFilePointerEx",
    "FlushFileBuffers",
    "SetFileInformationByHandle",
    "GetCurrentDirectoryW",
    "SetCurrentDirectoryW",
    "GetCurrentProcessId",
    "GetComputerNameW",
    "CreateSymbolicLinkW",
    "DeviceIoControl",
    "CreateThread",
    "LoadLibraryA",
    "GetProcAddress",
    "GetConsoleOutputCP",
    "SetConsoleOutputCP",
    "ReadConsoleW",
    "IsProcessorFeaturePresent",
    // From advapi32.dll (the last import; see `pe.rs`).
    "SystemFunction036",
];
pub(super) const IMP_WALL_TIME: usize = 13;
pub(super) const IMP_PERF_COUNTER: usize = 14;
pub(super) const IMP_PERF_FREQUENCY: usize = 15;
pub(super) const IMP_COMMAND_LINE: usize = 16;
pub(super) const IMP_ENVIRONMENT: usize = 17;
pub(super) const IMP_WIDE_CHAR: usize = 18;
pub(super) const IMP_FILE_ATTRIBUTES: usize = 19;
pub(super) const IMP_DELETE_FILE: usize = 20;
pub(super) const IMP_REMOVE_DIRECTORY: usize = 21;
pub(super) const IMP_CREATE_DIRECTORY: usize = 22;
pub(super) const IMP_MOVE_FILE: usize = 23;
pub(super) const IMP_FILE_INFO_BY_HANDLE: usize = 24;
pub(super) const IMP_SLEEP: usize = 25;
pub(super) const IMP_SET_FILE_POINTER: usize = 26;
pub(super) const IMP_FLUSH_FILE_BUFFERS: usize = 27;
pub(super) const IMP_SET_FILE_INFO: usize = 28;
pub(super) const IMP_GET_CWD: usize = 29;
pub(super) const IMP_SET_CWD: usize = 30;
pub(super) const IMP_GET_PID: usize = 31;
pub(super) const IMP_COMPUTER_NAME: usize = 32;
pub(super) const IMP_SYMLINK: usize = 33;
pub(super) const IMP_IOCTL: usize = 34;
pub(super) const IMP_CREATE_THREAD: usize = 35;
pub(super) const IMP_LOAD_LIBRARY: usize = 36;
pub(super) const IMP_GET_PROC_ADDRESS: usize = 37;
pub(super) const IMP_GET_OUTPUT_CP: usize = 38;
pub(super) const IMP_SET_OUTPUT_CP: usize = 39;
pub(super) const IMP_READ_CONSOLE: usize = 40;
pub(super) const IMP_CPU_FEATURE: usize = 41;
pub(super) const IMP_RTL_GEN_RANDOM: usize = 42;
pub(super) const IMP_GET_STD_HANDLE: usize = 0;
pub(super) const IMP_WRITE_FILE: usize = 1;
pub(super) const IMP_EXIT_PROCESS: usize = 2;
pub(super) const IMP_VIRTUAL_ALLOC: usize = 3;
pub(super) const IMP_VIRTUAL_FREE: usize = 4;
pub(super) const IMP_ADD_VEH: usize = 5;
pub(super) const IMP_VIRTUAL_PROTECT: usize = 6;
pub(super) const IMP_GET_CONSOLE_MODE: usize = 7;
pub(super) const IMP_READ_FILE: usize = 8;
pub(super) const IMP_CREATE_FILE: usize = 9;
pub(super) const IMP_CLOSE_HANDLE: usize = 10;
pub(super) const IMP_MULTI_BYTE: usize = 11;
pub(super) const IMP_GET_LAST_ERROR: usize = 12;

/// Windows: where the thread block keeps StackBase, StackLimit, DeallocationStack and the guaranteed bytes.
const TEB_STACK: [u32; 4] = [0x8, 0x10, 0x1478, 0x1748];
/// What `tasks.pel` reserves below a stack (`RT_GUARD`): the room in which an overflow is reported.
const STACK_BELOW: i32 = 16384;
/// Linux: the lowest 1 MiB of our stack is mapped inaccessible, so running into it is a fault.
const GUARD_LINUX: i64 = 1 << 20;
/// Windows: a `PAGE_GUARD` page this far above the lowest committed address raises an exception while
/// there is still committed room below it to run the handler; the handler commits more.
const GUARD_WIN: i64 = 64 * 1024;
/// Faults this far below the base count as stack overflow too (a frame can step over a guard).
const SLACK: i32 = 1 << 20;
/// Where the stack pointer of the interrupted code is in the `ucontext` a Linux signal handler gets.
const UCONTEXT_SP: i32 = 160;
/// Size of the stack the Linux signal handler runs on.
const ALT_STACK: i64 = 32 * 1024;

/// Calls an imported Windows function with the arguments already in `rcx rdx r8 r9`: aligns the
/// stack, makes the shadow space, lets `setup` store further arguments (the fifth is at `[rsp + 32]`),
/// and restores the stack afterwards. Only `rbp` is used for that, and it is restored.
fn win_call(a: &mut Asm, import: usize, setup: impl FnOnce(&mut Asm)) {
    a.push(RBP);
    a.mov_rr(RBP, RSP, 8);
    a.alu_ri(Alu::And, RSP, -16, 8);
    a.alu_ri(Alu::Sub, RSP, 48, 8);
    setup(a);
    a.call_mem_sect(Sect::Idata, super::pe::iat_slot(import));
    a.mov_rr(RSP, RBP, 8);
    a.pop(RBP);
}
/// Like [`win_call`] with room for seven arguments (three beyond the registers).
fn win_call7(a: &mut Asm, import: usize, setup: impl FnOnce(&mut Asm)) {
    a.push(RBP);
    a.mov_rr(RBP, RSP, 8);
    a.alu_ri(Alu::And, RSP, -16, 8);
    a.alu_ri(Alu::Sub, RSP, 64, 8);
    setup(a);
    a.call_mem_sect(Sect::Idata, super::pe::iat_slot(import));
    a.mov_rr(RSP, RBP, 8);
    a.pop(RBP);
}
/// Reading what is typed at a console (descriptor 0): `rbx` the handle, `r12` the destination, `r13` how many bytes
/// it takes, and the frame of the read routine (three pushes and 16 bytes), which this ends. `ReadConsoleW` gives
/// UTF-16, converted to UTF-8 in a block of its own (bytes at 0, UTF-16 at 1024, counts at 2048); what does not
/// fit the destination waits there for the next read. A line that starts with Ctrl+Z is the end of the input.
fn emit_console_read(a: &mut Asm, entry: Label) {
    let (have_block, deliver, whole, copy, copied) = (
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
    );
    let (eof, fail, out) = (a.new_label(), a.new_label(), a.new_label());
    a.bind(entry);
    a.push(R14);
    a.push(RSI);
    a.test_rr(R13, R13, 8);
    a.jcc(Cc::E, eof);
    state(a, RAX, 256);
    a.load(R14, mem(RAX, 0), 8);
    a.test_rr(R14, R14, 8);
    a.jcc(Cc::Ne, have_block);
    a.alu_rr(Alu::Xor, RCX, RCX, 4);
    a.mov_ri(RDX, 4096);
    a.mov_ri(R8, 0x3000);
    a.mov_ri(R9, 4);
    win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
    a.test_rr(RAX, RAX, 8);
    a.jcc(Cc::E, fail);
    a.mov_rr(R14, RAX, 8);
    state(a, RCX, 256);
    a.store(mem(RCX, 0), R14, 8);
    a.bind(have_block);
    state(a, RSI, 264);
    a.load(RAX, mem(RSI, 4), 4);
    a.load(RCX, mem(RSI, 0), 4);
    a.alu_rr(Alu::Cmp, RAX, RCX, 4);
    a.jcc(Cc::B, deliver);
    // ReadConsoleW(handle, wide, 128, &count, 0)
    a.mov_rr(RCX, RBX, 8);
    a.lea(RDX, mem(R14, 1024));
    a.mov_ri(R8, 128);
    a.lea(R9, mem(R14, 2048));
    win_call(a, IMP_READ_CONSOLE, |a| {
        a.store_imm(mem(RSP, 32), 0, 8);
    });
    a.test_rr(RAX, RAX, 4);
    a.jcc(Cc::E, fail);
    a.load(RAX, mem(R14, 2048), 4);
    a.test_rr(RAX, RAX, 4);
    a.jcc(Cc::E, eof);
    a.load_ext(RCX, mem(R14, 1024), 2, false, false);
    a.alu_ri(Alu::Cmp, RCX, 26, 4);
    a.jcc(Cc::E, eof);
    // A high surrogate at the end: its other half is one more unit.
    a.load_ext(RCX, mem_idx(R14, RAX, 2, 1022), 2, false, false);
    a.alu_ri(Alu::And, RCX, 0xFC00, 4);
    a.alu_ri(Alu::Cmp, RCX, 0xD800, 4);
    a.jcc(Cc::Ne, whole);
    a.mov_rr(RCX, RBX, 8);
    a.lea(RDX, mem_idx(R14, RAX, 2, 1024));
    a.mov_ri(R8, 1);
    a.lea(R9, mem(R14, 2052));
    win_call(a, IMP_READ_CONSOLE, |a| {
        a.store_imm(mem(RSP, 32), 0, 8);
    });
    a.test_rr(RAX, RAX, 4);
    a.jcc(Cc::E, fail);
    a.load(RAX, mem(R14, 2048), 4);
    a.load(RCX, mem(R14, 2052), 4);
    a.alu_rr(Alu::Add, RAX, RCX, 4);
    a.store(mem(R14, 2048), RAX, 4);
    a.bind(whole);
    // WideCharToMultiByte(CP_UTF8, 0, wide, units, bytes, 1024, 0, 0)
    a.mov_ri(RCX, 65001);
    a.alu_rr(Alu::Xor, RDX, RDX, 4);
    a.lea(R8, mem(R14, 1024));
    a.load(R9, mem(R14, 2048), 4);
    win_call7(a, IMP_WIDE_CHAR, |a| {
        a.store(mem(RSP, 32), R14, 8);
        a.store_imm(mem(RSP, 40), 1024, 8);
        a.store_imm(mem(RSP, 48), 0, 8);
        a.store_imm(mem(RSP, 56), 0, 8);
    });
    a.test_rr(RAX, RAX, 4);
    a.jcc(Cc::E, fail);
    a.store(mem(RSI, 0), RAX, 4);
    a.store_imm(mem(RSI, 4), 0, 4);
    a.bind(deliver);
    // n = min(len - pos, count); copy from pos, then move pos on.
    a.load(RCX, mem(RSI, 4), 4);
    a.load(RAX, mem(RSI, 0), 4);
    a.alu_rr(Alu::Sub, RAX, RCX, 8);
    a.alu_rr(Alu::Cmp, RAX, R13, 8);
    a.cmov(Cc::A, RAX, R13, 8);
    a.lea(RDX, mem_idx(RCX, RAX, 1, 0));
    a.store(mem(RSI, 4), RDX, 4);
    a.alu_rr(Alu::Add, RCX, R14, 8);
    a.alu_rr(Alu::Xor, RDX, RDX, 4);
    a.bind(copy);
    a.alu_rr(Alu::Cmp, RDX, RAX, 8);
    a.jcc(Cc::Ae, copied);
    a.load_ext(R8, mem_idx(RCX, RDX, 1, 0), 1, false, false);
    a.store(mem_idx(R12, RDX, 1, 0), R8, 1);
    a.alu_ri(Alu::Add, RDX, 1, 8);
    a.jmp(copy);
    a.bind(copied);
    a.jmp(out);
    a.bind(eof);
    a.alu_rr(Alu::Xor, RAX, RAX, 4);
    a.jmp(out);
    a.bind(fail);
    a.mov_ri(RAX, -3);
    a.bind(out);
    a.pop(RSI);
    a.pop(R14);
    a.alu_ri(Alu::Add, RSP, 16, 8);
    a.pop(R13);
    a.pop(R12);
    a.pop(RBX);
    a.ret();
}

/// The largest block served from the free lists: header plus payload.
const SMALL_MAX: i32 = 64 * 1024;
const LARGE_CLASS: i32 = 255;
/// Windows: a large block of at least this many bytes reserves eight times its size up front and
/// commits pages as it grows, so `rtRealloc` extends it in place (there is no `mremap`).
const RESERVE_MIN: i32 = 1 << 20;

/// Linux: the largest payload served from the region; bigger blocks get their own mapping.
pub(super) const REGION_MAX: i32 = 8192;
/// Linux: the region is asked for this many bytes of address space (nothing is resident until used)
/// and the request is halved until the system agrees, down to `REGION_MIN`.
pub(super) const REGION_BYTES: i64 = 1 << 36;
pub(super) const REGION_MIN: i32 = 1 << 24;
/// Linux: the region starts with the class table (`CLASSES` entries of 32 bytes: free list, bump
/// pointer, bump limit, block size) and then the span table at this offset (one byte per 64 KiB span).
pub(super) const SPAN_TABLE: i32 = 2048;
/// Linux: a word of the region's header (after the class table, before the span table): 1 + the lowest span index that
/// may be free again after a trim, 0 when none is. Read and written by `core/trim.pel` as well as by the refill.
pub(super) const SPAN_HINT: i32 = 2040;

/// Emits the class of the payload size in `rdi` (at most [`REGION_MAX`]) into `dst`: classes 16 to 256 bytes in
/// steps of 16, then four per doubling. Clobbers `rax`, `rcx`, `rdx`; keeps `rdi`. Ends at `done` (the label is
/// bound by the caller right after).
fn emit_class(a: &mut Asm, dst: Reg, big: Label, done: Label) {
    let (grow, grown) = (a.new_label(), a.new_label());
    a.alu_ri(Alu::Cmp, RDI, 256, 8);
    a.jcc(Cc::A, big);
    // Up to 256 bytes: class (n + 15) / 16 - 1, at least 0.
    a.lea(RAX, mem(RDI, 15));
    a.shift_imm(Shift::Shr, RAX, 4, 8);
    a.mov_ri(RCX, 1);
    a.alu_rr(Alu::Cmp, RAX, RCX, 8);
    a.cmov(Cc::B, RAX, RCX, 8);
    a.lea(dst, mem(RAX, -1));
    a.jmp(done);
    // Above: with m = n - 1 and e = the position of its top bit, class 4 * e - 16 + the next two bits.
    a.bind(big);
    a.lea(RDX, mem(RDI, -1));
    a.mov_ri(RCX, 8);
    a.mov_ri(RAX, 512);
    a.bind(grow);
    a.alu_rr(Alu::Cmp, RDX, RAX, 8);
    a.jcc(Cc::B, grown);
    a.alu_ri(Alu::Add, RCX, 1, 8);
    a.alu_rr(Alu::Add, RAX, RAX, 8);
    a.jmp(grow);
    a.bind(grown);
    a.mov_rr(dst, RCX, 8);
    a.shift_imm(Shift::Shl, dst, 2, 8);
    a.alu_ri(Alu::Sub, dst, 16, 8);
    a.alu_ri(Alu::Sub, RCX, 2, 8);
    a.shift_cl(Shift::Shr, RDX, 8);
    a.alu_ri(Alu::And, RDX, 3, 8);
    a.alu_rr(Alu::Add, dst, RDX, 8);
}

/// Emits the Linux small-block allocator for `rtAlloc` (payload size in `rdi`, `rbx` and `r12` saved
/// by the caller): classes 16 to 256 bytes in steps of 16, then four per doubling up to
/// [`REGION_MAX`]; blocks come from 64 KiB spans bump-carved out of one reserved region, with no header.
/// A reused block is cleared; a carved one is zero already. Ends with `ret`; larger sizes jump to `large`.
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
    let (small_bs, have_bs, reginit, try_map, mapped) = (
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
    );
    a.alu_ri(Alu::Cmp, RDI, REGION_MAX, 8);
    a.jcc(Cc::A, large);
    emit_class(a, R12, big, classed);

    a.bind(classed);
    state(a, R10, 0);
    a.load(R9, mem(R10, 0), 8); // the region's base, 0 before the first allocation
    a.test_rr(R9, R9, 8);
    a.jcc(Cc::Ne, have_region);
    a.call(reginit);
    a.mov_rr(R9, RAX, 8);
    a.bind(have_region);
    a.mov_rr(RSI, R12, 8);
    a.shift_imm(Shift::Shl, RSI, 5, 8);
    a.alu_rr(Alu::Add, RSI, R9, 8); // this class's entry
    a.bind(retry);
    a.load(RDX, mem(RSI, 0), 8);
    a.test_rr(RDX, RDX, 8);
    a.jcc(Cc::E, bump);
    // Reuse: unlink, then clear the whole block.
    a.load(RCX, mem(RDX, 0), 8);
    a.store(mem(RSI, 0), RCX, 8);
    a.load(RCX, mem(RSI, 24), 8);
    a.mov_rr(RAX, RDX, 8);
    a.bind(zero);
    a.store_imm(mem(RDX, 0), 0, 8);
    a.store_imm(mem(RDX, 8), 0, 8);
    a.alu_ri(Alu::Add, RDX, 16, 8);
    a.alu_ri(Alu::Sub, RCX, 16, 8);
    a.jcc(Cc::Ne, zero);
    a.jmp(done);
    // Fresh: carve from the current span (zero already); a class that has no span yet has block size 0.
    a.bind(bump);
    a.load(RAX, mem(RSI, 8), 8);
    a.load(RCX, mem(RSI, 24), 8);
    a.test_rr(RCX, RCX, 8);
    a.jcc(Cc::E, refill);
    a.lea(RDX, mem_idx(RAX, RCX, 1, 0));
    a.alu_rm(Alu::Cmp, RDX, mem(RSI, 16), 8);
    a.jcc(Cc::A, refill);
    a.store(mem(RSI, 8), RDX, 8);
    a.bind(done);
    state(a, RSI, 112);
    a.alu_mi(Alu::Add, mem(RSI, 0), 1, 8);
    a.pop(R12);
    a.pop(RBX);
    a.ret();

    // Take the next 64 KiB span for this class: block size 16 * (k + 1) below class 16, else
    // (5 + (k & 3)) << (6 + ((k - 16) >> 2)).
    a.bind(refill);
    a.alu_ri(Alu::Cmp, R12, 16, 8);
    a.jcc(Cc::B, small_bs);
    a.lea(RDX, mem(R12, -16));
    a.mov_rr(RAX, RDX, 8);
    a.alu_ri(Alu::And, RAX, 3, 8);
    a.alu_ri(Alu::Add, RAX, 5, 8);
    a.shift_imm(Shift::Shr, RDX, 2, 8);
    a.alu_ri(Alu::Add, RDX, 6, 8);
    a.mov_rr(RCX, RDX, 8);
    a.shift_cl(Shift::Shl, RAX, 8);
    a.mov_rr(RCX, RAX, 8);
    a.jmp(have_bs);
    a.bind(small_bs);
    a.lea(RCX, mem(R12, 1));
    a.shift_imm(Shift::Shl, RCX, 4, 8);
    a.bind(have_bs);
    a.store(mem(RSI, 24), RCX, 8);
    let have_span = a.new_label();
    if trim {
        // A span that `std.os.trimMemory` gave back (table byte 255) is taken before a fresh one. The word at
        // `SPAN_HINT` is 1 + the lowest index that may hold one, 0 when none does; its pages read as zero.
        let (fresh, scan, miss, found) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.load(R8, mem(R9, SPAN_HINT), 8);
        a.test_rr(R8, R8, 8);
        a.jcc(Cc::E, fresh);
        state(a, R10, 0);
        a.load(RDX, mem(R10, 16), 8);
        a.alu_rr(Alu::Sub, RDX, R9, 8);
        a.shift_imm(Shift::Shr, RDX, 16, 8); // the spans handed out so far
        a.lea(RAX, mem(R8, -1));
        a.bind(scan);
        a.alu_rr(Alu::Cmp, RAX, RDX, 8);
        a.jcc(Cc::Ae, miss);
        a.load_ext(R10, mem_idx(R9, RAX, 1, SPAN_TABLE), 1, false, true);
        a.alu_ri(Alu::Cmp, R10, 255, 8);
        a.jcc(Cc::E, found);
        a.alu_ri(Alu::Add, RAX, 1, 8);
        a.jmp(scan);
        a.bind(miss);
        a.store_imm(mem(R9, SPAN_HINT), 0, 8);
        a.jmp(fresh);
        a.bind(found);
        a.lea(R8, mem(RAX, 2));
        a.store(mem(R9, SPAN_HINT), R8, 8);
        a.shift_imm(Shift::Shl, RAX, 16, 8);
        a.alu_rr(Alu::Add, RAX, R9, 8);
        a.jmp(have_span);
        a.bind(fresh);
    }
    state(a, R10, 0);
    a.load(RAX, mem(R10, 16), 8); // the next unused span
    a.load(R8, mem(R10, 8), 8);
    a.alu_rr(Alu::Add, R8, R9, 8); // end of the region
    a.lea(RDX, mem(RAX, 65536));
    a.alu_rr(Alu::Cmp, RDX, R8, 8);
    a.jcc(Cc::A, oom);
    a.store(mem(R10, 16), RDX, 8);
    a.bind(have_span);
    a.mov_rr(R8, RAX, 8);
    a.alu_rr(Alu::Sub, R8, R9, 8);
    a.shift_imm(Shift::Shr, R8, 16, 8);
    a.alu_rr(Alu::Add, R8, R9, 8);
    a.store(mem(R8, SPAN_TABLE), R12, 1); // the span's class
    a.mov_rr(R10, RAX, 8);
    a.mov_ri(RAX, 65536);
    a.alu_rr(Alu::Xor, RDX, RDX, 4);
    a.div(RCX, 8);
    a.imul_rr(RAX, RCX, 8);
    a.alu_rr(Alu::Add, RAX, R10, 8);
    a.store(mem(RSI, 16), RAX, 8);
    a.store(mem(RSI, 8), R10, 8);
    a.jmp(retry);

    // First allocation: reserve the region (halving the request until the system agrees), tell the
    // kernel not to back it with huge pages (a first touch would then cost 2 MiB), and set the state.
    a.bind(reginit);
    a.mov_ri(RSI, REGION_BYTES);
    a.bind(try_map);
    a.mov_ri(RAX, 9);
    a.alu_rr(Alu::Xor, RDI, RDI, 4);
    a.mov_ri(RDX, 3);
    a.mov_ri(R10, 0x4022); // private, anonymous, no reservation
    a.mov_ri(R8, -1);
    a.alu_rr(Alu::Xor, R9, R9, 4);
    a.syscall();
    a.alu_ri(Alu::Cmp, RAX, -4095, 8);
    a.jcc(Cc::B, mapped);
    a.shift_imm(Shift::Shr, RSI, 1, 8);
    a.alu_ri(Alu::Cmp, RSI, REGION_MIN, 8);
    a.jcc(Cc::Ae, try_map);
    a.jmp(oom);
    a.bind(mapped);
    a.push(RAX);
    a.push(RSI);
    a.mov_rr(RDI, RAX, 8);
    a.mov_ri(RDX, 15); // MADV_NOHUGEPAGE
    a.mov_ri(RAX, 28);
    a.syscall();
    a.pop(RSI);
    a.pop(RAX);
    state(a, R9, 0);
    a.store(mem(R9, 0), RAX, 8);
    a.store(mem(R9, 8), RSI, 8);
    a.mov_rr(RDX, RSI, 8);
    a.shift_imm(Shift::Shr, RDX, 16, 8);
    a.alu_ri(Alu::Add, RDX, SPAN_TABLE + 65535, 8);
    a.alu_ri(Alu::And, RDX, -65536, 8);
    a.alu_rr(Alu::Add, RDX, RAX, 8);
    a.store(mem(R9, 16), RDX, 8); // the first span follows the tables
    a.ret();
}

/// `r10` = this thread's block. In a program that makes its own threads `fs:0` holds the block's address. In
/// one whose threads are the C library's, `fs:0` holds the thread's own address, and the block is the
/// program's thread-local storage, which ends there.
fn load_thread_block(a: &mut Asm, c_threads: bool) {
    a.bytes(&[0x64, 0x4C, 0x8B, 0x14, 0x25, 0, 0, 0, 0]); // mov r10, fs:[0]
    if c_threads {
        a.lea(R10, mem(R10, -(TB_SIZE as i32)));
    }
}

/// The entry points of the runtime.
#[derive(Clone)]
pub struct Runtime {
    /// What the system routines allocate and free with: on Windows with threads the locked entries, since two
    /// threads can be in those routines at once; elsewhere the routines themselves.
    pub os_alloc: Label,
    pub os_free: Label,
    /// `rtWrite(fd = rdi, ptr = rsi, len = rdx)`: writes everything, waiting while the descriptor would block, or
    /// gives up on an error, which it keeps at [`OUT_ERROR`] when the descriptor is standard output.
    pub write_fd: Label,
    /// `rtPrint(ptr = rsi, len = rdx)`: appends to the output buffer; clobbers the argument registers.
    pub print: Label,
    /// `rtStopAt(ptr = rdi, len = rsi, location = rdx)`: `rtStop` that also says where (a location, `Span::at`: the
    /// file number over the line; 0 for nowhere): `file:line: stopped: <message>`.
    pub stop_at: Label,
    /// `rtStop(ptr = rdi, len = rsi)`: prints `stopped: <message>` to standard error and exits with status 1.
    pub stop: Label,
    /// `rtAlloc(size = rdi) -> rax`: zeroed memory, 16-byte aligned; never fails (stops when out of memory).
    pub alloc: Label,
    /// `rtFree(ptr = rdi)`: accepts null.
    pub free: Label,
    /// `rtRealloc(ptr = rdi, size = rsi) -> rax`: a block of the new size holding the old contents (null
    /// allocates); the rest is zero. A large block is remapped, so growing a big buffer copies nothing.
    pub realloc: Label,
    /// The entry points the generated code calls for `print`, `alloc`, `free` and `realloc`: the routines above,
    /// taken under the runtime's lock once a thread has been started (`rtThreadStart`), else just jumped to.
    pub print_x: Label,
    pub alloc_x: Label,
    pub free_x: Label,
    pub realloc_x: Label,
    /// `rtExit(status = rdi)`
    pub exit: Label,
    /// `rtWriteU64(fd = rdi, value = rsi)`: decimal digits.
    pub write_u64: Label,
    /// `rtCtxInit(base = rdi, size = rsi, code = rdx, env = rcx) -> rax`: a context on that stack that
    /// starts by calling `code(env)`; the result is what `rtCtxSwitch` takes.
    pub ctx_init: Label,
    /// `rtCtxSwitch(save = rdi, to = rsi)`: saves the callee-saved registers on this stack, stores the
    /// stack pointer at `save`, and continues the context `to`.
    pub ctx_switch: Label,
    /// In a shared library, what an exported function calls on the way in and on the way out. The first
    /// takes the library's lock (one thread at a time runs Pelago code; the same thread may come in again),
    /// the second writes out what was printed and releases it. They keep only the callee-saved registers.
    pub library: Option<(Label, Label)>,
    /// The operating system memory calls, by `OsKind` order (reserve, commit, release, remap, advise):
    /// arguments in `rdi`, `rsi`, `rdx`, the result in `rax` (an address or 0, or a negative error).
    pub os: [Label; OsKind::ALL.len()],
}

fn state(a: &mut Asm, r: Reg, off: u32) {
    a.lea_sect(r, Sect::Data, off);
}

/// In the write system routine (`rdi` the descriptor, `rdx` the count): an empty write to standard output, which
/// is how `flush` asks, returns the error of the output that was lost, if any was.
fn report_lost_output(a: &mut Asm) {
    let fine = a.new_label();
    a.test_rr(RDX, RDX, 8);
    a.jcc(Cc::Ne, fine);
    a.alu_ri(Alu::Cmp, RDI, 1, 8);
    a.jcc(Cc::Ne, fine);
    state(a, RAX, OUT_ERROR);
    a.load(RAX, mem(RAX, 0), 8);
    a.test_rr(RAX, RAX, 8);
    a.jcc(Cc::E, fine);
    a.ret();
    a.bind(fine);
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
    target: Os,
) -> Runtime {
    emit_for(a, ro, data, main, leak_check, target, Uses::ALL, &[])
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
    target: Os,
    uses: Uses,
    files: &[String],
) -> Runtime {
    let win = target == Os::Windows;
    // `realloc` allocates and frees.
    let alloc_used = uses.alloc || uses.realloc;
    let free_used = uses.free || uses.realloc;
    let state_at = data.add_zero(STATE_SIZE, 16);
    assert_eq!(state_at, 0, "the runtime state must come first in .data");
    data.front = STATE_SIZE;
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
        print: a.new_label(),
        stop: a.new_label(),
        stop_at: a.new_label(),
        alloc: a.new_label(),
        free: a.new_label(),
        realloc: a.new_label(),
        print_x: a.new_label(),
        alloc_x: a.new_label(),
        free_x: a.new_label(),
        realloc_x: a.new_label(),
        exit: a.new_label(),
        write_u64: a.new_label(),
        ctx_init: a.new_label(),
        ctx_switch: a.new_label(),
        library,
        os: os_calls,
    };
    (rt.os_alloc, rt.os_free) = if target == Os::Windows && uses.threads {
        (rt.alloc_x, rt.free_x)
    } else {
        (rt.alloc, rt.free)
    };
    let flush = a.new_label();
    let fault = a.new_label();
    let mt = uses.threads && !win;
    let (lock_l, flush_all, flush_some) = (a.new_label(), a.new_label(), a.new_label());
    let main_tb = if mt { data.add_zero(TB_SIZE, 16) } else { 0 };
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

    // The main thread's `fs:0`, for a program that C may call on threads of its own.
    let main_fs = (mt && uses.callbacks).then(|| data.add_zero(8, 8));
    // ---- _start ------------------------------------------------------------------------------------
    if uses.library {
        // The loader calls this like `main(argc, argv, envp)` when the library is loaded, on its own
        // stack, and it returns. The start block is what lies around `argv`.
        // Windows calls `DllMain(module, reason, reserved)`, also when a thread comes or goes: only the
        // loading (reason 1) sets up.
        let attach = a.new_label();
        if win {
            a.alu_ri(Alu::Cmp, RDX, 1, 4);
            a.jcc(Cc::E, attach);
            a.mov_ri(RAX, 1);
            a.ret();
        }
        a.bind(attach);
        for r in [RBP, RBX, RDI, RSI, R12, R13, R14, R15] {
            a.push(r);
        }
        a.alu_ri(Alu::Sub, RSP, 8, 8);
        if uses.os && !win {
            a.lea(RAX, mem(RSI, -8));
            state(a, RCX, 168);
            a.store(mem(RCX, 0), RAX, 8);
        }
    } else if uses.os && !win {
        // The kernel's start block: argument count, arguments, environment (offset 168 of the state).
        state(a, RCX, 168);
        a.store(mem(RCX, 0), RSP, 8);
    }
    a.alu_rr(Alu::Xor, RBP, RBP, 4);
    // A big stack of our own, taken lazily, so deep recursion works like it does in the
    // interpreter; if the mapping fails, the stack the system gave us stays.
    let keep = a.new_label();
    if uses.library {
        // The host's stack stays.
    } else if win {
        // Reserve the whole stack, commit its top. If either fails, the system stack stays (and no
        // guard is set up: the base stays 0).
        a.alu_rr(Alu::Xor, RCX, RCX, 4);
        a.mov_ri(RDX, STACK_WIN);
        a.mov_ri(R8, 0x2000); // reserve
        a.mov_ri(R9, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, keep);
        a.mov_rr(RBX, RAX, 8);
        a.lea(RCX, mem(RBX, (STACK_WIN - COMMIT_WIN) as i32));
        a.mov_ri(RDX, COMMIT_WIN);
        a.mov_ri(R8, 0x1000); // commit
        a.mov_ri(R9, 4);
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, keep);
        state(a, RCX, 144);
        a.store(mem(RCX, 0), RBX, 8);
        state(a, RCX, 152);
        a.store(mem(RCX, 0), RAX, 8);
        a.lea(RSP, mem(RBX, STACK_WIN as i32));
    } else {
        a.mov_ri(RAX, 9);
        a.alu_rr(Alu::Xor, RDI, RDI, 4);
        a.mov_ri(RSI, STACK);
        a.mov_ri(RDX, 3);
        a.mov_ri(R10, 0x4022); // private, anonymous, no reservation
        a.mov_ri(R8, -1);
        a.alu_rr(Alu::Xor, R9, R9, 4);
        a.syscall();
        a.alu_ri(Alu::Cmp, RAX, -4095, 8);
        a.jcc(Cc::Ae, keep);
        // Big frames (a 40 MB array in a local) fault in 2 MiB at a time when the kernel agrees. The
        // top 2 MiB stay on small pages: a program that only uses a few KiB of stack would otherwise
        // fault in a whole huge page on its first call.
        a.push(RAX);
        a.mov_rr(RDI, RAX, 8);
        a.mov_ri(RSI, STACK - STACK_SMALL);
        a.mov_ri(RDX, 14); // MADV_HUGEPAGE
        a.mov_ri(RAX, 28);
        a.syscall();
        a.pop(RAX);
        state(a, RCX, 144);
        a.store(mem(RCX, 0), RAX, 8);
        a.lea(RSP, mem(RAX, STACK as i32));
    }
    a.bind(keep);
    a.alu_ri(Alu::And, RSP, -16, 8);
    // A concurrent library has no buffer to share: each `print` writes, under the lock.
    if uses.print && !uses.concurrent {
        // The output buffer; without one, `print` writes straight through.
        if win {
            a.alu_rr(Alu::Xor, RCX, RCX, 4);
            a.mov_ri(RDX, PRINT_BUF);
            a.mov_ri(R8, 0x3000);
            a.mov_ri(R9, 4);
            win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        } else {
            a.mov_ri(RAX, 9);
            a.alu_rr(Alu::Xor, RDI, RDI, 4);
            a.mov_ri(RSI, PRINT_BUF);
            a.mov_ri(RDX, 3);
            a.mov_ri(R10, 0x22); // private, anonymous
            a.mov_ri(R8, -1);
            a.alu_rr(Alu::Xor, R9, R9, 4);
            a.syscall();
            let ok = a.new_label();
            a.alu_ri(Alu::Cmp, RAX, -4095, 8);
            a.jcc(Cc::Be, ok);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.bind(ok);
        }
        state(a, RSI, 128);
        a.store(mem(RSI, 0), RAX, 8);
        // A person watching a terminal sees each print at once: no buffer there.
        let piped = a.new_label();
        if win {
            a.mov_ri(RCX, -11);
            win_call(a, IMP_GET_STD_HANDLE, |_| {});
            a.mov_rr(RCX, RAX, 8);
            state(a, RDX, 160);
            win_call(a, IMP_GET_CONSOLE_MODE, |_| {});
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, piped);
        } else {
            a.alu_ri(Alu::Sub, RSP, 64, 8);
            a.mov_ri(RAX, 16); // ioctl(1, TCGETS, &termios)
            a.mov_ri(RDI, 1);
            a.mov_ri(RSI, 0x5401);
            a.mov_rr(RDX, RSP, 8);
            a.syscall();
            a.alu_ri(Alu::Add, RSP, 64, 8);
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::Ne, piped);
        }
        state(a, RSI, 128);
        a.store_imm(mem(RSI, 0), 0, 8);
        a.bind(piped);
    }
    if win && (uses.print || uses.os) {
        // The program's text is UTF-8: a console shows it as such for the run. Without a console both calls
        // fail and the saved page stays 0.
        win_call(a, IMP_GET_OUTPUT_CP, |_| {});
        state(a, RCX, 248);
        a.store(mem(RCX, 0), RAX, 4);
        a.mov_ri(RCX, 65001); // CP_UTF8
        win_call(a, IMP_SET_OUTPUT_CP, |_| {});
    }
    // Guard against running off the stack, and report stray addresses as stops. A library leaves the
    // host's signal handlers alone.
    let noguard = a.new_label();
    if uses.library {
    } else if win {
        state(a, RAX, 152);
        a.load(RCX, mem(RAX, 0), 8);
        a.test_rr(RCX, RCX, 8);
        a.jcc(Cc::E, noguard);
        a.alu_ri(Alu::Add, RCX, GUARD_WIN as i32, 8);
        a.mov_ri(RDX, 4096);
        a.mov_ri(R8, 0x104); // read and write, guard page
        state(a, R9, 160);
        win_call(a, IMP_VIRTUAL_PROTECT, |_| {});
        a.bind(noguard);
        a.mov_ri(RCX, 1);
        a.lea_label(RDX, fault);
        win_call(a, IMP_ADD_VEH, |_| {});
    } else {
        state(a, RSI, 144);
        a.load(RDI, mem(RSI, 0), 8);
        a.test_rr(RDI, RDI, 8);
        a.jcc(Cc::E, noguard);
        a.mov_ri(RSI, GUARD_LINUX);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.mov_ri(RAX, 10); // mprotect(base, guard, PROT_NONE)
        a.syscall();
        a.bind(noguard);
        // A stack of its own for the handler: the faulting one may be the one that ran out.
        let nosig = a.new_label();
        a.mov_ri(RAX, 9);
        a.alu_rr(Alu::Xor, RDI, RDI, 4);
        a.mov_ri(RSI, ALT_STACK);
        a.mov_ri(RDX, 3);
        a.mov_ri(R10, 0x22);
        a.mov_ri(R8, -1);
        a.alu_rr(Alu::Xor, R9, R9, 4);
        a.syscall();
        a.alu_ri(Alu::Cmp, RAX, -4095, 8);
        a.jcc(Cc::Ae, nosig);
        a.alu_ri(Alu::Sub, RSP, 64, 8);
        a.store(mem(RSP, 0), RAX, 8); // stack_t { sp, flags, size }
        a.store_imm(mem(RSP, 8), 0, 8);
        a.store_imm(mem(RSP, 16), ALT_STACK as i32, 8);
        a.mov_ri(RAX, 131); // sigaltstack
        a.mov_rr(RDI, RSP, 8);
        a.alu_rr(Alu::Xor, RSI, RSI, 4);
        a.syscall();
        // struct sigaction { handler, flags, restorer, mask }: on the alternate stack, with siginfo.
        a.lea_label(RAX, fault);
        a.store(mem(RSP, 32), RAX, 8);
        // The kernel insists on a restorer; the handler never returns, so any address will do.
        a.store_imm(mem(RSP, 40), 0x0C00_0004, 8);
        a.store(mem(RSP, 48), RAX, 8);
        a.store_imm(mem(RSP, 56), 0, 8);
        for sig in [11, 7] {
            a.mov_ri(RAX, 13); // rtSigaction(sig, &act, 0, 8)
            a.mov_ri(RDI, sig);
            a.lea(RSI, mem(RSP, 32));
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_ri(R10, 8);
            a.syscall();
        }
        a.alu_ri(Alu::Add, RSP, 64, 8);
        a.bind(nosig);
    }
    if uses.library {
        if uses.concurrent {
            // The heap and `print` are locked from now on; then what the library sets up in Pelago.
            state(a, R11, 176);
            a.store_imm(mem(R11, 0), 1, 8);
            a.call(main);
        }
        a.alu_ri(Alu::Add, RSP, 8, 8);
        for r in [R15, R14, R13, R12, RSI, RDI, RBX, RBP] {
            a.pop(r);
        }
        if win {
            a.mov_ri(RAX, 1);
        }
        a.ret();
    } else {
        if let Some(word) = main_fs {
            // The heap and the output buffer are locked from the start: C may call back on any thread.
            state(a, R11, 176);
            a.store_imm(mem(R11, 0), 1, 8);
            a.bytes(&[0x64, 0x48, 0x8B, 0x04, 0x25, 0, 0, 0, 0]); // mov rax, fs:[0]
            a.lea_sect(RCX, Sect::Data, word);
            a.store(mem(RCX, 0), RAX, 8);
        }
        a.call(main);
    }
    let clean = a.new_label();
    if leak_check {
        if mt {
            let none = a.new_label();
            state(a, RSI, 176);
            a.alu_mi(Alu::Cmp, mem(RSI, 0), 0, 8);
            a.jcc(Cc::E, none);
            a.call(flush_all);
            a.bind(none);
        }
        state(a, RSI, 112);
        a.load(RAX, mem(RSI, 0), 8);
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, clean);
        a.mov_rr(RBX, RAX, 8);
        a.mov_ri(RDI, 2);
        a.lea_sect(RSI, Sect::Rodata, msg_leak1);
        a.mov_ri(RDX, 7);
        a.call(rt.write_fd);
        a.mov_ri(RDI, 2);
        a.mov_rr(RSI, RBX, 8);
        a.call(rt.write_u64);
        a.mov_ri(RDI, 2);
        a.lea_sect(RSI, Sect::Rodata, msg_leak2);
        a.mov_ri(RDX, 15);
        a.call(rt.write_fd);
        a.mov_ri(RDI, 3);
        a.call(rt.exit);
    }
    a.bind(clean);
    a.alu_rr(Alu::Xor, RDI, RDI, 4);
    a.call(rt.exit);

    // ---- rtExit -----------------------------------------------------------------------------------
    a.bind(rt.exit);
    if uses.print {
        a.push(RDI);
        a.call(flush);
        a.pop(RDI);
        // Output was lost: the program may not report success.
        let kept = a.new_label();
        a.test_rr(RDI, RDI, 4);
        a.jcc(Cc::Ne, kept);
        state(a, RAX, OUT_ERROR);
        a.load(RAX, mem(RAX, 0), 8);
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, kept);
        a.mov_ri(RDI, 1);
        a.bind(kept);
    }
    if win && (uses.print || uses.os) {
        let none = a.new_label();
        state(a, RCX, 248);
        a.load(RCX, mem(RCX, 0), 4);
        a.test_rr(RCX, RCX, 4);
        a.jcc(Cc::E, none);
        a.push(RDI);
        win_call(a, IMP_SET_OUTPUT_CP, |_| {});
        a.pop(RDI);
        a.bind(none);
    }
    if let Some(slot) = uses.c_exit {
        // The C library's `exit` flushes its streams; it needs an aligned stack (and on Windows the
        // argument in `rcx` and 32 bytes of shadow space).
        a.mov_rr(RCX, RDI, 4);
        a.alu_ri(Alu::And, RSP, -16, 8);
        if win {
            a.alu_ri(Alu::Sub, RSP, 32, 8);
        }
        a.call_mem_sect(Sect::Idata, slot);
    }
    if win {
        a.mov_rr(RCX, RDI, 4);
        win_call(a, IMP_EXIT_PROCESS, |_| {});
    } else {
        a.mov_ri(RAX, 231);
        a.syscall();
    }
    a.ud2();

    if let Some((enter, leave)) = rt.library {
        // The owner (the thread pointer, 0 when free) and how deep it is.
        let words = data.add_zero(16, 8);
        let (retry, inside, held, done) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        // `mov rax, fs:[0]`, or on Windows the thread's id, `mov rax, gs:[0x48]`.
        let thread_pointer = if win {
            [0x65, 0x48, 0x8B, 0x04, 0x25, 0x48, 0, 0, 0]
        } else {
            [0x64, 0x48, 0x8B, 0x04, 0x25, 0, 0, 0, 0]
        };
        a.bind(enter);
        a.bytes(&thread_pointer);
        a.lea_sect(RCX, Sect::Data, words);
        a.alu_rm(Alu::Cmp, RAX, mem(RCX, 0), 8);
        a.jcc(Cc::E, inside);
        a.bind(retry);
        a.bytes(&thread_pointer);
        a.mov_rr(R10, RAX, 8);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.lea_sect(RCX, Sect::Data, words);
        a.lock_cmpxchg(mem(RCX, 0), R10);
        a.jcc(Cc::E, inside);
        if win {
            a.alu_rr(Alu::Xor, RCX, RCX, 4);
            win_call(a, IMP_SLEEP, |_| {});
        } else {
            a.mov_ri(RAX, 24); // sched_yield
            a.syscall();
        }
        a.jmp(retry);
        a.bind(inside);
        a.alu_mi(Alu::Add, mem(RCX, 8), 1, 8);
        a.ret();

        a.bind(leave);
        a.lea_sect(RCX, Sect::Data, words);
        a.alu_mi(Alu::Sub, mem(RCX, 8), 1, 8);
        a.jcc(Cc::Ne, held);
        if uses.print {
            a.call(flush);
        }
        a.lea_sect(RCX, Sect::Data, words);
        a.store_imm(mem(RCX, 0), 0, 8);
        a.jmp(done);
        a.bind(held);
        a.bind(done);
        a.ret();
    }
    if uses.print {
        // ---- rtFlush ----------------------------------------------------------------------------------
        // Writes what the output buffer holds. Falls through nowhere: it ends in `rtWrite` or a `ret`.
        a.bind(flush);
        {
            let none = a.new_label();
            state(a, R8, 128);
            a.load(RSI, mem(R8, 0), 8);
            a.load(RDX, mem(R8, 8), 8);
            a.test_rr(RSI, RSI, 8);
            a.jcc(Cc::E, none);
            a.test_rr(RDX, RDX, 8);
            a.jcc(Cc::E, none);
            a.store_imm(mem(R8, 8), 0, 8);
            a.mov_ri(RDI, 1);
            a.jmp(rt.write_fd);
            a.bind(none);
            a.ret();
        }

        // ---- rtPrint ----------------------------------------------------------------------------------
        // Buffered standard output: copy into the buffer; when it does not fit, write the buffer out
        // first; text that is bigger than the whole buffer is written directly.
        a.bind(rt.print);
        {
            let (direct, copy, big) = (a.new_label(), a.new_label(), a.new_label());
            state(a, R8, 128);
            a.load(RAX, mem(R8, 0), 8);
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::E, direct);
            a.load(RCX, mem(R8, 8), 8);
            a.mov_ri(R9, PRINT_BUF);
            a.alu_rr(Alu::Sub, R9, RCX, 8);
            a.alu_rr(Alu::Cmp, RDX, R9, 8);
            a.jcc(Cc::Be, copy);
            // Full: write out what is there, then start again.
            a.push(RSI);
            a.push(RDX);
            a.mov_ri(RDI, 1);
            a.mov_rr(RSI, RAX, 8);
            a.mov_rr(RDX, RCX, 8);
            a.call(rt.write_fd);
            a.pop(RDX);
            a.pop(RSI);
            state(a, R8, 128);
            a.store_imm(mem(R8, 8), 0, 8);
            a.load(RAX, mem(R8, 0), 8);
            a.alu_rr(Alu::Xor, RCX, RCX, 4);
            a.mov_ri(R9, PRINT_BUF);
            a.alu_rr(Alu::Cmp, RDX, R9, 8);
            a.jcc(Cc::A, big);
            a.bind(copy);
            a.lea(
                RDI,
                Mem {
                    base: RAX,
                    index: Some((RCX, 1)),
                    disp: 0,
                },
            );
            a.alu_rr(Alu::Add, RCX, RDX, 8);
            a.store(mem(R8, 8), RCX, 8);
            a.mov_rr(RCX, RDX, 8);
            a.rep_movsb();
            a.ret();
            a.bind(direct);
            a.bind(big);
            a.mov_ri(RDI, 1);
            a.jmp(rt.write_fd);
        }
    }

    // ---- rtWrite ----------------------------------------------------------------------------------
    a.bind(rt.write_fd);
    if win {
        // GetStdHandle once, then WriteFile until everything is written. `rbx`, `r12`, `r13` hold the
        // handle, the pointer and the count across the calls; the caller's values are kept on the stack.
        a.push(RBX);
        a.push(R12);
        a.push(R13);
        a.alu_ri(Alu::Sub, RSP, 16, 8); // room for the count `WriteFile` reports
        a.mov_rr(R12, RSI, 8);
        a.mov_rr(R13, RDX, 8);
        let (std_out, have) = (a.new_label(), a.new_label());
        a.alu_ri(Alu::Cmp, RDI, 1, 8);
        a.jcc(Cc::E, std_out);
        a.mov_ri(RCX, -12); // standard error
        a.jmp(have);
        a.bind(std_out);
        a.mov_ri(RCX, -11); // standard output
        a.bind(have);
        win_call(a, IMP_GET_STD_HANDLE, |_| {});
        a.mov_rr(RBX, RAX, 8);
        let (wloop, wdone) = (a.new_label(), a.new_label());
        a.bind(wloop);
        a.test_rr(R13, R13, 8);
        a.jcc(Cc::E, wdone);
        a.mov_rr(RCX, RBX, 8);
        a.mov_rr(RDX, R12, 8);
        a.mov_rr(R8, R13, 4);
        a.lea(R9, mem(RSP, 0));
        win_call(a, IMP_WRITE_FILE, |a| {
            a.store_imm(mem(RSP, 32), 0, 8); // no overlapped I/O
        });
        let failed = a.new_label();
        a.test_rr(RAX, RAX, 4);
        a.jcc(Cc::E, failed);
        a.load(RAX, mem(RSP, 0), 4);
        a.test_rr(RAX, RAX, 4);
        a.jcc(Cc::E, failed);
        a.alu_rr(Alu::Add, R12, RAX, 8);
        a.alu_rr(Alu::Sub, R13, RAX, 8);
        a.jmp(wloop);
        a.bind(failed);
        if uses.print {
            a.alu_ri(Alu::Cmp, RDI, 1, 8);
            a.jcc(Cc::Ne, wdone);
            state(a, RAX, OUT_ERROR);
            a.store_imm(mem(RAX, 0), -3, 8);
        }
        a.bind(wdone);
        a.alu_ri(Alu::Add, RSP, 16, 8);
        a.pop(R13);
        a.pop(R12);
        a.pop(RBX);
        a.ret();
    } else {
        let (wloop, wdone) = (a.new_label(), a.new_label());
        a.bind(wloop);
        a.test_rr(RDX, RDX, 8);
        a.jcc(Cc::E, wdone);
        a.mov_ri(RAX, 1);
        a.syscall();
        a.alu_ri(Alu::Cmp, RAX, -4, 8); // interrupted: try again
        a.jcc(Cc::E, wloop);
        let (failed, block) = (a.new_label(), a.new_label());
        a.alu_ri(Alu::Cmp, RAX, -11, 8); // the descriptor would block (EAGAIN)
        a.jcc(Cc::E, block);
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::Le, failed);
        a.alu_rr(Alu::Add, RSI, RAX, 8);
        a.alu_rr(Alu::Sub, RDX, RAX, 8);
        a.jmp(wloop);
        // poll(&{fd, POLLOUT}, 1, -1), then write again.
        a.bind(block);
        a.push(RDI);
        a.push(RSI);
        a.push(RDX);
        a.mov_ri(RAX, 4 << 32);
        a.alu_rr(Alu::Or, RAX, RDI, 8);
        a.push(RAX);
        a.mov_rr(RDI, RSP, 8);
        a.mov_ri(RSI, 1);
        a.mov_ri(RDX, -1);
        a.mov_ri(RAX, 7);
        a.syscall();
        a.pop(RAX);
        a.pop(RDX);
        a.pop(RSI);
        a.pop(RDI);
        a.jmp(wloop);
        a.bind(failed);
        if uses.print {
            // Keep the first error of standard output (nothing written counts as an I/O error, -5).
            let store = a.new_label();
            a.alu_ri(Alu::Cmp, RDI, 1, 8);
            a.jcc(Cc::Ne, wdone);
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::Ne, store);
            a.mov_ri(RAX, -5);
            a.bind(store);
            state(a, R11, OUT_ERROR);
            a.store(mem(R11, 0), RAX, 8);
        }
        a.bind(wdone);
        a.ret();
    }

    if leak_check || uses.write_u64 || files_at.is_some() {
        // ---- rtWriteU64 ------------------------------------------------------------------------------
        a.bind(rt.write_u64);
        a.push(RBX);
        a.alu_ri(Alu::Sub, RSP, 32, 8);
        a.lea(RBX, mem(RSP, 32));
        a.mov_rr(RAX, RSI, 8);
        a.mov_ri(RCX, 10);
        let digit = a.new_label();
        a.bind(digit);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.div(RCX, 8);
        a.alu_ri(Alu::Add, RDX, 48, 1);
        a.alu_ri(Alu::Sub, RBX, 1, 8);
        a.store(mem(RBX, 0), RDX, 1);
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::Ne, digit);
        a.mov_rr(RSI, RBX, 8);
        a.lea(RDX, mem(RSP, 32));
        a.alu_rr(Alu::Sub, RDX, RBX, 8);
        a.call(rt.write_fd);
        a.alu_ri(Alu::Add, RSP, 32, 8);
        a.pop(RBX);
        a.ret();
    }

    // ---- rtStop -----------------------------------------------------------------------------------
    a.bind(rt.stop);
    a.alu_rr(Alu::Xor, RDX, RDX, 4);
    a.bind(rt.stop_at);
    a.mov_rr(R12, RDI, 8);
    a.mov_rr(R13, RSI, 8);
    a.mov_rr(R14, RDX, 8);
    if uses.print {
        a.call(flush); // what the program printed comes first
    }
    if let Some(files_at) = files_at {
        // `file:line: ` first, when the stop knows where it happened: the file's name is the `rax`-th entry of
        // the table (a length byte, then the name), the line is the low 20 bits of the location.
        let (skip, scan, found) = (a.new_label(), a.new_label(), a.new_label());
        a.test_rr(R14, R14, 8);
        a.jcc(Cc::E, skip);
        a.mov_rr(RAX, R14, 8);
        a.shift_imm(Shift::Shr, RAX, 20, 8);
        a.lea_sect(RSI, Sect::Rodata, files_at);
        a.bind(scan);
        a.alu_ri(Alu::Sub, RAX, 1, 8);
        a.jcc(Cc::E, found);
        a.load_ext(RCX, mem(RSI, 0), 1, false, true);
        a.lea(RSI, mem_idx(RSI, RCX, 1, 1));
        a.jmp(scan);
        a.bind(found);
        a.load_ext(RDX, mem(RSI, 0), 1, false, true);
        a.alu_ri(Alu::Add, RSI, 1, 8);
        a.mov_ri(RDI, 2);
        a.call(rt.write_fd);
        a.mov_ri(RDI, 2);
        a.lea_sect(RSI, Sect::Rodata, msg_colon);
        a.mov_ri(RDX, 1);
        a.call(rt.write_fd);
        a.mov_ri(RDI, 2);
        a.mov_rr(RSI, R14, 8);
        a.alu_ri(Alu::And, RSI, 0xF_FFFF, 8);
        a.call(rt.write_u64);
        a.mov_ri(RDI, 2);
        a.lea_sect(RSI, Sect::Rodata, msg_colsp);
        a.mov_ri(RDX, 2);
        a.call(rt.write_fd);
        a.bind(skip);
    }
    a.mov_ri(RDI, 2);
    a.lea_sect(RSI, Sect::Rodata, msg_stopped);
    a.mov_ri(RDX, 9);
    a.call(rt.write_fd);
    a.mov_ri(RDI, 2);
    a.mov_rr(RSI, R12, 8);
    a.mov_rr(RDX, R13, 8);
    a.call(rt.write_fd);
    a.mov_ri(RDI, 2);
    a.lea_sect(RSI, Sect::Rodata, msg_nl);
    a.mov_ri(RDX, 1);
    a.call(rt.write_fd);
    a.mov_ri(RDI, 1);
    a.call(rt.exit);

    // ---- the fault handler -------------------------------------------------------------------------
    // Linux: `rdi` signal, `rsi` siginfo (the address at +16). Windows: `rcx` the exception pointers;
    // anything but a guard page hit, a stack overflow or an access violation is passed on.
    {
        let (check, overflow, invalid) = (a.new_label(), a.new_label(), a.new_label());
        let grow = a.new_label();
        a.bind(fault);
        if win {
            let pass = a.new_label();
            a.load(RAX, mem(RCX, 0), 8);
            a.load(RDX, mem(RAX, 0), 4);
            a.alu_ri(Alu::Cmp, RDX, 0x8000_0001u32 as i32, 4); // guard page violation
            a.jcc(Cc::E, grow);
            a.alu_ri(Alu::Cmp, RDX, 0xC000_00FDu32 as i32, 4); // stack overflow
            a.jcc(Cc::E, overflow);
            a.alu_ri(Alu::Cmp, RDX, 0xC000_0005u32 as i32, 4); // access violation
            a.jcc(Cc::E, check);
            a.bind(pass);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.ret();
            // Our stack's guard page: commit the next chunk below, put the guard further down, and
            // go on. When the reservation is used up (or the commit fails), that is an overflow.
            a.bind(grow);
            state(a, R8, 152);
            a.load(RCX, mem(R8, 0), 8);
            a.test_rr(RCX, RCX, 8);
            a.jcc(Cc::E, pass); // not ours
            state(a, R9, 144);
            a.load(RAX, mem(R9, 0), 8);
            a.lea(RDX, mem(RCX, -(COMMIT_WIN as i32)));
            a.alu_rr(Alu::Cmp, RDX, RAX, 8);
            a.jcc(Cc::B, overflow);
            a.mov_rr(RCX, RDX, 8);
            a.mov_ri(RDX, COMMIT_WIN);
            a.mov_ri(R8, 0x1000);
            a.mov_ri(R9, 4);
            win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::E, overflow);
            state(a, R8, 152);
            a.store(mem(R8, 0), RAX, 8);
            a.lea(RCX, mem(RAX, GUARD_WIN as i32));
            a.mov_ri(RDX, 4096);
            a.mov_ri(R8, 0x104);
            state(a, R9, 160);
            win_call(a, IMP_VIRTUAL_PROTECT, |_| {});
            a.mov_ri(RAX, -1); // EXCEPTION_CONTINUE_EXECUTION
            a.ret();
            a.bind(check);
            a.load(RAX, mem(RAX, 0x28), 8);
        } else {
            a.load(RAX, mem(RSI, 16), 8);
            // A task's stack and a thread's are not the one below: an address near the stack pointer of the
            // faulting code (`ucontext` in `rdx`) is the end of whichever stack it was running on.
            a.load(R8, mem(RDX, UCONTEXT_SP), 8);
            a.mov_rr(RCX, RAX, 8);
            a.alu_rr(Alu::Sub, RCX, R8, 8);
            a.alu_ri(Alu::Add, RCX, SLACK, 8);
            a.alu_ri(Alu::Cmp, RCX, 2 * SLACK, 8);
            a.jcc(Cc::B, overflow);
            a.bind(check);
        }
        state(a, R8, 144);
        a.load(RCX, mem(R8, 0), 8);
        a.test_rr(RCX, RCX, 8);
        a.jcc(Cc::E, invalid);
        a.alu_rr(Alu::Sub, RAX, RCX, 8);
        a.alu_ri(Alu::Add, RAX, SLACK, 8);
        let end = if win { STACK_WIN } else { GUARD_LINUX };
        a.mov_ri(RDX, SLACK as i64 + end);
        a.alu_rr(Alu::Cmp, RAX, RDX, 8);
        a.jcc(Cc::B, overflow);
        a.bind(invalid);
        a.lea_sect(RDI, Sect::Rodata, msg_invalid);
        a.mov_ri(RSI, 21);
        a.call(rt.stop);
        a.bind(overflow);
        a.lea_sect(RDI, Sect::Rodata, msg_overflow);
        a.mov_ri(RSI, 14);
        a.call(rt.stop);
    }

    // The entry points of the shared routines. One thread (no `rtThreadStart` yet, the flag at 176 is 0): a jump
    // to the routine, the whole cost. Several: a spin lock (a `lock cmpxchg` on the word at 184 with `pause`) held
    // for the routine, one lock for the heap and the output buffer, since both are short. Per-worker free lists
    // would remove the contention; that is an optimisation for when a benchmark shows it. The routines keep
    // `rbx`, `rbp` and `r12` to `r15`, and the wrappers touch only `rax`, `r10` and `r11`, so every argument
    // register reaches the routine as it was.
    let (alloc_mt, free_mt) = (a.new_label(), a.new_label());
    for (used, outer, inner, fast) in [
        (uses.print, rt.print_x, rt.print, None),
        (alloc_used, rt.alloc_x, rt.alloc, mt.then_some(alloc_mt)),
        (free_used, rt.free_x, rt.free, mt.then_some(free_mt)),
        (uses.realloc, rt.realloc_x, rt.realloc, None),
    ] {
        if !used {
            continue;
        }
        let locked = a.new_label();
        a.bind(outer);
        state(a, R11, 176);
        a.alu_mi(Alu::Cmp, mem(R11, 0), 0, 8);
        a.jcc(Cc::Ne, fast.unwrap_or(locked));
        a.jmp(inner);
        a.bind(locked);
        a.call(lock_l);
        a.call(inner);
        state(a, R11, 176);
        a.store_imm(mem(R11, 8), 0, 8);
        a.ret();
    }
    // The lock: test and test-and-set, waiting with plain reads of the word (the cache line stays shared) and
    // trying the `lock cmpxchg` only when it reads free, so waiting threads do not bounce the line between cores.
    // Touches only `rax`, `r10` and `r11`.
    {
        let (spin, try_lock) = (a.new_label(), a.new_label());
        a.bind(lock_l);
        state(a, R11, 176);
        a.mov_ri(R10, 1);
        a.bind(spin);
        a.alu_mi(Alu::Cmp, mem(R11, 8), 0, 8);
        a.jcc(Cc::E, try_lock);
        a.byte(0xF3); // pause
        a.byte(0x90);
        a.jmp(spin);
        a.bind(try_lock);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.lock_cmpxchg(mem(R11, 8), R10);
        a.jcc(Cc::Ne, spin);
        a.ret();
    }
    if mt {
        let c_threads = uses.c_threads.is_some();
        let thread_block = |a: &mut Asm| load_thread_block(a, c_threads);
        let unlock = |a: &mut Asm| {
            state(a, R11, 176);
            a.store_imm(mem(R11, 8), 0, 8);
        };
        // ---- rtAlloc with several threads: a block of the thread's own cache, else the shared heap ---------
        if alloc_used {
            let (slow, big, classed, zero) =
                (a.new_label(), a.new_label(), a.new_label(), a.new_label());
            a.bind(alloc_mt);
            a.alu_ri(Alu::Cmp, RDI, REGION_MAX, 8);
            a.jcc(Cc::A, slow);
            emit_class(a, R9, big, classed);
            a.bind(classed);
            thread_block(a);
            a.mov_rr(RAX, R9, 8);
            a.shift_imm(Shift::Shl, RAX, 5, 8);
            a.lea(R8, mem_idx(R10, RAX, 1, 32));
            a.load(RDX, mem(R8, 0), 8);
            a.test_rr(RDX, RDX, 8);
            a.jcc(Cc::E, slow);
            a.load(RCX, mem(RDX, 0), 8);
            a.store(mem(R8, 0), RCX, 8);
            a.alu_mi(Alu::Sub, mem(R8, 8), 1, 8);
            a.alu_mi(Alu::Add, mem(R10, 8), 1, 8);
            a.load(RCX, mem(R8, 16), 8);
            a.mov_rr(RAX, RDX, 8);
            a.bind(zero);
            a.store_imm(mem(RDX, 0), 0, 8);
            a.store_imm(mem(RDX, 8), 0, 8);
            a.alu_ri(Alu::Add, RDX, 16, 8);
            a.alu_ri(Alu::Sub, RCX, 16, 8);
            a.jcc(Cc::Ne, zero);
            a.ret();
            a.bind(slow);
            a.call(lock_l);
            a.call(rt.alloc);
            unlock(a);
            a.ret();
        }
        // ---- rtFree with several threads: onto the thread's own cache ---------------------------------------
        if free_used {
            let (slow, done) = (a.new_label(), a.new_label());
            a.bind(free_mt);
            a.test_rr(RDI, RDI, 8);
            a.jcc(Cc::E, done);
            state(a, R11, 0);
            a.load(RDX, mem(R11, 0), 8); // the region's base
            a.mov_rr(RAX, RDI, 8);
            a.alu_rr(Alu::Sub, RAX, RDX, 8);
            a.alu_rm(Alu::Cmp, RAX, mem(R11, 8), 8);
            a.jcc(Cc::Ae, slow);
            a.shift_imm(Shift::Shr, RAX, 16, 8);
            a.alu_rr(Alu::Add, RAX, RDX, 8);
            a.load_ext(RAX, mem(RAX, SPAN_TABLE), 1, false, true); // the class
            a.shift_imm(Shift::Shl, RAX, 5, 8);
            thread_block(a);
            a.lea(R8, mem_idx(R10, RAX, 1, 32));
            a.load(RCX, mem(R8, 8), 8);
            a.load(R9, mem(R8, 0), 8);
            a.store(mem(RDI, 0), R9, 8);
            a.store(mem(R8, 0), RDI, 8);
            a.alu_ri(Alu::Add, RCX, 1, 8);
            a.store(mem(R8, 8), RCX, 8);
            a.load(R9, mem_idx(RDX, RAX, 1, 24), 8); // the class's block size
            a.store(mem(R8, 16), R9, 8);
            a.alu_mi(Alu::Sub, mem(R10, 8), 1, 8);
            a.alu_ri(Alu::Cmp, RCX, CACHE_LIMIT, 8);
            a.jcc(Cc::B, done);
            a.mov_rr(R9, RAX, 8);
            a.call(flush_some);
            a.bind(done);
            a.ret();
            a.bind(slow);
            a.call(lock_l);
            a.call(rt.free);
            unlock(a);
            a.ret();
        }
        // flush_some(r8 = the thread's entry for a class, r9 = that class's offset in the shared table): moves
        // `CACHE_FLUSH` cached blocks to the shared list.
        {
            let lp = a.new_label();
            a.bind(flush_some);
            a.push(R8);
            a.push(R9);
            a.call(lock_l);
            a.pop(R9);
            a.pop(R8);
            state(a, R11, 0);
            a.load(RDX, mem(R11, 0), 8);
            a.alu_rr(Alu::Add, RDX, R9, 8);
            a.mov_ri(RCX, i64::from(CACHE_FLUSH));
            a.bind(lp);
            a.load(RAX, mem(R8, 0), 8);
            a.load(RSI, mem(RAX, 0), 8);
            a.store(mem(R8, 0), RSI, 8);
            a.load(RDI, mem(RDX, 0), 8);
            a.store(mem(RAX, 0), RDI, 8);
            a.store(mem(RDX, 0), RAX, 8);
            a.alu_ri(Alu::Sub, RCX, 1, 8);
            a.jcc(Cc::Ne, lp);
            a.alu_mi(Alu::Sub, mem(R8, 8), CACHE_FLUSH, 8);
            unlock(a);
            a.ret();
        }
        // flush_all: the thread's whole cache goes back to the shared lists and its count of live blocks is added
        // to the shared one (a thread's end, and the leak check for the main thread).
        {
            let (cls, next, pop, done) =
                (a.new_label(), a.new_label(), a.new_label(), a.new_label());
            a.bind(flush_all);
            a.call(lock_l);
            thread_block(a);
            a.load(RAX, mem(R10, 8), 8);
            a.store_imm(mem(R10, 8), 0, 8);
            state(a, R9, 112);
            a.load(RDI, mem(R9, 0), 8);
            a.alu_rr(Alu::Add, RDI, RAX, 8);
            a.store(mem(R9, 0), RDI, 8);
            state(a, R11, 0);
            a.load(R9, mem(R11, 0), 8);
            a.test_rr(R9, R9, 8);
            a.jcc(Cc::E, done);
            a.lea(R8, mem(R10, 32));
            a.mov_ri(RCX, 64);
            a.bind(cls);
            a.load(RAX, mem(R8, 0), 8);
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::E, next);
            a.bind(pop);
            a.load(RSI, mem(RAX, 0), 8);
            a.load(RDI, mem(R9, 0), 8);
            a.store(mem(RAX, 0), RDI, 8);
            a.store(mem(R9, 0), RAX, 8);
            a.mov_rr(RAX, RSI, 8);
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::Ne, pop);
            a.store_imm(mem(R8, 0), 0, 8);
            a.store_imm(mem(R8, 8), 0, 8);
            a.bind(next);
            a.alu_ri(Alu::Add, R8, 32, 8);
            a.alu_ri(Alu::Add, R9, 32, 8);
            a.alu_ri(Alu::Sub, RCX, 1, 8);
            a.jcc(Cc::Ne, cls);
            a.bind(done);
            unlock(a);
            a.ret();
        }
    }
    if uses.os && rt.library.is_none() {
        // A program that also has `@export` functions takes no library lock: it is one already (see
        // `has_callbacks`).
        a.bind(rt.os[os_index(OsKind::LibraryEnter)]);
        a.bind(rt.os[os_index(OsKind::LibraryLeave)]);
        a.ret();
    }
    if uses.os {
        // callback_leave(): a thread that C made may end without a word, so it keeps no cached blocks.
        a.bind(rt.os[os_index(OsKind::CallbackLeave)]);
        if let Some(word) = main_fs {
            let main_thread = a.new_label();
            a.bytes(&[0x64, 0x48, 0x8B, 0x04, 0x25, 0, 0, 0, 0]); // mov rax, fs:[0]
            a.lea_sect(RCX, Sect::Data, word);
            a.alu_rm(Alu::Cmp, RAX, mem(RCX, 0), 8);
            a.jcc(Cc::E, main_thread);
            a.jmp(flush_all);
            a.bind(main_thread);
        }
        a.ret();
    }
    let oom = a.new_label();
    if alloc_used {
        // ---- out of memory -----------------------------------------------------------------------------
        a.bind(oom);
        a.lea_sect(RDI, Sect::Rodata, msg_oom);
        a.mov_ri(RSI, 13);
        a.call(rt.stop);

        // ---- rtAlloc ----------------------------------------------------------------------------------
        a.bind(rt.alloc);
        a.push(RBX);
        a.push(R12);
        a.lea(RBX, mem(RDI, 16)); // header plus payload
        let (large, have, size_loop, fresh, retry, carve, out) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        if !win {
            emit_region_alloc(a, large, oom, uses.state);
        }
        if win {
            a.alu_ri(Alu::Cmp, RBX, SMALL_MAX, 8);
            a.jcc(Cc::A, large);
            a.alu_rr(Alu::Xor, R12, R12, 4); // class
            a.mov_ri(RAX, 32); // block size of that class
            a.bind(size_loop);
            a.alu_rr(Alu::Cmp, RAX, RBX, 8);
            a.jcc(Cc::Ae, have);
            a.alu_rr(Alu::Add, RAX, RAX, 8);
            a.alu_ri(Alu::Add, R12, 1, 8);
            a.jmp(size_loop);
            a.bind(have);
            state(a, RSI, 0);
            a.mov_rr(RCX, R12, 8);
            a.shift_imm(Shift::Shl, RCX, 3, 8);
            a.alu_rr(Alu::Add, RSI, RCX, 8);
            a.load(RDX, mem(RSI, 0), 8); // head of this class's free list
            a.test_rr(RDX, RDX, 8);
            a.jcc(Cc::E, fresh);
            // Reuse: unlink, then clear the payload.
            a.load(RCX, mem(RDX, 16), 8);
            a.store(mem(RSI, 0), RCX, 8);
            a.lea(RDI, mem(RDX, 16));
            a.lea(RCX, mem(RAX, -16));
            a.mov_rr(RBX, RDX, 8);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.rep_stosb();
            a.mov_rr(RDX, RBX, 8);
            a.jmp(out);
            // Fresh: carve from the current chunk (already zero), asking for a new chunk when it is used up.
            a.bind(fresh);
            state(a, RSI, 96);
            a.bind(retry);
            a.load(RDX, mem(RSI, 0), 8);
            a.mov_rr(RCX, RDX, 8);
            a.alu_rr(Alu::Add, RCX, RAX, 8);
            a.alu_rm(Alu::Cmp, RCX, mem(RSI, 8), 8);
            a.jcc(Cc::Be, carve);
            a.push(RAX);
            a.push(RSI);
            emit_mmap(a, CHUNK, win);
            a.mov_rr(RDX, RAX, 8);
            a.pop(RSI);
            a.pop(RAX);
            map_failed(a, RDX, oom, win);
            if uses.state {
                emit_retire_chunk(a, win);
            }
            a.store(mem(RSI, 0), RDX, 8);
            a.lea(RCX, mem(RDX, 0));
            a.mov_ri(RDI, CHUNK);
            a.alu_rr(Alu::Add, RCX, RDI, 8);
            a.store(mem(RSI, 8), RCX, 8);
            a.jmp(retry);
            a.bind(carve);
            a.store(mem(RSI, 0), RCX, 8);
            a.store(mem(RDX, 0), R12, 8); // header: the class
            a.jmp(out);
        }
        // Large: its own mapping, rounded to whole pages; the header keeps the length.
        a.bind(large);
        a.lea(RSI, mem(RBX, 4095));
        a.alu_ri(Alu::And, RSI, -4096, 8);
        if !win {
            // From 2 MiB up the mapping is a whole number of 2 MiB pages, so the kernel can back it
            // with huge pages from its first byte (it aligns such mappings itself).
            let small = a.new_label();
            a.alu_ri(Alu::Cmp, RSI, HUGE_MIN, 8);
            a.jcc(Cc::B, small);
            a.alu_ri(Alu::Add, RSI, (2 << 20) - 1, 8);
            a.alu_ri(Alu::And, RSI, -(2 << 20), 8);
            a.bind(small);
        }
        a.mov_rr(R12, RSI, 8);
        // The block freed last, if it is big enough and not more than twice as big, is reused (cleared)
        // instead of a new mapping with its page faults.
        let mapnew = a.new_label();
        state(a, RDX, 120);
        a.load(RCX, mem(RDX, 0), 8);
        a.test_rr(RCX, RCX, 8);
        a.jcc(Cc::E, mapnew);
        a.load(RAX, mem(RCX, 8), 8);
        a.alu_rr(Alu::Cmp, RAX, RSI, 8);
        a.jcc(Cc::B, mapnew);
        a.lea(RDI, mem(RSI, 0));
        a.alu_rr(Alu::Add, RDI, RDI, 8);
        a.alu_rr(Alu::Cmp, RAX, RDI, 8);
        a.jcc(Cc::A, mapnew);
        a.store_imm(mem(RDX, 0), 0, 8);
        a.mov_rr(RBX, RCX, 8);
        a.lea(RDI, mem(RCX, 16));
        a.lea(RCX, mem(RAX, -16));
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.rep_stosb();
        a.mov_rr(RDX, RBX, 8);
        a.jmp(out);
        a.bind(mapnew);
        if win {
            // Reserve eight times the length, commit the length; the header word 0 keeps the reserved
            // bytes above the class byte, word 1 the committed length.
            let plain = a.new_label();
            a.alu_ri(Alu::Cmp, R12, RESERVE_MIN, 8);
            a.jcc(Cc::B, plain);
            a.alu_rr(Alu::Xor, RCX, RCX, 4);
            a.mov_rr(RDX, R12, 8);
            a.shift_imm(Shift::Shl, RDX, 3, 8);
            a.mov_ri(R8, 0x2000); // reserve
            a.mov_ri(R9, 4);
            win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::E, plain); // no room to reserve: an ordinary mapping
            a.mov_rr(RBX, RAX, 8);
            a.mov_rr(RCX, RBX, 8);
            a.mov_rr(RDX, R12, 8);
            a.mov_ri(R8, 0x1000); // commit
            a.mov_ri(R9, 4);
            win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::E, oom);
            a.mov_rr(RDX, RBX, 8);
            a.mov_rr(RAX, R12, 8);
            a.shift_imm(Shift::Shl, RAX, 11, 8);
            a.alu_ri(Alu::Or, RAX, LARGE_CLASS, 8);
            a.store(mem(RDX, 0), RAX, 8);
            a.store(mem(RDX, 8), R12, 8);
            a.jmp(out);
            a.bind(plain);
        }
        a.mov_rr(RSI, R12, 8);
        emit_mmap_reg(a, RSI, win);
        a.mov_rr(RDX, RAX, 8);
        map_failed(a, RDX, oom, win);
        if !win {
            advise_huge(a, RDX, R12);
        }
        a.store_imm(mem(RDX, 0), LARGE_CLASS, 8);
        a.store(mem(RDX, 8), R12, 8);
        a.bind(out);
        a.lea(RAX, mem(RDX, 16));
        state(a, RSI, 112);
        a.alu_mi(Alu::Add, mem(RSI, 0), 1, 8);
        a.pop(R12);
        a.pop(RBX);
        a.ret();
    }

    if uses.os {
        emit_os(
            a,
            &rt,
            win,
            flush,
            uses.print,
            alloc_used && free_used,
            mt.then_some((main_tb as usize, flush_all)),
            uses.c_threads,
            uses.io,
        );
    }

    if uses.ctx {
        // ---- rtCtxSwitch / rtCtxInit --------------------------------------------------------------
        // A saved context is a stack pointer with six registers above it, then the return address:
        // r15, r14, r13, r12, rbp, rbx, ret.
        a.bind(rt.ctx_switch);
        for r in [RBX, RBP, R12, R13, R14, R15] {
            a.push(r);
        }
        // Windows: the thread block's words about the stack belong to the context, so the system grows
        // the stack that is running: StackBase, StackLimit, DeallocationStack and the guarantee.
        if win {
            for at in TEB_STACK {
                a.bytes(&[0x65, 0xFF, 0x34, 0x25]); // push qword gs:[at]
                a.bytes(&at.to_le_bytes());
            }
        }
        a.store(mem(RDI, 0), RSP, 8);
        a.mov_rr(RSP, RSI, 8);
        if win {
            a.pop(RAX);
            a.bytes(&[0x65, 0x89, 0x04, 0x25]); // mov gs:[at], eax: the guarantee is 32 bits
            a.bytes(&TEB_STACK[3].to_le_bytes());
            for at in TEB_STACK[..3].iter().rev() {
                a.bytes(&[0x65, 0x8F, 0x04, 0x25]); // pop qword gs:[at]
                a.bytes(&at.to_le_bytes());
            }
        }
        for r in [R15, R14, R13, R12, RBP, RBX] {
            a.pop(r);
        }
        a.ret();

        let tramp = a.new_label();
        a.bind(rt.ctx_init);
        a.mov_rr(RAX, RDI, 8);
        a.alu_rr(Alu::Add, RAX, RSI, 8);
        if win {
            // The word 16 bytes below the top: the lowest committed address of a stack that grows, with
            // the low bit set while it has no guard page yet. Anything else: committed down to `base`.
            let (whole, known) = (a.new_label(), a.new_label());
            a.alu_ri(Alu::Sub, RAX, 16, 8);
            a.load(R9, mem(RAX, 0), 8);
            a.mov_rr(R8, R9, 8);
            a.alu_ri(Alu::And, R8, 4094, 8);
            a.jcc(Cc::Ne, whole);
            a.alu_rr(Alu::Cmp, R9, RDI, 8);
            a.jcc(Cc::Be, whole);
            a.alu_rr(Alu::Cmp, R9, RAX, 8);
            a.jcc(Cc::Ae, whole);
            a.mov_rr(R8, R9, 8);
            a.alu_ri(Alu::And, R8, 1, 8);
            a.jcc(Cc::E, known);
            a.alu_ri(Alu::Sub, R9, 1, 8);
            a.store(mem(RAX, 0), R9, 8);
            for r in [RAX, RCX, RDX, R9] {
                a.push(r);
            }
            a.lea(RCX, mem(R9, -4096));
            a.mov_ri(RDX, 4096);
            a.mov_ri(R8, 0x104); // read and write, guard page
            state(a, R9, 160);
            win_call(a, IMP_VIRTUAL_PROTECT, |_| {});
            for r in [R9, RDX, RCX, RAX] {
                a.pop(r);
            }
            a.jmp(known);
            a.bind(whole);
            a.mov_rr(R9, RDI, 8);
            a.bind(known);
            // StackBase, StackLimit, DeallocationStack and the guarantee, below the six registers.
            a.lea(R8, mem(RDI, 0));
            a.alu_rr(Alu::Add, R8, RSI, 8);
            a.store(mem(RAX, -64), R8, 8);
            a.store(mem(RAX, -72), R9, 8);
            a.lea(R8, mem(RDI, -STACK_BELOW));
            a.store(mem(RAX, -80), R8, 8);
            a.store_imm(mem(RAX, -88), STACK_BELOW, 8);
        }
        a.alu_ri(Alu::And, RAX, -16, 8);
        a.lea_label(R8, tramp);
        a.store(mem(RAX, -8), R8, 8);
        a.store(mem(RAX, -16), RCX, 8); // rbx: the environment
        a.store_imm(mem(RAX, -24), 0, 8); // rbp: 0 ends frame chains
        a.store(mem(RAX, -32), RDX, 8); // r12: the code
        a.alu_ri(Alu::Sub, RAX, if win { 88 } else { 56 }, 8);
        a.ret();
        // The first switch into a context returns here with the stack 16-byte aligned.
        a.bind(tramp);
        a.mov_rr(RDI, RBX, 8);
        a.call_reg(R12);
        a.ud2();
    }

    if free_used {
        // ---- rtFree -----------------------------------------------------------------------------------
        a.bind(rt.free);
        let (fdone, flarge) = (a.new_label(), a.new_label());
        a.test_rr(RDI, RDI, 8);
        a.jcc(Cc::E, fdone);
        if win {
            a.lea(RDX, mem(RDI, -16));
            a.load(RAX, mem(RDX, 0), 8);
            a.extend_rr(RAX, RAX, 1, false, false); // the class byte
            state(a, RSI, 112);
            a.alu_mi(Alu::Sub, mem(RSI, 0), 1, 8);
            a.alu_ri(Alu::Cmp, RAX, LARGE_CLASS, 8);
            a.jcc(Cc::E, flarge);
            a.shift_imm(Shift::Shl, RAX, 3, 8);
            state(a, RSI, 0);
            a.alu_rr(Alu::Add, RSI, RAX, 8);
            a.load(RCX, mem(RSI, 0), 8);
            a.store(mem(RDX, 16), RCX, 8);
            a.store(mem(RSI, 0), RDX, 8);
        } else {
            // A block inside the region: its span's class says which free list takes it back.
            let outside = a.new_label();
            state(a, RSI, 0);
            a.load(RDX, mem(RSI, 0), 8);
            a.mov_rr(RAX, RDI, 8);
            a.alu_rr(Alu::Sub, RAX, RDX, 8);
            a.alu_rm(Alu::Cmp, RAX, mem(RSI, 8), 8);
            a.jcc(Cc::Ae, outside);
            a.shift_imm(Shift::Shr, RAX, 16, 8);
            a.alu_rr(Alu::Add, RAX, RDX, 8);
            a.load_ext(RAX, mem(RAX, SPAN_TABLE), 1, false, true);
            a.shift_imm(Shift::Shl, RAX, 5, 8);
            a.alu_rr(Alu::Add, RAX, RDX, 8);
            a.load(RCX, mem(RAX, 0), 8);
            a.store(mem(RDI, 0), RCX, 8);
            a.store(mem(RAX, 0), RDI, 8);
            state(a, RSI, 112);
            a.alu_mi(Alu::Sub, mem(RSI, 0), 1, 8);
            a.ret();
            a.bind(outside);
            a.lea(RDX, mem(RDI, -16));
            state(a, RSI, 112);
            a.alu_mi(Alu::Sub, mem(RSI, 0), 1, 8);
            a.jmp(flarge);
        }
        a.bind(fdone);
        a.ret();
        a.bind(flarge);
        // Keep one large block for the next large allocation; unmap when the slot is taken.
        let unmap = a.new_label();
        state(a, RSI, 120);
        a.load(RCX, mem(RSI, 0), 8);
        a.test_rr(RCX, RCX, 8);
        a.jcc(Cc::Ne, unmap);
        a.store(mem(RSI, 0), RDX, 8);
        a.ret();
        a.bind(unmap);
        if win {
            a.mov_rr(RCX, RDX, 8);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_ri(R8, 0x8000); // release
            win_call(a, IMP_VIRTUAL_FREE, |_| {});
        } else {
            a.load(RSI, mem(RDX, 8), 8);
            a.mov_rr(RDI, RDX, 8);
            a.mov_ri(RAX, 11);
            a.syscall();
        }
        a.ret();
    }

    if uses.realloc {
        // ---- rtRealloc --------------------------------------------------------------------------------
        // A large block moves with `mremap` (Linux): the kernel moves the pages, nothing is copied and the
        // new tail is zero. Anything else gets a new block, the smaller of the two sizes copied, and the
        // old block freed. Windows has no remap: a large block reserves eight times its size and commits
        // pages as it grows, which is the same in-place growth.
        a.bind(rt.realloc);
        let (generic, rdone) = (a.new_label(), a.new_label());
        a.push(RBX);
        a.push(R12);
        a.push(R13);
        a.mov_rr(RBX, RDI, 8);
        a.mov_rr(R12, RSI, 8);
        a.test_rr(RBX, RBX, 8);
        a.jcc(Cc::E, generic);
        if win {
            a.lea(RDX, mem(RBX, -16));
            a.load(RAX, mem(RDX, 0), 8);
            a.extend_rr(RAX, RAX, 1, false, false);
            a.alu_ri(Alu::Cmp, RAX, LARGE_CLASS, 8);
            a.jcc(Cc::Ne, generic);
        } else {
            // A block inside the region is moved by the generic path.
            state(a, RSI, 0);
            a.load(RAX, mem(RSI, 0), 8);
            a.mov_rr(RCX, RBX, 8);
            a.alu_rr(Alu::Sub, RCX, RAX, 8);
            a.alu_rm(Alu::Cmp, RCX, mem(RSI, 8), 8);
            a.jcc(Cc::B, generic);
            a.lea(RDX, mem(RBX, -16));
        }
        if win {
            // Grow in place inside the reservation: commit the new pages, which arrive zeroed.
            a.lea(RCX, mem(R12, 16 + 4095));
            a.alu_ri(Alu::And, RCX, -4096, 8);
            a.load(RSI, mem(RDX, 8), 8); // committed length
            a.alu_rr(Alu::Cmp, RCX, RSI, 8);
            a.jcc(Cc::E, rdone);
            a.jcc(Cc::B, generic); // shrinking copies
            a.load(RAX, mem(RDX, 0), 8);
            a.shift_imm(Shift::Shr, RAX, 8, 8); // reserved bytes, 0 for an ordinary mapping
            a.alu_rr(Alu::Cmp, RCX, RAX, 8);
            a.jcc(Cc::A, generic);
            a.mov_rr(R13, RCX, 8);
            a.lea(RCX, mem(RBX, -16));
            a.alu_rr(Alu::Add, RCX, RSI, 8);
            a.mov_rr(RDX, R13, 8);
            a.alu_rr(Alu::Sub, RDX, RSI, 8);
            a.mov_ri(R8, 0x1000); // commit
            a.mov_ri(R9, 4);
            win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::E, oom);
            a.store(mem(RBX, -8), R13, 8);
            a.jmp(rdone);
        } else {
            // New mapping length: header plus payload, whole pages.
            a.lea(RCX, mem(R12, 16 + 4095));
            a.alu_ri(Alu::And, RCX, -4096, 8);
            a.load(RSI, mem(RDX, 8), 8); // old length
            a.alu_rr(Alu::Cmp, RCX, RSI, 8);
            a.jcc(Cc::E, rdone); // same pages: the block stays
            a.mov_rr(R13, RCX, 8);
            a.mov_rr(RDI, RDX, 8);
            a.mov_rr(RDX, RCX, 8);
            a.mov_ri(R10, 1); // may move
            a.mov_ri(RAX, 25);
            a.syscall();
            a.alu_ri(Alu::Cmp, RAX, -4095, 8);
            a.jcc(Cc::Ae, oom);
            a.store(mem(RAX, 8), R13, 8);
            a.mov_rr(RDX, RAX, 8);
            advise_huge(a, RDX, R13);
            a.lea(RBX, mem(RDX, 16));
            a.jmp(rdone);
        }
        // Generic: allocate, copy what fits, free the old block.
        a.bind(generic);
        a.mov_rr(RDI, R12, 8);
        a.call(rt.alloc);
        a.mov_rr(R13, RAX, 8);
        let rfree = a.new_label();
        a.test_rr(RBX, RBX, 8);
        a.jcc(Cc::E, rfree);
        // Bytes the old block can give: the rest of its class, or its mapping.
        if win {
            a.load(RAX, mem(RBX, -16), 8);
            a.extend_rr(RAX, RAX, 1, false, false);
            let (rclass, rcopy) = (a.new_label(), a.new_label());
            a.alu_ri(Alu::Cmp, RAX, LARGE_CLASS, 8);
            a.jcc(Cc::Ne, rclass);
            a.load(RCX, mem(RBX, -8), 8);
            a.jmp(rcopy);
            a.bind(rclass);
            a.mov_rr(RCX, RAX, 8);
            a.mov_ri(RAX, 32);
            a.shift_cl(Shift::Shl, RAX, 8);
            a.mov_rr(RCX, RAX, 8);
            a.bind(rcopy);
            a.alu_ri(Alu::Sub, RCX, 16, 8);
        } else {
            // What the old block holds: its class's block size, or its mapping less the header.
            let (rlarge, rcap) = (a.new_label(), a.new_label());
            state(a, RSI, 0);
            a.load(RAX, mem(RSI, 0), 8);
            a.mov_rr(RCX, RBX, 8);
            a.alu_rr(Alu::Sub, RCX, RAX, 8);
            a.alu_rm(Alu::Cmp, RCX, mem(RSI, 8), 8);
            a.jcc(Cc::Ae, rlarge);
            a.shift_imm(Shift::Shr, RCX, 16, 8);
            a.alu_rr(Alu::Add, RCX, RAX, 8);
            a.load_ext(RCX, mem(RCX, SPAN_TABLE), 1, false, true);
            a.shift_imm(Shift::Shl, RCX, 5, 8);
            a.alu_rr(Alu::Add, RCX, RAX, 8);
            a.load(RCX, mem(RCX, 24), 8);
            a.jmp(rcap);
            a.bind(rlarge);
            a.load(RCX, mem(RBX, -8), 8);
            a.alu_ri(Alu::Sub, RCX, 16, 8);
            a.bind(rcap);
        }
        a.alu_rr(Alu::Cmp, RCX, R12, 8);
        let keep = a.new_label();
        a.jcc(Cc::Be, keep);
        a.mov_rr(RCX, R12, 8);
        a.bind(keep);
        a.mov_rr(RDI, R13, 8);
        a.mov_rr(RSI, RBX, 8);
        a.rep_movsb();
        a.mov_rr(RDI, RBX, 8);
        a.call(rt.free);
        a.bind(rfree);
        a.mov_rr(RBX, R13, 8);
        a.bind(rdone);
        a.mov_rr(RAX, RBX, 8);
        a.pop(R13);
        a.pop(R12);
        a.pop(RBX);
        a.ret();
    }
    rt
}

/// Windows, when the program reads the state: the chunk being left (`rsi` points at its bump position, the word after
/// is its end) gets an entry in the chunk table: its base and where carving stopped, so that `core/trim.pel` can tell a
/// chunk whose every block is free. The table is taken from the system the first time. `rax`, `rdx`, `rsi`, `rbx` and
/// `r12` are kept; `rcx`, `rdi` and `r8` to `r11` are lost.
fn emit_retire_chunk(a: &mut Asm, win: bool) {
    let (done, have) = (a.new_label(), a.new_label());
    a.load(R8, mem(RSI, 8), 8); // the end of the chunk being left, 0 for the first chunk
    a.test_rr(R8, R8, 8);
    a.jcc(Cc::E, done);
    state(a, R9, CHUNK_TABLE);
    a.load(R10, mem(R9, 0), 8);
    a.test_rr(R10, R10, 8);
    a.jcc(Cc::Ne, have);
    a.push(RAX);
    a.push(RDX);
    a.push(RSI);
    emit_mmap(a, 4096 * 16, win); // 4096 entries of room, 4095 used
    a.mov_rr(R10, RAX, 8);
    a.pop(RSI);
    a.pop(RDX);
    a.pop(RAX);
    a.test_rr(R10, R10, 8);
    a.jcc(Cc::E, done);
    state(a, R9, CHUNK_TABLE);
    a.store(mem(R9, 0), R10, 8);
    a.bind(have);
    a.load(RCX, mem(R9, 8), 8); // the count
    a.alu_ri(Alu::Cmp, RCX, CHUNK_TABLE_ENTRIES, 8);
    a.jcc(Cc::Ae, done);
    a.mov_rr(RDI, RCX, 8);
    a.shift_imm(Shift::Shl, RDI, 4, 8);
    a.alu_rr(Alu::Add, RDI, R10, 8); // this entry
    a.load(R8, mem(RSI, 8), 8);
    a.alu_ri(Alu::Sub, R8, CHUNK_BYTES as i32, 8); // the base of the chunk being left
    a.store(mem(RDI, 0), R8, 8);
    a.load(R8, mem(RSI, 0), 8); // where carving stopped
    a.store(mem(RDI, 8), R8, 8);
    a.alu_ri(Alu::Add, RCX, 1, 8);
    a.store(mem(R9, 8), RCX, 8);
    a.bind(done);
}

/// Takes `len` bytes of fresh zeroed memory (`mmap` on Linux, `VirtualAlloc` on Windows): the address
/// in `rax`, or an error value that [`map_failed`] recognises.
fn emit_mmap(a: &mut Asm, len: i64, win: bool) {
    a.mov_ri(RSI, len);
    emit_mmap_reg(a, RSI, win);
}

/// The same with the length already in `rsi`.
fn emit_mmap_reg(a: &mut Asm, len: Reg, win: bool) {
    debug_assert_eq!(len, RSI);
    if win {
        a.alu_rr(Alu::Xor, RCX, RCX, 4);
        a.mov_rr(RDX, RSI, 8);
        a.mov_ri(R8, 0x3000); // commit and reserve
        a.mov_ri(R9, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        return;
    }
    a.mov_ri(RAX, 9);
    a.alu_rr(Alu::Xor, RDI, RDI, 4);
    a.mov_ri(RDX, 3);
    a.mov_ri(R10, 0x22);
    a.mov_ri(R8, -1);
    a.alu_rr(Alu::Xor, R9, R9, 4);
    a.syscall();
}

/// Mappings at least this big ask for huge pages: a 40 MB buffer then takes a few page faults instead
/// of ten thousand. Only a hint (the kernel may say no); Linux only.
const HUGE_MIN: i32 = 2 << 20;

/// `madvise(addr, len, MADV_HUGEPAGE)` for a big mapping; `addr` and `len` registers are kept.
fn advise_huge(a: &mut Asm, addr: Reg, len: Reg) {
    let skip = a.new_label();
    a.alu_ri(Alu::Cmp, len, HUGE_MIN, 8);
    a.jcc(Cc::B, skip);
    a.push(addr);
    a.mov_rr(RDI, addr, 8);
    a.mov_rr(RSI, len, 8);
    a.mov_ri(RDX, 14);
    a.mov_ri(RAX, 28);
    a.syscall();
    a.pop(addr);
    a.bind(skip);
}

/// Jumps to `oom` when the mapping call that left its result in `r` failed.
fn map_failed(a: &mut Asm, r: Reg, oom: Label, win: bool) {
    if win {
        a.test_rr(r, r, 8);
        a.jcc(Cc::E, oom);
    } else {
        a.alu_ri(Alu::Cmp, r, -4095, 8);
        a.jcc(Cc::Ae, oom);
    }
}

/// The OS memory calls, in a function of their own: `emit_for` is already a huge
/// frame in debug builds.
#[inline(never)]
/// `threads`: with several threads allowed (Linux), the main thread's block in `.data` and the routine that
/// returns a thread's cache to the shared heap.
/// Windows threads. `thread_start(code = rdi, arg = rsi, stack_top = rdx)` is `CreateThread` on a small routine that
/// moves to the given stack, calls `code(arg)`, and then clears and wakes the word at `stack_top - 8` (the same
/// contract as the Linux call: the word is 1 while the thread lives, and the stack may be freed once it is 0). The
/// waits are `WaitOnAddress` and `WakeByAddress*`, looked up with `GetProcAddress` at the first wait (so an image
/// that never waits does not import them, and a system without them falls back to a short `Sleep` and a re-check).
fn emit_win_threads(a: &mut Asm, rt: &Runtime) {
    let thunk = a.new_label();
    let resolve = a.new_label();
    let failed = a.new_label();
    // ---- thread_start ----------------------------------------------------------------------------------
    a.bind(rt.os[19]);
    state(a, R11, 176);
    a.store_imm(mem(R11, 0), 1, 8); // from now on the heap and the output buffer are locked
    a.alu_ri(Alu::And, RDX, -16, 8);
    a.store_imm(mem(RDX, -8), 1, 8); // the word
    a.store(mem(RDX, -24), RDI, 8); // the code
    a.store(mem(RDX, -32), RSI, 8); // the argument
    a.lea(R9, mem(RDX, -32));
    win_call(a, IMP_CREATE_THREAD, |a| {
        a.alu_rr(Alu::Xor, RCX, RCX, 4);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.lea_label(R8, thunk);
        a.store_imm(mem(RSP, 32), 0, 8);
        state(a, RAX, 160);
        a.store(mem(RSP, 40), RAX, 8);
    });
    a.test_rr(RAX, RAX, 8);
    a.jcc(Cc::E, failed);
    a.mov_rr(RCX, RAX, 8);
    win_call(a, IMP_CLOSE_HANDLE, |_| {});
    a.mov_ri(RAX, 1);
    a.ret();
    a.bind(failed);
    a.mov_ri(RAX, -3);
    a.ret();

    // ---- the routine the new thread starts in: rcx = the block at the top of its stack -----------------
    a.bind(thunk);
    for r in [RBX, RBP, RDI, RSI, R12, R13, R14, R15] {
        a.push(r);
    }
    a.mov_rr(RBX, RSP, 8);
    a.mov_rr(RAX, RCX, 8);
    a.load(RDI, mem(RAX, 0), 8);
    a.load(R12, mem(RAX, 8), 8);
    a.lea(R13, mem(RAX, 24));
    // The thread's two words of its own sit just below the block and are what the TEB points to; the stack
    // starts under them.
    a.lea(RDX, mem(RAX, -16));
    a.store_imm(mem(RDX, 0), 0, 8);
    a.store_imm(mem(RDX, 8), 0, 8);
    a.bytes(&[0x65, 0x48, 0x89, 0x14, 0x25, 0x78, 0x16, 0, 0]); // mov gs:[0x1678], rdx (TlsSlots[63])
    a.mov_rr(RSP, RDX, 8);
    a.alu_rr(Alu::Xor, RBP, RBP, 4);
    a.call_reg(R12);
    a.mov_rr(RSP, RBX, 8);
    a.store_imm(mem(R13, 0), 0, 8);
    let skip = a.new_label();
    state(a, RAX, WAIT_ON_ADDRESS);
    a.load(RAX, mem(RAX, 0), 8);
    a.alu_ri(Alu::Cmp, RAX, 0, 8);
    a.jcc(Cc::Le, skip);
    a.alu_ri(Alu::And, RSP, -16, 8);
    a.alu_ri(Alu::Sub, RSP, 48, 8);
    a.mov_rr(RCX, R13, 8);
    state(a, RAX, WAIT_ON_ADDRESS + 16);
    a.load(RAX, mem(RAX, 0), 8);
    a.call_reg(RAX);
    a.bind(skip);
    a.mov_rr(RSP, RBX, 8);
    for r in [R15, R14, R13, R12, RSI, RDI, RBP, RBX] {
        a.pop(r);
    }
    a.alu_rr(Alu::Xor, RAX, RAX, 4);
    a.ret();

    // ---- resolve: the wait functions into the state, or -1 in the first word -----------------------------
    let (over, names, rfail, rdone) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
    let strs = [
        &b"kernelbase.dll\0"[..],
        b"WaitOnAddress\0",
        b"WakeByAddressSingle\0",
        b"WakeByAddressAll\0",
    ];
    let name_labels: Vec<Label> = strs.iter().map(|_| a.new_label()).collect();
    a.bind(resolve);
    // Called from `futex_wait` with the stack 16-byte aligned before the call: one push and 40 keep it aligned.
    a.push(RBX);
    a.alu_ri(Alu::Sub, RSP, 40, 8);
    a.jmp(over);
    a.bind(names);
    for (l, s) in name_labels.iter().zip(strs) {
        a.bind(*l);
        a.bytes(s);
    }
    a.bind(over);
    a.lea_label(RCX, name_labels[0]);
    a.call_mem_sect(Sect::Idata, super::pe::iat_slot(IMP_LOAD_LIBRARY));
    a.test_rr(RAX, RAX, 8);
    a.jcc(Cc::E, rfail);
    a.mov_rr(RBX, RAX, 8);
    // The wake functions first and `WaitOnAddress` last: the first word is what the other threads test, and a thread
    // that sees it set must find the others set too.
    for (i, l) in name_labels.iter().enumerate().skip(1).rev() {
        a.mov_rr(RCX, RBX, 8);
        a.lea_label(RDX, *l);
        a.call_mem_sect(Sect::Idata, super::pe::iat_slot(IMP_GET_PROC_ADDRESS));
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, rfail);
        state(a, RDX, WAIT_ON_ADDRESS + 8 * (i as u32 - 1));
        a.store(mem(RDX, 0), RAX, 8);
    }
    a.jmp(rdone);
    a.bind(rfail);
    state(a, RDX, WAIT_ON_ADDRESS);
    a.mov_ri(RAX, -1);
    a.store(mem(RDX, 0), RAX, 8);
    a.bind(rdone);
    a.alu_ri(Alu::Add, RSP, 40, 8);
    a.pop(RBX);
    a.ret();

    // ---- futex_wait(address = rdi, expected = rsi, nanoseconds = rdx) -----------------------------------
    let (resolved, poll, inf, ms_ok, wdone) = (
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
        a.new_label(),
    );
    a.bind(rt.os[20]);
    a.push(RBP);
    a.mov_rr(RBP, RSP, 8);
    a.push(R12);
    a.push(R13);
    a.push(R14);
    a.mov_rr(R12, RDI, 8);
    a.mov_rr(R13, RSI, 8);
    a.mov_rr(R14, RDX, 8);
    state(a, RAX, WAIT_ON_ADDRESS);
    a.load(RAX, mem(RAX, 0), 8);
    a.test_rr(RAX, RAX, 8);
    a.jcc(Cc::Ne, resolved);
    a.call(resolve);
    state(a, RAX, WAIT_ON_ADDRESS);
    a.load(RAX, mem(RAX, 0), 8);
    a.bind(resolved);
    a.alu_ri(Alu::Cmp, RAX, -1, 8);
    a.jcc(Cc::E, poll);
    a.test_rr(R14, R14, 8);
    a.jcc(Cc::S, inf);
    a.lea(RAX, mem(R14, 999_999));
    a.alu_rr(Alu::Xor, RDX, RDX, 4);
    a.mov_ri(RCX, 1_000_000);
    a.div(RCX, 8);
    a.mov_ri(RCX, 0xFFFF_FFFE);
    a.alu_rr(Alu::Cmp, RAX, RCX, 8);
    a.jcc(Cc::Be, ms_ok);
    a.mov_rr(RAX, RCX, 8);
    a.jmp(ms_ok);
    a.bind(inf);
    a.mov_ri(RAX, 0xFFFF_FFFF);
    a.bind(ms_ok);
    a.mov_rr(R9, RAX, 8);
    a.alu_ri(Alu::And, RSP, -16, 8);
    a.alu_ri(Alu::Sub, RSP, 48, 8);
    a.store(mem(RSP, 32), R13, 8);
    a.mov_rr(RCX, R12, 8);
    a.lea(RDX, mem(RSP, 32));
    a.mov_ri(R8, 8);
    state(a, RAX, WAIT_ON_ADDRESS);
    a.load(RAX, mem(RAX, 0), 8);
    a.call_reg(RAX);
    a.jmp(wdone);
    // No wait function: look once, sleep a millisecond, and let the caller look again.
    a.bind(poll);
    a.load(RAX, mem(R12, 0), 8);
    a.alu_rr(Alu::Cmp, RAX, R13, 8);
    a.jcc(Cc::Ne, wdone);
    a.mov_ri(RCX, 1);
    win_call(a, IMP_SLEEP, |_| {});
    a.bind(wdone);
    a.lea(RSP, mem(RBP, -24));
    a.pop(R14);
    a.pop(R13);
    a.pop(R12);
    a.pop(RBP);
    a.alu_rr(Alu::Xor, RAX, RAX, 4);
    a.ret();

    // ---- futex_wake(address = rdi, count = rsi) ---------------------------------------------------------
    let (one, go, none) = (a.new_label(), a.new_label(), a.new_label());
    a.bind(rt.os[21]);
    state(a, RAX, WAIT_ON_ADDRESS);
    a.load(RAX, mem(RAX, 0), 8);
    a.alu_ri(Alu::Cmp, RAX, 0, 8);
    a.jcc(Cc::Le, none);
    a.alu_ri(Alu::Cmp, RSI, 1, 8);
    a.jcc(Cc::E, one);
    state(a, RAX, WAIT_ON_ADDRESS + 16);
    a.jmp(go);
    a.bind(one);
    state(a, RAX, WAIT_ON_ADDRESS + 8);
    a.bind(go);
    a.load(RAX, mem(RAX, 0), 8);
    a.mov_rr(RCX, RDI, 8);
    a.push(RBP);
    a.mov_rr(RBP, RSP, 8);
    a.alu_ri(Alu::And, RSP, -16, 8);
    a.alu_ri(Alu::Sub, RSP, 48, 8);
    a.call_reg(RAX);
    a.mov_rr(RSP, RBP, 8);
    a.pop(RBP);
    a.bind(none);
    a.alu_rr(Alu::Xor, RAX, RAX, 4);
    a.ret();
}

/// `thread_start` where the C library makes the threads: `pthread_create` (then `pthread_detach`) on a
/// routine that moves to the stack the caller gave, runs `code(arg)` there, moves back, and then clears the
/// word at the top of that stack and wakes its waiters, as the kernel does for the runtime's own threads.
/// The top of the stack holds, from `stack_top - 48`: the code, the argument, two unused words and, at
/// `stack_top - 8`, the word.
fn emit_c_thread_start(a: &mut Asm, c: CThreads, flush_all: Label, failed: Label) {
    let (start, bad) = (a.new_label(), a.new_label());
    state(a, R11, 176);
    a.store_imm(mem(R11, 0), 1, 8); // from now on the heap and the output buffer are locked
    a.alu_ri(Alu::And, RDX, -16, 8);
    a.store(mem(RDX, -48), RDI, 8);
    a.store(mem(RDX, -40), RSI, 8);
    a.store_imm(mem(RDX, -8), 1, 8);
    a.push(RBP);
    a.mov_rr(RBP, RSP, 8);
    a.alu_ri(Alu::And, RSP, -16, 8);
    a.alu_ri(Alu::Sub, RSP, 16, 8); // the new thread's id
    a.lea(RCX, mem(RDX, -48));
    a.mov_rr(RDI, RSP, 8);
    a.alu_rr(Alu::Xor, RSI, RSI, 4);
    a.lea_label(RDX, start);
    a.call_mem_sect(Sect::Idata, c.create);
    a.test_rr(RAX, RAX, 4);
    a.jcc(Cc::Ne, bad);
    a.load(RDI, mem(RSP, 0), 8);
    a.call_mem_sect(Sect::Idata, c.detach);
    a.mov_rr(RSP, RBP, 8);
    a.pop(RBP);
    a.mov_ri(RAX, 1);
    a.ret();
    a.bind(bad);
    a.mov_rr(RSP, RBP, 8);
    a.pop(RBP);
    a.jmp(failed);

    // start(block = rdi), called by the C library.
    a.bind(start);
    for r in [RBP, RBX, R12, R13, R14, R15] {
        a.push(r);
    }
    a.mov_rr(R12, RSP, 8);
    a.mov_rr(RBX, RDI, 8);
    a.mov_rr(RSP, RDI, 8); // 16-byte aligned: the block is 48 below the aligned top
    a.load(RAX, mem(RBX, 0), 8);
    a.load(RDI, mem(RBX, 8), 8);
    a.call_reg(RAX);
    a.call(flush_all);
    a.mov_rr(RSP, R12, 8);
    // Past this store the stack may be freed.
    a.store_imm(mem(RBX, 40), 0, 8);
    a.lea(RDI, mem(RBX, 40));
    a.mov_ri(RSI, 1); // FUTEX_WAKE
    a.mov_ri(RDX, i64::from(i32::MAX));
    a.mov_ri(RAX, 202);
    a.syscall();
    for r in [R15, R14, R13, R12, RBX, RBP] {
        a.pop(r);
    }
    a.alu_rr(Alu::Xor, RAX, RAX, 4);
    a.ret();
}

#[allow(clippy::too_many_arguments)]
fn emit_os(
    a: &mut Asm,
    rt: &Runtime,
    win: bool,
    flush: Label,
    print: bool,
    heap: bool,
    threads: Option<(usize, Label)>,
    uses_c: Option<CThreads>,
    io: bool,
) {
    let mt = threads.is_some();
    let (main_tb, flush_all) = threads.unwrap_or((0, flush));
    // ---- the OS memory calls ----------------------------------------------
    // Sizes and addresses must be whole pages (else -2). A system error becomes -1 (no memory), -2
    // (invalid argument) or -3. Callers treat every register but the callee-saved ones as lost.
    let (bad, nomem, other) = (a.new_label(), a.new_label(), a.new_label());
    // The shared exits: `bad` returns -2, `os_error` maps the negative errno in `rax` (Linux) and
    // `other` returns -3.
    let os_error = a.new_label();
    let page_size = |a: &mut Asm, r: Reg, bad: Label| {
        // A size: positive and a multiple of 4096.
        a.alu_ri(Alu::Cmp, r, 0, 8);
        a.jcc(Cc::Le, bad);
        a.mov_rr(RAX, r, 8);
        a.alu_ri(Alu::And, RAX, 4095, 8);
        a.jcc(Cc::Ne, bad);
    };
    let page_aligned = |a: &mut Asm, r: Reg, bad: Label| {
        a.mov_rr(RAX, r, 8);
        a.alu_ri(Alu::And, RAX, 4095, 8);
        a.jcc(Cc::Ne, bad);
    };
    // reserve(size)
    a.bind(rt.os[0]);
    page_size(a, RDI, bad);
    if win {
        a.mov_rr(RDX, RDI, 8);
        a.alu_rr(Alu::Xor, RCX, RCX, 4);
        a.mov_ri(R8, 0x2000); // reserve
                              // Read and write, which nothing reserved allows until it is committed: the pages a task's stack
                              // grows into take the protection of the reservation (under wine at least).
        a.mov_ri(R9, 4);
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, nomem);
        a.ret();
    } else {
        a.mov_rr(RSI, RDI, 8);
        a.mov_ri(RAX, 9);
        a.alu_rr(Alu::Xor, RDI, RDI, 4);
        a.alu_rr(Alu::Xor, RDX, RDX, 4); // PROT_NONE
        a.mov_ri(R10, 0x4022); // private, anonymous, no reserve
        a.mov_ri(R8, -1);
        a.alu_rr(Alu::Xor, R9, R9, 4);
        a.syscall();
        a.jmp(os_error);
    }
    // commit(addr, size)
    a.bind(rt.os[1]);
    page_aligned(a, RDI, bad);
    page_size(a, RSI, bad);
    if win {
        a.mov_rr(RCX, RDI, 8);
        a.mov_rr(RDX, RSI, 8);
        a.mov_ri(R8, 0x1000); // commit
        a.mov_ri(R9, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, other);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
    } else {
        a.mov_ri(RDX, 3);
        a.mov_ri(RAX, 10);
        a.syscall();
        a.jmp(os_error);
    }
    // release(addr, size)
    a.bind(rt.os[2]);
    page_aligned(a, RDI, bad);
    page_size(a, RSI, bad);
    if win {
        a.mov_rr(RCX, RDI, 8);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.mov_ri(R8, 0x8000); // release
        win_call(a, IMP_VIRTUAL_FREE, |_| {});
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, other);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
    } else {
        a.mov_ri(RAX, 11);
        a.syscall();
        a.jmp(os_error);
    }
    // remap(addr, old, new)
    a.bind(rt.os[3]);
    page_aligned(a, RDI, bad);
    page_size(a, RSI, bad);
    page_size(a, RDX, bad);
    if win {
        // No kernel remap: a new block, the smaller size copied, the old one released.
        a.push(RBX);
        a.push(R12);
        a.push(R13);
        a.mov_rr(RBX, RDI, 8);
        a.mov_rr(R12, RSI, 8);
        a.mov_rr(R13, RDX, 8);
        a.alu_rr(Alu::Xor, RCX, RCX, 4);
        a.mov_rr(RDX, R13, 8);
        a.mov_ri(R8, 0x3000); // commit and reserve
        a.mov_ri(R9, 4);
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        let fail = a.new_label();
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, fail);
        a.mov_rr(RDI, RAX, 8);
        a.mov_rr(RSI, RBX, 8);
        a.mov_rr(RCX, R12, 8);
        a.alu_rr(Alu::Cmp, RCX, R13, 8);
        let keep = a.new_label();
        a.jcc(Cc::Be, keep);
        a.mov_rr(RCX, R13, 8);
        a.bind(keep);
        a.mov_rr(R12, RAX, 8); // the new block
        a.rep_movsb();
        a.mov_rr(RCX, RBX, 8);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.mov_ri(R8, 0x8000);
        win_call(a, IMP_VIRTUAL_FREE, |_| {});
        a.mov_rr(RAX, R12, 8);
        let done = a.new_label();
        a.jmp(done);
        a.bind(fail);
        a.mov_ri(RAX, -1);
        a.bind(done);
        a.pop(R13);
        a.pop(R12);
        a.pop(RBX);
        a.ret();
    } else {
        a.mov_ri(R10, 1); // may move
        a.mov_ri(RAX, 25);
        a.syscall();
        a.jmp(os_error);
    }
    // advise_nohuge(addr, size)
    a.bind(rt.os[4]);
    page_aligned(a, RDI, bad);
    page_size(a, RSI, bad);
    if win {
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
    } else {
        a.mov_ri(RDX, 15); // MADV_NOHUGEPAGE
        a.mov_ri(RAX, 28);
        a.syscall();
        a.jmp(os_error);
    }
    // advise_huge(addr, size)
    a.bind(rt.os[26]);
    page_aligned(a, RDI, bad);
    page_size(a, RSI, bad);
    if win {
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
    } else {
        a.mov_ri(RDX, 14); // MADV_HUGEPAGE
        a.mov_ri(RAX, 28);
        a.syscall();
        a.jmp(os_error);
    }
    // discard(addr, size): the pages are dead and read as zero afterwards. Linux: `MADV_DONTNEED`. Windows:
    // decommit and commit again.
    a.bind(rt.os[22]);
    page_aligned(a, RDI, bad);
    page_size(a, RSI, bad);
    if win {
        a.mov_rr(RCX, RDI, 8);
        a.mov_rr(RDX, RSI, 8);
        a.mov_ri(R8, 0x4000); // decommit
        win_call(a, IMP_VIRTUAL_FREE, |_| {});
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, other);
        a.mov_rr(RCX, RDI, 8);
        a.mov_rr(RDX, RSI, 8);
        a.mov_ri(R8, 0x1000); // commit
        a.mov_ri(R9, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::E, other);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
    } else {
        a.mov_ri(RDX, 4); // MADV_DONTNEED
        a.mov_ri(RAX, 28);
        a.syscall();
        a.jmp(os_error);
    }
    // state(): the address of the runtime's state words, with the kind of allocator in the low four bits.
    a.bind(rt.os[23]);
    state(a, RAX, 0);
    a.alu_ri(Alu::Or, RAX, if win { 2 } else { 1 }, 8); // the low bits say which allocator: 1 the region's, 2 the chunks'
    a.ret();
    // The exits.
    a.bind(bad);
    a.mov_ri(RAX, -2);
    a.ret();
    a.bind(nomem);
    a.mov_ri(RAX, -1);
    a.ret();
    a.bind(other);
    a.mov_ri(RAX, -3);
    a.ret();
    // ---- the process calls (Linux only): write(fd, ptr, len), read(fd, ptr, len), exit(status), argv() ----
    if !win {
        // write: standard output is flushed first, so output keeps its order; one `write`, retried when
        // interrupted. The result is the count or a negative errno.
        a.bind(rt.os[5]);
        if print {
            a.push(RDI);
            a.push(RSI);
            a.push(RDX);
            a.call(flush);
            a.pop(RDX);
            a.pop(RSI);
            a.pop(RDI);
            report_lost_output(a);
        }
        let retry = a.new_label();
        a.bind(retry);
        a.mov_ri(RAX, 1);
        a.syscall();
        a.alu_ri(Alu::Cmp, RAX, -4, 8);
        a.jcc(Cc::E, retry);
        a.ret();
        a.bind(rt.os[6]);
        let retry = a.new_label();
        a.bind(retry);
        a.mov_ri(RAX, 0);
        a.syscall();
        a.alu_ri(Alu::Cmp, RAX, -4, 8);
        a.jcc(Cc::E, retry);
        a.ret();
        a.bind(rt.os[7]);
        a.jmp(rt.exit);
        a.bind(rt.os[8]);
        state(a, RAX, 168);
        a.load(RAX, mem(RAX, 0), 8);
        a.ret();
        // open(path = rdi, mode = rsi): 0 reads, 1 writes (create, truncate), else appends; permissions 0666
        // before the umask. The descriptor, or -4 (no such file), -5 (denied) or the negative errno (anything else).
        a.bind(rt.os[9]);
        let (ro, wr, go, newf) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        // Bit 6 of the mode marks the flag form `fs.openWith` uses: the Linux `open` flags are in bits 8 to 19.
        a.mov_rr(RAX, RSI, 8);
        a.alu_ri(Alu::And, RAX, 0x40, 8);
        a.jcc(Cc::Ne, newf);
        a.test_rr(RSI, RSI, 8);
        a.jcc(Cc::E, ro);
        a.alu_ri(Alu::Cmp, RSI, 1, 8);
        a.jcc(Cc::E, wr);
        a.mov_ri(RSI, 0x441); // O_WRONLY | O_CREAT | O_APPEND
        a.jmp(go);
        a.bind(wr);
        a.mov_ri(RSI, 0x241); // O_WRONLY | O_CREAT | O_TRUNC
        a.jmp(go);
        a.bind(newf);
        a.shift_imm(Shift::Shr, RSI, 8, 8);
        a.alu_ri(Alu::And, RSI, 0xFFF, 8);
        a.jmp(go);
        a.bind(ro);
        a.mov_ri(RSI, 0); // O_RDONLY
        a.bind(go);
        // `O_CLOEXEC`: a program started from this one does not get the file.
        a.alu_ri(Alu::Or, RSI, 0x80000, 8);
        a.mov_ri(RDX, 0o666);
        a.mov_ri(RAX, 2);
        a.syscall();
        let (done, noent, acces) = (a.new_label(), a.new_label(), a.new_label());
        a.alu_ri(Alu::Cmp, RAX, -4095, 8);
        a.jcc(Cc::B, done);
        a.alu_ri(Alu::Cmp, RAX, -2, 8);
        a.jcc(Cc::E, noent);
        a.alu_ri(Alu::Cmp, RAX, -13, 8);
        a.jcc(Cc::E, acces);
        a.ret(); // any other error: the negative errno stays in `rax`
        a.bind(noent);
        a.mov_ri(RAX, -4);
        a.ret();
        a.bind(acces);
        a.mov_ri(RAX, -5);
        a.bind(done);
        a.ret();
        // close(fd = rdi)
        a.bind(rt.os[10]);
        a.mov_ri(RAX, 3);
        a.syscall();
        a.ret();
        // clock(which = rdi, timespec = rsi): `clock_gettime`, the kernel's `{ seconds, nanoseconds }` is the
        // layout `OsKind::Clock` promises. 0, or a negative errno.
        a.bind(rt.os[11]);
        a.mov_ri(RAX, 228);
        a.syscall();
        a.ret();
        // fs(op = rdi, path = rsi, aux = rdx): the path calls of `OsKind::Fs`, by `op`. 0, a size and kind
        // written at `aux` for `stat`, or -4 (no such file), -5 (denied), the negative errno (anything else).
        let (acc, unl, rmd, mkd, ren, sta, res) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        let (go, noent, acces, done) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.bind(rt.os[12]);
        a.mov_rr(R8, RDX, 8);
        a.mov_rr(RCX, RDI, 8);
        a.mov_rr(RDI, RSI, 8);
        a.mov_rr(RSI, RDX, 8);
        let (cwd, chd, pid, utsn) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        let (sym, rdl) = (a.new_label(), a.new_label());
        for (k, l) in [
            (10, sym),
            (13, sym),
            (11, rdl),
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
        ] {
            a.alu_ri(Alu::Cmp, RCX, k, 8);
            a.jcc(Cc::E, l);
        }
        a.mov_ri(RAX, -2);
        a.ret();
        // getcwd(buffer = path, size = aux): the kernel gives the length with the zero; the result leaves it out.
        a.bind(cwd);
        a.mov_ri(RAX, 79);
        a.syscall();
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::S, res);
        a.alu_ri(Alu::Sub, RAX, 1, 8);
        a.ret();
        a.bind(chd);
        a.mov_ri(RAX, 80); // chdir
        a.jmp(go);
        // symlink(target = path, link = aux), readlink(path, aux = { buffer, size }) (the length, not cut at a zero)

        a.bind(sym);
        a.mov_ri(RAX, 88);
        a.jmp(go);
        a.bind(rdl);
        a.load(RSI, mem(R8, 0), 8);
        a.load(RDX, mem(R8, 8), 8);
        a.mov_ri(RAX, 89);
        a.jmp(go);
        a.bind(pid);
        a.mov_ri(RAX, 39); // getpid
        a.syscall();
        a.ret();
        a.bind(utsn);
        a.mov_ri(RAX, 63); // uname: the record of 390 bytes at the buffer
        a.jmp(go);
        a.bind(acc);
        a.mov_ri(RSI, 0); // F_OK
        a.mov_ri(RAX, 21); // access
        a.jmp(go);
        a.bind(unl);
        a.mov_ri(RAX, 87); // unlink
        a.jmp(go);
        a.bind(rmd);
        a.mov_ri(RAX, 84); // rmdir
        a.jmp(go);
        a.bind(mkd);
        a.mov_ri(RSI, 0o777); // before the umask
        a.mov_ri(RAX, 83); // mkdir
        a.jmp(go);
        a.bind(ren);
        a.mov_ri(RAX, 82); // rename
        a.bind(go);
        a.syscall();
        a.jmp(res);
        // stat: the kernel's 144-byte record on the stack; `st_mode` is at 24 and `st_size` at 48.
        a.bind(sta);
        a.alu_ri(Alu::Sub, RSP, 144, 8);
        a.mov_rr(RSI, RSP, 8);
        a.mov_ri(RAX, 4);
        a.syscall();
        let (failed, is_file, is_dir, put) =
            (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::Ne, failed);
        a.load_ext(RDX, mem(RSP, 24), 4, false, false);
        a.alu_ri(Alu::And, RDX, 0xF000, 4);
        a.mov_ri(RCX, 3);
        a.alu_ri(Alu::Cmp, RDX, 0x8000, 4);
        a.jcc(Cc::E, is_file);
        a.alu_ri(Alu::Cmp, RDX, 0x4000, 4);
        a.jcc(Cc::E, is_dir);
        a.jmp(put);
        a.bind(is_file);
        a.mov_ri(RCX, 1);
        a.jmp(put);
        a.bind(is_dir);
        a.mov_ri(RCX, 2);
        a.bind(put);
        a.load(RDX, mem(RSP, 48), 8);
        a.store(mem(R8, 0), RDX, 8);
        a.store(mem(R8, 8), RCX, 8);
        a.alu_ri(Alu::Add, RSP, 144, 8);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        a.bind(failed);
        a.alu_ri(Alu::Add, RSP, 144, 8);
        a.bind(res);
        a.alu_ri(Alu::Cmp, RAX, -4095, 8);
        a.jcc(Cc::B, done);
        a.alu_ri(Alu::Cmp, RAX, -2, 8);
        a.jcc(Cc::E, noent);
        a.alu_ri(Alu::Cmp, RAX, -13, 8);
        a.jcc(Cc::E, acces);
        a.ret(); // any other error: the negative errno stays in `rax`
        a.bind(noent);
        a.mov_ri(RAX, -4);
        a.ret();
        a.bind(acces);
        a.mov_ri(RAX, -5);
        a.bind(done);
        a.ret();
        // dents(fd = rdi, buffer = rsi, count = rdx): `getdents64`; the bytes written, 0 at the end, or the
        // errors of `fs`.
        a.bind(rt.os[13]);
        a.mov_ri(RAX, 217);
        a.syscall();
        a.jmp(res);
        // sleep(seconds = rdi, nanoseconds = rsi): `nanosleep` on a timespec built on the stack. An early
        // return (a signal) is not an error: the caller looks at the clock again.
        a.bind(rt.os[15]);
        a.alu_ri(Alu::Sub, RSP, 16, 8);
        a.store(mem(RSP, 0), RDI, 8);
        a.store(mem(RSP, 8), RSI, 8);
        a.mov_rr(RDI, RSP, 8);
        a.alu_rr(Alu::Xor, RSI, RSI, 4);
        a.mov_ri(RAX, 35);
        a.syscall();
        a.alu_ri(Alu::Add, RSP, 16, 8);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        // random(buffer = rdi, count = rsi): `getrandom` with no flags. A count of 1 to 256 is never cut short
        // by a signal once the generator is ready, so anything but the whole count is an error.
        let (rbad, rother) = (a.new_label(), a.new_label());
        a.bind(rt.os[14]);
        a.alu_ri(Alu::Cmp, RSI, 1, 8);
        a.jcc(Cc::L, rbad);
        a.alu_ri(Alu::Cmp, RSI, 256, 8);
        a.jcc(Cc::G, rbad);
        a.mov_rr(R8, RSI, 8);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.mov_ri(RAX, 318);
        a.syscall();
        a.alu_rr(Alu::Cmp, RAX, R8, 8);
        a.jcc(Cc::Ne, rother);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        a.bind(rbad);
        a.mov_ri(RAX, -2);
        a.ret();
        a.bind(rother);
        a.mov_ri(RAX, -3);
        a.ret();
    }
    // The atomics (the same on every x86-64 target: no system call). Each gives the old value in `rax` and is
    // sequentially consistent, as the `lock` prefix and `xchg` are.
    // cas(address = rdi, expected = rsi, new = rdx)
    a.bind(rt.os[16]);
    a.mov_rr(RAX, RSI, 8);
    a.lock_cmpxchg(mem(RDI, 0), RDX);
    a.ret();
    // add(address = rdi, delta = rsi)
    a.bind(rt.os[17]);
    a.lock_xadd(mem(RDI, 0), RSI);
    a.mov_rr(RAX, RSI, 8);
    a.ret();
    // swap(address = rdi, new = rsi)
    a.bind(rt.os[18]);
    a.xchg_mem(mem(RDI, 0), RSI);
    a.mov_rr(RAX, RSI, 8);
    a.ret();
    // syscall(block = rdi): the number and six arguments from the block; Windows has none to offer.
    a.bind(rt.os[27]);
    if win {
        a.mov_ri(RAX, -3);
    } else {
        a.mov_rr(R11, RDI, 8);
        for (r, at) in [
            (RAX, 0),
            (RDI, 8),
            (RSI, 16),
            (RDX, 24),
            (R10, 32),
            (R8, 40),
            (R9, 48),
        ] {
            a.load(r, mem(R11, at), 8);
        }
        a.syscall();
    }
    a.ret();
    // thread_word(): the address of this thread's two words (`OsKind::ThreadWord`). Linux with threads: the thread's
    // block, found through `fs:0` once a thread has started (the main thread's block in `.data` before); Windows: the
    // block the thread routine put in the last thread-local slot of the thread's TEB (`gs:[0x1678]`, `TlsSlots[63]`; `ArbitraryUserPointer` is used by the loader), the static words
    // for the main thread; anywhere else the static words.
    cpu_bits(a, rt.os[os_index(OsKind::CpuBits)]);
    a.bind(rt.os[25]);
    if win {
        let have = a.new_label();
        a.bytes(&[0x65, 0x48, 0x8B, 0x04, 0x25, 0x78, 0x16, 0, 0]); // mov rax, gs:[0x1678]
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::Ne, have);
        state(a, RAX, THREAD_WORD);
        a.bind(have);
        a.ret();
    } else if mt && uses_c.is_some() {
        load_thread_block(a, true);
        a.lea(RAX, mem(R10, 16));
        a.ret();
    } else if mt {
        let tls = a.new_label();
        state(a, R11, 176);
        a.alu_mi(Alu::Cmp, mem(R11, 0), 0, 8);
        a.jcc(Cc::Ne, tls);
        a.lea_sect(RAX, Sect::Data, main_tb as u32 + 16);
        a.ret();
        a.bind(tls);
        load_thread_block(a, false);
        a.lea(RAX, mem(R10, 16));
        a.ret();
    } else {
        state(a, RAX, THREAD_WORD);
        a.ret();
    }
    if !win {
        // thread_start(code = rdi, arg = rsi, stack_top = rdx): `clone` sharing the address space, files, handlers
        // and thread group. The top of the stack holds, from `stack_top - 8` down, the thread's word (the kernel
        // writes its id there at once and clears it, waking a futex wait, when the thread has ended: the stack is
        // free to go after that), a pad, the code and the argument; the child pops the argument and the code and
        // calls `code(arg)`, then ends only its own thread (`exit`, not `exit_group`).
        let (parent, failed) = (a.new_label(), a.new_label());
        a.bind(rt.os[19]);
        if !mt {
            a.jmp(failed);
        }
        if let (true, Some(c)) = (mt, uses_c) {
            emit_c_thread_start(a, c, flush_all, failed);
        } else if mt {
            // The first thread: the main thread gets a block of its own too (its `fs` base, which is 0 until now).
            let started = a.new_label();
            state(a, R11, 176);
            a.alu_mi(Alu::Cmp, mem(R11, 0), 0, 8);
            a.jcc(Cc::Ne, started);
            a.push(RDI);
            a.push(RSI);
            a.push(RDX);
            a.lea_sect(RSI, Sect::Data, main_tb as u32);
            a.store(mem(RSI, 0), RSI, 8);
            a.mov_ri(RDI, 0x1002); // ARCH_SET_FS
            a.mov_ri(RAX, 158); // arch_prctl
            a.syscall();
            a.pop(RDX);
            a.pop(RSI);
            a.pop(RDI);
            a.bind(started);
            state(a, R11, 176);
            // From now on the heap and the output buffer are locked.
            a.store_imm(mem(R11, 0), 1, 8);
            // The thread's block sits at the top of its stack, below the word the kernel clears; the code and the
            // argument go below the block.
            a.alu_ri(Alu::And, RDX, -16, 8);
            a.lea(R8, mem(RDX, -(16 + TB_SIZE as i32)));
            a.mov_rr(RAX, R8, 8);
            a.mov_ri(RCX, (TB_SIZE / 8) as i64);
            let zl = a.new_label();
            a.bind(zl);
            a.store_imm(mem(RAX, 0), 0, 8);
            a.alu_ri(Alu::Add, RAX, 8, 8);
            a.alu_ri(Alu::Sub, RCX, 1, 8);
            a.jcc(Cc::Ne, zl);
            a.store(mem(R8, 0), R8, 8);
            a.store(mem(R8, -8), RDI, 8);
            a.store(mem(R8, -16), RSI, 8);
            a.lea(RSI, mem(R8, -16));
            a.lea(R10, mem(RDX, -8));
            a.mov_rr(RDX, R10, 8);
            a.mov_ri(RDI, 0x3D0F00); // VM, FS, FILES, SIGHAND, THREAD, SYSVSEM, SETTLS, PARENT_SETTID, CHILD_CLEARTID
            a.mov_ri(RAX, 56);
            a.syscall();
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::Ne, parent);
            a.pop(RDI);
            a.pop(RAX);
            a.call_reg(RAX);
            a.call(flush_all);
            a.alu_rr(Alu::Xor, RDI, RDI, 4);
            a.mov_ri(RAX, 60);
            a.syscall();
        }
        a.bind(parent);
        a.alu_ri(Alu::Cmp, RAX, 0, 8);
        a.jcc(Cc::L, failed);
        a.ret();
        a.bind(failed);
        a.mov_ri(RAX, -3);
        a.ret();
        // futex_wait(address = rdi, expected = rsi, nanoseconds = rdx): `futex` with `FUTEX_WAIT` and a
        // relative timeout (none when negative). Every outcome but a failure to call is 0.
        let (forever, go) = (a.new_label(), a.new_label());
        a.bind(rt.os[20]);
        a.alu_ri(Alu::Sub, RSP, 16, 8);
        a.alu_ri(Alu::Cmp, RDX, 0, 8);
        a.jcc(Cc::L, forever);
        a.mov_rr(RAX, RDX, 8);
        a.mov_ri(RCX, 1_000_000_000);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.div(RCX, 8);
        a.store(mem(RSP, 0), RAX, 8);
        a.store(mem(RSP, 8), RDX, 8);
        a.mov_rr(R10, RSP, 8);
        a.jmp(go);
        a.bind(forever);
        a.alu_rr(Alu::Xor, R10, R10, 4);
        a.bind(go);
        a.mov_rr(RDX, RSI, 8);
        a.mov_ri(RSI, 0); // FUTEX_WAIT (not private: the kernel wakes a thread's word that way)
        a.alu_rr(Alu::Xor, R8, R8, 4);
        a.alu_rr(Alu::Xor, R9, R9, 4);
        a.mov_ri(RAX, 202);
        a.syscall();
        a.alu_ri(Alu::Add, RSP, 16, 8);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        // futex_wake(address = rdi, count = rsi): `FUTEX_WAKE`; gives how many woke.
        a.bind(rt.os[21]);
        a.mov_rr(RDX, RSI, 8);
        a.mov_ri(RSI, 1); // FUTEX_WAKE
        a.mov_ri(RAX, 202);
        a.syscall();
        a.ret();
    } else {
        if win {
            emit_win_threads(a, rt);
        } else {
            for i in [19, 20, 21] {
                a.bind(rt.os[i]);
                a.mov_ri(RAX, -3);
                a.ret();
            }
        }
    }
    if !win && io {
        // io(op = rdi, fd = rsi, arg = rdx): the calls of `OsKind::Io` on a descriptor. 0 to 2 are `lseek` (the
        // op is the `whence`), 3 `ioctl(TCGETS)` (1 for a terminal), 4 `fsync`, 5 `ftruncate`; anything
        // else -2. The result is 0 or more, or the negative errno.
        let (seek, tty, sync, cut, tty_no) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        a.bind(rt.os[24]);
        a.alu_ri(Alu::Cmp, RDI, 3, 8);
        a.jcc(Cc::B, seek);
        a.jcc(Cc::E, tty);
        a.alu_ri(Alu::Cmp, RDI, 4, 8);
        a.jcc(Cc::E, sync);
        a.alu_ri(Alu::Cmp, RDI, 5, 8);
        a.jcc(Cc::E, cut);
        a.mov_ri(RAX, -2);
        a.ret();
        a.bind(seek);
        a.mov_rr(RCX, RDI, 8);
        a.mov_rr(RDI, RSI, 8);
        a.mov_rr(RSI, RDX, 8);
        a.mov_rr(RDX, RCX, 8);
        a.mov_ri(RAX, 8); // lseek
        a.syscall();
        a.ret();
        a.bind(tty);
        a.alu_ri(Alu::Sub, RSP, 64, 8);
        a.mov_rr(RDI, RSI, 8);
        a.mov_ri(RSI, 0x5401); // TCGETS
        a.mov_rr(RDX, RSP, 8);
        a.mov_ri(RAX, 16); // ioctl
        a.syscall();
        a.alu_ri(Alu::Add, RSP, 64, 8);
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::Ne, tty_no);
        a.mov_ri(RAX, 1);
        a.ret();
        a.bind(tty_no);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        a.bind(sync);
        a.mov_rr(RDI, RSI, 8);
        a.mov_ri(RAX, 74); // fsync
        a.syscall();
        a.ret();
        a.bind(cut);
        a.mov_rr(RDI, RSI, 8);
        a.mov_rr(RSI, RDX, 8);
        a.mov_ri(RAX, 77); // ftruncate
        a.syscall();
        a.ret();
    }
    if win {
        // The handle for descriptor `rdi` in `rax`: 0, 1 and 2 are the standard handles, anything else is a
        // handle from `open`.
        let std_handle = |a: &mut Asm| {
            let (raw, have) = (a.new_label(), a.new_label());
            a.alu_ri(Alu::Cmp, RDI, 3, 8);
            a.jcc(Cc::Ge, raw);
            a.mov_ri(RCX, -10);
            a.alu_rr(Alu::Sub, RCX, RDI, 8);
            win_call(a, IMP_GET_STD_HANDLE, |_| {});
            a.jmp(have);
            a.bind(raw);
            a.mov_rr(RAX, RDI, 8);
            a.bind(have);
        };
        // write(fd = rdi, ptr = rsi, count = rdx): standard output is flushed first; one `WriteFile`; the
        // count written or -3.
        a.bind(rt.os[5]);
        if print {
            a.push(RDI);
            a.push(RSI);
            a.push(RDX);
            a.call(flush);
            a.pop(RDX);
            a.pop(RSI);
            a.pop(RDI);
            report_lost_output(a);
        }
        let console = a.new_label();
        for (slot, import) in [(5, IMP_WRITE_FILE), (6, IMP_READ_FILE)] {
            if slot == 6 {
                a.bind(rt.os[6]);
            }
            a.push(RBX);
            a.push(R12);
            a.push(R13);
            a.alu_ri(Alu::Sub, RSP, 16, 8);
            a.mov_rr(R12, RSI, 8);
            a.mov_rr(R13, RDX, 8);
            std_handle(a);
            if slot == 6 {
                // Typed input is read as UTF-16 and converted: `ReadFile` gives a console's own code page.
                let plain = a.new_label();
                a.mov_rr(RBX, RAX, 8);
                a.test_rr(RDI, RDI, 8);
                a.jcc(Cc::Ne, plain);
                a.mov_rr(RCX, RBX, 8);
                a.lea(RDX, mem(RSP, 0));
                win_call(a, IMP_GET_CONSOLE_MODE, |_| {});
                a.test_rr(RAX, RAX, 4);
                a.jcc(Cc::Ne, console);
                a.bind(plain);
                a.mov_rr(RAX, RBX, 8);
            }
            a.mov_rr(RCX, RAX, 8);
            a.mov_rr(RDX, R12, 8);
            a.mov_rr(R8, R13, 4);
            a.lea(R9, mem(RSP, 0));
            win_call(a, import, |a| {
                a.store_imm(mem(RSP, 32), 0, 8); // no overlapped I/O
            });
            let (fail, out) = (a.new_label(), a.new_label());
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, fail);
            a.load(RAX, mem(RSP, 0), 4);
            a.jmp(out);
            a.bind(fail);
            if slot == 6 {
                // A pipe whose writer has gone (ERROR_BROKEN_PIPE, 109) is the end of the input.
                let (eof, other_err) = (a.new_label(), a.new_label());
                win_call(a, IMP_GET_LAST_ERROR, |_| {});
                a.alu_ri(Alu::Cmp, RAX, 109, 4);
                a.jcc(Cc::E, eof);
                a.bind(other_err);
                a.mov_ri(RAX, -3);
                a.jmp(out);
                a.bind(eof);
                a.alu_rr(Alu::Xor, RAX, RAX, 4);
            } else {
                a.mov_ri(RAX, -3);
            }
            a.bind(out);
            a.alu_ri(Alu::Add, RSP, 16, 8);
            a.pop(R13);
            a.pop(R12);
            a.pop(RBX);
            a.ret();
        }
        emit_console_read(a, console);
        if io {
            // io(op = rdi, fd = rsi, arg = rdx): the calls of `OsKind::Io` through kernel32: 0 to 2 `SetFilePointerEx`
            // (the op is the move method), 3 `GetConsoleMode` (1 for a console), 4 `FlushFileBuffers`, 5
            // `SetFileInformationByHandle` with the end-of-file class (the position stays); anything else -2. 0 or
            // more, or -3 when the call fails.
            let (io_seek, io_tty, io_sync, io_cut, io_fail, io_out, io_bad) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            a.bind(rt.os[24]);
            a.push(RBX);
            a.push(R12);
            a.push(R13);
            a.alu_ri(Alu::Sub, RSP, 16, 8);
            a.mov_rr(RBX, RDI, 8);
            a.mov_rr(R12, RDX, 8);
            a.mov_rr(RDI, RSI, 8);
            std_handle(a);
            a.mov_rr(R13, RAX, 8);
            a.alu_ri(Alu::Cmp, RBX, 3, 8);
            a.jcc(Cc::B, io_seek);
            a.jcc(Cc::E, io_tty);
            a.alu_ri(Alu::Cmp, RBX, 4, 8);
            a.jcc(Cc::E, io_sync);
            a.alu_ri(Alu::Cmp, RBX, 5, 8);
            a.jcc(Cc::E, io_cut);
            a.bind(io_bad);
            a.mov_ri(RAX, -2);
            a.jmp(io_out);
            a.bind(io_seek);
            a.mov_rr(RCX, R13, 8);
            a.mov_rr(RDX, R12, 8);
            a.mov_rr(R8, RSP, 8);
            a.mov_rr(R9, RBX, 8);
            win_call(a, IMP_SET_FILE_POINTER, |_| {});
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, io_fail);
            a.load(RAX, mem(RSP, 0), 8);
            a.jmp(io_out);
            a.bind(io_tty);
            a.mov_rr(RCX, R13, 8);
            a.mov_rr(RDX, RSP, 8);
            win_call(a, IMP_GET_CONSOLE_MODE, |_| {});
            let io_no = a.new_label();
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, io_no);
            a.mov_ri(RAX, 1);
            a.jmp(io_out);
            a.bind(io_no);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.jmp(io_out);
            a.bind(io_sync);
            a.mov_rr(RCX, R13, 8);
            win_call(a, IMP_FLUSH_FILE_BUFFERS, |_| {});
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, io_fail);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.jmp(io_out);
            a.bind(io_cut);
            a.store(mem(RSP, 0), R12, 8);
            a.mov_rr(RCX, R13, 8);
            a.mov_ri(RDX, 6); // FileEndOfFileInfo
            a.mov_rr(R8, RSP, 8);
            a.mov_ri(R9, 8);
            win_call(a, IMP_SET_FILE_INFO, |_| {});
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, io_fail);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.jmp(io_out);
            a.bind(io_fail);
            a.mov_ri(RAX, -3);
            a.bind(io_out);
            a.alu_ri(Alu::Add, RSP, 16, 8);
            a.pop(R13);
            a.pop(R12);
            a.pop(RBX);
            a.ret();
        }
        a.bind(rt.os[7]);
        a.jmp(rt.exit);
        // argv: the start-up block, made on the first call and kept at offset 168 of the state. Windows gives the
        // command line as one UTF-16 text, so the block has count -1, the command line in UTF-8 as its one text
        // (`core`'s `rtWinSplit` splits it), a zero, then the environment's `NAME=value` texts (without the
        // `=C:` ones that hold the current directories) and a zero. One `VirtualAlloc` holds it all: the header,
        // room for the environment's pointers (at most one per two bytes of it), then the texts.
        let (made, scan, env_go, env_skip, env_next, env_done) = (
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
            a.new_label(),
        );
        a.bind(rt.os[8]);
        state(a, RAX, 168);
        a.load(RAX, mem(RAX, 0), 8);
        a.test_rr(RAX, RAX, 8);
        a.jcc(Cc::Ne, made);
        a.push(RBX);
        a.push(R12);
        a.push(R13);
        a.push(R14);
        a.push(R15);
        win_call(a, IMP_COMMAND_LINE, |_| {});
        a.mov_rr(R12, RAX, 8);
        win_call(a, IMP_ENVIRONMENT, |_| {});
        a.mov_rr(R13, RAX, 8);
        // r14: the environment's length in UTF-16 units, up to and with the second zero of the two that end it.
        a.alu_rr(Alu::Xor, R14, R14, 4);
        a.bind(scan);
        a.load_ext(RAX, mem_idx(R13, R14, 2, 0), 2, false, true);
        a.alu_ri(Alu::Add, R14, 1, 8);
        a.test_rr(RAX, RAX, 4);
        a.jcc(Cc::Ne, scan);
        a.load_ext(RAX, mem_idx(R13, R14, 2, 0), 2, false, true);
        a.test_rr(RAX, RAX, 4);
        a.jcc(Cc::Ne, scan);
        a.alu_ri(Alu::Add, R14, 1, 8);
        // rbx and r15: the UTF-8 sizes of the command line (with its zero) and of the environment.
        let size_of = |a: &mut Asm, text: Reg, units: Option<Reg>| {
            a.mov_ri(RCX, 65001); // CP_UTF8
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_rr(R8, text, 8);
            match units {
                Some(u) => a.mov_rr(R9, u, 8),
                None => a.mov_ri(R9, -1),
            }
            win_call7(a, IMP_WIDE_CHAR, |a| {
                for at in [32, 40, 48, 56] {
                    a.store_imm(mem(RSP, at), 0, 8);
                }
            });
        };
        size_of(a, R12, None);
        a.mov_rr(RBX, RAX, 8);
        size_of(a, R13, Some(R14));
        a.mov_rr(R15, RAX, 8);
        // rdi: where the texts start; rsi: the block. Both survive the Windows calls.
        a.mov_rr(RDI, R15, 8);
        a.shift_imm(Shift::Shr, RDI, 1, 8);
        a.lea(RDI, mem(RDI, 2));
        a.shift_imm(Shift::Shl, RDI, 3, 8);
        a.alu_ri(Alu::Add, RDI, 24, 8);
        a.alu_rr(Alu::Xor, RCX, RCX, 4);
        a.lea(RDX, mem_idx(RDI, RBX, 1, 0));
        a.alu_rr(Alu::Add, RDX, R15, 8);
        a.mov_ri(R8, 0x3000); // commit and reserve
        a.mov_ri(R9, 4); // read and write
        win_call(a, IMP_VIRTUAL_ALLOC, |_| {});
        a.mov_rr(RSI, RAX, 8);
        a.store_imm(mem(RSI, 0), -1, 8);
        a.lea(RAX, mem_idx(RSI, RDI, 1, 0));
        a.store(mem(RSI, 8), RAX, 8);
        a.store_imm(mem(RSI, 16), 0, 8);
        // The two conversions, into the texts area.
        let convert = |a: &mut Asm, text: Reg, units: Option<Reg>, skip: Option<Reg>, room: Reg| {
            a.mov_ri(RCX, 65001);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_rr(R8, text, 8);
            match units {
                Some(u) => a.mov_rr(R9, u, 8),
                None => a.mov_ri(R9, -1),
            }
            win_call7(a, IMP_WIDE_CHAR, |a| {
                a.lea(RAX, mem_idx(RSI, RDI, 1, 0));
                if let Some(k) = skip {
                    a.alu_rr(Alu::Add, RAX, k, 8);
                }
                a.store(mem(RSP, 32), RAX, 8);
                a.store(mem(RSP, 40), room, 8);
                a.store_imm(mem(RSP, 48), 0, 8);
                a.store_imm(mem(RSP, 56), 0, 8);
            });
        };
        convert(a, R12, None, None, RBX);
        convert(a, R13, Some(R14), Some(RBX), R15);
        // The environment's pointers: rcx walks the texts, rdx is the next slot.
        a.lea(RCX, mem_idx(RSI, RDI, 1, 0));
        a.alu_rr(Alu::Add, RCX, RBX, 8);
        a.lea(RDX, mem(RSI, 24));
        a.bind(env_go);
        a.load_ext(RAX, mem(RCX, 0), 1, false, true);
        a.test_rr(RAX, RAX, 4);
        a.jcc(Cc::E, env_done);
        a.alu_ri(Alu::Cmp, RAX, 61, 4); // `=`
        a.jcc(Cc::E, env_skip);
        a.store(mem(RDX, 0), RCX, 8);
        a.alu_ri(Alu::Add, RDX, 8, 8);
        a.bind(env_skip);
        a.bind(env_next);
        a.load_ext(RAX, mem(RCX, 0), 1, false, true);
        a.alu_ri(Alu::Add, RCX, 1, 8);
        a.test_rr(RAX, RAX, 4);
        a.jcc(Cc::Ne, env_next);
        a.jmp(env_go);
        a.bind(env_done);
        a.store_imm(mem(RDX, 0), 0, 8);
        state(a, RAX, 168);
        a.store(mem(RAX, 0), RSI, 8);
        a.mov_rr(RAX, RSI, 8);
        a.pop(R15);
        a.pop(R14);
        a.pop(R13);
        a.pop(R12);
        a.pop(RBX);
        a.bind(made);
        a.ret();
        // open(path = rdi, mode = rsi): the zero-terminated UTF-8 path is converted to UTF-16 in a block of
        // its own (never longer than twice the bytes), then `CreateFileW`: mode 0 reads an existing file, 1
        // creates or empties one, else appends (creating). Sharing is permissive, as on Linux.
        a.bind(rt.os[9]);
        // Without the allocator (a program that never opens a file) there is nothing to convert with.
        if !heap {
            a.mov_ri(RAX, -3);
            a.ret();
        } else {
            a.push(RBX);
            a.push(R12);
            a.push(R13);
            a.push(R14);
            a.mov_rr(RBX, RDI, 8);
            a.mov_rr(R12, RSI, 8);
            a.alu_rr(Alu::Xor, R13, R13, 4);
            let (sl, sd) = (a.new_label(), a.new_label());
            a.bind(sl);
            a.load_ext(RAX, mem_idx(RBX, R13, 1, 0), 1, false, true);
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, sd);
            a.alu_ri(Alu::Add, R13, 1, 8);
            a.jmp(sl);
            a.bind(sd);
            a.lea(RDI, mem_idx(R13, R13, 1, 2));
            a.call(rt.os_alloc);
            a.mov_rr(R14, RAX, 8);
            a.mov_ri(RCX, 65001); // CP_UTF8
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_rr(R8, RBX, 8);
            a.mov_ri(R9, -1);
            win_call(a, IMP_MULTI_BYTE, |a| {
                a.store(mem(RSP, 32), R14, 8);
                a.lea(RAX, mem(R13, 1));
                a.store(mem(RSP, 40), RAX, 8);
            });
            let (converted, created, failed, noent, acces, out) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::Ne, converted);
            a.mov_ri(RBX, -1);
            a.jmp(created);
            a.bind(converted);
            let (rd, wr, go, newf) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
            // The flag form (bit 6): the disposition is in bits 0 to 2, the access in the top 32 bits.
            a.mov_rr(RAX, R12, 8);
            a.alu_ri(Alu::And, RAX, 0x40, 8);
            a.jcc(Cc::Ne, newf);
            a.test_rr(R12, R12, 8);
            a.jcc(Cc::E, rd);
            a.alu_ri(Alu::Cmp, R12, 1, 8);
            a.jcc(Cc::E, wr);
            a.mov_ri(R13, 4); // FILE_APPEND_DATA
            a.mov_ri(R12, 4); // OPEN_ALWAYS
            a.jmp(go);
            a.bind(newf);
            a.mov_rr(R13, R12, 8);
            a.shift_imm(Shift::Shr, R13, 32, 8);
            a.alu_ri(Alu::And, R12, 7, 8);
            a.jmp(go);
            a.bind(wr);
            a.mov_ri(R13, 0x4000_0000); // GENERIC_WRITE
            a.mov_ri(R12, 2); // CREATE_ALWAYS
            a.jmp(go);
            a.bind(rd);
            a.mov_ri(R13, 0x8000_0000); // GENERIC_READ
            a.mov_ri(R12, 3); // OPEN_EXISTING
            a.bind(go);
            a.mov_rr(RCX, R14, 8);
            a.mov_rr(RDX, R13, 8);
            a.mov_ri(R8, 7); // share read, write, delete
            a.alu_rr(Alu::Xor, R9, R9, 4);
            win_call7(a, IMP_CREATE_FILE, |a| {
                a.store(mem(RSP, 32), R12, 8);
                a.store_imm(mem(RSP, 40), 0x0200_0080, 8); // FILE_ATTRIBUTE_NORMAL, and BACKUP_SEMANTICS so a directory opens
                a.store_imm(mem(RSP, 48), 0, 8);
            });
            a.mov_rr(RBX, RAX, 8);
            a.bind(created);
            // The error number must be read before anything else can change it.
            win_call(a, IMP_GET_LAST_ERROR, |_| {});
            a.mov_rr(R13, RAX, 8);
            a.mov_rr(RDI, R14, 8);
            a.call(rt.os_free);
            a.alu_ri(Alu::Cmp, RBX, -1, 8);
            a.jcc(Cc::E, failed);
            a.mov_rr(RAX, RBX, 8);
            a.jmp(out);
            a.bind(failed);
            a.alu_ri(Alu::Cmp, R13, 2, 8);
            a.jcc(Cc::E, noent);
            a.alu_ri(Alu::Cmp, R13, 3, 8);
            a.jcc(Cc::E, noent);
            a.alu_ri(Alu::Cmp, R13, 5, 8);
            a.jcc(Cc::E, acces);
            a.mov_ri(RAX, -3);
            a.jmp(out);
            a.bind(noent);
            a.mov_ri(RAX, -4);
            a.jmp(out);
            a.bind(acces);
            a.mov_ri(RAX, -5);
            a.bind(out);
            a.pop(R14);
            a.pop(R13);
            a.pop(R12);
            a.pop(RBX);
            a.ret();
        }
        // close(fd = rdi): 0, or -3.
        a.bind(rt.os[10]);
        a.mov_rr(RCX, RDI, 8);
        win_call(a, IMP_CLOSE_HANDLE, |_| {});
        let bad_close = a.new_label();
        a.test_rr(RAX, RAX, 4);
        a.jcc(Cc::E, bad_close);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        a.bind(bad_close);
        a.mov_ri(RAX, -3);
        a.ret();
        // clock(which = rdi, timespec = rsi): the wall clock from `GetSystemTimePreciseAsFileTime` (100 ns steps
        // since 1601), the monotonic one from the performance counter. `rsi` and `rdi` survive the calls (the
        // Windows convention keeps them).
        let (mono, cbad) = (a.new_label(), a.new_label());
        a.bind(rt.os[11]);
        a.test_rr(RDI, RDI, 8);
        a.jcc(Cc::Ne, mono);
        a.mov_rr(RCX, RSI, 8);
        win_call(a, IMP_WALL_TIME, |_| {});
        a.load(RAX, mem(RSI, 0), 8);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.mov_ri(RCX, 10_000_000);
        a.div(RCX, 8);
        a.imul_rri(RDX, RDX, 100, 8);
        a.mov_ri(RCX, 11_644_473_600); // seconds from 1601 to 1970
        a.alu_rr(Alu::Sub, RAX, RCX, 8);
        a.store(mem(RSI, 0), RAX, 8);
        a.store(mem(RSI, 8), RDX, 8);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        a.bind(mono);
        a.alu_ri(Alu::Cmp, RDI, 1, 8);
        a.jcc(Cc::Ne, cbad);
        a.lea(RCX, mem(RSI, 8));
        win_call(a, IMP_PERF_FREQUENCY, |_| {});
        a.mov_rr(RCX, RSI, 8);
        win_call(a, IMP_PERF_COUNTER, |_| {});
        a.load(RAX, mem(RSI, 0), 8);
        a.load(R8, mem(RSI, 8), 8);
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.div(R8, 8);
        a.store(mem(RSI, 0), RAX, 8);
        // The remainder is below the frequency, so `remainder * 10^9 / frequency` is below 10^9.
        a.mov_rr(RAX, RDX, 8);
        a.mov_ri(RCX, 1_000_000_000);
        a.mul(RCX, 8);
        a.div(R8, 8);
        a.store(mem(RSI, 8), RAX, 8);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        a.bind(cbad);
        a.mov_ri(RAX, -2);
        a.ret();
        // sleep(seconds = rdi, nanoseconds = rsi): `Sleep` in whole milliseconds, rounded up and held to 2^31 - 1 (about
        // 24 days; the caller looks at the clock again). An early return is not an error.
        let (sl_clamp, sl_go) = (a.new_label(), a.new_label());
        a.bind(rt.os[15]);
        a.alu_ri(Alu::Cmp, RDI, 2_000_000, 8);
        a.jcc(Cc::A, sl_clamp);
        a.mov_rr(RAX, RDI, 8);
        a.mov_ri(RCX, 1000);
        a.mul(RCX, 8);
        a.mov_rr(R9, RAX, 8);
        a.lea(RAX, mem(RSI, 999_999));
        a.alu_rr(Alu::Xor, RDX, RDX, 4);
        a.mov_ri(RCX, 1_000_000);
        a.div(RCX, 8);
        a.alu_rr(Alu::Add, RAX, R9, 8);
        a.alu_ri(Alu::Cmp, RAX, 0x7FFF_FFFF, 8);
        a.jcc(Cc::Be, sl_go);
        a.bind(sl_clamp);
        a.mov_ri(RAX, 0x7FFF_FFFF);
        a.bind(sl_go);
        a.mov_rr(RCX, RAX, 8);
        win_call(a, IMP_SLEEP, |_| {});
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        // fs(op = rdi, path = rsi, aux = rdx): the path calls of `OsKind::Fs` through kernel32, the path (and for
        // `rename` the second one, `aux`) converted to UTF-16 first. 0, a size and kind written at `aux` for `stat`,
        // or -4 (no such file), -5 (denied), -3 (anything else). Without the allocator there is nothing to convert
        // with. `dents` (directory listing) has no Windows form yet.
        if !heap {
            // The process id (8) converts no path, so a program without the allocator has it too.
            let other = a.new_label();
            a.bind(rt.os[12]);
            a.alu_ri(Alu::Cmp, RDI, 8, 8);
            a.jcc(Cc::Ne, other);
            win_call(a, IMP_GET_PID, |_| {});
            a.mov_rr(RAX, RAX, 4);
            a.ret();
            a.bind(other);
            a.mov_ri(RAX, -3);
            a.ret();
        } else {
            let wide = a.new_label();
            let (stat, del, rmd, mkd, ren, fin, fail, ok_exit, bad_op) = (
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
            let freeing = a.new_label();
            let (cwd, chd, pid, host, sym, rdl) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            // wide(utf8 = rdi) -> rax: the UTF-16 copy in a block of its own (never longer than twice the bytes).
            a.bind(wide);
            a.push(RBX);
            a.push(R12);
            a.push(R13);
            a.mov_rr(RBX, RDI, 8);
            a.alu_rr(Alu::Xor, R12, R12, 4);
            let (wl, wd) = (a.new_label(), a.new_label());
            a.bind(wl);
            a.load_ext(RAX, mem_idx(RBX, R12, 1, 0), 1, false, true);
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, wd);
            a.alu_ri(Alu::Add, R12, 1, 8);
            a.jmp(wl);
            a.bind(wd);
            a.lea(RDI, mem_idx(R12, R12, 1, 2));
            a.call(rt.os_alloc);
            a.mov_rr(R13, RAX, 8);
            a.mov_ri(RCX, 65001); // CP_UTF8
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_rr(R8, RBX, 8);
            a.mov_ri(R9, -1);
            win_call(a, IMP_MULTI_BYTE, |a| {
                a.store(mem(RSP, 32), R13, 8);
                a.lea(RAX, mem(R12, 1));
                a.store(mem(RSP, 40), RAX, 8);
            });
            a.mov_rr(RAX, R13, 8);
            a.pop(R13);
            a.pop(R12);
            a.pop(RBX);
            a.ret();
            // fs: rbx the path, r14 the second path (`rename`), r13 `aux`, r12 the operation, r15 the `stat` record.
            a.bind(rt.os[12]);
            a.push(RBX);
            a.push(R12);
            a.push(R13);
            a.push(R14);
            a.push(R15);
            a.mov_rr(R12, RDI, 8);
            a.mov_rr(R13, RDX, 8);
            a.alu_rr(Alu::Xor, R14, R14, 4);
            a.alu_rr(Alu::Xor, RBX, RBX, 4);
            // The operations whose "path" operand is no path (a buffer, a record, a handle, nothing) are not
            // converted: the current directory (6), process id (8), host name (9). Above 13 there is
            // nothing.
            let unsupported = a.new_label();
            for (k, l) in [(6, cwd), (8, pid), (9, host)] {
                a.alu_ri(Alu::Cmp, R12, k, 8);
                a.jcc(Cc::E, l);
            }
            a.alu_ri(Alu::Cmp, R12, 13, 8);
            a.jcc(Cc::A, unsupported);
            a.mov_rr(RDI, RSI, 8);
            a.call(wide);
            a.mov_rr(RBX, RAX, 8);
            // The second path: the new name of `rename` (4), the link of `symlink` (10 and 13).
            let (no2, two) = (a.new_label(), a.new_label());
            for k in [4, 10, 13] {
                a.alu_ri(Alu::Cmp, R12, k, 8);
                a.jcc(Cc::E, two);
            }
            a.jmp(no2);
            a.bind(two);
            a.mov_rr(RDI, R13, 8);
            a.call(wide);
            a.mov_rr(R14, RAX, 8);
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
                a.alu_ri(Alu::Cmp, R12, k, 8);
                a.jcc(Cc::E, l);
            }
            a.jmp(bad_op);
            // chdir (7): `SetCurrentDirectoryW(path)`.
            a.bind(chd);
            a.mov_rr(RCX, RBX, 8);
            win_call(a, IMP_SET_CWD, |_| {});
            a.jmp(fin);
            // pid (8).
            a.bind(pid);
            win_call(a, IMP_GET_PID, |_| {});
            a.mov_rr(R12, RAX, 8);
            a.jmp(freeing);
            // getcwd (6): the buffer is `rsi`, its size `aux` (r13). The directory comes in UTF-16 into a block
            // of its own, then goes to the buffer as UTF-8. The result is the length without the zero, or -34 (too
            // small, ERANGE) as on Linux, so the caller asks again with a bigger buffer.
            a.bind(cwd);
            a.mov_rr(R15, RSI, 8);
            a.lea(RDI, mem_idx(R13, R13, 1, 2));
            a.call(rt.os_alloc);
            a.mov_rr(R14, RAX, 8);
            a.mov_rr(RCX, R13, 8);
            a.mov_rr(RDX, R14, 8);
            win_call(a, IMP_GET_CWD, |_| {});
            let (cwd_small, cwd_conv) = (a.new_label(), a.new_label());
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, fail);
            a.alu_rr(Alu::Cmp, RAX, R13, 8);
            a.jcc(Cc::Ae, cwd_small);
            a.bind(cwd_conv);
            a.mov_ri(RCX, 65001);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_rr(R8, R14, 8);
            a.mov_ri(R9, -1);
            win_call7(a, IMP_WIDE_CHAR, |a| {
                a.store(mem(RSP, 32), R15, 8);
                a.store(mem(RSP, 40), R13, 8);
                a.store_imm(mem(RSP, 48), 0, 8);
                a.store_imm(mem(RSP, 56), 0, 8);
            });
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, cwd_small);
            a.lea(R12, mem(RAX, -1));
            a.jmp(freeing);
            a.bind(cwd_small);
            a.mov_ri(R12, -34);
            a.jmp(freeing);
            // host name (9): the record is `rsi`; `GetComputerNameW` into a block of 256 bytes (the name at the start,
            // its size in characters at 192), then UTF-8 at offset 65 of the record, 64 bytes at most.
            a.bind(host);
            a.mov_rr(R15, RSI, 8);
            a.mov_ri(RDI, 256);
            a.call(rt.os_alloc);
            a.mov_rr(R14, RAX, 8);
            a.store_imm(mem(R14, 192), 64, 4);
            a.mov_rr(RCX, R14, 8);
            a.lea(RDX, mem(R14, 192));
            win_call(a, IMP_COMPUTER_NAME, |_| {});
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, fail);
            a.mov_ri(RCX, 65001);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_rr(R8, R14, 8);
            a.mov_ri(R9, -1);
            win_call7(a, IMP_WIDE_CHAR, |a| {
                a.lea(RAX, mem(R15, 65));
                a.store(mem(RSP, 32), RAX, 8);
                a.store_imm(mem(RSP, 40), 64, 8);
                a.store_imm(mem(RSP, 48), 0, 8);
                a.store_imm(mem(RSP, 56), 0, 8);
            });
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, fail);
            a.alu_rr(Alu::Xor, R12, R12, 4);
            a.jmp(freeing);
            // symlink (10 file, 13 directory): `CreateSymbolicLinkW(link = r14, target = rbx, flags)`; flag 2 lets a
            // program without the privilege make links when the system's developer mode is on, 1 is a directory.
            // A target written with `/` is turned into `\`, the form the system stores.
            let (sw, sw_next, sw_done, sw_dir) =
                (a.new_label(), a.new_label(), a.new_label(), a.new_label());
            a.bind(sym);
            a.alu_rr(Alu::Xor, RCX, RCX, 4);
            a.bind(sw);
            a.load_ext(RAX, mem_idx(RBX, RCX, 2, 0), 2, false, true);
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, sw_done);
            a.alu_ri(Alu::Cmp, RAX, 47, 4);
            a.jcc(Cc::Ne, sw_next);
            a.mov_ri(RDX, 92);
            a.store(mem_idx(RBX, RCX, 2, 0), RDX, 2);
            a.bind(sw_next);
            a.alu_ri(Alu::Add, RCX, 1, 8);
            a.jmp(sw);
            a.bind(sw_done);
            a.mov_rr(RCX, R14, 8);
            a.mov_rr(RDX, RBX, 8);
            a.mov_ri(R8, 2);
            a.alu_ri(Alu::Cmp, R12, 13, 8);
            a.jcc(Cc::Ne, sw_dir);
            a.mov_ri(R8, 3);
            a.bind(sw_dir);
            win_call(a, IMP_SYMLINK, |_| {});
            // A BOOLEAN: only the low byte means anything.
            a.alu_ri(Alu::And, RAX, 0xFF, 4);
            a.jmp(fin);
            // readlink (11): open the link itself (`FILE_FLAG_OPEN_REPARSE_POINT`, and `BACKUP_SEMANTICS` for a
            // directory link), `FSCTL_GET_REPARSE_POINT` into a block of 16 KiB, then the print name (the text the user
            // wrote, else the substitute name) as UTF-8 into the caller's buffer; the aux record is { buffer, size }.
            // Not a link: -22 (EINVAL). A text that does not fit: the size (the caller asks again with a bigger
            // buffer).
            let (rl_notlink, rl_have, rl_sub, rl_conv, rl_empty, rl_fail, rl_done) = (
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
                a.new_label(),
            );
            a.bind(rdl);
            a.mov_rr(RCX, RBX, 8);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_ri(R8, 7);
            a.alu_rr(Alu::Xor, R9, R9, 4);
            win_call7(a, IMP_CREATE_FILE, |a| {
                a.store_imm(mem(RSP, 32), 3, 8); // OPEN_EXISTING
                a.store_imm(mem(RSP, 40), 0x0220_0000, 8);
                a.store_imm(mem(RSP, 48), 0, 8);
            });
            a.mov_rr(R15, RAX, 8);
            a.alu_ri(Alu::Cmp, R15, -1, 8);
            a.jcc(Cc::E, fail);
            a.mov_ri(RDI, 16400);
            a.call(rt.os_alloc);
            a.mov_rr(R14, RAX, 8);
            a.mov_rr(RCX, R15, 8);
            a.mov_ri(RDX, 0x9_00A8); // FSCTL_GET_REPARSE_POINT
            a.alu_rr(Alu::Xor, R8, R8, 4);
            a.alu_rr(Alu::Xor, R9, R9, 4);
            win_call7(a, IMP_IOCTL, |a| {
                a.store(mem(RSP, 32), R14, 8);
                a.store_imm(mem(RSP, 40), 16384, 8);
                a.lea(RAX, mem(R14, 16384));
                a.store(mem(RSP, 48), RAX, 8);
                a.store_imm(mem(RSP, 56), 0, 8);
            });
            a.mov_rr(R12, RAX, 8);
            a.test_rr(R12, R12, 4);
            a.jcc(Cc::Ne, rl_have);
            // The error first (the close would not change it, but read it before anything else).
            win_call(a, IMP_GET_LAST_ERROR, |_| {});
            a.mov_rr(R12, RAX, 8);
            a.mov_rr(RCX, R15, 8);
            win_call(a, IMP_CLOSE_HANDLE, |_| {});
            a.alu_ri(Alu::Cmp, R12, 4390, 4); // ERROR_NOT_A_REPARSE_POINT
            a.jcc(Cc::E, rl_notlink);
            a.jmp(rl_fail);
            a.bind(rl_have);
            a.mov_rr(RCX, R15, 8);
            win_call(a, IMP_CLOSE_HANDLE, |_| {});
            a.load_ext(RAX, mem(R14, 0), 4, false, true);
            a.mov_ri(RCX, 0xA000_000C);
            a.alu_rr(Alu::Cmp, RAX, RCX, 8);
            a.jcc(Cc::Ne, rl_notlink);
            // rcx: the name's byte length, rdx: its offset in the path buffer; the print name, or the substitute
            // name when there is no print name.
            a.load_ext(RCX, mem(R14, 14), 2, false, true);
            a.load_ext(RDX, mem(R14, 12), 2, false, true);
            a.test_rr(RCX, RCX, 8);
            a.jcc(Cc::Ne, rl_conv);
            a.bind(rl_sub);
            a.load_ext(RCX, mem(R14, 10), 2, false, true);
            a.load_ext(RDX, mem(R14, 8), 2, false, true);
            a.bind(rl_conv);
            a.test_rr(RCX, RCX, 8);
            a.jcc(Cc::E, rl_empty);
            a.shift_imm(Shift::Shr, RCX, 1, 8);
            a.mov_rr(R9, RCX, 8);
            a.lea(R8, mem_idx(R14, RDX, 1, 20));
            a.mov_ri(RCX, 65001);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            win_call7(a, IMP_WIDE_CHAR, |a| {
                a.load(RAX, mem(R13, 0), 8);
                a.store(mem(RSP, 32), RAX, 8);
                a.load(RAX, mem(R13, 8), 8);
                a.store(mem(RSP, 40), RAX, 8);
                a.store_imm(mem(RSP, 48), 0, 8);
                a.store_imm(mem(RSP, 56), 0, 8);
            });
            a.mov_rr(R12, RAX, 8);
            a.test_rr(R12, R12, 4);
            a.jcc(Cc::Ne, rl_done);
            a.load(R12, mem(R13, 8), 8); // did not fit: the caller's size, so it asks again with more room
            a.jmp(rl_done);
            a.bind(rl_empty);
            a.alu_rr(Alu::Xor, R12, R12, 4);
            a.bind(rl_done);
            a.jmp(freeing);
            a.bind(rl_notlink);
            a.mov_ri(R12, -22);
            a.jmp(freeing);
            a.bind(rl_fail);
            a.jmp(fail);
            // exists (0) and stat (5): `GetFileAttributesExW(path, 0, &data)`; the record is 36 bytes (attributes at 0,
            // size high at 28, size low at 32).
            a.bind(stat);
            a.alu_ri(Alu::Sub, RSP, 48, 8);
            a.mov_rr(R15, RSP, 8);
            a.mov_rr(RCX, RBX, 8);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.mov_rr(R8, R15, 8);
            win_call(a, IMP_FILE_ATTRIBUTES, |_| {});
            let (statfail, is_dir, put) = (a.new_label(), a.new_label(), a.new_label());
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, statfail);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.alu_ri(Alu::Cmp, R12, 0, 8);
            a.jcc(Cc::E, put);
            a.load_ext(RDX, mem(R15, 28), 4, false, true);
            a.shift_imm(Shift::Shl, RDX, 32, 8);
            a.load_ext(RCX, mem(R15, 32), 4, false, true);
            a.alu_rr(Alu::Or, RDX, RCX, 8);
            a.store(mem(R13, 0), RDX, 8);
            a.load_ext(RCX, mem(R15, 0), 4, false, true);
            a.mov_ri(RDX, 1);
            a.alu_ri(Alu::And, RCX, 0x10, 4);
            a.jcc(Cc::E, is_dir);
            a.mov_ri(RDX, 2);
            a.bind(is_dir);
            a.store(mem(R13, 8), RDX, 8);
            a.bind(put);
            a.alu_ri(Alu::Add, RSP, 48, 8);
            a.jmp(ok_exit);
            a.bind(statfail);
            a.alu_ri(Alu::Add, RSP, 48, 8);
            a.jmp(fail);
            for (l, imp) in [(del, IMP_DELETE_FILE), (rmd, IMP_REMOVE_DIRECTORY)] {
                a.bind(l);
                a.mov_rr(RCX, RBX, 8);
                win_call(a, imp, |_| {});
                a.jmp(fin);
            }
            a.bind(mkd);
            a.mov_rr(RCX, RBX, 8);
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            win_call(a, IMP_CREATE_DIRECTORY, |_| {});
            a.jmp(fin);
            a.bind(ren);
            a.mov_rr(RCX, RBX, 8);
            a.mov_rr(RDX, R14, 8);
            a.mov_ri(R8, 1); // MOVEFILE_REPLACE_EXISTING
            win_call(a, IMP_MOVE_FILE, |_| {});
            // A BOOL in `eax`: 0 is a failure.
            a.bind(fin);
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, fail);
            a.bind(ok_exit);
            a.alu_rr(Alu::Xor, R12, R12, 4);
            a.jmp(freeing);
            // The error number, read before anything else can change it.
            a.bind(fail);
            win_call(a, IMP_GET_LAST_ERROR, |_| {});
            let (nf, den, other) = (a.new_label(), a.new_label(), a.new_label());
            a.mov_ri(R12, -3);
            a.alu_ri(Alu::Cmp, RAX, 2, 4);
            a.jcc(Cc::E, nf);
            a.alu_ri(Alu::Cmp, RAX, 3, 4);
            a.jcc(Cc::E, nf);
            a.alu_ri(Alu::Cmp, RAX, 5, 4);
            a.jcc(Cc::E, den);
            a.alu_ri(Alu::Cmp, RAX, 183, 4); // ERROR_ALREADY_EXISTS
            a.jcc(Cc::Ne, other);
            a.mov_ri(R12, -17);
            a.jmp(other);
            a.bind(nf);
            a.mov_ri(R12, -4);
            a.jmp(other);
            a.bind(den);
            a.mov_ri(R12, -5);
            a.bind(other);
            a.bind(freeing);
            a.mov_rr(RDI, RBX, 8);
            a.call(rt.os_free);
            let no_free2 = a.new_label();
            a.test_rr(R14, R14, 8);
            a.jcc(Cc::E, no_free2);
            a.mov_rr(RDI, R14, 8);
            a.call(rt.os_free);
            a.bind(no_free2);
            a.mov_rr(RAX, R12, 8);
            a.pop(R15);
            a.pop(R14);
            a.pop(R13);
            a.pop(R12);
            a.pop(RBX);
            a.ret();
            a.bind(bad_op);
            a.mov_ri(R12, -2);
            a.jmp(freeing);
            a.bind(unsupported);
            a.mov_ri(RAX, -2);
            a.pop(R15);
            a.pop(R14);
            a.pop(R13);
            a.pop(R12);
            a.pop(RBX);
            a.ret();
        }
        // dents(fd = rdi, buffer = rsi, count = rdx): the directory handle's next batch from
        // `GetFileInformationByHandleEx` (`FileIdBothDirectoryInfo`, 2 KiB at a time), written to the buffer in the
        // shape Linux's `getdents64` has (a 19-byte header with the record length at 16, then the UTF-8 name and
        // its zero), so `readDir` in `std.fs` is the same everywhere. 0 at the end, or the errors of `fs`. The
        // output of one batch is under 3 KiB, well inside the 8 KiB the caller gives.
        {
            let (lp, fin, err, exit, zero, nf, den, isdir, oth) = (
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
            a.bind(rt.os[13]);
            a.push(RBX);
            a.push(R12);
            a.push(R13);
            a.push(R14);
            a.alu_ri(Alu::Sub, RSP, 2064, 8);
            a.lea(R13, mem(RSP, 15));
            a.alu_ri(Alu::And, R13, -16, 8);
            a.mov_rr(RBX, RSI, 8);
            a.mov_rr(R12, RSI, 8);
            a.mov_rr(RCX, RDI, 8);
            a.mov_ri(RDX, 10); // FileIdBothDirectoryInfo
            a.mov_rr(R8, R13, 8);
            a.mov_ri(R9, 2048);
            win_call(a, IMP_FILE_INFO_BY_HANDLE, |_| {});
            a.test_rr(RAX, RAX, 4);
            a.jcc(Cc::E, err);
            a.mov_rr(R14, R13, 8);
            a.bind(lp);
            a.mov_ri(RCX, 65001); // CP_UTF8
            a.alu_rr(Alu::Xor, RDX, RDX, 4);
            a.lea(R8, mem(R14, 104));
            a.load_ext(R9, mem(R14, 60), 4, false, true);
            a.shift_imm(Shift::Shr, R9, 1, 8);
            win_call7(a, IMP_WIDE_CHAR, |a| {
                a.lea(RAX, mem(R12, 19));
                a.store(mem(RSP, 32), RAX, 8);
                a.store_imm(mem(RSP, 40), 1024, 8);
                a.store_imm(mem(RSP, 48), 0, 8);
                a.store_imm(mem(RSP, 56), 0, 8);
            });
            a.mov_rr(RDX, RAX, 4);
            a.store_imm(mem_idx(R12, RDX, 1, 19), 0, 1);
            a.lea(RCX, mem(RDX, 27));
            a.alu_ri(Alu::And, RCX, -8, 8);
            a.store(mem(R12, 16), RCX, 2);
            a.load_ext(RAX, mem(R14, 56), 4, false, true);
            a.mov_ri(RDX, 8); // a file
            a.alu_ri(Alu::And, RAX, 0x10, 4);
            a.jcc(Cc::E, isdir);
            a.mov_ri(RDX, 4); // a directory
            a.bind(isdir);
            a.store(mem(R12, 18), RDX, 1);
            a.store_imm(mem(R12, 0), 0, 8);
            a.store_imm(mem(R12, 8), 0, 8);
            a.alu_rr(Alu::Add, R12, RCX, 8);
            a.load_ext(RAX, mem(R14, 0), 4, false, true);
            a.test_rr(RAX, RAX, 8);
            a.jcc(Cc::E, fin);
            a.alu_rr(Alu::Add, R14, RAX, 8);
            a.jmp(lp);
            a.bind(fin);
            a.mov_rr(RAX, R12, 8);
            a.alu_rr(Alu::Sub, RAX, RBX, 8);
            a.jmp(exit);
            a.bind(err);
            win_call(a, IMP_GET_LAST_ERROR, |_| {});
            a.alu_ri(Alu::Cmp, RAX, 18, 4); // ERROR_NO_MORE_FILES
            a.jcc(Cc::E, zero);
            a.alu_ri(Alu::Cmp, RAX, 2, 4);
            a.jcc(Cc::E, nf);
            a.alu_ri(Alu::Cmp, RAX, 3, 4);
            a.jcc(Cc::E, nf);
            a.alu_ri(Alu::Cmp, RAX, 5, 4);
            a.jcc(Cc::E, den);
            a.mov_ri(RAX, -3);
            a.jmp(oth);
            a.bind(zero);
            a.alu_rr(Alu::Xor, RAX, RAX, 4);
            a.jmp(oth);
            a.bind(nf);
            a.mov_ri(RAX, -4);
            a.jmp(oth);
            a.bind(den);
            a.mov_ri(RAX, -5);
            a.bind(oth);
            a.bind(exit);
            a.alu_ri(Alu::Add, RSP, 2064, 8);
            a.pop(R14);
            a.pop(R13);
            a.pop(R12);
            a.pop(RBX);
            a.ret();
        }
        // random(buffer = rdi, count = rsi): `RtlGenRandom` (`SystemFunction036`), 1 to 256 bytes.
        let (wbad, wfail) = (a.new_label(), a.new_label());
        a.bind(rt.os[14]);
        a.alu_ri(Alu::Cmp, RSI, 1, 8);
        a.jcc(Cc::L, wbad);
        a.alu_ri(Alu::Cmp, RSI, 256, 8);
        a.jcc(Cc::G, wbad);
        a.mov_rr(RCX, RDI, 8);
        a.mov_rr(RDX, RSI, 8);
        win_call(a, IMP_RTL_GEN_RANDOM, |_| {});
        a.test_rr(RAX, RAX, 1); // a BOOLEAN in `al`
        a.jcc(Cc::E, wfail);
        a.alu_rr(Alu::Xor, RAX, RAX, 4);
        a.ret();
        a.bind(wbad);
        a.mov_ri(RAX, -2);
        a.ret();
        a.bind(wfail);
        a.mov_ri(RAX, -3);
        a.ret();
    }
    a.bind(os_error);
    // Linux: `rax` is the result, or -errno in the last 4095 values.
    let ok = a.new_label();
    a.alu_ri(Alu::Cmp, RAX, -4095, 8);
    a.jcc(Cc::B, ok);
    a.alu_ri(Alu::Cmp, RAX, -12, 8);
    a.jcc(Cc::E, nomem);
    a.alu_ri(Alu::Cmp, RAX, -22, 8);
    a.jcc(Cc::E, bad);
    a.jmp(other);
    a.bind(ok);
    a.ret();
}

/// Where a system call's routine is among [`Runtime::os`].
fn os_index(kind: OsKind) -> usize {
    OsKind::ALL.iter().position(|k| *k == kind).unwrap_or(0)
}

/// `OsKind::CpuBits`: `cpuid` leaf 1's `ecx`, the FMA bit (12) cleared unless the system saves the AVX registers
/// (`OSXSAVE` and `XCR0` bits 1 and 2), bits 32 and up from leaf 7's `ebx` (BMI1, AVX2, BMI2), and bit 62 set.
fn cpu_bits(a: &mut Asm, at: Label) {
    let (no_fma, done) = (a.new_label(), a.new_label());
    a.bind(at);
    a.push(RBX);
    a.mov_ri(RAX, 1);
    a.cpuid();
    a.mov_rr(R8, RCX, 4);
    a.alu_ri(Alu::And, RCX, 1 << 27, 4);
    a.jcc(Cc::E, no_fma);
    a.alu_rr(Alu::Xor, RCX, RCX, 4);
    a.xgetbv();
    a.alu_ri(Alu::And, RAX, 6, 4);
    a.alu_ri(Alu::Cmp, RAX, 6, 4);
    a.jcc(Cc::E, done);
    a.bind(no_fma);
    a.alu_ri(Alu::And, R8, !(1 << 12), 4);
    a.bind(done);
    // Leaf 7, when there is one: BMI1, AVX2 and BMI2 go above bit 31.
    let no_leaf7 = a.new_label();
    a.alu_rr(Alu::Xor, R9, R9, 4);
    a.alu_rr(Alu::Xor, RAX, RAX, 4);
    a.cpuid();
    a.alu_ri(Alu::Cmp, RAX, 7, 4);
    a.jcc(Cc::B, no_leaf7);
    a.mov_ri(RAX, 7);
    a.alu_rr(Alu::Xor, RCX, RCX, 4);
    a.cpuid();
    a.mov_rr(R9, RBX, 4);
    a.alu_ri(Alu::And, R9, 1 << 3 | 1 << 5 | 1 << 8, 4);
    a.bind(no_leaf7);
    a.shift_imm(Shift::Shl, R9, 32, 8);
    a.mov_ri(RAX, 1 << 62);
    a.alu_rr(Alu::Or, RAX, R8, 8);
    a.alu_rr(Alu::Or, RAX, R9, 8);
    a.pop(RBX);
    a.ret();
}
