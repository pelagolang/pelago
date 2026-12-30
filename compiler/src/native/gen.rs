//! The x86-64 code generator driver: it lays out the runtime, the data and the stop routines, then hands
//! each function to the machine IR (`x86_select.rs`, `ralloc.rs`, `x86_emit.rs`) and
//! writes the executable.

use super::elf::{self, Blob, Symbol};
use super::rt::{self, Runtime};
use super::x86::*;
use super::{pe, Os};
use crate::ir::{AbiLoc, Func, IrTy, Module};

const INT_REGS: [Reg; 6] = [RDI, RSI, RDX, RCX, R8, R9];
pub(super) const MAX_FLOAT_REGS: usize = 8;

// Tests can shrink the register set (the number of registers of each kind the allocator may use) to
// push the allocator through its spilling and splitting paths with ordinary programs.
#[cfg(test)]
thread_local! {
    pub static REG_LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
}

pub(super) fn reg_limit() -> usize {
    #[cfg(test)]
    {
        REG_LIMIT.with(|l| l.get())
    }
    #[cfg(not(test))]
    {
        // For debugging the allocators: `PELAGO_REG_LIMIT=2` keeps two registers of each kind.
        static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *LIMIT.get_or_init(|| {
            std::env::var("PELAGO_REG_LIMIT")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(usize::MAX)
        })
    }
}

/// What to build.
pub struct Options {
    /// Report leaked blocks at exit (status 3): for tests.
    pub leak_check: bool,
    pub target: Os,
    /// Keep the section headers and the symbol table (for gdb, objdump, callgrind and `perf`).
    pub symbols: bool,
    /// Where the Linux image is loaded (`None`: the usual `elf::BASE`). `pelago run` picks an address
    /// the kernel gave it, so the image never collides with the compiler's own mappings.
    pub base: Option<u64>,
    /// `--lib-path`: more directories to look for libraries in (see [`super::search_dirs`]).
    pub lib_path: Vec<String>,
    /// The program is kept and may have its own libraries beside it.
    pub beside: bool,
    /// Build a library of the `@export` functions under this file name, not a program.
    pub lib: Option<String>,
    /// The library is a static one, for a C toolchain to link, rather than a shared one.
    pub static_lib: bool,
}

/// A loop that stores at least this many bytes of one value is a `rep stos`: it starts slowly.
pub(super) const FILL_BYTES: i128 = 512;

fn is_float(t: IrTy) -> bool {
    matches!(t, IrTy::F32 | IrTy::F64)
}

/// Where an argument or parameter travels.
pub(super) enum Loc {
    Int(usize),
    Float(usize),
    Stack(usize),
}

pub(super) fn classify(tys: &[IrTy]) -> Vec<Loc> {
    let (mut i, mut f, mut s) = (0, 0, 0);
    tys.iter()
        .map(|t| {
            if *t == IrTy::V2I64 {
                // A vector takes one vector register, or a 16-byte aligned pair of stack slots.
                if f < MAX_FLOAT_REGS {
                    f += 1;
                    return Loc::Float(f - 1);
                }
                s = (s + 1) & !1;
                s += 2;
                return Loc::Stack(s - 2);
            } else if is_float(*t) {
                if f < MAX_FLOAT_REGS {
                    f += 1;
                    return Loc::Float(f - 1);
                }
            } else if i < INT_REGS.len() {
                i += 1;
                return Loc::Int(i - 1);
            }
            s += 1;
            Loc::Stack(s - 1)
        })
        .collect()
}

