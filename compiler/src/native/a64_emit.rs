//! From allocated AArch64 MIR to bytes.
//!
//! The frame has no frame pointer. From `sp` up: the outgoing argument area, the saved registers (`x30`
//! when the function calls, then the callee-saved ones it uses), the other frame objects. The stack
//! pointer moves once, in the prologue, and stays: every frame object is `[sp + k]` and the arguments the
//! caller left on the stack are at `[sp + size + 8 * i]`. `x16` and `x17` belong to the assembler's own
//! helpers (`a64.rs`) and to the address of an indexed access; `x9` to `x12` are the allocator's, and a
//! macro that needs one of them says so in `clobbers`.

use super::a64::{self as hw, Asm, Cond, Label, Sect, Shift};
use super::a64_mir::{cc_of, op, SYM_FUNC};
use super::elf::Blob;
use super::mir::*;
use super::rt_a64::Runtime;

/// What the emitter takes from the generator.
pub struct Env<'a> {
    pub a: &'a mut Asm,
    pub ro: &'a mut Blob,
    pub funcs: &'a [Label],
    pub data_off: &'a [u32],
    /// Where each foreign function's address is, in the loader's table (`Sect::Idata`).
    pub foreign_slots: &'a [u32],
    /// The label of each foreign function that is linked into the program.
    pub foreign_direct: &'a [Option<Label>],
    /// The exits of this function that stop the program, by `SYM_*` number (emitted at its end when used).
    pub stops: [Label; 4],
    pub rt: &'a Runtime,
    /// The tiered runtime: where the function table is in `Sect::Data` (calls and function addresses go
    /// through it), which entry each function of the module has (empty: its own number), and the entry
    /// counter word (4 bytes in `Sect::Data`) the prologue adds one to.
    pub slots: Option<u32>,
    pub slot_map: &'a [u32],
    pub counter: Option<u32>,
}

const STOP_MESSAGES: [&str; 4] = [
    "division by zero",
    "shifted by the width or more",
    "arithmetic overflow",
    "reached unreachable code",
];

fn gp(p: PReg) -> hw::Reg {
    debug_assert!(p.0 < 32, "{p:?} is not a general register");
    hw::Reg(p.0)
}

fn vr(p: PReg) -> hw::V {
    debug_assert!(p.0 >= 32, "{p:?} is not a vector register");
    hw::V(p.0 - 32)
}

fn is_vec(p: PReg) -> bool {
    p.0 >= 32
}

fn phys(o: &Operand) -> PReg {
    match o {
        Operand::Reg(Reg::Phys(p), _) => *p,
        o => panic!("an unallocated or missing register: {o:?}"),
    }
}

fn r(o: &Operand) -> hw::Reg {
    gp(phys(o))
}

fn imm(o: &Operand) -> i64 {
    match o {
        Operand::Imm(n) => *n,
        o => panic!("an immediate was expected: {o:?}"),
    }
}

/// A saved register.
#[derive(Clone, Copy)]
enum Save {
    X(hw::Reg),
    D(hw::V),
}

struct Frame {
    /// Offset of each object from `sp` (the incoming arguments from `sp` too).
    off: Vec<i32>,
    saves: Vec<Save>,
    save_at: i32,
    /// The `sub sp` amount, a multiple of 16.
    size: i32,
}

fn layout(f: &MFunc) -> Frame {
    let mut off = vec![0i32; f.frame.len()];
    let mut at = 0i32;
    let place = |i: usize, at: &mut i32, off: &mut Vec<i32>| {
        let o = &f.frame[i];
        let al = (o.align as i32).max(1);
        *at = (*at + al - 1) / al * al;
        off[i] = *at;
        *at += o.size as i32;
    };
    // The outgoing arguments first: they sit at `[sp]`.
    for (i, o) in f.frame.iter().enumerate() {
        if o.kind == FrameKind::Outgoing {
            place(i, &mut at, &mut off);
        }
    }
    let calls = f
        .blocks
        .iter()
        .flat_map(|b| &b.insts)
        .any(|i| i.flags.has(IFlags::CALL));
    let mut saves = Vec::new();
    if calls {
        saves.push(Save::X(hw::LR));
    }
    for p in f.used_callee_saved.iter() {
        saves.push(if is_vec(p) {
            Save::D(vr(p))
        } else {
            Save::X(gp(p))
        });
    }
    at = (at + 7) / 8 * 8;
    let save_at = at;
    at += 8 * saves.len() as i32;
    for (i, o) in f.frame.iter().enumerate() {
        if !matches!(o.kind, FrameKind::Outgoing | FrameKind::Incoming) {
            place(i, &mut at, &mut off);
        }
    }
    let size = (at + 15) / 16 * 16;
    for (i, o) in f.frame.iter().enumerate() {
        if o.kind == FrameKind::Incoming {
            off[i] = size;
        }
    }
    Frame {
        off,
        saves,
        save_at,
        size,
    }
}

/// The out-of-line half of a stop that carries a test (a `CheckedIf`): after the overflow branch, stop
/// when the test holds, else go back to `resume`. Registers are as they were at the branch.
struct Cold {
    label: Label,
    resume: Label,
    stop: Label,
    test: Vec<Operand>,
}

/// The branch taken on overflow.
enum Br {
    Cc(Cond),
    Nz(hw::Reg),
}

/// A memory access: base plus offset, or base plus register.
enum Ea {
    Off(hw::Reg, i32),
    Idx(hw::Reg, hw::Reg, bool),
}

struct Em<'e, 'a> {
    env: &'e mut Env<'a>,
    fr: Frame,
    labels: Vec<Label>,
    strings: &'e [String],
    asm: &'e [crate::ir::AsmBlock],
    cold: Vec<Cold>,
    used: [bool; 4],
    /// The location of the instruction being emitted (`Span::at`; 0 for none).
    loc: u32,
    /// The entries of this function's stop routines that take the place in `x2`, made when a check names one.
    at: [Option<Label>; 4],
    /// The stubs that say where: one per kind and location, each `mov x2, location` and a branch to the `_at` entry.
    places: Vec<(u32, u32, Label)>,
}

