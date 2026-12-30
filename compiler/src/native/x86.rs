//! An x86-64 instruction encoder: only the forms the code generator uses.
//!
//! `Asm` collects bytes and labels. Jumps and calls to labels are always `rel32`; references to
//! the data sections are patched when the final layout is known ([`Asm::finish`]). Every encoding
//! is checked against the system assembler by the tests (golden bytes, plus a live check when `as`
//! is installed).

/// A general-purpose register, numbered as the hardware numbers them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Reg(pub u8);

pub const RAX: Reg = Reg(0);
pub const RCX: Reg = Reg(1);
pub const RDX: Reg = Reg(2);
pub const RBX: Reg = Reg(3);
pub const RSP: Reg = Reg(4);
pub const RBP: Reg = Reg(5);
pub const RSI: Reg = Reg(6);
pub const RDI: Reg = Reg(7);
pub const R8: Reg = Reg(8);
pub const R9: Reg = Reg(9);
pub const R10: Reg = Reg(10);
pub const R11: Reg = Reg(11);
pub const R12: Reg = Reg(12);
pub const R13: Reg = Reg(13);
pub const R14: Reg = Reg(14);
pub const R15: Reg = Reg(15);

/// An SSE register.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Xmm(pub u8);

/// A memory operand: `[base + index * scale + disp]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mem {
    pub base: Reg,
    /// A register and its scale (1, 2, 4 or 8); never `rsp`.
    pub index: Option<(Reg, u8)>,
    pub disp: i32,
}

pub const fn mem(base: Reg, disp: i32) -> Mem {
    Mem {
        base,
        index: None,
        disp,
    }
}

pub const fn mem_idx(base: Reg, index: Reg, scale: u8, disp: i32) -> Mem {
    Mem {
        base,
        index: Some((index, scale)),
        disp,
    }
}

/// A place in the code, bound once.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(pub u32);

/// The sections of the final image that code can refer to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sect {
    Text,
    Rodata,
    Data,
    /// The import address table of a Windows image.
    Idata,
}

/// The virtual addresses of the sections of the final image.
#[derive(Clone, Copy, Debug, Default)]
pub struct SectAddrs {
    pub text: u64,
    pub rodata: u64,
    pub data: u64,
    pub idata: u64,
    /// Bytes at the start of the data blob that sit somewhere else, and where: the runtime's state, all zeros.
    pub front: (u32, u64),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Alu {
    Add = 0,
    Or = 1,
    And = 4,
    Sub = 5,
    Xor = 6,
    Cmp = 7,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shift {
    Shl = 4,
    Shr = 5,
    Sar = 7,
}

/// Condition codes, as the low four bits of `jcc`, `setcc` and `cmovcc`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cc {
    O = 0,
    No = 1,
    B = 2,
    Ae = 3,
    E = 4,
    Ne = 5,
    Be = 6,
    A = 7,
    S = 8,
    Ns = 9,
    P = 10,
    Np = 11,
    L = 12,
    Ge = 13,
    Le = 14,
    G = 15,
}

impl Cc {
    /// The condition that holds exactly when this one does not (they differ in the lowest bit).
    pub fn invert(self) -> Cc {
        match self {
            Cc::O => Cc::No,
            Cc::No => Cc::O,
            Cc::B => Cc::Ae,
            Cc::Ae => Cc::B,
            Cc::E => Cc::Ne,
            Cc::Ne => Cc::E,
            Cc::Be => Cc::A,
            Cc::A => Cc::Be,
            Cc::S => Cc::Ns,
            Cc::Ns => Cc::S,
            Cc::P => Cc::Np,
            Cc::Np => Cc::P,
            Cc::L => Cc::Ge,
            Cc::Ge => Cc::L,
            Cc::Le => Cc::G,
            Cc::G => Cc::Le,
        }
    }
}

/// The lane-wise integer operations on two 64-bit lanes (opcode byte after `66 0f`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VAlu {
    Add = 0xD4,
    Sub = 0xFB,
    And = 0xDB,
    Or = 0xEB,
    Xor = 0xEF,
    AddB = 0xFC,
    AddH = 0xFD,
    AddS = 0xFE,
    SubB = 0xF8,
    SubH = 0xF9,
    SubS = 0xFA,
    QAddSB = 0xEC,
    QAddSH = 0xED,
    QAddUB = 0xDC,
    QAddUH = 0xDD,
    QSubSB = 0xE8,
    QSubSH = 0xE9,
    QSubUB = 0xD8,
    QSubUH = 0xD9,
    MulH = 0xD5,
    UMinB = 0xDA,
    UMaxB = 0xDE,
    SMinH = 0xEA,
    SMaxH = 0xEE,
    EqB = 0x74,
    EqH = 0x75,
    EqS = 0x76,
    GtB = 0x64,
    GtH = 0x65,
    GtS = 0x66,
    PackH = 0x63,
    PackS = 0x6B,
    ZipB = 0x60,
    ZipH = 0x61,
}

/// The `66 0F 38` opcodes of `VBin::MulS` to `VBin::UMaxS`.
const SSE41: [u8; 9] = [0x40, 0x38, 0x3C, 0x3A, 0x3E, 0x39, 0x3D, 0x3B, 0x3F];

/// Scalar floating-point arithmetic.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Sse {
    Add = 0x58,
    Mul = 0x59,
    Sub = 0x5C,
    Div = 0x5E,
    Sqrt = 0x51,
    Min = 0x5D,
    Max = 0x5F,
}

/// A scalar float operand: a register or memory.
pub enum Fp {
    Reg(Xmm),
    Mem(Mem),
}

enum Rm {
    Reg(u8),
    Mem(Mem),
    /// `[rip + label]`
    Rip(Label),
    /// `[rip + section offset]`
    RipSect(Sect, u32),
}

enum FixKind {
    /// A 32-bit offset from the end of the field (plus `extra` bytes that follow it) to a label.
    Label(Label),
    Sect(Sect, u32),
}

struct Fixup {
    /// Where the 4-byte field is.
    at: usize,
    /// Bytes of instruction that come after the field (an immediate).
    extra: usize,
    kind: FixKind,
}

/// Code whose length depends on where it sits, so that [`Asm::shorten`] can lay a stretch out again.
enum Item {
    /// `len` bytes of no-ops from `at`, to a multiple of `to` when that takes at most `max`.
    Align {
        at: usize,
        len: usize,
        to: usize,
        max: usize,
    },
    /// `len` bytes of no-ops from `at`, in front of a jump (and the compare that fuses with it) that ends at `end`.
    Guard { at: usize, len: usize, end: usize },
    /// A near jump (`cc` is `None` for an unconditional one) at `at`.
    Jump {
        at: usize,
        cc: Option<u8>,
        to: Label,
    },
}

/// Where a stretch of code starts, for [`Asm::shorten`].
#[derive(Clone, Copy)]
pub struct Mark {
    code: usize,
    items: usize,
    fixups: usize,
    bound: usize,
}

/// The no-ops that keep the `len` bytes of a fused jump, starting at `start`, off a 32-byte boundary.
fn guard_pad(start: usize, len: usize) -> usize {
    let end = start + len;
    if len >= 32 || (start / 32 == (end - 1) / 32 && !end.is_multiple_of(32)) {
        0
    } else {
        32 - start % 32
    }
}

#[derive(Default)]
pub struct Asm {
    items: Vec<Item>,
    /// The labels bound here, in the order they were.
    bound: Vec<u32>,
    pub code: Vec<u8>,
    labels: Vec<Option<usize>>,
    fixups: Vec<Fixup>,
    /// Keep jumps (and the compare that fuses with one) clear of 32-byte boundaries: a jump that
    /// crosses or ends at one runs slowly on Skylake-derived Intel cores (the JCC erratum).
    pub pad_jumps: bool,
    /// The position of the latest label bound.
    last_bound: usize,
    /// Labels that name code outside this assembler, at an absolute address (see [`Asm::chunk_after`]).
    externs: std::collections::HashMap<u32, u64>,
    /// The addresses the last [`Asm::finish`] was given: linked C code is relocated against them.
    pub seen: std::cell::Cell<SectAddrs>,
    /// Offsets in the data blob of words that hold absolute addresses, for an image that the system moves.
    pub rebases: Vec<u32>,
    /// A linked object holds an address the system cannot adjust: the image must load at its usual address.
    pub fixed: bool,
}

