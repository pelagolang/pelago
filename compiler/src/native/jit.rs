//! The tiered runtime's engine (x86-64 Linux first): a program compiled function by function into
//! executable memory it owns, calling its functions through a table so a function can later be
//! replaced by better code without touching the code that calls it.
//!
//! The memory is a window of address space ([`super::load::reserve`]):
//!
//! ```text
//!   ro      constants: strings, stop messages (grows while functions are compiled; the host writes it)
//!   data    the runtime's state, the program's static data, the function table, then zeroed space
//!   code    the runtime, then one chunk per compiled function (append only, never modified)
//! ```
//!
//! Code is written while its pages are writable and executed only after they are made executable (W^X:
//! no page is ever both). A chunk is compiled against the runtime already in memory: its calls into the
//! runtime are absolute (`Asm::chunk_after`), and its calls to other functions go through the table
//! (`call [rip + slot]`). A function is replaced by storing the address of its new code in its slot.
//!
//! The semantics are the IR's, so they do not depend on the tier: a tier only changes how the same
//! operations are compiled (`limit`: registers the allocator may use; the IR given to it).

use super::elf::Blob;
use super::gen::{used_files, Gen};
use super::load::{protect, WINDOW_SIZE};
use super::x86::{Asm, Sect, SectAddrs};
use super::Os;
use crate::ir::Module;

const PAGE: u64 = 0x1000;
const PROT_R: i32 = 1;
const PROT_W: i32 = 2;
const PROT_X: i32 = 4;
/// Room for constants (the data the lowering makes is in `data`; this is for strings and messages).
const RO_CAPACITY: u64 = 8 << 20;
/// Functions the table has room for beyond the module's own (code the optimiser makes later).
const SPARE_SLOTS: usize = 256;

fn up(v: u64, a: u64) -> u64 {
    v.div_ceil(a) * a
}

/// The functions `main` (function `root`) can call or take the address of, in module order.
fn reachable(m: &Module, root: usize) -> Vec<usize> {
    use crate::ir::Op;
    let mut seen = vec![false; m.funcs.len()];
    seen[root] = true;
    let mut stack = vec![root];
    while let Some(x) = stack.pop() {
        let f = &m.funcs[x];
        for &i in f.blocks.iter().flat_map(|b| b.insts.iter()) {
            if let Op::Call(c, _) | Op::FuncAddr(c) = &f.insts[i].op {
                if !seen[c.0 as usize] {
                    seen[c.0 as usize] = true;
                    stack.push(c.0 as usize);
                }
            }
        }
    }
    (0..m.funcs.len()).filter(|i| seen[*i]).collect()
}

/// A program in memory.
pub struct Jit<'m> {
    g: Gen<'m>,
    rt_asm: Asm,
    ro_at: u64,
    data_at: u64,
    code_at: u64,
    /// Where the next chunk goes (page aligned).
    cursor: u64,
    end: u64,
    slots: u32,
    /// Bytes of `ro` already in memory.
    ro_written: usize,
    /// The program's entry: the runtime's start.
    pub entry: usize,
}