/// Compiles the module to an executable whose entry runs the function named `entry`.
pub fn compile(m: &Module, entry: &str, opts: &Options) -> Result<Vec<u8>, String> {
    // A program has no exports: what they would give C is only a library's to give.
    let program = (opts.lib.is_none() && !m.exports.is_empty()).then(|| {
        let mut m = m.clone();
        m.exports.clear();
        m
    });
    let m = program.as_ref().unwrap_or(m);
    let marked = super::mark_calls_c(m);
    let m = marked.as_ref().unwrap_or(m);
    // A static library does not link its C inputs: it carries them along.
    let plain = opts.static_lib.then(|| super::without_static(m)).flatten();
    let inputs = plain.as_ref().map_or(&[][..], |p| &p.1[..]);
    let m = plain.as_ref().map_or(m, |p| &p.0);
    if !matches!(opts.target, super::Os::Linux | super::Os::Windows) && super::uses_process(m) {
        return Err(super::PROCESS_REFUSED.to_string());
    }
    if !matches!(opts.target, Os::Linux | Os::Windows) && super::uses_foreign(m) {
        return Err(super::FOREIGN_REFUSED.to_string());
    }
    // C objects and static libraries that the program names are read and resolved first: they may ask the
    // loader for more library functions.
    let linked = match crate::link::has_static(m) {
        true => Some(crate::link::link(m, opts.target, super::Arch::X86_64)?),
        false => None,
    };
    let m = linked.as_ref().map_or(m, |(with, _)| with);
    let linked = linked.as_ref().map(|(_, l)| l);
    if let Some(what) = opts
        .lib
        .as_ref()
        .and(linked)
        .and_then(|l| l.position_dependent())
    {
        return Err(format!(
            "{what}: a shared library moves in memory, and this C code holds a fixed address: compile it with `-fPIC`"
        ));
    }
    let library = opts.lib.is_some();
    if library {
        super::check_library(m)?;
    }
    let main_fn = m.funcs.iter().position(|f| f.name == entry);
    if main_fn.is_none() && !library {
        return Err(format!("no function `{entry}`"));
    }
    let mut g = Gen::new(m);
    g.foreign_slots = super::foreign_slots(m, opts.target);
    g.win = opts.target == Os::Windows;
    let main_label = main_fn.map(|i| g.funcs[i]);
    let mut main_label = main_label.unwrap_or_else(|| g.a.new_label());
    // A library never runs `main`; a concurrent one has something else to run when it is loaded.
    if library && m.concurrent {
        let start = m
            .funcs
            .iter()
            .position(|f| f.name == crate::lower::LIBRARY_START);
        main_label = g.funcs[start.ok_or("the library has no start function")?];
    }
    let mut uses = super::Uses::of_for(m, opts.target);
    uses.library = library;
    let rt = rt::emit_for(
        &mut g.a,
        &mut g.ro,
        &mut g.data,
        main_label,
        opts.leak_check,
        opts.target,
        uses,
        &used_files(m),
    );
    g.rt = Some(rt);
    // Room for the linked constants and data goes in before the program's zeroed blocks are placed.
    let mut place = linked.map(|l| crate::native::place::Placed::new(l, &mut g.ro, &mut g.data));
    if let Some(l) = linked {
        g.foreign_direct = l.entry.iter().map(|e| e.map(|_| g.a.new_label())).collect();
    }
    let mut bss = g.place_data(opts.target == Os::Linux);
    if let Some(p) = &mut place {
        bss = p.zeroed(g.data.len(), bss);
    }
    // Callees are selected and allocated first, so that a call can be told what its callee writes;
    // the code is laid out in the order of the module.
    let mut sets: Vec<Option<super::mir::RegSet>> = vec![None; m.funcs.len()];
    let mut mfuncs: Vec<Option<super::mir::MFunc>> = (0..m.funcs.len()).map(|_| None).collect();
    for i in super::clobber::order(m) {
        let (mf, w) = g.prepare(&m.funcs[i], &sets)?;
        sets[i] = Some(w);
        mfuncs[i] = Some(mf);
    }
    let mut syms = Vec::new();
    for (i, f) in m.funcs.iter().enumerate() {
        let mf = mfuncs[i].take().expect("every function is prepared");
        align_function(&mut g.a, &f.name, &mf);
        let start = g.a.here();
        // On Windows C's convention is not the one our functions use: a callback gets an entry that
        // moves the arguments over, and the body follows it.
        let public = g.funcs[i];
        if f.c_callback && g.win {
            g.funcs[i] = g.a.new_label();
            g.callback_entry(public, g.funcs[i], f);
        }
        g.function(i, mf);
        g.funcs[i] = public;
        syms.push(Symbol {
            name: f.name.clone(),
            offset: start as u64,
            size: (g.a.here() - start) as u64,
        });
    }
    let mut exported = Vec::new();
    if library {
        for e in &m.exports {
            let body = m.funcs.iter().position(|f| f.name == e.func);
            let body = body.ok_or_else(|| format!("no function `{}`", e.func))?;
            exported.push((e.symbol.clone(), syms[body].offset));
        }
    }
    // After the functions, so only the stubs that a check jumps to are emitted.
    g.stop_stubs();
    if opts.static_lib {
        // The C runtime of Windows passes the start code nothing; it expects the arguments of `DllMain`.
        let mut init = 0;
        if opts.target == Os::Windows {
            let start = g.a.new_label();
            g.a.bind_at(start, 0);
            init = g.a.here() as u64;
            g.a.mov_ri(RDX, 1);
            g.a.jmp(start);
        }
        let (code, refs) = g.a.relocatable()?;
        let program = super::obj::Program {
            code,
            refs,
            rodata: g.ro.bytes,
            data_tail: g.data.tail,
            data: g.data.bytes,
            bss: bss as u64,
            exports: exported,
            imports: Vec::new(),
            init,
        };
        return super::static_library(m, program, inputs, opts.target, super::Arch::X86_64);
    }
    if let Some(p) = &mut place {
        p.code(&mut g.a.code)?;
        for (l, at) in g.foreign_direct.iter().zip(p.entries()) {
            if let (Some(l), Some(at)) = (l, at) {
                g.a.bind_at(*l, at);
            }
        }
        g.a.rebases = p.rebases();
        g.a.fixed = p.needs_fixed_address();
    }
    // Position independent, unless a linked object holds an address that cannot be adjusted.
    let default_base = if g.a.fixed { elf::BASE } else { 0 };
    let program = |g: &Gen| match opts.target {
        Os::Linux if super::uses_foreign(m) => elf::write_dyn(
            &g.a,
            opts.base.unwrap_or(default_base),
            &g.ro,
            &g.data,
            bss,
            opts.symbols.then_some(&syms[..]),
            &super::dynamic_imports(
                m,
                Os::Linux,
                &super::search_dirs(m, Os::Linux, &opts.lib_path, opts.beside),
            ),
        ),
        Os::Linux => elf::write(
            &g.a,
            opts.base.unwrap_or(default_base),
            &g.ro,
            &g.data,
            bss,
            opts.symbols.then_some(&syms[..]),
        ),
        Os::Windows => pe::write(&g.a, &g.ro, &g.data, bss, &super::windows_imports(m)),
        Os::MacOs => Err("macOS programs are built for AArch64 only (use --arch=aarch64)".into()),
    };
    let write = |g: &Gen| {
        let Some(name) = &opts.lib else {
            return program(g);
        };
        if opts.target == Os::Windows {
            let dll = pe::Dll {
                name: name.clone(),
                exports: exported.clone(),
            };
            let imports = super::windows_imports(m);
            return pe::write_dll(&g.a, &g.ro, &g.data, bss, &imports, &dll);
        }
        let dynamic = super::library_imports(m, &opts.lib_path);
        let shared = elf::Shared {
            name: name.clone(),
            exports: exported.clone(),
        };
        elf::write_shared(&g.a, &g.ro, &g.data, bss, &dynamic, &shared)
    };
    let image = write(&g)?;
    let Some(p) = place else {
        return Ok(image);
    };
    // The addresses are known now: relocate the linked parts and write again, at the same size.
    let addrs = g.a.seen.get();
    p.apply(
        addrs,
        opts.target,
        &g.foreign_slots,
        &mut g.a.code,
        &mut g.ro,
        &mut g.data,
    )?;
    write(&g)
}