/// Where the place `p` is after the moves of [`Asm::shorten`].
fn place(moves: &[(usize, isize)], p: usize) -> usize {
    match moves.partition_point(|m| m.0 <= p) {
        0 => p,
        n => (p as isize + moves[n - 1].1) as usize,
    }
}

fn fits_i8(v: i64) -> bool {
    (-128..=127).contains(&v)
}

fn fits_i32(v: i64) -> bool {
    (i32::MIN as i64..=i32::MAX as i64).contains(&v)
}

impl Asm {
    pub fn new() -> Asm {
        Asm::default()
    }

    pub fn here(&self) -> usize {
        self.code.len()
    }

    /// An assembler for more code that sits after `base` in memory and calls into it: it starts with the
    /// same labels, and every label `base` bound names its absolute address (`text` is where `base`'s
    /// code starts). A label `base` left unbound stays unbound, to be bound here. Used to compile one
    /// function at a time against a runtime emitted once.
    pub fn chunk_after(base: &Asm, text: u64) -> Asm {
        let mut a = Asm::new();
        a.pad_jumps = base.pad_jumps;
        a.labels = vec![None; base.labels.len()];
        for (i, l) in base.labels.iter().enumerate() {
            if let Some(off) = l {
                a.externs.insert(i as u32, text + *off as u64);
            }
        }
        for (l, addr) in &base.externs {
            a.externs.insert(*l, *addr);
        }
        a
    }

    /// Makes `l` name the code at an absolute address, for a label this assembler never binds.
    pub fn bind_extern(&mut self, l: Label, addr: u64) {
        self.externs.insert(l.0, addr);
    }

    /// Binds the label to an offset in the code, for code that was appended as bytes.
    pub fn bind_at(&mut self, l: Label, offset: usize) {
        debug_assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        self.labels[l.0 as usize] = Some(offset);
    }

