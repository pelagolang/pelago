//! Address space and memory protection for the tiered runtime on Windows: the same few calls as `load.rs`
//! has for Linux (`reserve`, `protect`, `release`), made with `VirtualAlloc`, `VirtualProtect` and
//! `VirtualFree`.
//!
//! A window is reserved with no access; `protect` commits the pages it is asked about (committing pages
//! that are already committed does nothing) and then sets their protection, so code is written while its
//! pages are read-write and executed only after they are made read-execute (W^X, as on Linux).

use std::ffi::c_void;

extern "system" {
    fn VirtualAlloc(addr: *mut c_void, size: usize, kind: u32, protect: u32) -> *mut c_void;
    fn VirtualProtect(addr: *mut c_void, size: usize, new: u32, old: *mut u32) -> i32;
    fn VirtualFree(addr: *mut c_void, size: usize, kind: u32) -> i32;
    fn GetCurrentProcess() -> isize;
    fn FlushInstructionCache(process: isize, addr: *const c_void, size: usize) -> i32;
}

const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;
const PAGE_NOACCESS: u32 = 0x01;
const PAGE_READONLY: u32 = 0x02;
const PAGE_READWRITE: u32 = 0x04;
const PAGE_EXECUTE_READ: u32 = 0x20;
const PAGE_EXECUTE_READWRITE: u32 = 0x40;

/// The size of the address space a program is given (see [`reserve`]).
pub const WINDOW_SIZE: u64 = WINDOW as u64;

/// Address space asked from the system for a program: its code, constants and data must fit.
const WINDOW: usize = 256 << 20;

/// Reserves address space for a program and gives its start (64 KiB aligned, as the system gives it).
pub fn reserve() -> Result<u64, String> {
    // SAFETY: a reservation with no access, which nothing else refers to.
    let p = unsafe { VirtualAlloc(std::ptr::null_mut(), WINDOW, MEM_RESERVE, PAGE_NOACCESS) };
    if p.is_null() {
        return Err("no address space for the program".into());
    }
    Ok(p as u64)
}

/// Changes the protection of pages inside a window; `prot` is 1 read, 2 write, 4 execute (as on Linux).
pub fn protect(addr: u64, len: u64, prot: i32) -> Result<(), String> {
    let flag = match (prot & 1 != 0, prot & 2 != 0, prot & 4 != 0) {
        (_, true, true) => PAGE_EXECUTE_READWRITE,
        (_, true, false) => PAGE_READWRITE,
        (_, false, true) => PAGE_EXECUTE_READ,
        (true, false, false) => PAGE_READONLY,
        _ => PAGE_NOACCESS,
    };
    // SAFETY: the caller names pages of a window it owns.
    unsafe {
        if VirtualAlloc(
            addr as *mut c_void,
            len as usize,
            MEM_COMMIT,
            PAGE_READWRITE,
        )
        .is_null()
        {
            return Err("cannot commit the program's memory".into());
        }
        let mut old = 0u32;
        if VirtualProtect(addr as *mut c_void, len as usize, flag, &mut old) == 0 {
            return Err("cannot change the protection of the program's memory".into());
        }
        // AArch64 does not keep the instruction cache in step with writes by itself.
        if prot & 4 != 0
            && FlushInstructionCache(GetCurrentProcess(), addr as *const c_void, len as usize) == 0
        {
            return Err("cannot flush the instruction cache".into());
        }
    }
    Ok(())
}

/// Gives back what [`reserve`] took, when the program cannot run after all.
pub fn release(base: u64) {
    // SAFETY: the window was reserved by `reserve` and nothing runs in it.
    unsafe {
        VirtualFree(base as *mut c_void, 0, MEM_RELEASE);
    }
}