/// Where a function starts, before its code is emitted.
///
/// A function starts 16 bytes before a cache line: where the hot code of a function falls
/// in its lines (and so what a call and return cost) must not depend on how big the runtime
/// in front of it is. Measured on `fib` and `tak`, a start 48 bytes into a line is the best
/// of the four (the worst of them is 25 percent slower on `fib`).
/// A function the source marks cold by its name (`...Slow`, `..._slow`) is not padded: nothing hot is in it.
/// A tiny one with no loop and no call has no hot spot to place: it only has to stay in one line.
pub(super) fn align_function(a: &mut Asm, name: &str, mf: &super::mir::MFunc) {
    if !(name.ends_with("Slow") || name.ends_with("_slow")) {
        if is_tiny_leaf(mf) {
            a.align(32, 31);
        } else {
            a.align(64, 63);
            a.nops(48);
        }
    }
}

/// Whether `f` is a few instructions with no call and no jump backwards.
fn is_tiny_leaf(f: &super::mir::MFunc) -> bool {
    let size: usize = f.blocks.iter().map(|b| b.insts.len()).sum();
    size <= TINY_INSTS
        && (0..f.blocks.len()).all(|b| {
            super::mir::successors(f, b).iter().all(|&s| s > b)
                && f.blocks[b].insts.iter().all(|i| i.clobbers.is_empty())
        })
}

