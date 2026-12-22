//! Address space and memory protection for the tiered runtime on macOS (Apple Silicon): the same calls
//! `load.rs` has for Linux (`reserve`, `protect`, `release`), made through the system library, which the
//! compiler is linked with.
//!
//! Code is written while its pages are read-write and executed only after they are made read-execute
//! (W^X), which needs no `MAP_JIT` in a process without the hardened runtime, as the compiler is. Pages
//! are 16 KiB, and the instruction cache is brought up to date for pages that become executable.

use std::ffi::c_void;

extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, off: i64)
        -> *mut c_void;
    fn mprotect(addr: *mut c_void, len: usize, prot: i32) -> i32;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
}

const PROT_NONE: i32 = 0;
const PROT_EXEC: i32 = 4;
const MAP_PRIVATE: i32 = 0x0002;
const MAP_NORESERVE: i32 = 0x0040;
const MAP_ANON: i32 = 0x1000;

/// The size of the address space a program is given (see [`reserve`]).
pub const WINDOW_SIZE: u64 = WINDOW as u64;

/// Address space asked from the system for a program: its code, constants and data must fit.
const WINDOW: usize = 256 << 20;

/// Reserves address space for a program and gives its start (page aligned).
pub fn reserve() -> Result<u64, String> {
    let flags = MAP_PRIVATE | MAP_ANON | MAP_NORESERVE;
    // SAFETY: a new mapping with no access, which nothing else refers to.
    let p = unsafe { mmap(std::ptr::null_mut(), WINDOW, PROT_NONE, flags, -1, 0) };
    if p as isize == -1 {
        return Err("no address space for the program".into());
    }
    Ok(p as u64)
}

/// Changes the protection of pages inside a window; `prot` is 1 read, 2 write, 4 execute (as on Linux).
pub fn protect(addr: u64, len: u64, prot: i32) -> Result<(), String> {
    let (at, len) = (addr as *mut c_void, len as usize);
    // SAFETY: the caller names pages of a window it owns.
    unsafe {
        if mprotect(at, len, prot) != 0 {
            return Err("cannot change the protection of the program's memory".into());
        }
        if prot & PROT_EXEC != 0 {
            sys_icache_invalidate(at, len);
        }
    }
    Ok(())
}

/// Gives back what [`reserve`] took, when the program cannot run after all.
pub fn release(base: u64) {
    // SAFETY: the window was mapped by `reserve` and nothing runs in it.
    unsafe {
        munmap(base as *mut c_void, WINDOW);
    }
}