impl Em<'_, '_> {
    fn a(&mut self) -> &mut Asm {
        self.env.a
    }

    fn block_label(&self, o: &Operand) -> Label {
        match o {
            Operand::Block(b) => self.labels[*b as usize],
            o => panic!("a block was expected: {o:?}"),
        }
    }

    /// Where a check of kind `n` (a `SYM_*` number) branches when it fails: the function's stop routine, or the
    /// stub for the place of the instruction being emitted when it knows one.
    fn stop(&mut self, n: u32) -> Label {
        self.used[n as usize] = true;
        let loc = self.loc;
        if loc == 0 {
            return self.env.stops[n as usize];
        }
        if let Some((_, _, l)) = self.places.iter().find(|p| p.0 == n && p.1 == loc) {
            return *l;
        }
        if self.at[n as usize].is_none() {
            self.at[n as usize] = Some(self.env.a.new_label());
        }
        let l = self.env.a.new_label();
        self.places.push((n, loc, l));
        l
    }

    fn stop_label(&mut self, o: &Operand) -> Label {
        self.used_label(o)
    }

    /// The routine itself, with no place (unreachable code and compare-and-stop checks).
    fn used_label(&mut self, o: &Operand) -> Label {
        match o {
            Operand::Sym(n) => {
                self.used[*n as usize] = true;
                self.env.stops[*n as usize]
            }
            o => panic!("a stop routine was expected: {o:?}"),
        }
    }

    // ---- Frame -------------------------------------------------------------------------------------

    fn saved(&mut self, load: bool) {
        let saves = std::mem::take(&mut self.fr.saves);
        let at = self.fr.save_at;
        let mut k = 0;
        while k < saves.len() {
            let off = at + 8 * k as i32;
            match (saves[k], saves.get(k + 1)) {
                (Save::X(x), Some(&Save::X(y))) if off + 8 <= 504 => {
                    if load {
                        self.a().ldp(x, y, hw::SP, off);
                    } else {
                        self.a().stp(x, y, hw::SP, off);
                    }
                    k += 2;
                }
                (Save::X(x), _) => {
                    if load {
                        self.a().ldr(x, hw::SP, off, 8);
                    } else {
                        self.a().str(x, hw::SP, off, 8);
                    }
                    k += 1;
                }
                (Save::D(v), _) => {
                    if load {
                        self.a().ldr_f(v, hw::SP, off, 8);
                    } else {
                        self.a().str_f(v, hw::SP, off, 8);
                    }
                    k += 1;
                }
            }
        }
        self.fr.saves = saves;
    }

    /// The table entry of function `f` of the module.
    fn slot_of(&self, f: u32) -> u32 {
        self.env.slot_map.get(f as usize).copied().unwrap_or(f)
    }

    fn prologue(&mut self) {
        if let Some(off) = self.env.counter {
            // x16 and x17 are never allocated, and the arguments are in x0 to x7: free to use here.
            let a = &mut *self.env.a;
            a.lea_sect(hw::X16, Sect::Data, off);
            a.ldr(hw::X17, hw::X16, 0, 4);
            a.add_ri(hw::X17, hw::X17, 1);
            a.str(hw::X17, hw::X16, 0, 4);
        }
        let size = self.fr.size;
        if size > 0 {
            // A big frame must not step over the guard: touch each page, top down, first.
            let pages = size / 4096;
            let a = &mut *self.env.a;
            if pages <= 8 {
                for k in 1..=pages {
                    a.sub_ri(hw::X16, hw::SP, 4096 * k as u32);
                    a.ldr(hw::XZR, hw::X16, 0, 8);
                }
            } else {
                // A loop, not a probe per page in the code: a 40 MB array is 10 000 of them.
                let top = a.new_label();
                a.mov_from_sp(hw::X16);
                a.add_imm(hw::X17, hw::SP, -(4096 * pages as i64));
                a.bind(top);
                a.sub_ri(hw::X16, hw::X16, 4096);
                a.ldr(hw::XZR, hw::X16, 0, 8);
                a.cmp_rr(hw::X16, hw::X17);
                a.b_cond(Cond::Hi, top);
            }
            a.add_imm(hw::SP, hw::SP, -(size as i64));
        }
        self.saved(false);
    }

    fn epilogue(&mut self) {
        self.saved(true);
        let size = self.fr.size;
        if size > 0 {
            self.a().add_imm(hw::SP, hw::SP, size as i64);
        }
        self.a().ret();
    }

    // ---- Operands ----------------------------------------------------------------------------------

    fn ea(&mut self, o: &Operand, size: u8) -> Ea {
        let Operand::Mem { base, index, disp } = o else {
            panic!("a memory operand was expected: {o:?}")
        };
        let (b, extra) = match base {
            MemBase::Reg(Reg::Phys(p)) => (gp(*p), 0),
            MemBase::Frame(id) => (hw::SP, self.fr.off[id.0 as usize]),
            MemBase::Reg(x) => panic!("an unallocated register {x:?}"),
        };
        let disp = disp + extra;
        let Some((ix, scale)) = index else {
            return Ea::Off(b, disp);
        };
        let Reg::Phys(ix) = ix else {
            panic!("an unallocated register {ix:?}")
        };
        let i = gp(*ix);
        if disp == 0 {
            if *scale == 1 {
                return Ea::Idx(b, i, false);
            }
            if *scale == size {
                return Ea::Idx(b, i, true);
            }
        }
        let sh = scale.trailing_zeros();
        let a = &mut *self.env.a;
        if b == hw::SP {
            if sh > 0 {
                a.lsl_ri(hw::X17, i, sh);
                a.add_ext(hw::X17, hw::SP, hw::X17);
            } else {
                a.add_ext(hw::X17, hw::SP, i);
            }
        } else {
            a.add_rr_sh(hw::X17, b, i, Shift::Lsl, sh);
        }
        Ea::Off(hw::X17, disp)
    }