const TINY_INSTS: usize = 24;

pub(super) struct Gen<'m> {
    pub(super) m: &'m Module,
    pub(super) a: Asm,
    pub(super) ro: Blob,
    pub(super) data: Blob,
    pub(super) funcs: Vec<Label>,
    pub(super) data_off: Vec<u32>,
    pub(super) rt: Option<Runtime>,
    /// Table of function addresses in `.data` that calls go through (tiered runtime), if any.
    pub(super) slots: Option<u32>,
    /// Registers the allocator may use (`None`: all, unless `PELAGO_REG_LIMIT` says otherwise).
    pub(super) limit: Option<usize>,
    /// Ignores the variables that print what is compiled.
    pub(super) quiet: bool,
    /// The table entry of each function of `m` (empty: its own number), and the counter the code adds to.
    pub(super) slot_map: Vec<u32>,
    pub(super) counter: Option<u32>,
    pub(super) foreign_slots: Vec<u32>,
    pub(super) foreign_direct: Vec<Option<Label>>,
    pub(super) win: bool,
    stop_div0: Label,
    stop_shift: Label,
    stop_overflow: Label,
    stop_unreachable: Label,
    /// The entries of those routines that take the place in `rdx`, by `SYM_*` number.
    stop_at: [Label; 4],
    pub(super) traps: super::x86_emit::Traps,
}

