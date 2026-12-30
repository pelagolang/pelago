//! The AArch64 code generator driver: it lays out the runtime and the data, then hands each function to
//! the machine IR (`a64_select.rs`, `ralloc.rs`, `a64_emit.rs`) and writes the
//! executable. The rules for division, shifts, overflow and NaN are the same as on x86-64.

use super::a64::*;
use super::elf::{self, Blob, Symbol};
use super::gen::Options;
use super::rt_a64::{self, Runtime};
use super::Os;
use crate::ir::{Func, IrTy, Module};

const INT_REGS: [Reg; 8] = [X0, X1, X2, X3, X4, X5, X6, X7];
const MAX_FLOAT_REGS: usize = 8;

/// Compiles the module to an AArch64 Linux executable whose entry runs the function named `entry`.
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
    // C objects and static libraries that the program names are read and resolved first: they may ask the
    // loader for more library functions.
    let linked = match crate::link::has_static(m) {
        true => Some(crate::link::link(m, opts.target, super::Arch::Aarch64)?),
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
    g.os = opts.target;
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
    let rt = rt_a64::emit_for(
        &mut g.a,
        &mut g.ro,
        &mut g.data,
        main_label,
        opts.leak_check,
        opts.target,
        uses,
        &super::gen::used_files(m),
    );
    g.rt = Some(rt);
    // Room for the linked constants and data goes in before the program's zeroed blocks are placed.
    let mut place = linked.map(|l| crate::native::place::Placed::new(l, &mut g.ro, &mut g.data));
    if let Some(l) = linked {
        g.foreign_direct = l.entry.iter().map(|e| e.map(|_| g.a.new_label())).collect();
    }
    g.data.hole = m.hole.clone();
    let (offs, mut bss) = super::place_module_data(
        &super::used_data(m),
        &mut g.data,
        opts.target == Os::Linux,
        &super::used_files_on_disk(m),
    );
    g.data_off = offs;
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
        g.a.align(16);
        let start = g.a.here();
        g.function(i, mfuncs[i].take().expect("every function is prepared"));
        syms.push(Symbol {
            name: f.name.clone(),
            offset: start as u64,
            size: (g.a.here() - start) as u64,
        });
    }
    // What a library gives its users: the symbol of each export and where its code starts.
    let mut exported = Vec::new();
    if opts.lib.is_some() {
        for e in &m.exports {
            let body = m.funcs.iter().position(|f| f.name == e.func);
            let body = body.ok_or_else(|| format!("no function `{}`", e.func))?;
            exported.push((e.symbol.clone(), syms[body].offset));
        }
    }
    if opts.static_lib {
        // The C runtime of Windows passes the start code nothing; it expects the arguments of `DllMain`.
        let mut init = 0;
        if opts.target == Os::Windows {
            let start = g.a.new_label();
            g.a.bind_at(start, 0);
            init = g.a.here() as u64;
            g.a.mov_ri(X1, 1);
            g.a.b(start);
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
        return super::static_library(m, program, inputs, opts.target, super::Arch::Aarch64);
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
        Os::Linux if super::uses_foreign(m) => elf::write_a64_dyn(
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
        Os::Linux => elf::write_a64(
            &g.a,
            opts.base.unwrap_or(default_base),
            &g.ro,
            &g.data,
            bss,
            opts.symbols.then_some(&syms[..]),
        ),
        Os::Windows => super::pe::write_a64(&g.a, &g.ro, &g.data, bss, &super::windows_imports(m)),
        Os::MacOs => super::macho::write_a64(
            &g.a,
            &g.ro,
            &g.data,
            bss,
            &super::macos_imports(m),
            &super::search_dirs(m, Os::MacOs, &opts.lib_path, opts.beside),
        ),
    };
    // A library is written by its own writers, a program by these.
    let write = |g: &Gen| {
        let Some(name) = &opts.lib else {
            return program(g);
        };
        if opts.target == Os::Windows {
            let dll = super::pe::Dll {
                name: name.clone(),
                exports: exported.clone(),
            };
            let imports = super::windows_imports(m);
            return super::pe::write_a64_dll(&g.a, &g.ro, &g.data, bss, &imports, &dll);
        }
        if opts.target == Os::MacOs {
            let dylib = super::macho::Dylib {
                name: name.clone(),
                exports: exported.clone(),
            };
            return super::macho::write_a64_dylib(
                &g.a,
                &g.ro,
                &g.data,
                bss,
                &super::macos_imports(m),
                &super::search_dirs(m, Os::MacOs, &opts.lib_path, true),
                &dylib,
            );
        }
        let shared = elf::Shared {
            name: name.clone(),
            exports: exported.clone(),
        };
        let dynamic = super::library_imports(m, &opts.lib_path);
        elf::write_a64_shared(&g.a, &g.ro, &g.data, bss, &dynamic, &shared)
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

pub(super) struct Gen<'m> {
    pub(super) m: &'m Module,
    pub(super) a: Asm,
    pub(super) ro: Blob,
    pub(super) data: Blob,
    pub(super) funcs: Vec<Label>,
    pub(super) data_off: Vec<u32>,
    pub(super) foreign_slots: Vec<u32>,
    pub(super) foreign_direct: Vec<Option<Label>>,
    pub(super) os: Os,
    pub(super) rt: Option<Runtime>,
    /// The tiered runtime (see `jit`): the function table's offset in `Sect::Data`, the entry of each
    /// function, the registers per class the allocator may use, and the entry counter's offset.
    pub(super) slots: Option<u32>,
    pub(super) slot_map: Vec<u32>,
    pub(super) limit: Option<usize>,
    /// Ignores the variables that print what is compiled.
    pub(super) quiet: bool,
    pub(super) counter: Option<u32>,
}

impl<'m> Gen<'m> {
    pub(super) fn new(m: &'m Module) -> Gen<'m> {
        Gen::new_in(m, Asm::new())
    }

    /// A generator that adds to `a`, which may have labels already (see `Asm::chunk_after`).
    pub(super) fn new_in(m: &'m Module, mut a: Asm) -> Gen<'m> {
        let funcs = m.funcs.iter().map(|_| a.new_label()).collect();
        Gen {
            m,
            a,
            ro: Blob::default(),
            data: Blob::default(),
            funcs,
            data_off: Vec::new(),
            foreign_slots: Vec::new(),
            foreign_direct: Vec::new(),
            os: Os::Linux,
            rt: None,
            slots: None,
            slot_map: Vec::new(),
            limit: None,
            quiet: false,
            counter: None,
        }
    }

    /// All static data goes into `.data` (the lowering writes to some tables at run time).
    #[allow(dead_code)]
    pub(super) fn place_data(&mut self, bss: bool) -> usize {
        let (offs, zeroed) = super::place_module_data(&self.m.data, &mut self.data, bss, &[]);
        self.data_off = offs;
        zeroed
    }

    /// Selects and allocates `f`; also gives the registers a call of it destroys.
    pub(super) fn prepare(
        &mut self,
        f: &Func,
        sets: &[Option<super::mir::RegSet>],
    ) -> Result<(super::mir::MFunc, super::mir::RegSet), String> {
        let Some(mut mf) = super::a64_select::select(f, &self.m.funcs, &self.m.foreign) else {
            return Err(format!(
                "`{}` uses a value the AArch64 selector does not handle",
                f.name
            ));
        };
        mf.cold_syms = (0..self.m.funcs.len() as u32)
            .filter(|i| crate::ir::opt::is_cold(&self.m.funcs[*i as usize].name))
            .map(|i| super::a64_mir::SYM_FUNC + i)
            .collect();
        let target = super::a64_mir::A64::new();
        super::clobber::narrow_calls(
            &mut mf,
            &target,
            super::a64_mir::op::CALL,
            super::a64_mir::SYM_FUNC,
            sets,
        );
        if cfg!(debug_assertions) {
            super::mir::verify(&mf, &target)?;
        }
        let dump = !self.quiet && std::env::var("PELAGO_MIR_DUMP").is_ok_and(|v| v == "1");
        if dump {
            eprintln!("{}", mf.print(&target));
        }
        super::ralloc::allocate(
            &mut mf,
            &target,
            self.limit.unwrap_or_else(super::gen::reg_limit),
        );
        if dump {
            eprintln!("after allocation:\n{}", mf.print(&target));
        }
        // The probe of a big frame writes `x16` and `x17`, which are never allocated.
        let w = super::clobber::written(&mf, &target, super::mir::RegSet::default());
        Ok((mf, w))
    }

    pub(super) fn function(&mut self, fi: usize, mf: super::mir::MFunc) {
        let label = self.funcs[fi];
        let stops = [
            self.a.new_label(),
            self.a.new_label(),
            self.a.new_label(),
            self.a.new_label(),
        ];
        let mut env = super::a64_emit::Env {
            a: &mut self.a,
            ro: &mut self.ro,
            funcs: &self.funcs,
            data_off: &self.data_off,
            foreign_slots: &self.foreign_slots,
            foreign_direct: &self.foreign_direct,
            stops,
            rt: self.rt.as_ref().expect("the runtime is emitted first"),
            slots: self.slots,
            slot_map: &self.slot_map,
            counter: self.counter,
        };
        super::a64_emit::emit(&mut env, &mf, label);
    }
}