    /// `dst = src` for registers, immediates and frame addresses.
    fn copy(&mut self, d: PReg, s: &Operand) {
        match s {
            Operand::Reg(Reg::Phys(s), _) => {
                if d == *s {
                    return;
                }
                if is_vec(d) {
                    self.a().vmov(vr(d), vr(*s));
                } else {
                    self.a().mov_rr(gp(d), gp(*s));
                }
            }
            Operand::Imm(n) => self.a().mov_ri(gp(d), *n),
            Operand::Frame(id, disp) => {
                let off = self.fr.off[id.0 as usize] + disp;
                self.a().add_imm(gp(d), hw::SP, off as i64);
            }
            o => panic!("copy from {o:?}"),
        }
    }

    /// `d = a op b` for `add`, `sub`, `and`, `orr`, `eor`.
    fn alu(&mut self, opc: u16, ops: &[Operand]) {
        let (d, x) = (r(&ops[0]), r(&ops[1]));
        match &ops[2] {
            Operand::Imm(n) => {
                let n = *n;
                let a = &mut *self.env.a;
                match opc {
                    op::ADD => a.add_imm(d, x, n),
                    op::SUB => a.add_imm(d, x, n.wrapping_neg()),
                    _ => {
                        let done = match opc {
                            op::AND => a.and_ri(d, x, n as u64),
                            op::OR => a.orr_ri(d, x, n as u64),
                            _ => a.eor_ri(d, x, n as u64),
                        };
                        if !done {
                            a.mov_ri(hw::X17, n);
                            match opc {
                                op::AND => a.and_rr(d, x, hw::X17),
                                op::OR => a.orr_rr(d, x, hw::X17),
                                _ => a.eor_rr(d, x, hw::X17),
                            }
                        }
                    }
                }
            }
            o => {
                let y = r(o);
                let a = &mut *self.env.a;
                match opc {
                    op::ADD => a.add_rr(d, x, y),
                    op::SUB => a.sub_rr(d, x, y),
                    op::AND => a.and_rr(d, x, y),
                    op::OR => a.orr_rr(d, x, y),
                    _ => a.eor_rr(d, x, y),
                }
            }
        }
    }

    /// `cmp a, b` where `b` is a register or an immediate.
    fn cmp(&mut self, x: &Operand, y: &Operand) {
        let rx = r(x);
        match y {
            Operand::Imm(n) if Asm::fits_addsub(*n as u64) => self.a().cmp_ri(rx, *n as u32),
            Operand::Imm(n) => {
                let a = &mut *self.env.a;
                a.mov_ri(hw::X17, *n);
                a.cmp_rr(rx, hw::X17);
            }
            y => self.a().cmp_rr(rx, r(y)),
        }
    }

    // ---- Stops -------------------------------------------------------------------------------------

    /// The branch taken on overflow. An instruction that carries a test (`tail`, from a `CheckedIf`)
    /// branches to a cold stub that stops only when the test holds.
    fn ov_branch(&mut self, br: Br, stop: Label, tail: &[Operand]) {
        let (label, resume) = if tail.is_empty() {
            (stop, None)
        } else {
            let (l, r) = (self.a().new_label(), self.a().new_label());
            (l, Some(r))
        };
        match br {
            Br::Cc(cc) => self.a().b_cond(cc, label),
            Br::Nz(x) => self.a().cbnz(x, label),
        }
        if let Some(resume) = resume {
            self.a().bind(resume);
            self.cold.push(Cold {
                label,
                resume,
                stop,
                test: tail.to_vec(),
            });
        }
    }

    fn cold_stubs(&mut self) {
        for c in std::mem::take(&mut self.cold) {
            self.a().bind(c.label);
            match imm(&c.test[0]) {
                // `[0, cond, when]`: stop when the bool equals `when`.
                0 => {
                    let x = r(&c.test[1]);
                    if imm(&c.test[2]) == 1 {
                        self.a().cbz(x, c.resume);
                    } else {
                        self.a().cbnz(x, c.resume);
                    }
                }
                // `[1, cc, a, b]`: stop when the comparison holds.
                _ => {
                    self.cmp(&c.test[2], &c.test[3]);
                    self.a().b_cond(cc_of(imm(&c.test[1])).invert(), c.resume);
                }
            }
            self.a().b(c.stop);
        }
    }

    fn stop_routines(&mut self) {
        for (n, loc, l) in std::mem::take(&mut self.places) {
            let at = self.at[n as usize].expect("a place stub has its entry");
            let a = &mut *self.env.a;
            a.bind(l);
            a.mov_ri(hw::X2, i64::from(loc));
            a.b(at);
        }
        for (k, msg) in STOP_MESSAGES.iter().enumerate() {
            if !self.used[k] {
                continue;
            }
            let off = self.env.ro.add(msg.as_bytes(), 1);
            let l = self.env.stops[k];
            let stop = self.env.rt.stop_at;
            let at = self.at[k];
            let a = &mut *self.env.a;
            a.bind(l);
            // A check with no place: the place is none.
            a.mov_ri(hw::X2, 0);
            if let Some(at) = at {
                a.bind(at);
            }
            a.lea_sect(hw::X0, Sect::Rodata, off);
            a.mov_ri(hw::X1, msg.len() as i64);
            a.bl(stop);
        }
    }

    // ---- Macros ------------------------------------------------------------------------------------