    pub fn new_label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() as u32 - 1)
    }

    /// Binds the label to the current position.
    pub fn bind(&mut self, l: Label) {
        debug_assert!(self.labels[l.0 as usize].is_none(), "label bound twice");
        self.labels[l.0 as usize] = Some(self.code.len());
        self.bound.push(l.0);
        self.last_bound = self.code.len();
    }

    /// Whether any jump, call or address so far names the label.
    pub fn is_referenced(&self, l: Label) -> bool {
        self.fixups
            .iter()
            .any(|f| matches!(f.kind, FixKind::Label(x) if x == l))
    }

    pub fn label_offset(&self, l: Label) -> Option<usize> {
        self.labels[l.0 as usize]
    }

    pub fn byte(&mut self, b: u8) {
        self.code.push(b);
    }

    /// `n` bytes of no-ops, as few instructions as possible.
    pub fn nops(&mut self, mut n: usize) {
        const NOPS: [&[u8]; 9] = [
            &[0x90],
            &[0x66, 0x90],
            &[0x0F, 0x1F, 0x00],
            &[0x0F, 0x1F, 0x40, 0x00],
            &[0x0F, 0x1F, 0x44, 0x00, 0x00],
            &[0x66, 0x0F, 0x1F, 0x44, 0x00, 0x00],
            &[0x0F, 0x1F, 0x80, 0x00, 0x00, 0x00, 0x00],
            &[0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
            &[0x66, 0x0F, 0x1F, 0x84, 0x00, 0x00, 0x00, 0x00, 0x00],
        ];
        while n > 0 {
            let k = n.min(NOPS.len());
            self.code.extend_from_slice(NOPS[k - 1]);
            n -= k;
        }
    }

    /// Pads with no-ops up to a multiple of `to` (a power of two) when that takes at most `max_skip` bytes.
    pub fn align(&mut self, to: usize, max_skip: usize) {
        let skip = self.code.len().wrapping_neg() & (to - 1);
        let len = if skip <= max_skip { skip } else { 0 };
        self.items.push(Item::Align {
            at: self.code.len(),
            len,
            to,
            max: max_skip,
        });
        self.nops(len);
    }

    /// Called before emitting a jump of `len` bytes. `start` is where the instruction that sets its flags
    /// begins (the pair fuses into one micro-operation), or `here()` for a jump on its own. If the
    /// bytes from `start` to the end of the jump would cross a 32-byte boundary or end on one, no-ops
    /// move them to the next boundary. The padding goes before `start`, so the pair stays together.
    pub fn guard_jump(&mut self, start: usize, len: usize) {
        if !self.pad_jumps {
            return;
        }
        let jump_end = self.code.len() + len;
        let pad = guard_pad(start, jump_end - start);
        // The no-ops go in front of the instruction that sets the flags, when nothing after it names a place.
        // A label that sits there keeps pointing at the no-ops, which is harmless.
        if start != self.code.len()
            && (self.fixups.last().is_some_and(|f| f.at >= start) || self.last_bound > start)
        {
            let here = self.code.len();
            self.guard_jump(here, len);
            return;
        }
        self.items.push(Item::Guard {
            at: start,
            len: pad,
            end: jump_end + pad,
        });
        let tail = self.code.split_off(start);
        self.nops(pad);
        self.code.extend_from_slice(&tail);
    }

    pub fn mark(&self) -> Mark {
        Mark {
            code: self.code.len(),
            items: self.items.len(),
            fixups: self.fixups.len(),
            bound: self.bound.len(),
        }
    }

    /// Gives the jumps written since `from` whose target is near and was bound since then their two-byte form,
    /// and pads the alignments and guarded jumps of that stretch again for where they now sit.
    pub fn shorten(&mut self, from: Mark) {
        let items = self.items.split_off(from.items);
        let end = self.code.len();
        let labels = &self.labels;
        let near = |l: Label| labels[l.0 as usize].filter(|&t| t >= from.code && t <= end);
        let mut short: Vec<bool> = items
            .iter()
            .map(|i| matches!(i, Item::Jump { to, .. } if near(*to).is_some()))
            .collect();
        // The old end of each item, and how far a place from there on has moved.
        let moves = loop {
            let mut moves: Vec<(usize, isize)> = Vec::with_capacity(items.len());
            let mut moved = 0isize;
            for (k, item) in items.iter().enumerate() {
                let now = |at: usize| (at as isize + moved) as usize;
                let (old_end, old, new) = match *item {
                    Item::Align { at, len, to, max } => {
                        let skip = now(at).wrapping_neg() & (to - 1);
                        (at + len, len, if skip <= max { skip } else { 0 })
                    }
                    Item::Guard { at, len, end } => {
                        // The jump this guards is the next one.
                        let cut = match items[k + 1..]
                            .iter()
                            .position(|i| matches!(i, Item::Jump { .. }))
                        {
                            Some(j) if short[k + 1 + j] => match items[k + 1 + j] {
                                Item::Jump { cc, .. } => 3 + usize::from(cc.is_some()),
                                _ => 0,
                            },
                            _ => 0,
                        };
                        (at + len, len, guard_pad(now(at), end - at - len - cut))
                    }
                    Item::Jump { at, cc, .. } => {
                        let long = 5 + usize::from(cc.is_some());
                        (at + long, long, if short[k] { 2 } else { long })
                    }
                };
                moved += new as isize - old as isize;
                moves.push((old_end, moved));
            }
            let place = |p: usize| place(&moves, p);
            let mut grew = false;
            for (k, item) in items.iter().enumerate() {
                if let Item::Jump { at, to, .. } = *item {
                    if short[k] {
                        let target = near(to).expect("a short jump has a near target");
                        if !fits_i8(place(target) as i64 - (place(at) + 2) as i64) {
                            short[k] = false;
                            grew = true;
                        }
                    }
                }
            }
            if !grew {
                break moves;
            }
        };
        let targets: Vec<usize> = items
            .iter()
            .map(|i| match i {
                Item::Jump { to, .. } => near(*to).unwrap_or(0),
                _ => 0,
            })
            .collect();
        let old = self.code.split_off(from.code);
        let mut done = from.code;
        let mut gone = Vec::new();
        for (k, item) in items.iter().enumerate() {
            let (at, len) = match *item {
                Item::Align { at, len, .. } | Item::Guard { at, len, .. } => (at, len),
                Item::Jump { at, cc, .. } => (at, 5 + usize::from(cc.is_some())),
            };
            if matches!(item, Item::Jump { .. }) && !short[k] {
                continue;
            }
            self.code
                .extend_from_slice(&old[done - from.code..at - from.code]);
            done = at + len;
            let new_at = self.code.len();
            let new_len = (at + len) as isize + moves[k].1 - new_at as isize;
            match *item {
                Item::Jump { cc, .. } => {
                    let target = place(&moves, targets[k]);
                    let rel = target as isize - (new_at + 2) as isize;
                    self.code
                        .extend_from_slice(&[cc.map_or(0xEB, |c| 0x70 + c), rel as i8 as u8]);
                    // The displacement field of the near form, which is no longer there.
                    gone.push(at + len - 4);
                }
                _ => self.nops(new_len as usize),
            }
        }
        self.code.extend_from_slice(&old[done - from.code..]);
        let mut tail = self.fixups.split_off(from.fixups);
        tail.retain(|f| gone.binary_search(&f.at).is_err());
        for f in &mut tail {
            f.at = place(&moves, f.at);
        }
        self.fixups.append(&mut tail);
        for &l in &self.bound[from.bound..] {
            if let Some(at) = &mut self.labels[l as usize] {
                *at = place(&moves, *at);
            }
        }
        self.last_bound = place(&moves, self.last_bound.max(from.code));
    }

    pub fn bytes(&mut self, b: &[u8]) {
        self.code.extend_from_slice(b);
    }

    fn imm(&mut self, v: i64, n: usize) {
        self.code.extend_from_slice(&v.to_le_bytes()[..n]);
    }

    // ---- The generic encoder ----------------------------------------------------------------------

    /// `prefix? REX? opcode modrm sib? disp?`; `reg` is the register field (or an opcode extension).
    /// `imm_after` is the number of immediate bytes the caller appends, which matters for `rip` offsets.
    #[allow(clippy::too_many_arguments)]
    fn op(
        &mut self,
        prefix: Option<u8>,
        w: bool,
        opcode: &[u8],
        reg: u8,
        rm: Rm,
        force_rex: bool,
        imm_after: usize,
    ) {
        if let Some(p) = prefix {
            self.byte(p);
        }
        let b = match &rm {
            Rm::Reg(r) => *r >> 3,
            Rm::Mem(m) => m.base.0 >> 3,
            _ => 0,
        };
        let x = match &rm {
            Rm::Mem(Mem {
                index: Some((i, _)),
                ..
            }) => i.0 >> 3,
            _ => 0,
        };
        let rex = 0x40 | (u8::from(w) << 3) | ((reg >> 3) << 2) | (x << 1) | b;
        if rex != 0x40 || force_rex {
            self.byte(rex);
        }
        self.bytes(opcode);
        self.modrm(reg, rm, imm_after);
    }

    /// The ModRM byte of an operand, with its SIB byte, displacement or `rip` fixup.
    fn modrm(&mut self, reg: u8, rm: Rm, imm_after: usize) {
        let r = (reg & 7) << 3;
        match rm {
            Rm::Reg(x) => self.byte(0xC0 | r | (x & 7)),
            Rm::Mem(m) => {
                let base = m.base.0 & 7;
                let (md, dlen) = if m.disp == 0 && base != 5 {
                    (0x00, 0)
                } else if fits_i8(m.disp as i64) {
                    (0x40, 1)
                } else {
                    (0x80, 4)
                };
                if let Some((i, scale)) = m.index {
                    assert!(i != RSP, "rsp cannot be an index");
                    let ss = match scale {
                        1 => 0,
                        2 => 1,
                        4 => 2,
                        _ => 3,
                    };
                    self.byte(md | r | 4);
                    self.byte(ss << 6 | (i.0 & 7) << 3 | base);
                } else if base == 4 {
                    self.byte(md | r | 4);
                    self.byte(0x24);
                } else {
                    self.byte(md | r | base);
                }
                if dlen > 0 {
                    self.imm(m.disp as i64, dlen);
                }
            }
            Rm::Rip(l) => {
                self.byte(r | 5);
                self.fixups.push(Fixup {
                    at: self.code.len(),
                    extra: imm_after,
                    kind: FixKind::Label(l),
                });
                self.imm(0, 4);
            }
            Rm::RipSect(s, off) => {
                self.byte(r | 5);
                self.fixups.push(Fixup {
                    at: self.code.len(),
                    extra: imm_after,
                    kind: FixKind::Sect(s, off),
                });
                self.imm(0, 4);
            }
        }
    }

    /// An integer instruction on `size` bytes (1, 2, 4 or 8) with the given opcode.
    fn int_op(
        &mut self,
        size: u8,
        opcode: &[u8],
        reg: u8,
        rm: Rm,
        byte_regs: &[Reg],
        imm_after: usize,
    ) {
        let prefix = (size == 2).then_some(0x66);
        let force = size == 1 && byte_regs.iter().any(|r| (4..8).contains(&r.0));
        self.op(prefix, size == 8, opcode, reg, rm, force, imm_after);
    }

    // ---- Moves --------------------------------------------------------------------------------------

    pub fn mov_rr(&mut self, dst: Reg, src: Reg, size: u8) {
        let op = if size == 1 { 0x88 } else { 0x89 };
        self.int_op(size, &[op], src.0, Rm::Reg(dst.0), &[dst, src], 0);
    }

    /// Loads a constant into the whole register, in the shortest form.
    pub fn mov_ri(&mut self, dst: Reg, v: i64) {
        if (0..=u32::MAX as i64).contains(&v) {
            // `mov r32, imm32` clears the upper half.
            if dst.0 >= 8 {
                self.byte(0x41);
            }
            self.byte(0xB8 + (dst.0 & 7));
            self.imm(v, 4);
        } else if fits_i32(v) {
            self.op(None, true, &[0xC7], 0, Rm::Reg(dst.0), false, 4);
            self.imm(v, 4);
        } else {
            self.byte(0x48 | (dst.0 >> 3));
            self.byte(0xB8 + (dst.0 & 7));
            self.imm(v, 8);
        }
    }

    pub fn load(&mut self, dst: Reg, m: Mem, size: u8) {
        let op = if size == 1 { 0x8A } else { 0x8B };
        self.int_op(size, &[op], dst.0, Rm::Mem(m), &[dst], 0);
    }

    pub fn store(&mut self, m: Mem, src: Reg, size: u8) {
        let op = if size == 1 { 0x88 } else { 0x89 };
        self.int_op(size, &[op], src.0, Rm::Mem(m), &[src], 0);
    }

    /// `lock cmpxchg [m], src`: compares `rax` with the memory; equal stores `src`, else loads it into `rax`.
    pub fn lock_cmpxchg(&mut self, m: Mem, src: Reg) {
        self.byte(0xF0);
        self.int_op(8, &[0x0F, 0xB1], src.0, Rm::Mem(m), &[src], 0);
    }

    /// `lock xadd [m], src`: adds `src` to the memory and puts the old value in `src`.
    pub fn lock_xadd(&mut self, m: Mem, src: Reg) {
        self.byte(0xF0);
        self.int_op(8, &[0x0F, 0xC1], src.0, Rm::Mem(m), &[src], 0);
    }

    /// `xchg [m], src` (locked by the processor): swaps the register and the memory.
    pub fn xchg_mem(&mut self, m: Mem, src: Reg) {
        self.int_op(8, &[0x87], src.0, Rm::Mem(m), &[src], 0);
    }

    /// Stores a sign-extended 32-bit constant.
    pub fn store_imm(&mut self, m: Mem, v: i32, size: u8) {
        if size == 1 {
            self.int_op(1, &[0xC6], 0, Rm::Mem(m), &[], 1);
            self.imm(v as i64, 1);
        } else {
            let n = if size == 2 { 2 } else { 4 };
            self.int_op(size, &[0xC7], 0, Rm::Mem(m), &[], n);
            self.imm(v as i64, n);
        }
    }

    /// Loads `size` bytes and widens to 32 or 64 bits, with zeros or the sign.
    pub fn load_ext(&mut self, dst: Reg, m: Mem, size: u8, signed: bool, to64: bool) {
        match (size, signed) {
            (1, false) => self.op(None, to64, &[0x0F, 0xB6], dst.0, Rm::Mem(m), false, 0),
            (2, false) => self.op(None, to64, &[0x0F, 0xB7], dst.0, Rm::Mem(m), false, 0),
            (1, true) => self.op(None, to64, &[0x0F, 0xBE], dst.0, Rm::Mem(m), false, 0),
            (2, true) => self.op(None, to64, &[0x0F, 0xBF], dst.0, Rm::Mem(m), false, 0),
            (4, true) => self.op(None, true, &[0x63], dst.0, Rm::Mem(m), false, 0),
            (4, false) => self.op(None, false, &[0x8B], dst.0, Rm::Mem(m), false, 0),
            _ => self.load(dst, m, 8),
        }
    }

    /// Widens the low `size` bytes of `src` into `dst` (32 or 64 bits).
    pub fn extend_rr(&mut self, dst: Reg, src: Reg, size: u8, signed: bool, to64: bool) {
        let force = size == 1 && (4..8).contains(&src.0);
        match (size, signed) {
            (1, false) => self.op(None, to64, &[0x0F, 0xB6], dst.0, Rm::Reg(src.0), force, 0),
            (2, false) => self.op(None, to64, &[0x0F, 0xB7], dst.0, Rm::Reg(src.0), false, 0),
            (1, true) => self.op(None, to64, &[0x0F, 0xBE], dst.0, Rm::Reg(src.0), force, 0),
            (2, true) => self.op(None, to64, &[0x0F, 0xBF], dst.0, Rm::Reg(src.0), false, 0),
            (4, true) => self.op(None, true, &[0x63], dst.0, Rm::Reg(src.0), false, 0),
            (4, false) => self.mov_rr(dst, src, 4),
            _ => self.mov_rr(dst, src, 8),
        }
    }

    pub fn lea(&mut self, dst: Reg, m: Mem) {
        self.op(None, true, &[0x8D], dst.0, Rm::Mem(m), false, 0);
    }

    /// `lea dst, [rip + label]`
    pub fn lea_label(&mut self, dst: Reg, l: Label) {
        self.op(None, true, &[0x8D], dst.0, Rm::Rip(l), false, 0);
    }

    /// `lea dst, [rip + section + offset]`
    pub fn lea_sect(&mut self, dst: Reg, s: Sect, off: u32) {
        self.op(None, true, &[0x8D], dst.0, Rm::RipSect(s, off), false, 0);
    }

    /// `add dword [rip + section + offset], v`.
    pub fn add_sect_imm(&mut self, s: Sect, off: u32, v: i8) {
        self.alu_ixm(Alu::Add, Rm::RipSect(s, off), i32::from(v), 4, &[]);
    }

    /// `mov dst, [rip + section + offset]` (64 bits).
    pub fn load_sect(&mut self, dst: Reg, s: Sect, off: u32) {
        self.op(None, true, &[0x8B], dst.0, Rm::RipSect(s, off), false, 0);
    }

    pub fn push(&mut self, r: Reg) {
        if r.0 >= 8 {
            self.byte(0x41);
        }
        self.byte(0x50 + (r.0 & 7));
    }

    pub fn pop(&mut self, r: Reg) {
        if r.0 >= 8 {
            self.byte(0x41);
        }
        self.byte(0x58 + (r.0 & 7));
    }

    // ---- Arithmetic ---------------------------------------------------------------------------------

    pub fn alu_rr(&mut self, op: Alu, dst: Reg, src: Reg, size: u8) {
        let o = (op as u8) << 3 | u8::from(size != 1);
        self.int_op(size, &[o], src.0, Rm::Reg(dst.0), &[dst, src], 0);
    }

    /// `dst = dst op [mem]`
    pub fn alu_rm(&mut self, op: Alu, dst: Reg, m: Mem, size: u8) {
        let o = (op as u8) << 3 | if size == 1 { 2 } else { 3 };
        self.int_op(size, &[o], dst.0, Rm::Mem(m), &[dst], 0);
    }

    pub fn alu_ri(&mut self, op: Alu, dst: Reg, v: i32, size: u8) {
        self.alu_ixm(op, Rm::Reg(dst.0), v, size, &[dst]);
    }

    /// `[mem] = [mem] op imm`
    pub fn alu_mi(&mut self, op: Alu, m: Mem, v: i32, size: u8) {
        self.alu_ixm(op, Rm::Mem(m), v, size, &[]);
    }

    fn alu_ixm(&mut self, op: Alu, rm: Rm, v: i32, size: u8, regs: &[Reg]) {
        let ext = op as u8;
        // The assembler's short forms for the accumulator.
        if matches!(rm, Rm::Reg(0)) && (size == 1 || !fits_i8(v as i64)) {
            let n = match size {
                1 => 1,
                2 => 2,
                _ => 4,
            };
            let o = (ext << 3) | if size == 1 { 4 } else { 5 };
            self.int_op(size, &[o], 0, Rm::Reg(0), &[], 0);
            // `int_op` writes a mod-rm byte; the accumulator forms have none.
            self.code.pop();
            self.imm(v as i64, n);
            return;
        }
        if size == 1 {
            self.int_op(1, &[0x80], ext, rm, regs, 1);
            self.imm(v as i64, 1);
        } else if fits_i8(v as i64) {
            self.int_op(size, &[0x83], ext, rm, regs, 1);
            self.imm(v as i64, 1);
        } else {
            let n = if size == 2 { 2 } else { 4 };
            self.int_op(size, &[0x81], ext, rm, regs, n);
            self.imm(v as i64, n);
        }
    }

    pub fn test_rr(&mut self, a: Reg, b: Reg, size: u8) {
        let op = if size == 1 { 0x84 } else { 0x85 };
        self.int_op(size, &[op], b.0, Rm::Reg(a.0), &[a, b], 0);
    }

    pub fn imul_rr(&mut self, dst: Reg, src: Reg, size: u8) {
        self.int_op(size, &[0x0F, 0xAF], dst.0, Rm::Reg(src.0), &[], 0);
    }

    /// `dst = src * imm` (the three-operand form; `size` is 4 or 8).
    pub fn imul_rri(&mut self, dst: Reg, src: Reg, v: i32, size: u8) {
        if fits_i8(v as i64) {
            self.int_op(size, &[0x6B], dst.0, Rm::Reg(src.0), &[], 1);
            self.imm(v as i64, 1);
        } else {
            self.int_op(size, &[0x69], dst.0, Rm::Reg(src.0), &[], 4);
            self.imm(v as i64, 4);
        }
    }

    pub fn neg(&mut self, r: Reg, size: u8) {
        let op = if size == 1 { 0xF6 } else { 0xF7 };
        self.int_op(size, &[op], 3, Rm::Reg(r.0), &[r], 0);
    }

    pub fn not(&mut self, r: Reg, size: u8) {
        let op = if size == 1 { 0xF6 } else { 0xF7 };
        self.int_op(size, &[op], 2, Rm::Reg(r.0), &[r], 0);
    }

    /// Unsigned multiply of `rax` by `r` into `rdx:rax` (sets the carry flag when `rdx` is not zero).
    pub fn mul(&mut self, r: Reg, size: u8) {
        let op = if size == 1 { 0xF6 } else { 0xF7 };
        self.int_op(size, &[op], 4, Rm::Reg(r.0), &[r], 0);
    }

    /// Signed `rdx:rax = rax * r`.
    pub fn imul1(&mut self, r: Reg, size: u8) {
        let op = if size == 1 { 0xF6 } else { 0xF7 };
        self.int_op(size, &[op], 5, Rm::Reg(r.0), &[r], 0);
    }

    /// Unsigned divide of `rdx:rax` by `r`.
    pub fn div(&mut self, r: Reg, size: u8) {
        let op = if size == 1 { 0xF6 } else { 0xF7 };
        self.int_op(size, &[op], 6, Rm::Reg(r.0), &[r], 0);
    }

    /// Signed divide of `rdx:rax` by `r`.
    pub fn idiv(&mut self, r: Reg, size: u8) {
        let op = if size == 1 { 0xF6 } else { 0xF7 };
        self.int_op(size, &[op], 7, Rm::Reg(r.0), &[r], 0);
    }

    /// Sign-extends `eax` into `edx` (size 4) or `rax` into `rdx` (size 8).
    pub fn sign_extend_acc(&mut self, size: u8) {
        if size == 8 {
            self.byte(0x48);
        }
        self.byte(0x99);
    }

    pub fn shift_cl(&mut self, op: Shift, r: Reg, size: u8) {
        let o = if size == 1 { 0xD2 } else { 0xD3 };
        self.int_op(size, &[o], op as u8, Rm::Reg(r.0), &[r], 0);
    }

    pub fn shift_imm(&mut self, op: Shift, r: Reg, n: u8, size: u8) {
        let o = if size == 1 { 0xC0 } else { 0xC1 };
        self.int_op(size, &[o], op as u8, Rm::Reg(r.0), &[r], 1);
        self.byte(n);
    }

    /// `set<cc> r8`, then the caller usually widens with `extend_rr`.
    pub fn setcc(&mut self, cc: Cc, r: Reg) {
        let force = (4..8).contains(&r.0);
        self.op(
            None,
            false,
            &[0x0F, 0x90 + cc as u8],
            0,
            Rm::Reg(r.0),
            force,
            0,
        );
    }

    pub fn cmov(&mut self, cc: Cc, dst: Reg, src: Reg, size: u8) {
        self.int_op(
            size,
            &[0x0F, 0x40 + cc as u8],
            dst.0,
            Rm::Reg(src.0),
            &[],
            0,
        );
    }

    // ---- Control flow -------------------------------------------------------------------------------

    fn rel32_to(&mut self, l: Label, extra: usize) {
        self.fixups.push(Fixup {
            at: self.code.len(),
            extra,
            kind: FixKind::Label(l),
        });
        self.imm(0, 4);
    }

    pub fn jmp(&mut self, l: Label) {
        self.guard_jump(self.code.len(), 5);
        self.items.push(Item::Jump {
            at: self.code.len(),
            cc: None,
            to: l,
        });
        self.byte(0xE9);
        self.rel32_to(l, 0);
    }

    pub fn jcc(&mut self, cc: Cc, l: Label) {
        self.guard_jump(self.code.len(), 6);
        self.items.push(Item::Jump {
            at: self.code.len(),
            cc: Some(cc as u8),
            to: l,
        });
        self.bytes(&[0x0F, 0x80 + cc as u8]);
        self.rel32_to(l, 0);
    }

    pub fn call(&mut self, l: Label) {
        self.byte(0xE8);
        self.rel32_to(l, 0);
    }

    pub fn call_reg(&mut self, r: Reg) {
        self.op(None, false, &[0xFF], 2, Rm::Reg(r.0), false, 0);
    }

    /// `call [rip + section + offset]`: through a pointer stored in memory (a Windows import).
    pub fn call_mem_sect(&mut self, s: Sect, off: u32) {
        self.op(None, false, &[0xFF], 2, Rm::RipSect(s, off), false, 0);
    }

    /// `jmp [rip + section + offset]`.
    pub fn jmp_mem_sect(&mut self, s: Sect, off: u32) {
        self.op(None, false, &[0xFF], 4, Rm::RipSect(s, off), false, 0);
    }

    pub fn jmp_reg(&mut self, r: Reg) {
        self.op(None, false, &[0xFF], 4, Rm::Reg(r.0), false, 0);
    }

    pub fn ret(&mut self) {
        self.byte(0xC3);
    }

    pub fn syscall(&mut self) {
        self.bytes(&[0x0F, 0x05]);
    }

    pub fn cpuid(&mut self) {
        self.bytes(&[0x0F, 0xA2]);
    }

    pub fn xgetbv(&mut self) {
        self.bytes(&[0x0F, 0x01, 0xD0]);
    }

    pub fn ud2(&mut self) {
        self.bytes(&[0x0F, 0x0B]);
    }

    /// Copies `rcx` bytes from `[rsi]` to `[rdi]`.
    pub fn rep_movsb(&mut self) {
        self.bytes(&[0xF3, 0xA4]);
    }

    /// Fills `rcx` bytes at `[rdi]` with `al`.
    pub fn rep_stosb(&mut self) {
        self.bytes(&[0xF3, 0xAA]);
    }

    /// Fills `rcx` elements of `size` bytes at `[rdi]` with `al`, `ax`, `eax` or `rax`.
    pub fn rep_stos(&mut self, size: u8) {
        match size {
            1 => self.bytes(&[0xF3, 0xAA]),
            2 => self.bytes(&[0x66, 0xF3, 0xAB]),
            4 => self.bytes(&[0xF3, 0xAB]),
            _ => self.bytes(&[0xF3, 0x48, 0xAB]),
        }
    }

    // ---- SSE ----------------------------------------------------------------------------------------

    fn sse(&mut self, prefix: Option<u8>, w: bool, opcode: &[u8], reg: u8, rm: Rm) {
        self.op(prefix, w, opcode, reg, rm, false, 0);
    }

    /// Loads a float (`double`: 8 bytes, else 4) from memory.
    pub fn fload(&mut self, dst: Xmm, m: Mem, double: bool) {
        let p = if double { 0xF2 } else { 0xF3 };
        self.sse(Some(p), false, &[0x0F, 0x10], dst.0, Rm::Mem(m));
    }

    /// 16 bytes, any alignment: for copying and clearing.
    pub fn movups_load(&mut self, dst: Xmm, m: Mem) {
        self.sse(None, false, &[0x0F, 0x10], dst.0, Rm::Mem(m));
    }

    pub fn fld_tbyte(&mut self, m: Mem) {
        self.sse(None, false, &[0xDB], 5, Rm::Mem(m));
    }

    pub fn fstp_tbyte(&mut self, m: Mem) {
        self.sse(None, false, &[0xDB], 7, Rm::Mem(m));
    }

    pub fn movups_store(&mut self, m: Mem, src: Xmm) {
        self.sse(None, false, &[0x0F, 0x11], src.0, Rm::Mem(m));
    }

    pub fn fstore(&mut self, m: Mem, src: Xmm, double: bool) {
        let p = if double { 0xF2 } else { 0xF3 };
        self.sse(Some(p), false, &[0x0F, 0x11], src.0, Rm::Mem(m));
    }

    pub fn fmov_rr(&mut self, dst: Xmm, src: Xmm) {
        self.sse(None, false, &[0x0F, 0x28], dst.0, Rm::Reg(src.0));
    }

    /// `dst = src * rm + dst` with one rounding (FMA3 `vfmadd231sd` / `vfmadd231ss`). `rm` is `src2`: a
    /// register or a memory operand.
    pub fn vfmadd231(&mut self, dst: Xmm, src: Xmm, src2: Fp, double: bool) {
        let rm = match src2 {
            Fp::Reg(x) => Rm::Reg(x.0),
            Fp::Mem(m) => Rm::Mem(m),
        };
        let b = match &rm {
            Rm::Reg(r) => *r >> 3,
            Rm::Mem(m) => m.base.0 >> 3,
            _ => 0,
        };
        let x = match &rm {
            Rm::Mem(Mem {
                index: Some((i, _)),
                ..
            }) => i.0 >> 3,
            _ => 0,
        };
        // Three-byte VEX: the inverted R, X and B bits, the 0F38 map, W for double, the inverted second
        // source, a scalar (L = 0) and the 66 prefix.
        self.byte(0xC4);
        self.byte((!(dst.0 >> 3) & 1) << 7 | (!x & 1) << 6 | (!b & 1) << 5 | 0b00010);
        self.byte(u8::from(double) << 7 | (!src.0 & 0xF) << 3 | 0b01);
        self.byte(0xB9);
        self.modrm(dst.0, rm, 0);
    }

    pub fn farith(&mut self, op: Sse, dst: Xmm, src: Xmm, double: bool) {
        let p = if double { 0xF2 } else { 0xF3 };
        self.sse(Some(p), false, &[0x0F, op as u8], dst.0, Rm::Reg(src.0));
    }

    /// A bit count of the 64-bit `src`: 0 the bits set (`popcnt`), 1 the zeroes above the highest set bit and
    /// 2 those below the lowest (`bsr` and `bsf`, for a value that is not zero).
    pub fn bits(&mut self, kind: u8, dst: Reg, src: Reg) {
        match kind {
            0 => self.sse(Some(0xF3), true, &[0x0F, 0xB8], dst.0, Rm::Reg(src.0)),
            1 => {
                self.sse(None, true, &[0x0F, 0xBD], dst.0, Rm::Reg(src.0));
                self.alu_ri(Alu::Xor, dst, 63, 8);
            }
            2 => self.sse(None, true, &[0x0F, 0xBC], dst.0, Rm::Reg(src.0)),
            _ => {
                // `bswap` works in place.
                self.mov_rr(dst, src, 8);
                self.byte(0x48 | (dst.0 >> 3));
                self.bytes(&[0x0F, 0xC8 + (dst.0 & 7)]);
            }
        }
    }

    /// `dst = sqrt(src)` (`sqrtsd` / `sqrtss`), correctly rounded.
    pub fn fsqrt(&mut self, dst: Xmm, src: Xmm, double: bool) {
        let p = if double { 0xF2 } else { 0xF3 };
        self.sse(Some(p), false, &[0x0F, 0x51], dst.0, Rm::Reg(src.0));
    }

    /// `dst = src` rounded to a whole number (`roundsd` / `roundss`, SSE4.1): `mode` 1 rounds down, 2 up. Bit 3
    /// keeps the "inexact" flag quiet.
    pub fn fround(&mut self, dst: Xmm, src: Xmm, mode: u8, double: bool) {
        let op = if double { 0x0B } else { 0x0A };
        self.op(
            Some(0x66),
            false,
            &[0x0F, 0x3A, op],
            dst.0,
            Rm::Reg(src.0),
            false,
            1,
        );
        self.byte(mode | 8);
    }

    /// Compares and sets the flags like an unsigned compare; the parity flag marks "unordered".
    pub fn fcmp(&mut self, a: Xmm, b: Xmm, double: bool) {
        let p = double.then_some(0x66);
        self.sse(p, false, &[0x0F, 0x2E], a.0, Rm::Reg(b.0));
    }

    /// Integer (32 or 64 bits) to float.
    pub fn cvt_int_to_float(&mut self, dst: Xmm, src: Reg, src64: bool, double: bool) {
        let p = if double { 0xF2 } else { 0xF3 };
        self.sse(Some(p), src64, &[0x0F, 0x2A], dst.0, Rm::Reg(src.0));
    }

    /// Float to integer, truncating toward zero.
    pub fn cvt_float_to_int(&mut self, dst: Reg, src: Xmm, dst64: bool, double: bool) {
        let p = if double { 0xF2 } else { 0xF3 };
        self.sse(Some(p), dst64, &[0x0F, 0x2C], dst.0, Rm::Reg(src.0));
    }

    /// `to_double`: single to double, else double to single.
    pub fn cvt_float_resize(&mut self, dst: Xmm, src: Xmm, to_double: bool) {
        let p = if to_double { 0xF3 } else { 0xF2 };
        self.sse(Some(p), false, &[0x0F, 0x5A], dst.0, Rm::Reg(src.0));
    }

    pub fn fxor(&mut self, dst: Xmm, src: Xmm) {
        self.sse(None, false, &[0x0F, 0x57], dst.0, Rm::Reg(src.0));
    }

    /// Moves the raw bits of a general register into an SSE register.
    pub fn movq_to_xmm(&mut self, dst: Xmm, src: Reg, wide: bool) {
        self.sse(Some(0x66), wide, &[0x0F, 0x6E], dst.0, Rm::Reg(src.0));
    }

    /// Moves the raw bits of an SSE register into a general register.
    pub fn movq_from_xmm(&mut self, dst: Reg, src: Xmm, wide: bool) {
        self.sse(Some(0x66), wide, &[0x0F, 0x7E], src.0, Rm::Reg(dst.0));
    }

    /// Lane-wise 64-bit integer operation on two SSE registers (two lanes of an `i64`).
    pub fn valu(&mut self, op: VAlu, dst: Xmm, src: Xmm) {
        self.sse(Some(0x66), false, &[0x0F, op as u8], dst.0, Rm::Reg(src.0));
    }

    /// `cmpps` (or with `double` `cmppd`): 0 equal, 1 less, 2 less or equal.
    pub fn vfcmp(&mut self, kind: u8, double: bool, dst: Xmm, src: Xmm) {
        let prefix = double.then_some(0x66);
        self.sse(prefix, false, &[0x0F, 0xC2], dst.0, Rm::Reg(src.0));
        self.bytes(&[kind]);
    }

    /// `addps`, `mulpd` and the like: four `f32`, or with `double` two `f64`.
    pub fn vfloat(&mut self, op: Sse, double: bool, dst: Xmm, src: Xmm) {
        let prefix = double.then_some(0x66);
        self.sse(prefix, false, &[0x0F, op as u8], dst.0, Rm::Reg(src.0));
    }

    /// Both 64-bit lanes shifted by a constant: left, or logically right.
    pub fn vshift(&mut self, left: bool, dst: Xmm, count: u8) {
        let digit = if left { 6 } else { 2 };
        self.sse(Some(0x66), false, &[0x0F, 0x73], digit, Rm::Reg(dst.0));
        self.bytes(&[count]);
    }

    /// The low lane of both registers side by side: with the same register twice, a copy of the low
    /// lane into the high one.
    pub fn punpcklqdq(&mut self, dst: Xmm, src: Xmm) {
        self.sse(Some(0x66), false, &[0x0F, 0x6C], dst.0, Rm::Reg(src.0));
    }

    /// Shuffles the four 32-bit lanes of `src` by `order`.
    pub fn pshufd(&mut self, dst: Xmm, src: Xmm, order: u8) {
        self.sse(Some(0x66), false, &[0x0F, 0x70], dst.0, Rm::Reg(src.0));
        self.bytes(&[order]);
    }

    /// `pmulld` and the minima and maxima SSE4.1 adds, in the order of `VBin` from `MulS`.
    pub fn vsse41(&mut self, k: usize, dst: Xmm, src: Xmm) {
        let op = SSE41[k];
        self.sse(Some(0x66), false, &[0x0F, 0x38, op], dst.0, Rm::Reg(src.0));
    }

    // ---- AVX2 (`--cpu=x86-64-v3`) ------------------------------------------------------------------

    /// A 256-bit VEX instruction of the `0F` map: `dst = src1 op rm`. `pp` 0 none, 1 `66`, 2 `F3`. An
    /// instruction with one source names register 0 as `src1`.
    fn vex(&mut self, pp: u8, opcode: u8, dst: u8, src1: u8, rm: Rm) {
        self.vex_map(1, pp, opcode, dst, src1, rm);
    }

    /// The same in map `0F` (1) or `0F 38` (2).
    fn vex_map(&mut self, map: u8, pp: u8, opcode: u8, dst: u8, src1: u8, rm: Rm) {
        let (x, b) = match &rm {
            Rm::Reg(r) => (0, *r >> 3),
            Rm::Mem(m) => (m.index.map_or(0, |(i, _)| i.0 >> 3), m.base.0 >> 3),
            _ => (0, 0),
        };
        self.byte(0xC4);
        self.byte(((dst >> 3) ^ 1) << 7 | (x ^ 1) << 6 | (b ^ 1) << 5 | map);
        self.byte((!src1 & 15) << 3 | 1 << 2 | pp);
        self.byte(opcode);
        self.modrm(dst, rm, 0);
    }

    /// `Op::VecWide` on the 32 bytes at `[out]` and `[b]`, the result to `[out]`. Uses `ymm12` to `ymm15` and
    /// ends with `vzeroupper`, so the SSE code around it pays nothing.
    pub fn vec_wide(&mut self, k: u8, out: Reg, b: Reg, flags: Option<Reg>) {
        const X: u8 = 12;
        const Y: u8 = 13;
        const R: u8 = 14;
        const T: u8 = 15;
        // `vmovdqu`
        self.vex(2, 0x6F, X, 0, Rm::Mem(mem(out, 0)));
        self.vex(2, 0x6F, Y, 0, Rm::Mem(mem(b, 0)));
        if k < 64 {
            const INT: [VAlu; 11] = [
                VAlu::Add,
                VAlu::Sub,
                VAlu::And,
                VAlu::Or,
                VAlu::Xor,
                VAlu::AddB,
                VAlu::AddH,
                VAlu::AddS,
                VAlu::SubB,
                VAlu::SubH,
                VAlu::SubS,
            ];
            const FLOAT: [Sse; 4] = [Sse::Add, Sse::Sub, Sse::Mul, Sse::Div];
            const MORE: [VAlu; 9] = [
                VAlu::QAddSB,
                VAlu::QAddSH,
                VAlu::QAddUB,
                VAlu::QAddUH,
                VAlu::QSubSB,
                VAlu::QSubSH,
                VAlu::QSubUB,
                VAlu::QSubUH,
                VAlu::MulH,
            ];
            const MINMAX: [VAlu; 4] = [VAlu::UMinB, VAlu::UMaxB, VAlu::SMinH, VAlu::SMaxH];
            let n = usize::from(k);
            match k {
                0..=10 => self.vex(1, INT[n] as u8, R, X, Rm::Reg(Y)),
                // `ps` has no prefix, `pd` has `66`.
                11..=18 => self.vex(
                    u8::from(n >= 15),
                    FLOAT[(n - 11) % 4] as u8,
                    R,
                    X,
                    Rm::Reg(Y),
                ),
                19..=27 => self.vex(1, MORE[n - 19] as u8, R, X, Rm::Reg(Y)),
                28 | 29 => self.vex(u8::from(k == 29), Sse::Sqrt as u8, R, 0, Rm::Reg(Y)),
                30..=33 => self.vex(1, MINMAX[n - 30] as u8, R, X, Rm::Reg(Y)),
                34..=37 => {
                    let op = if k.is_multiple_of(2) {
                        Sse::Min
                    } else {
                        Sse::Max
                    };
                    self.vex(u8::from(k >= 36), op as u8, R, X, Rm::Reg(Y));
                }
                54..=62 => self.vex_map(2, 1, SSE41[n - 54], R, X, Rm::Reg(Y)),
                _ => panic!("no AVX2 form of vector operation {k}"),
            }
            self.vex(2, 0x7F, R, 0, Rm::Mem(mem(out, 0)));
        } else {
            let kind = k - 64;
            let (size, signed, subtract) = (kind / 4, kind & 2 != 0, kind & 1 != 0);
            let op = [
                [VAlu::AddB, VAlu::AddH, VAlu::AddS, VAlu::Add],
                [VAlu::SubB, VAlu::SubH, VAlu::SubS, VAlu::Sub],
            ][usize::from(subtract)][usize::from(size)];
            let (and, or, xor) = (VAlu::And as u8, VAlu::Or as u8, VAlu::Xor as u8);
            self.vex(1, op as u8, R, X, Rm::Reg(Y));
            self.vex(2, 0x7F, R, 0, Rm::Mem(mem(out, 0)));
            // The top bit of each lane of `T` ends up set when the lane did not fit.
            if signed {
                // add: `(x ^ r) & (y ^ r)`; sub: `(x ^ y) & (x ^ r)`.
                self.vex(1, xor, T, X, Rm::Reg(if subtract { Y } else { R }));
                self.vex(1, xor, Y, if subtract { X } else { Y }, Rm::Reg(R));
                self.vex(1, and, T, T, Rm::Reg(Y));
            } else {
                // add: `(x & y) | ((x | y) & !r)`; sub: `(!x & y) | ((!x | y) & r)`.
                if subtract {
                    // `vpcmpeqd` gives all ones.
                    self.vex(1, VAlu::EqS as u8, T, T, Rm::Reg(T));
                    self.vex(1, xor, X, X, Rm::Reg(T));
                }
                self.vex(1, and, T, X, Rm::Reg(Y));
                self.vex(1, or, X, X, Rm::Reg(Y));
                // `vpandn` is `!first & second`.
                let late = if subtract { and } else { 0xDF };
                if subtract {
                    self.vex(1, late, X, X, Rm::Reg(R));
                } else {
                    self.vex(1, late, X, R, Rm::Reg(X));
                }
                self.vex(1, or, T, T, Rm::Reg(X));
            }
            let flags = flags.expect("a checked operation has a result");
            // `vpmovmskb`: the top bit of every byte; keep those that are the top of a lane.
            self.vex(1, 0xD7, flags.0, 0, Rm::Reg(T));
            let tops = [
                -1i32,
                0xAAAA_AAAAu32 as i32,
                0x8888_8888u32 as i32,
                0x8080_8080u32 as i32,
            ];
            self.alu_ri(Alu::And, flags, tops[usize::from(size)], 4);
        }
        self.bytes(&[0xC5, 0xF8, 0x77]);
    }

    // ---- the 16-byte scan --------------------------------------------------------------------------

    /// `dst` = the number of the first of the 16 bytes at `[ptr]` that stops plain text (or, with
    /// `space`, that is not white space), or 16. Uses `eax` and `xmm13` to `xmm15`.
    pub fn scan16(&mut self, dst: Reg, ptr: Reg, space: bool) {
        let (data, hit, t) = (Xmm(15), Xmm(14), Xmm(13));
        let packed = |a: &mut Self, opcode: u8, d: Xmm, s: Xmm| {
            a.sse(Some(0x66), false, &[0x0F, opcode], d.0, Rm::Reg(s.0));
        };
        let splat = |a: &mut Self, d: Xmm, byte: u8| {
            a.bytes(&[0xB8, byte, byte, byte, byte]); // mov eax, imm32
            a.movq_to_xmm(d, Reg(0), false);
            a.pshufd(d, d, 0);
        };
        // movdqu data, [ptr]: first, so `ptr` may be `rax`.
        self.sse(
            Some(0xF3),
            false,
            &[0x0F, 0x6F],
            data.0,
            Rm::Mem(mem(ptr, 0)),
        );
        const EQ: u8 = 0x74;
        const OR: u8 = 0xEB;
        let wanted: [u8; 4] = if space { *b" \n\r\t" } else { *b"\"\\\0\0" };
        splat(self, hit, wanted[0]);
        packed(self, EQ, hit, data);
        for &c in &wanted[1..if space { 4 } else { 2 }] {
            splat(self, t, c);
            packed(self, EQ, t, data);
            packed(self, OR, hit, t);
        }
        if !space {
            // A byte is below 32 exactly when the smaller of it and 31 is itself.
            splat(self, t, 31);
            packed(self, 0xDA, t, data); // pminub
            packed(self, EQ, t, data);
            packed(self, OR, hit, t);
        }
        self.sse(Some(0x66), false, &[0x0F, 0xD7], 0, Rm::Reg(hit.0)); // pmovmskb eax, hit
        if space {
            self.bytes(&[0x35, 0xFF, 0xFF, 0, 0]); // xor eax, 0xffff
        }
        self.bytes(&[0x0D, 0, 0, 1, 0]); // or eax, 0x10000
        self.sse(None, false, &[0x0F, 0xBC], dst.0, Rm::Reg(0)); // bsf dst, eax
    }

    /// `dst` = the number of the first of the 16 places at `[ptr]` whose next four bytes match a group of
    /// `[table]` (see `Op::ScanSet`), or 16. Uses `eax` last, and `xmm11` to `xmm15`.
    pub fn scan_set(&mut self, dst: Reg, ptr: Reg, table: Reg) {
        // v: the bytes, then what their low halves allow; h: their high halves; l: a table; m: 0x0f in every
        // byte; all: the groups that every position so far allows.
        let (v, h, l, m, all) = (Xmm(15), Xmm(14), Xmm(13), Xmm(12), Xmm(11));
        let two = |a: &mut Self, opcode: &[u8], d: Xmm, s: Xmm| {
            a.sse(Some(0x66), false, opcode, d.0, Rm::Reg(s.0));
        };
        let load = |a: &mut Self, d: Xmm, base: Reg, at: i32| {
            a.sse(
                Some(0xF3),
                false,
                &[0x0F, 0x6F],
                d.0,
                Rm::Mem(mem(base, at)),
            );
        };
        two(self, &[0x0F, 0x76], m, m); // pcmpeqd: all ones
        self.sse(Some(0x66), false, &[0x0F, 0x71], 2, Rm::Reg(m.0)); // psrlw m, 12
        self.bytes(&[12]);
        two(self, &[0x0F, 0x67], m, m); // packuswb
        for k in 0..4 {
            load(self, v, ptr, k);
            two(self, &[0x0F, 0x6F], h, v); // movdqa
            self.sse(Some(0x66), false, &[0x0F, 0x71], 2, Rm::Reg(h.0)); // psrlw h, 4
            self.bytes(&[4]);
            two(self, &[0x0F, 0xDB], h, m); // pand
            two(self, &[0x0F, 0xDB], v, m);
            load(self, l, table, 32 * k);
            two(self, &[0x0F, 0x38, 0x00], l, v); // pshufb
            load(self, v, table, 32 * k + 16);
            two(self, &[0x0F, 0x38, 0x00], v, h);
            two(self, &[0x0F, 0xDB], l, v);
            two(self, &[0x0F, if k == 0 { 0x6F } else { 0xDB }], all, l);
        }
        two(self, &[0x0F, 0xEF], v, v); // pxor
        two(self, &[0x0F, 0x74], all, v); // pcmpeqb: ones where no group is left
        self.sse(Some(0x66), false, &[0x0F, 0xD7], 0, Rm::Reg(all.0)); // pmovmskb eax, all
        self.bytes(&[0x35, 0xFF, 0xFF, 0, 0]); // xor eax, 0xffff
        self.bytes(&[0x0D, 0, 0, 1, 0]); // or eax, 0x10000
        self.sse(None, false, &[0x0F, 0xBC], dst.0, Rm::Reg(0)); // bsf dst, eax
    }

    // ---- x87 (only for the floating-point remainder) ---------------------------------------------------

    /// `fld` of a 4- or 8-byte float onto the x87 stack.
    pub fn x87_load(&mut self, m: Mem, double: bool) {
        let op = if double { 0xDD } else { 0xD9 };
        self.op(None, false, &[op], 0, Rm::Mem(m), false, 0);
    }

    /// `fstp`: store the top of the x87 stack and pop it.
    pub fn x87_store_pop(&mut self, m: Mem, double: bool) {
        let op = if double { 0xDD } else { 0xD9 };
        self.op(None, false, &[op], 3, Rm::Mem(m), false, 0);
    }

    /// `fprem`: partial remainder of `st0 / st1`; repeat while the C2 flag of the status word is set.
    pub fn x87_prem(&mut self) {
        self.bytes(&[0xD9, 0xF8]);
    }

    /// `fnstsw ax`
    pub fn x87_status_ax(&mut self) {
        self.bytes(&[0xDF, 0xE0]);
    }

    /// `fstp st(1)`: drop the second entry of the x87 stack.
    pub fn x87_drop_second(&mut self) {
        self.bytes(&[0xDD, 0xD9]);
    }

    // ---- Finishing ----------------------------------------------------------------------------------

    /// Resolves every reference. `text`, `rodata` and `data` are the virtual addresses the sections
    /// will have; the code itself starts at `text`.
    /// The code for a relocatable object: the jumps and calls within it resolved, and each reference to another
    /// section left zero and listed.
    pub fn relocatable(&self) -> Result<(Vec<u8>, Vec<super::obj::Ref>), String> {
        use super::obj::{Area, How, Ref};
        let mut out = self.code.clone();
        let mut refs = Vec::new();
        for f in &self.fixups {
            match f.kind {
                FixKind::Label(l) => {
                    let to = self.labels[l.0 as usize]
                        .ok_or_else(|| format!("label {} was never bound", l.0))?;
                    let rel = to as i64 - (f.at + 4 + f.extra) as i64;
                    out[f.at..f.at + 4].copy_from_slice(&(rel as i32).to_le_bytes());
                }
                FixKind::Sect(s, off) => refs.push(Ref {
                    at: f.at,
                    how: How::Rel32 { after: f.extra },
                    area: match s {
                        Sect::Text => Area::Text,
                        Sect::Rodata => Area::Rodata,
                        Sect::Data => Area::Data,
                        Sect::Idata => Area::Imports,
                    },
                    offset: u64::from(off),
                }),
            }
        }
        Ok((out, refs))
    }

    pub fn finish(&self, addrs: SectAddrs) -> Result<Vec<u8>, String> {
        self.seen.set(addrs);
        let SectAddrs {
            text,
            rodata,
            data,
            idata,
            front: addrs_front,
        } = addrs;
        let mut out = self.code.clone();
        for f in &self.fixups {
            let end = text as i64 + f.at as i64 + 4 + f.extra as i64;
            let target = match f.kind {
                FixKind::Label(l) => match self.labels[l.0 as usize] {
                    Some(off) => text as i64 + off as i64,
                    None => *self
                        .externs
                        .get(&l.0)
                        .ok_or_else(|| format!("label {} was never bound", l.0))?
                        as i64,
                },
                FixKind::Sect(s, off) => {
                    let base = match s {
                        Sect::Text => text,
                        Sect::Rodata => rodata,
                        Sect::Data => data,
                        Sect::Idata => idata,
                    };
                    match s {
                        Sect::Data if off < addrs_front.0 => {
                            (addrs_front.1 + u64::from(off)) as i64
                        }
                        Sect::Data => base as i64 + i64::from(off - addrs_front.0),
                        _ => base as i64 + off as i64,
                    }
                }
            };
            let rel = target - end;
            if !fits_i32(rel) {
                return Err("a reference is too far away".to_string());
            }
            out[f.at..f.at + 4].copy_from_slice(&(rel as i32).to_le_bytes());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod pad_tests {
    use super::*;

    /// Forward and backward jumps take two bytes where the target is near, and still land on it, with loops
    /// still aligned and jumps still clear of 32-byte boundaries.
    #[test]
    fn near_jumps_are_shortened_and_still_land() {
        for lead in 0..70 {
            for body in [0, 1, 20, 100, 126, 127, 128, 200] {
                let mut a = Asm::new();
                a.pad_jumps = true;
                a.nops(lead);
                let from = a.mark();
                let (top, out) = (a.new_label(), a.new_label());
                a.align(16, 15);
                a.bind(top);
                a.jcc(Cc::E, out);
                a.nops(body);
                a.jmp(top);
                a.bind(out);
                a.byte(0xC3);
                a.shorten(from);
                let at = |l| a.label_offset(l).unwrap();
                assert_eq!(a.code[at(out)], 0xC3, "{lead} {body}");
                assert!(at(top).is_multiple_of(16), "{lead} {body}");
                let text = a.finish(SectAddrs::default()).unwrap();
                // Walk the jumps: each lands where its label is.
                let mut seen = Vec::new();
                let mut p = at(top);
                while p < at(out) {
                    let (len, to) = match text[p] {
                        0x74 | 0xEB => (2, Some(text[p + 1] as i8 as isize)),
                        0xE9 => (5, Some(rel32(&text, p + 1))),
                        0x0F if text[p + 1] == 0x84 => (6, Some(rel32(&text, p + 2))),
                        _ => (1, None),
                    };
                    if let Some(rel) = to {
                        assert!(
                            p / 32 == (p + len - 1) / 32 && !(p + len).is_multiple_of(32),
                            "{lead} {body}"
                        );
                        seen.push(((p + len) as isize + rel) as usize);
                        p += len;
                    } else {
                        p += 1;
                    }
                }
                assert_eq!(seen, [at(out), at(top)], "{lead} {body}");
            }
        }
    }

    fn rel32(code: &[u8], at: usize) -> isize {
        i32::from_le_bytes(code[at..at + 4].try_into().unwrap()) as isize
    }

    #[test]
    fn a_jump_never_crosses_or_ends_at_a_32_byte_boundary() {
        for lead in 0..70 {
            let mut a = Asm::new();
            a.pad_jumps = true;
            let l = a.new_label();
            a.bind(l);
            a.nops(lead);
            let start = a.here();
            a.alu_rr(Alu::Cmp, RAX, RCX, 8);
            a.guard_jump(start, 6);
            let jstart = a.here();
            a.jcc(Cc::E, l);
            let (s, e) = (a.code.len() - 6, a.code.len());
            assert!(jstart == s);
            assert_eq!(s / 32, (e - 1) / 32, "crosses with {lead} lead bytes");
            assert_ne!(e % 32, 0, "ends on a boundary with {lead} lead bytes");
            // the compare stays right in front of the jump
            assert_eq!(&a.code[s - 3..s], &[0x48, 0x39, 0xC8]);
        }
    }

    #[test]
    fn align_pads_only_when_cheap() {
        let mut a = Asm::new();
        a.nops(3);
        a.align(16, 8);
        assert_eq!(a.here(), 3);
        a.nops(6);
        a.align(16, 8);
        assert_eq!(a.here(), 16);
    }
}

#[cfg(test)]
mod chunk_tests {
    use super::*;

    #[test]
    fn a_chunk_reaches_the_code_before_it_by_absolute_address() {
        let mut base = Asm::new();
        let f = base.new_label();
        base.bind(f);
        base.ret();
        base.nops(15);
        // A label of the base that the chunk calls: 0x1000 is where the base's code starts.
        let mut chunk = Asm::chunk_after(&base, 0x1000);
        chunk.call(f);
        let at = |text| SectAddrs {
            text,
            ..SectAddrs::default()
        };
        let bytes = chunk.finish(at(0x2000)).unwrap();
        // call rel32 from the end of the instruction (0x2005) to 0x1000.
        assert_eq!(bytes[0], 0xE8);
        assert_eq!(
            i32::from_le_bytes(bytes[1..5].try_into().unwrap()),
            0x1000 - 0x2005
        );
        // The chunk can bind labels the base left alone.
        let g = chunk.new_label();
        chunk.bind(g);
        chunk.call(g);
        assert!(chunk.finish(at(0x2000)).is_ok());
    }

    #[test]
    fn a_call_through_the_table_is_ff_15() {
        let mut a = Asm::new();
        a.call_mem_sect(Sect::Data, 8);
        let bytes = a
            .finish(SectAddrs {
                text: 0x1000,
                data: 0x3000,
                ..SectAddrs::default()
            })
            .unwrap();
        assert_eq!(&bytes[..2], &[0xFF, 0x15]);
        assert_eq!(
            i32::from_le_bytes(bytes[2..6].try_into().unwrap()),
            0x3008 - 0x1006
        );
    }
}