impl<'m> Jit<'m> {
    /// Maps the runtime, the data and a first compile of every function of `m` (`limit` registers each:
    /// 0 keeps every value in a frame slot). Nothing runs. `base` comes from [`super::load::reserve`].
    pub fn start(m: &'m Module, base: u64, limit: usize) -> Result<Jit<'m>, String> {
        if super::uses_process(m) {
            return Err(super::PROCESS_REFUSED.to_string());
        }
        let main_fn = m
            .funcs
            .iter()
            .position(|f| f.name == "main")
            .ok_or("no function `main`")?;
        let mut g = Gen::new(m);
        g.limit = Some(limit);
        let main_label = g.funcs[main_fn];
        let rt = super::rt::emit_for(
            &mut g.a,
            &mut g.ro,
            &mut g.data,
            main_label,
            false,
            Os::Linux,
            super::Uses::ALL,
            &used_files(m),
        );
        g.rt = Some(rt);
        let slots = g.data.add_zero(8 * (m.funcs.len() + SPARE_SLOTS), 8);
        g.slots = Some(slots);
        let bss = g.place_data(true);
        // `_start` calls `main` straight; here that call lands on a jump through the table.
        g.a.align(16, 15);
        g.a.bind(main_label);
        g.a.jmp_mem_sect(Sect::Data, slots + 8 * main_fn as u32);

        let ro_at = base;
        let data_at = base + RO_CAPACITY;
        let data_len = g.data.bytes.len() as u64 + bss as u64;
        let code_at = up(data_at + data_len, 0x1_0000);
        if code_at + (1 << 20) > base + WINDOW_SIZE {
            return Err("the program's data does not fit its window".into());
        }
        protect(base, code_at - base, PROT_R | PROT_W)?;
        // SAFETY: the data pages were just made writable inside our window; the blob fits (checked above).
        unsafe {
            let dst = data_at as *mut u8;
            std::ptr::copy_nonoverlapping(g.data.bytes.as_ptr(), dst, g.data.bytes.len());
        }
        let addrs = SectAddrs {
            text: code_at,
            rodata: ro_at,
            data: data_at,
            idata: 0,
        };
        let rt_code = g.a.finish(addrs)?;
        let rt_asm = std::mem::take(&mut g.a);
        let mut jit = Jit {
            g,
            rt_asm,
            ro_at,
            data_at,
            code_at,
            cursor: code_at,
            end: base + WINDOW_SIZE,
            slots,
            ro_written: 0,
            entry: code_at as usize,
        };
        jit.install(&rt_code)?;
        // Only what `main` can reach: the rest of the library is never called.
        for fi in reachable(m, main_fn) {
            jit.compile(fi)?;
        }
        jit.sync_ro()?;
        Ok(jit)
    }

    /// Writes `bytes` at the cursor, makes them executable and moves the cursor to the next page.
    fn install(&mut self, bytes: &[u8]) -> Result<u64, String> {
        let at = self.cursor;
        let len = up(bytes.len().max(1) as u64, PAGE);
        if at + len > self.end {
            return Err("out of room for code".into());
        }
        protect(at, len, PROT_R | PROT_W)?;
        // SAFETY: the pages are in our window and writable until the protect below.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), at as *mut u8, bytes.len()) };
        protect(at, len, PROT_R | PROT_X)?;
        self.cursor = at + len;
        Ok(at)
    }

    /// Copies the constants added since the last time into memory.
    fn sync_ro(&mut self) -> Result<(), String> {
        let ro: &Blob = &self.g.ro;
        if ro.bytes.len() as u64 > RO_CAPACITY {
            return Err("out of room for constants".into());
        }
        let n = ro.bytes.len();
        // SAFETY: the constants area is inside the window and writable.
        unsafe {
            std::ptr::copy_nonoverlapping(
                ro.bytes[self.ro_written..].as_ptr(),
                (self.ro_at + self.ro_written as u64) as *mut u8,
                n - self.ro_written,
            );
        }
        self.ro_written = n;
        Ok(())
    }

    /// Compiles function `fi` of the module into a chunk of its own and puts it in its table entry.
    fn compile(&mut self, fi: usize) -> Result<u64, String> {
        let m = self.g.m;
        let none = vec![None; m.funcs.len()];
        let (mf, _) = self.g.prepare(&m.funcs[fi], &none)?;
        self.g.a = Asm::chunk_after(&self.rt_asm, self.code_at);
        self.g.traps = Default::default();
        self.g.function(fi, mf);
        self.g.stop_stubs();
        let chunk = std::mem::take(&mut self.g.a);
        let start = chunk
            .label_offset(self.g.funcs[fi])
            .ok_or("the function was not emitted")? as u64;
        let addrs = SectAddrs {
            text: self.cursor,
            rodata: self.ro_at,
            data: self.data_at,
            idata: 0,
        };
        let code = chunk.finish(addrs)?;
        // The constants first: the code may name what this function just added.
        self.sync_ro()?;
        let at = self.install(&code)?;
        let entry = at + start;
        // SAFETY: the slot is in the data area, 8-byte aligned; a store is atomic on x86-64.
        unsafe {
            let slot = (self.data_at + u64::from(self.slots) + 8 * fi as u64) as *mut u64;
            std::ptr::write_volatile(slot, entry);
        }
        Ok(entry)
    }
}