    fn zero(&mut self, id: FrameId, disp: i32, size: i32) {
        let off = self.fr.off[id.0 as usize] + disp;
        let a = &mut *self.env.a;
        let mut k = 0;
        if size <= 128 {
            while size - k >= 16 && (off + k) % 8 == 0 && off + k >= 0 && off + k + 8 <= 504 {
                a.stp(hw::XZR, hw::XZR, hw::SP, off + k);
                k += 16;
            }
            for w in [8, 4, 2, 1] {
                while size - k >= w {
                    a.str(hw::XZR, hw::SP, off + k, w as u8);
                    k += w;
                }
            }
        } else {
            // x9 walks, x10 is the end of the 16-byte part.
            let top = a.new_label();
            a.add_imm(hw::X9, hw::SP, off as i64);
            a.add_imm(hw::X10, hw::X9, (size & !15) as i64);
            a.bind(top);
            a.stp(hw::XZR, hw::XZR, hw::X9, 0);
            a.add_ri(hw::X9, hw::X9, 16);
            a.cmp_rr(hw::X9, hw::X10);
            a.b_cond(Cond::Lo, top);
            let mut k = 0;
            for w in [8, 4, 2, 1] {
                while (size & 15) - k >= w {
                    a.str(hw::XZR, hw::X9, k, w as u8);
                    k += w;
                }
            }
        }
    }

    fn mem_copy(&mut self, to: &Operand, from: &Operand, len: i32) {
        let (Ea::Off(tb, to), Ea::Off(fb, from)) = (self.ea(to, 8), self.ea(from, 8)) else {
            panic!("a copy between indexed addresses")
        };
        let a = &mut *self.env.a;
        let mut k = 0;
        for w in [8, 4, 2, 1] {
            while len - k >= w {
                a.ldr(hw::X9, fb, from + k, w as u8);
                a.str(hw::X9, tb, to + k, w as u8);
                k += w;
            }
        }
    }

    fn mask(&mut self, d: hw::Reg, s: hw::Reg, bits: i64) {
        match bits {
            8 | 16 | 32 => self.a().uxt(d, s, bits as u32),
            _ => {
                if d != s {
                    self.a().mov_rr(d, s);
                }
            }
        }
    }

    fn chk(&mut self, ops: &[Operand]) {
        let (d, x) = (r(&ops[0]), r(&ops[1]));
        let kind = imm(&ops[3]);
        let tail = &ops[4..];
        let ov = self.stop(super::a64_mir::SYM_OVERFLOW);
        match kind {
            op::CHK_ADD_S | op::CHK_SUB_S | op::CHK_ADD_U | op::CHK_SUB_U => {
                let add = kind == op::CHK_ADD_S || kind == op::CHK_ADD_U;
                let a = &mut *self.env.a;
                match (&ops[2], add) {
                    (Operand::Imm(n), true) => a.adds_ri(d, x, *n as u32),
                    (Operand::Imm(n), false) => a.subs_ri(d, x, *n as u32),
                    (y, true) => a.adds_rr(d, x, r(y)),
                    (y, false) => a.subs_rr(d, x, r(y)),
                }
                let cc = match kind {
                    op::CHK_ADD_S | op::CHK_SUB_S => Cond::Vs,
                    op::CHK_ADD_U => Cond::Hs,
                    _ => Cond::Lo,
                };
                self.ov_branch(Br::Cc(cc), ov, tail);
            }
            op::CHK_MUL_S => {
                // The high half first: `d` may be one of the operands.
                let y = r(&ops[2]);
                let a = &mut *self.env.a;
                a.smulh(hw::X17, x, y);
                a.mul(d, x, y);
                a.cmp_rr_sh(hw::X17, d, Shift::Asr, 63);
                self.ov_branch(Br::Cc(Cond::Ne), ov, tail);
            }
            op::CHK_MUL_U => {
                let y = r(&ops[2]);
                let a = &mut *self.env.a;
                a.umulh(hw::X17, x, y);
                a.mul(d, x, y);
                self.ov_branch(Br::Nz(hw::X17), ov, tail);
            }
            k => panic!("check kind {k}"),
        }
    }

    fn div(&mut self, ops: &[Operand]) {
        let (d, x, y) = (r(&ops[0]), r(&ops[1]), r(&ops[2]));
        let kind = imm(&ops[3]);
        let (signed, rem) = (kind & op::DIV_SIGNED != 0, kind & op::DIV_REM != 0);
        let z = self.stop(super::a64_mir::SYM_DIV0);
        let a = &mut *self.env.a;
        a.cbz(y, z);
        // The IR division wraps for `MIN / -1`; the lowering stops it before this.
        let q = if rem { hw::X9 } else { d };
        if signed {
            a.sdiv(q, x, y);
        } else {
            a.udiv(q, x, y);
        }
        if rem {
            a.msub(d, hw::X9, y, x);
        }
    }

    /// Loads the operands from the buffer into their registers, runs the block, and writes the changed
    /// ones back. The buffer's address waits on the stack, so no register is needed to find it again.
    fn asm_block(&mut self, id: usize, buf: u32) {
        const LDR: u32 = 0xf940_0000;
        const STR: u32 = 0xf900_0000;
        const LDR_D: u32 = 0xfd40_0000;
        const STR_D: u32 = 0xfd00_0000;
        const SP: u32 = 31;
        // `[base, 8 * slot]`
        let at = |op: u32, t: u32, base: u32, slot: usize| op | (slot as u32) << 10 | base << 5 | t;
        let asm = self.asm;
        let block = &asm[id];
        let a = &mut self.env.a;
        a.word(0xf81f_0fe0 | buf); // str buf, [sp, #-16]!
        for (k, o) in block.operands.iter().enumerate().filter(|(_, o)| o.float) {
            a.word(at(LDR, 16, SP, 0));
            a.word(at(LDR_D, u32::from(o.reg), 16, k));
        }
        for (k, o) in block.operands.iter().enumerate().filter(|(_, o)| !o.float) {
            a.word(at(LDR, u32::from(o.reg), SP, 0));
            a.word(at(LDR, u32::from(o.reg), u32::from(o.reg), k));
        }
        for w in block.code.as_chunks::<4>().0 {
            a.word(u32::from_le_bytes(*w));
        }
        // `x16` waits next to the buffer's address, then becomes it.
        a.word(at(STR, 16, SP, 1));
        a.word(at(LDR, 16, SP, 0));
        for (k, o) in block.operands.iter().enumerate().filter(|(_, o)| o.changed) {
            if o.float {
                a.word(at(STR_D, u32::from(o.reg), 16, k));
            } else if o.reg != 16 {
                a.word(at(STR, u32::from(o.reg), 16, k));
            }
        }
        for (k, o) in block.operands.iter().enumerate() {
            if o.changed && !o.float && o.reg == 16 {
                a.word(at(LDR, 17, SP, 1));
                a.word(at(STR, 17, 16, k));
            }
        }
        a.word(0x9100_43ff); // add sp, sp, #16
    }