impl<'m> Gen<'m> {
    pub(super) fn new(m: &'m Module) -> Gen<'m> {
        let mut a = Asm::new();
        a.pad_jumps = true;
        Gen::new_in(m, a)
    }

    /// A generator that emits into `a` (which may already hold labels, see `Asm::chunk_after`).
    pub(super) fn new_in(m: &'m Module, mut a: Asm) -> Gen<'m> {
        let funcs = m.funcs.iter().map(|_| a.new_label()).collect();
        let (d, s, o, u) = (a.new_label(), a.new_label(), a.new_label(), a.new_label());
        let stop_at = [(); 4].map(|_| a.new_label());
        Gen {
            m,
            a,
            ro: Blob::default(),
            data: Blob::default(),
            funcs,
            data_off: Vec::new(),
            foreign_slots: Vec::new(),
            foreign_direct: Vec::new(),
            win: false,
            rt: None,
            slots: None,
            limit: None,
            quiet: false,
            slot_map: Vec::new(),
            counter: None,
            stop_div0: d,
            stop_shift: s,
            stop_overflow: o,
            stop_unreachable: u,
            stop_at,
            traps: Default::default(),
        }
    }

    /// The entry C calls on Windows x64 for a callback (at most four parameters): it keeps `rsi`, `rdi` and
    /// `xmm6` to `xmm15`, which C expects back and our code may change, and puts the arguments, which C
    /// passes by position, where our convention has them.
    fn callback_entry(&mut self, public: Label, body: Label, f: &Func) {
        const WIN_INT: [Reg; 4] = [RCX, RDX, R8, R9];
        const OWN_INT: [Reg; 4] = [RDI, RSI, RDX, RCX];
        let a = &mut self.a;
        a.bind(public);
        a.push(RBP);
        a.mov_rr(RBP, RSP, 8);
        a.push(RDI);
        a.push(RSI);
        a.alu_ri(Alu::Sub, RSP, 160, 8);
        for k in 0..10u8 {
            a.movups_store(mem(RSP, 16 * i32::from(k)), Xmm(6 + k));
        }
        // A function with a C convention of its own reads the registers where C left them; its stack
        // arguments, past the 32 bytes above the return address, move down to where it looks for them.
        let stack = f.c_abi.as_ref().map_or(0, |c| {
            c.params
                .iter()
                .filter(|l| matches!(l, AbiLoc::Stack { .. }))
                .count()
        });
        // Their places are numbered by position, so the first one is the fifth.
        let moved = if stack == 0 {
            0
        } else {
            (8 * (4 + stack as i32) + 15) & !15
        };
        if moved > 0 {
            a.alu_ri(Alu::Sub, RSP, moved, 8);
            for k in 0..stack as i32 {
                a.load(RAX, mem(RBP, 48 + 8 * k), 8);
                a.store(mem(RSP, 8 * (4 + k)), RAX, 8);
            }
        }
        // Each destination is written after every later position has its source still in place.
        let (mut ints, mut floats) = (0, 0u8);
        let params: &[IrTy] = if f.c_abi.is_some() { &[] } else { &f.params };
        for (pos, t) in params.iter().enumerate() {
            if t.is_float() {
                if usize::from(floats) != pos {
                    a.fmov_rr(Xmm(floats), Xmm(pos as u8));
                }
                floats += 1;
            } else {
                a.mov_rr(OWN_INT[ints], WIN_INT[pos], 8);
                ints += 1;
            }
        }
        a.call(body);
        if moved > 0 {
            a.alu_ri(Alu::Add, RSP, moved, 8);
        }
        for k in 0..10u8 {
            a.movups_load(Xmm(6 + k), mem(RSP, 16 * i32::from(k)));
        }
        a.alu_ri(Alu::Add, RSP, 160, 8);
        a.pop(RSI);
        a.pop(RDI);
        a.pop(RBP);
        a.ret();
    }

    fn rt(&self) -> &Runtime {
        self.rt.as_ref().expect("the runtime is emitted first")
    }

    /// All static data goes into `.data` (the lowering writes to some tables at run time).
    pub(super) fn place_data(&mut self, bss: bool) -> usize {
        self.data.hole = self.m.hole.clone();
        let (offs, zeroed) = super::place_module_data(
            &super::used_data(self.m),
            &mut self.data,
            bss,
            &super::used_files_on_disk(self.m),
        );
        self.data_off = offs;
        zeroed
    }

    /// The shared exits for the checks that stop the program.
    pub(super) fn stop_stubs(&mut self) {
        // The stubs that say where first: each loads its place and joins the shared routine at its `_at` entry.
        let places = std::mem::take(&mut self.traps.order);
        for (sym, loc, label) in places {
            self.a.bind(label);
            self.a.mov_ri(RDX, i64::from(loc));
            let at = self.stop_at[sym as usize];
            self.a.jmp(at);
        }
        // Only reached by `jcc`; a stub that no check names is left out, with its message.
        for (i, (label, msg)) in [
            (self.stop_div0, "division by zero"),
            (self.stop_shift, "shifted by the width or more"),
            (self.stop_overflow, "arithmetic overflow"),
            (self.stop_unreachable, "reached unreachable code"),
        ]
        .into_iter()
        .enumerate()
        {
            let at = self.stop_at[i];
            let by_place = self.a.is_referenced(at);
            if !self.a.is_referenced(label) && !by_place {
                continue;
            }
            let off = self.ro.add(msg.as_bytes(), 1);
            if self.a.is_referenced(label) {
                // A check with no place: the place is none.
                self.a.bind(label);
                self.a.alu_rr(Alu::Xor, RDX, RDX, 4);
            }
            self.a.bind(at);
            self.a.lea_sect(RDI, Sect::Rodata, off);
            self.a.mov_ri(RSI, msg.len() as i64);
            let stop = self.rt().stop_at;
            self.a.call(stop);
        }
    }

    /// The `Sym` numbers of the module's rarely called functions (see `MFunc::cold_syms`).
    pub(super) fn cold_syms(&self, base: u32) -> Vec<u32> {
        (0..self.m.funcs.len() as u32)
            .filter(|i| crate::ir::opt::is_cold(&self.m.funcs[*i as usize].name))
            .map(|i| base + i)
            .collect()
    }

    /// Selects and allocates `f`; also gives the registers a call of it destroys.
    pub(super) fn prepare(
        &mut self,
        f: &Func,
        sets: &[Option<super::mir::RegSet>],
    ) -> Result<(super::mir::MFunc, super::mir::RegSet), String> {
        let Some(mut mf) = super::x86_select::select(f, &self.m.funcs, &self.m.foreign, self.win)
        else {
            return Err(format!(
                "`{}` uses a value the x86-64 selector does not handle",
                f.name
            ));
        };
        mf.cold_syms = self.cold_syms(super::x86_mir::SYM_FUNC);
        let target = super::x86_mir::X86::new();
        super::clobber::narrow_calls(
            &mut mf,
            &target,
            super::x86_mir::op::CALL,
            super::x86_mir::SYM_FUNC,
            sets,
        );
        if cfg!(debug_assertions) {
            super::mir::verify(&mf, &target)?;
        }
        let dump = !self.quiet && std::env::var("PELAGO_MIR_DUMP").is_ok_and(|v| v == "1");
        if dump {
            eprintln!("{}", mf.print(&target));
        }
        super::ralloc::allocate(&mut mf, &target, self.limit.unwrap_or_else(reg_limit));
        if dump {
            eprintln!("after allocation:\n{}", mf.print(&target));
        }
        // The probe of a big frame writes `r10` and `r11` without saying so.
        let hidden = super::mir::RegSet::of(&[super::x86_mir::R10, super::x86_mir::R11]);
        let w = super::clobber::written(&mf, &target, hidden);
        Ok((mf, w))
    }

    pub(super) fn function(&mut self, fi: usize, mf: super::mir::MFunc) {
        let label = self.funcs[fi];
        let mut env = super::x86_emit::Env {
            a: &mut self.a,
            ro: &mut self.ro,
            funcs: &self.funcs,
            data_off: &self.data_off,
            foreign_slots: &self.foreign_slots,
            foreign_direct: &self.foreign_direct,
            stops: [
                self.stop_div0,
                self.stop_shift,
                self.stop_overflow,
                self.stop_unreachable,
            ],
            rt: self.rt.as_ref().expect("the runtime is emitted first"),
            traps: &mut self.traps,
            slots: self.slots,
            slot_map: &self.slot_map,
            counter: self.counter,
        };
        super::x86_emit::emit(&mut env, &mf, label);
    }
}

/// The names of the source files that a stop of the module can name, in file-number order; an empty name for a
/// file none of them names (the runtime keeps no text for it).
pub(super) fn used_files(m: &Module) -> Vec<String> {
    use crate::ir::{BinOp, Op, Term};
    let mut used = vec![false; m.files.len()];
    let mut mark = |loc: crate::span::Span| {
        if let Some((f, _)) = loc.place() {
            if let Some(u) = used.get_mut(f as usize - 1) {
                *u = true;
            }
        }
    };
    for f in &m.funcs {
        for i in &f.insts {
            let traps = match &i.op {
                Op::Checked(..) | Op::CheckedIf(..) => true,
                Op::Bin(o, ..) => matches!(
                    o,
                    BinOp::Div
                        | BinOp::Rem
                        | BinOp::UDiv
                        | BinOp::URem
                        | BinOp::Shl
                        | BinOp::Shr
                        | BinOp::UShr
                ),
                _ => false,
            };
            if traps {
                mark(i.span);
            }
        }
        for b in &f.blocks {
            if let Some(Term::Stop(_, at)) = &b.term {
                mark(*at);
            }
        }
    }
    m.files
        .iter()
        .zip(used)
        .map(|(n, u)| if u { n.clone() } else { String::new() })
        .collect()
}