    fn inst(&mut self, i: &MInst, next: Option<u32>) {
        self.loc = i.loc;
        let ops = &i.ops;
        match i.op {
            COPY => {
                let d = phys(&ops[0]);
                self.copy(d, &ops[1]);
            }
            op::ADD | op::SUB | op::AND | op::OR | op::XOR => self.alu(i.op, ops),
            op::MUL => self.a().mul(r(&ops[0]), r(&ops[1]), r(&ops[2])),
            op::MADD => self
                .a()
                .madd(r(&ops[0]), r(&ops[1]), r(&ops[2]), r(&ops[3])),
            op::MSUB => self
                .a()
                .msub(r(&ops[0]), r(&ops[1]), r(&ops[2]), r(&ops[3])),
            op::LEA => {
                let d = r(&ops[0]);
                let Operand::Mem { base, index, disp } = &ops[1] else {
                    panic!("lea wants a memory operand")
                };
                let (b, extra) = match base {
                    MemBase::Reg(Reg::Phys(p)) => (gp(*p), 0),
                    MemBase::Frame(id) => (hw::SP, self.fr.off[id.0 as usize]),
                    MemBase::Reg(x) => panic!("an unallocated register {x:?}"),
                };
                let disp = (disp + extra) as i64;
                match index {
                    None => self.a().add_imm(d, b, disp),
                    Some((Reg::Phys(ix), s)) => {
                        let (ix, sh) = (gp(*ix), s.trailing_zeros());
                        let a = &mut *self.env.a;
                        if b == hw::SP {
                            if sh > 0 {
                                a.lsl_ri(hw::X17, ix, sh);
                                a.add_ext(d, hw::SP, hw::X17);
                            } else {
                                a.add_ext(d, hw::SP, ix);
                            }
                        } else {
                            a.add_rr_sh(d, b, ix, Shift::Lsl, sh);
                        }
                        if disp != 0 {
                            a.add_imm(d, d, disp);
                        }
                    }
                    Some((x, _)) => panic!("an unallocated register {x:?}"),
                }
            }
            op::NEG => self.a().neg(r(&ops[0]), r(&ops[1])),
            op::NOT => self.a().mvn(r(&ops[0]), r(&ops[1])),
            op::SHL_I => self.a().lsl_ri(r(&ops[0]), r(&ops[1]), imm(&ops[2]) as u32),
            op::SHR_I => self.a().lsr_ri(r(&ops[0]), r(&ops[1]), imm(&ops[2]) as u32),
            op::SAR_I => self.a().asr_ri(r(&ops[0]), r(&ops[1]), imm(&ops[2]) as u32),
            op::MASK => self.mask(r(&ops[0]), r(&ops[1]), imm(&ops[2])),
            op::EXT => {
                let (d, s) = (r(&ops[0]), r(&ops[1]));
                let bits = 8 * imm(&ops[2]) as u32;
                if bits >= 64 {
                    if d != s {
                        self.a().mov_rr(d, s);
                    }
                } else if imm(&ops[3]) == 1 {
                    self.a().sxt(d, s, bits);
                } else {
                    self.a().uxt(d, s, bits);
                }
            }
            op::LOAD => {
                let d = r(&ops[0]);
                let size = imm(&ops[2]) as u8;
                match self.ea(&ops[1], size) {
                    Ea::Off(b, off) => self.a().ldr(d, b, off, size),
                    Ea::Idx(b, x, scaled) => self.a().ldr_idx(d, b, x, size, scaled),
                }
            }
            op::STORE => {
                let size = imm(&ops[2]) as u8;
                let s = match &ops[1] {
                    Operand::Imm(0) => hw::XZR,
                    o => r(o),
                };
                match self.ea(&ops[0], size) {
                    Ea::Off(b, off) => self.a().str(s, b, off, size),
                    Ea::Idx(b, x, scaled) => self.a().str_idx(s, b, x, size, scaled),
                }
            }
            op::CMPJCC => {
                let l = self.block_label(&ops[3]);
                let cc = cc_of(imm(&ops[0]));
                match (&ops[2], cc) {
                    (Operand::Imm(0), Cond::Eq) => self.a().cbz(r(&ops[1]), l),
                    (Operand::Imm(0), Cond::Ne) => self.a().cbnz(r(&ops[1]), l),
                    _ => {
                        self.cmp(&ops[1], &ops[2]);
                        self.a().b_cond(cc, l);
                    }
                }
            }
            op::TESTJCC => {
                let l = self.block_label(&ops[2]);
                if cc_of(imm(&ops[0])) == Cond::Eq {
                    self.a().cbz(r(&ops[1]), l);
                } else {
                    self.a().cbnz(r(&ops[1]), l);
                }
            }
            op::JMP => {
                if let Operand::Block(b) = ops[0] {
                    if Some(b) == next {
                        return;
                    }
                }
                let l = self.block_label(&ops[0]);
                self.a().b(l);
            }
            op::CMPSET => {
                self.cmp(&ops[2], &ops[3]);
                self.a().cset(r(&ops[0]), cc_of(imm(&ops[1])));
            }
            op::CMPSEL => {
                self.cmp(&ops[4], &ops[5]);
                self.a()
                    .csel(r(&ops[0]), r(&ops[1]), r(&ops[2]), cc_of(imm(&ops[3])));
            }
            op::TESTSEL => {
                self.a().cmp_ri(r(&ops[3]), 0);
                self.a().csel(r(&ops[0]), r(&ops[1]), r(&ops[2]), Cond::Ne);
            }
            op::CHK => self.chk(ops),
            op::DIV => self.div(ops),
            op::MULHI => {
                let (d, x, y) = (r(&ops[0]), r(&ops[1]), r(&ops[2]));
                if imm(&ops[3]) == 1 {
                    self.a().smulh(d, x, y);
                } else {
                    self.a().umulh(d, x, y);
                }
            }
            op::SHIFT_CHK => {
                let (d, x, y) = (r(&ops[0]), r(&ops[1]), r(&ops[2]));
                let l = self.stop(super::a64_mir::SYM_SHIFT);
                let a = &mut *self.env.a;
                a.cmp_ri(y, imm(&ops[4]) as u32);
                a.b_cond(Cond::Hs, l);
                match imm(&ops[3]) {
                    0 => a.lslv(d, x, y),
                    1 => a.lsrv(d, x, y),
                    _ => a.asrv(d, x, y),
                }
            }
            op::CALL => {
                let Operand::Sym(n) = ops[0] else {
                    panic!("a call without a function")
                };
                match self.env.slots {
                    Some(base) => {
                        let off = base + 8 * self.slot_of(n - SYM_FUNC);
                        self.a().load_sect(hw::X16, Sect::Data, off);
                        self.a().blr(hw::X16);
                    }
                    None => {
                        let l = self.env.funcs[(n - SYM_FUNC) as usize];
                        self.a().bl(l);
                    }
                }
            }
            op::CALLR => self.a().blr(r(&ops[0])),
            op::CALLGOT => {
                let k = imm(&ops[0]) as usize;
                match self.env.foreign_direct.get(k).copied().flatten() {
                    Some(l) => self.a().bl(l),
                    None => {
                        let slot = self.env.foreign_slots[k];
                        self.a().lea_sect(hw::X16, Sect::Idata, slot);
                        self.a().ldr(hw::X16, hw::X16, 0, 8);
                        self.a().blr(hw::X16);
                    }
                }
            }
            op::CALLRT => {
                let rt = self.env.rt;
                let l = match imm(&ops[0]) {
                    op::RT_ALLOC => rt.alloc_x,
                    op::RT_FREE => rt.free_x,
                    op::RT_REALLOC => rt.realloc_x,
                    op::RT_CTX_INIT => rt.ctx_init,
                    op::RT_CTX_SWITCH => rt.ctx_switch,
                    k if (op::RT_OS..op::RT_OS + crate::ir::OsKind::ALL.len() as i64)
                        .contains(&k) =>
                    {
                        rt.os[(k - op::RT_OS) as usize]
                    }
                    op::RT_MEMCPY => rt.memcpy,
                    op::RT_FMOD | op::RT_FMOD32 => rt.fmod,
                    _ => rt.print_x,
                };
                let narrow = imm(&ops[0]) == op::RT_FMOD32;
                if narrow {
                    self.a().fcvt(true, hw::V(0), hw::V(0));
                    self.a().fcvt(true, hw::V(1), hw::V(1));
                }
                self.a().bl(l);
                if narrow {
                    self.a().fcvt(false, hw::V(0), hw::V(0));
                }
            }
            op::RET => self.epilogue(),
            op::STOP => {
                let Operand::Imm(n) = ops[0] else {
                    panic!("a stop without a message")
                };
                let msg = &self.strings[n as usize];
                let off = self.env.ro.add(msg.as_bytes(), 1);
                let len = msg.len() as i64;
                let at = match ops.get(1) {
                    Some(Operand::Imm(at)) => *at,
                    _ => 0,
                };
                let stop = self.env.rt.stop_at;
                let a = &mut *self.env.a;
                a.lea_sect(hw::X0, Sect::Rodata, off);
                a.mov_ri(hw::X1, len);
                a.mov_ri(hw::X2, at);
                a.bl(stop);
            }
            op::JMPSYM => {
                let l = self.stop_label(&ops[0]);
                self.a().b(l);
            }
            op::ZERO => {
                let Operand::Frame(id, disp) = ops[0] else {
                    panic!("zero wants a frame object")
                };
                self.zero(id, disp, imm(&ops[1]) as i32);
            }
            op::MEMCOPY => self.mem_copy(&ops[0], &ops[1], imm(&ops[2]) as i32),
            op::DATAADDR => {
                let off = self.env.data_off[imm(&ops[1]) as usize];
                self.a().lea_sect(r(&ops[0]), Sect::Data, off);
            }
            op::ASM => self.asm_block(imm(&ops[0]) as usize, u32::from(phys(&ops[1]).0)),
            op::FOREIGNADDR => {
                let (d, k) = (r(&ops[0]), imm(&ops[1]) as usize);
                match self.env.foreign_direct.get(k).copied().flatten() {
                    Some(l) => {
                        self.a().lea_label(d, l);
                        self.a().ldr(hw::X16, d, 0, 8);
                        self.a().add_rr(d, d, hw::X16);
                    }
                    None => {
                        let slot = self.env.foreign_slots[k];
                        self.a().lea_sect(d, Sect::Idata, slot);
                        self.a().ldr(d, d, 0, 8);
                    }
                }
            }
            op::FUNCADDR => {
                let Operand::Sym(n) = ops[1] else {
                    panic!("funcaddr without a function")
                };
                match self.env.slots {
                    // The code the entry holds now; older code stays valid, so the pointer does too.
                    Some(base) => {
                        let off = base + 8 * self.slot_of(n - SYM_FUNC);
                        self.a().load_sect(r(&ops[0]), Sect::Data, off);
                    }
                    None => {
                        let l = self.env.funcs[(n - SYM_FUNC) as usize];
                        self.a().lea_label(r(&ops[0]), l);
                    }
                }
            }
            op::CMPSTOP => {
                self.cmp(&ops[1], &ops[2]);
                let Operand::Sym(n) = ops[3] else {
                    panic!("a stop routine was expected")
                };
                let l = self.stop(n);
                self.ov_branch(Br::Cc(cc_of(imm(&ops[0]))), l, &ops[4..]);
            }
            op::FLD => {
                let d = vr(phys(&ops[0]));
                let size = match imm(&ops[2]) {
                    2 => 16,
                    1 => 8,
                    _ => 4,
                };
                match self.ea(&ops[1], size) {
                    Ea::Off(b, off) => self.a().ldr_f(d, b, off, size),
                    Ea::Idx(b, x, scaled) => self.a().ldr_f_idx(d, b, x, size, scaled),
                }
            }
            op::FST => {
                let s = vr(phys(&ops[1]));
                let size = match imm(&ops[2]) {
                    2 => 16,
                    1 => 8,
                    _ => 4,
                };
                match self.ea(&ops[0], size) {
                    Ea::Off(b, off) => self.a().str_f(s, b, off, size),
                    Ea::Idx(b, x, scaled) => self.a().str_f_idx(s, b, x, size, scaled),
                }
            }
            op::FCONST => {
                let d = vr(phys(&ops[0]));
                let dbl = imm(&ops[2]) == 1;
                let a = &mut *self.env.a;
                match imm(&ops[1]) {
                    0 => a.fmov_from_gp(dbl, d, hw::XZR),
                    n => {
                        a.mov_ri(hw::X17, n);
                        a.fmov_from_gp(dbl, d, hw::X17);
                    }
                }
            }
            op::FARITH => {
                let (d, x, y) = (vr(phys(&ops[0])), vr(phys(&ops[1])), vr(phys(&ops[2])));
                let dbl = imm(&ops[4]) == 1;
                let a = &mut *self.env.a;
                match imm(&ops[3]) {
                    0 => a.fadd(dbl, d, x, y),
                    1 => a.fsub(dbl, d, x, y),
                    2 => a.fmul(dbl, d, x, y),
                    _ => a.fdiv(dbl, d, x, y),
                }
            }
            op::FNEG => {
                let (d, s) = (vr(phys(&ops[0])), vr(phys(&ops[1])));
                self.a().fneg(imm(&ops[2]) == 1, d, s);
            }
            op::FCMPSET => {
                let (x, y) = (vr(phys(&ops[2])), vr(phys(&ops[3])));
                let d = r(&ops[0]);
                let a = &mut *self.env.a;
                a.fcmp(imm(&ops[4]) == 1, x, y);
                a.cset(d, cc_of(imm(&ops[1])));
            }
            op::FCMPJCC => {
                let (x, y) = (vr(phys(&ops[1])), vr(phys(&ops[2])));
                let l = self.block_label(&ops[3]);
                let a = &mut *self.env.a;
                a.fcmp(imm(&ops[4]) == 1, x, y);
                a.b_cond(cc_of(imm(&ops[0])), l);
            }
            op::ITOF => {
                let (d, s) = (vr(phys(&ops[0])), r(&ops[1]));
                self.a().scvtf(imm(&ops[2]) == 1, d, s);
            }
            op::FTOI => {
                // `fcvtzs` saturates and turns NaN into 0, like Rust's `as`; then cut to the width.
                let (d, s) = (r(&ops[0]), vr(phys(&ops[1])));
                self.a().fcvtzs(imm(&ops[2]) == 1, d, s);
                self.mask(d, d, imm(&ops[3]));
            }
            op::FRESIZE => {
                let (d, s) = (vr(phys(&ops[0])), vr(phys(&ops[1])));
                self.a().fcvt(imm(&ops[2]) == 1, d, s);
            }
            op::BITS => {
                let (d, s) = (r(&ops[0]), r(&ops[1]));
                match imm(&ops[2]) {
                    3 => self.a().rev(d.0, s.0),
                    k => self.a().zeros(k == 2, d.0, s.0),
                }
            }
            op::FUN => {
                let (d, s, dbl) = (vr(phys(&ops[0])), vr(phys(&ops[1])), imm(&ops[3]) == 1);
                match imm(&ops[2]) {
                    0 => self.a().fsqrt(dbl, d, s),
                    1 => self.a().frintm(dbl, d, s),
                    _ => self.a().frintp(dbl, d, s),
                }
            }
            op::FFMA => {
                let d = vr(phys(&ops[0]));
                let (x, y, z) = (vr(phys(&ops[1])), vr(phys(&ops[2])), vr(phys(&ops[3])));
                self.a().fmadd(imm(&ops[4]) == 1, d, x, y, z);
            }
            op::VSPLAT => {
                let (d, s) = (vr(phys(&ops[0])), r(&ops[1]));
                self.a().vdup(d, s);
            }
            op::VSHIFT => {
                let d = vr(phys(&ops[0]));
                let k = imm(&ops[2]) as u32;
                if imm(&ops[1]) == 1 {
                    self.a().vshl(d, d, k);
                } else {
                    self.a().vushr(d, d, k);
                }
            }
            op::SCANSET => {
                let (d, p, t) = (r(&ops[0]), r(&ops[1]), r(&ops[2]));
                self.a().scan_set(d, p, t);
            }
            op::SCAN => {
                let (d, p) = (r(&ops[0]), r(&ops[1]));
                self.a().scan16(d, p, imm(&ops[2]) == 1);
            }
            op::VREDUCE => {
                let (d, s) = (r(&ops[0]), vr(phys(&ops[1])));
                // `addp d31, vS.2d` sums the lanes into a scratch register.
                self.a().vaddp(hw::V(31), s);
                self.a().fmov_to_gp(true, d, hw::V(31));
            }
            op::VBUILD => {
                let d = vr(phys(&ops[0]));
                let (x, y) = (r(&ops[1]), r(&ops[2]));
                self.a().vins(d, 0, x);
                self.a().vins(d, 1, y);
            }
            op::VALU => {
                let d = vr(phys(&ops[0]));
                let (x, y) = (vr(phys(&ops[1])), vr(phys(&ops[2])));
                // `VBin` without `Build`: the words with no registers in them.
                const WORDS: [u32; 34] = [
                    0x4EE0_8400, // add .2d
                    0x6EE0_8400, // sub .2d
                    0x4E20_1C00, // and
                    0x4EA0_1C00, // orr
                    0x6E20_1C00, // eor
                    0x4E20_8400, // add .16b
                    0x4E60_8400, // add .8h
                    0x4EA0_8400, // add .4s
                    0x6E20_8400, // sub .16b
                    0x6E60_8400, // sub .8h
                    0x6EA0_8400, // sub .4s
                    0x4E20_D400, // fadd .4s
                    0x4EA0_D400, // fsub .4s
                    0x6E20_DC00, // fmul .4s
                    0x6E20_FC00, // fdiv .4s
                    0x4E60_D400, // fadd .2d
                    0x4EE0_D400, // fsub .2d
                    0x6E60_DC00, // fmul .2d
                    0x6E60_FC00, // fdiv .2d
                    0x4E20_0C00, // sqadd .16b
                    0x4E60_0C00, // sqadd .8h
                    0x6E20_0C00, // uqadd .16b
                    0x6E60_0C00, // uqadd .8h
                    0x4E20_2C00, // sqsub .16b
                    0x4E60_2C00, // sqsub .8h
                    0x6E20_2C00, // uqsub .16b
                    0x6E60_2C00, // uqsub .8h
                    0x4E60_9C00, // mul .8h
                    0x6EA1_F800, // fsqrt .4s
                    0x6EE1_F800, // fsqrt .2d
                    0x6E20_6C00, // umin .16b
                    0x6E20_6400, // umax .16b
                    0x4E60_6C00, // smin .8h
                    0x4E60_6400, // smax .8h
                ];
                let k = imm(&ops[3]) as usize;
                // A root has one source, where the others have their first.
                let (x, y) = if k == 28 || k == 29 {
                    (y, crate::native::a64::V(0))
                } else {
                    (x, y)
                };
                // Comparisons, narrowing (`uzp1`) and widening (`zip1`) of masks. "Less" is "greater" with
                // the operands the other way round.
                const MASKS: [u32; 16] = [
                    0x6E20_8C00, // cmeq .16b
                    0x6E60_8C00, // cmeq .8h
                    0x6EA0_8C00, // cmeq .4s
                    0x4E20_3400, // cmgt .16b
                    0x4E60_3400, // cmgt .8h
                    0x4EA0_3400, // cmgt .4s
                    0x4E20_E400, // fcmeq .4s
                    0x6EA0_E400, // fcmgt .4s
                    0x6E20_E400, // fcmge .4s
                    0x4E60_E400, // fcmeq .2d
                    0x6EE0_E400, // fcmgt .2d
                    0x6E60_E400, // fcmge .2d
                    0x4E00_1800, // uzp1 .16b
                    0x4E40_1800, // uzp1 .8h
                    0x4E00_3800, // zip1 .16b
                    0x4E40_3800, // zip1 .8h
                ];
                if (38..54).contains(&k) {
                    let swapped = matches!(k, 45 | 46 | 48 | 49);
                    let (x, y) = if swapped { (y, x) } else { (x, y) };
                    self.a().vec3(MASKS[k - 38], d, x, y);
                } else if let Some(&word) = WORDS.get(k) {
                    self.a().vec3(word, d, x, y);
                } else if k >= 54 {
                    const MORE: [u32; 9] = [
                        0x4EA0_9C00, // mul .4s
                        0x4E20_6C00, // smin .16b
                        0x4E20_6400, // smax .16b
                        0x6E60_6C00, // umin .8h
                        0x6E60_6400, // umax .8h
                        0x4EA0_6C00, // smin .4s
                        0x4EA0_6400, // smax .4s
                        0x6EA0_6C00, // umin .4s
                        0x6EA0_6400, // umax .4s
                    ];
                    self.a().vec3(MORE[k - 54], d, x, y);
                } else {
                    // `a < b ? a : b` and `a > b ? a : b`, which `fmin` and `fmax` are not: compare into the
                    // scratch register and pick (`bsl`).
                    let scratch = hw::V(31);
                    let greater = if k >= 36 { 0x6EE0_E400 } else { 0x6EA0_E400 };
                    let (hi, lo) = if k.is_multiple_of(2) { (y, x) } else { (x, y) };
                    self.a().vec3(greater, scratch, hi, lo);
                    self.a().vec3(0x6E60_1C00, scratch, x, y);
                    self.a().vec3(0x4EA0_1C00, d, scratch, scratch);
                }
            }
            o => panic!("the AArch64 emitter does not know opcode {o}"),
        }
    }
}

/// Emits the function; `label` is bound at its first byte.
pub fn emit(env: &mut Env, f: &MFunc, label: Label) {
    let fr = layout(f);
    let labels: Vec<Label> = f.blocks.iter().map(|_| env.a.new_label()).collect();
    let mut em = Em {
        env,
        fr,
        labels,
        strings: &f.strings,
        asm: &f.asm,
        cold: Vec::new(),
        used: [false; 4],
        loc: 0,
        at: [None; 4],
        places: Vec::new(),
    };
    em.a().bind(label);
    em.prologue();
    for (bi, b) in f.blocks.iter().enumerate() {
        let l = em.labels[bi];
        em.a().bind(l);
        let next = (bi + 1 < f.blocks.len()).then_some(bi as u32 + 1);
        for i in &b.insts {
            em.inst(i, next);
        }
    }
    em.cold_stubs();
    em.stop_routines();
}
