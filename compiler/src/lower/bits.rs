//! Bit fields of a `@c struct`: where C puts them, and how they are read and written.
//!
//! GCC and Clang (every system but Windows) put a bit field at the next free bit, unless it would then cross
//! a boundary of its own type, in which case it starts at that boundary. In a `@packed` struct it always
//! takes the next free bit. Microsoft's compiler keeps a *unit* of the declared type: fields of the same size
//! share it while they fit, and any other member starts after it. Bits count from the lowest bit of the first
//! byte on every target Pelago has.
//!
//! Reads and writes go byte by byte and touch only the bytes the field is in.

use super::ty::{align_up, Field, Layout, Repr};
use super::Lowerer;
use crate::ir::*;
use crate::span::Span;
use crate::typecheck::BitMember;
use crate::types::{Ty, TyKind};

/// The bits of one bit field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bits {
    /// From the start of the struct.
    pub pos: u32,
    pub width: u8,
    pub signed: bool,
}

/// The target's rules for placing bit fields.
#[derive(Clone, Copy)]
pub(crate) struct Rules {
    pub microsoft: bool,
    /// AArch64 outside Apple's and Microsoft's systems: unnamed bit fields raise the struct's alignment too.
    pub unnamed_align: bool,
    pub packed: bool,
}

/// One member to place: its size and alignment in bytes and, for a bit field, its width in bits.
#[derive(Clone, Copy)]
pub(crate) struct Item {
    pub size: u32,
    pub align: u32,
    pub width: Option<u8>,
    pub named: bool,
    /// What `@align` on the member asks, or 0.
    pub at_least: u32,
}

/// Where each member starts, in bits, and the struct's size and alignment in bytes.
pub(crate) fn place(rules: Rules, items: &[Item], at_least: u32) -> (Vec<u32>, u32, u32) {
    let mut out = Vec::with_capacity(items.len());
    let mut pos = 0u32;
    let mut align = at_least.max(1);
    // Microsoft: the size of the open unit in bytes, and the bit where it ends.
    let mut unit: Option<(u32, u32)> = None;
    for it in items {
        let own = if rules.packed { 1 } else { it.align };
        let Some(width) = it.width.map(u32::from) else {
            if let Some((_, end)) = unit.take() {
                pos = end;
            }
            // An `@align` on the member holds even in a packed struct.
            let own = own.max(it.at_least);
            pos = align_up(pos, own * 8);
            out.push(pos);
            pos += it.size * 8;
            align = align.max(own);
            continue;
        };
        // Microsoft's compiler gives a bit field no alignment of its own.
        if it.at_least > 0 && !rules.microsoft {
            // The field starts a unit of its own on that boundary.
            if let Some((_, end)) = unit.take() {
                pos = end;
            }
            pos = align_up(pos, it.at_least * 8);
            align = align.max(it.at_least);
        }
        if rules.microsoft {
            if width == 0 {
                // It only counts after a bit field.
                if let Some((_, end)) = unit.take() {
                    pos = align_up(end, own * 8);
                    align = align.max(own);
                }
                out.push(pos);
                continue;
            }
            match unit {
                Some((size, end)) if size == it.size && pos + width <= end => {}
                _ => {
                    if let Some((_, end)) = unit {
                        pos = end;
                    }
                    pos = align_up(pos, own * 8);
                    unit = Some((it.size, pos + it.size * 8));
                    align = align.max(own);
                }
            }
        } else {
            let bits = it.size * 8;
            // Width 0 always moves to the next boundary; another width only when it would cross one.
            if width == 0 || (!rules.packed && pos % bits + width > bits) {
                pos = align_up(pos, bits);
            }
            if width == 0 && rules.unnamed_align {
                // Even in a packed struct.
                align = align.max(it.align);
            } else if it.named || rules.unnamed_align {
                align = align.max(own);
            }
        }
        out.push(pos);
        pos += width;
    }
    if let Some((_, end)) = unit {
        pos = end;
    }
    (out, align_up(pos.div_ceil(8), align), align)
}

impl Lowerer<'_> {
    /// The fields and layout of a `@c struct` with bit fields.
    pub(crate) fn bit_struct(&mut self, t: Ty) -> (Vec<Field>, Layout) {
        let empty = (Vec::new(), Layout { size: 0, align: 1 });
        let TyKind::Adt(d, _) = self.kind(t) else {
            return empty;
        };
        let (Some(members), Some(info), Some(odd)) = (
            self.typed.c_bits.get(&d),
            self.typed.adts.get(&d),
            self.typed.c_layouts.get(&d),
        ) else {
            return empty;
        };
        let (members, at_least, packed): (Vec<BitMember>, u32, bool) =
            (members.clone(), odd.align, odd.packed);
        let tys: Vec<Ty> = info.fields.iter().map(|&(_, t)| t).collect();
        let least = self
            .typed
            .c_field_aligns
            .get(&d)
            .cloned()
            .unwrap_or_default();
        let target = &self.program.target;
        let rules = Rules {
            microsoft: target.os == "windows",
            unnamed_align: target.arch == "aarch64" && target.os == "linux",
            packed,
        };
        let items: Vec<Item> = members
            .iter()
            .map(|m| {
                let (size, align) = match (m.width, m.field) {
                    (Some(_), _) => (u32::from(m.unit), u32::from(m.unit)),
                    (None, Some(i)) => {
                        let l = self.layout(tys[i]);
                        (l.size, l.align)
                    }
                    (None, None) => (0, 1),
                };
                Item {
                    size,
                    align,
                    width: m.width,
                    named: m.field.is_some(),
                    at_least: m.field.and_then(|i| least.get(i).copied()).unwrap_or(0),
                }
            })
            .collect();
        let (starts, size, align) = place(rules, &items, at_least);
        let mut fields: Vec<Field> = Vec::with_capacity(tys.len());
        for (m, pos) in members.iter().zip(starts) {
            let Some(i) = m.field else { continue };
            fields.push(Field {
                off: pos / 8,
                ty: tys[i],
                bits: m.width.map(|width| Bits {
                    pos,
                    width,
                    signed: m.signed,
                }),
            });
        }
        (fields, Layout { size, align })
    }

    /// The address to read a field of the struct at `base` from. A bit field has none, so its value is put in
    /// a temporary: writing there does not change the struct (see `write_bits`).
    pub(crate) fn field_at(&mut self, base: Value, f: &Field) -> Value {
        let Some(bits) = f.bits else {
            return self.addr(base, f.off);
        };
        let slot = self.slot_for(f.ty);
        if let Some(v) = self.read_bits(base, bits, f.ty) {
            self.store_at(slot, 0, v);
        }
        slot
    }

    fn bits_op(&mut self, op: BinOp, a: Value, b: Value) -> Option<Value> {
        self.emit(Op::Bin(op, a, b), Some(IrTy::I64), Span::new(0, 0))
    }

    /// Shifts right by `n` bits, or left when `n` is negative.
    fn bits_shift(&mut self, v: Value, n: i64) -> Option<Value> {
        if n == 0 {
            return Some(v);
        }
        let by = self.i64c(n.abs());
        let op = if n > 0 { BinOp::UShr } else { BinOp::Shl };
        self.bits_op(op, v, by)
    }

    /// Keeps the low `width` bits of `v` and extends them by the sign or with zeroes.
    fn bits_extend(&mut self, v: Value, width: u8, signed: bool) -> Option<Value> {
        if width >= 64 {
            return Some(v);
        }
        let n = self.i64c(64 - i64::from(width));
        let up = self.bits_op(BinOp::Shl, v, n)?;
        let down = if signed { BinOp::Shr } else { BinOp::UShr };
        self.bits_op(down, up, n)
    }

    /// The value of a bit field, as a value of its type.
    pub(crate) fn read_bits(&mut self, base: Value, bits: Bits, t: Ty) -> Option<Value> {
        let at = Span::new(0, 0);
        let (first, last) = (bits.pos / 8, (bits.pos + u32::from(bits.width) - 1) / 8);
        let low = i64::from(bits.pos % 8);
        let mut v = self.i64c(0);
        for byte in first..=last {
            let b = self.load_at(base, byte, IrTy::I8);
            let b = self.resize(b, IrTy::I64, false, at);
            // Where this byte's lowest bit lands in the value.
            let b = self.bits_shift(b, low - i64::from((byte - first) * 8))?;
            v = self.bits_op(BinOp::Or, v, b)?;
        }
        let v = self.bits_extend(v, bits.width, bits.signed)?;
        let Repr::Scalar(s) = self.repr(t) else {
            return None;
        };
        if s == IrTy::Bool {
            let zero = self.i64c(0);
            return self.emit(Op::Cmp(CmpOp::Ne, v, zero), Some(IrTy::Bool), at);
        }
        Some(self.resize(v, s, bits.signed, at))
    }

    /// Stores `value` (of the field's type) in a bit field. A value that does not fit stops the program.
    pub(crate) fn write_bits(
        &mut self,
        base: Value,
        bits: Bits,
        value: Value,
        t: Ty,
    ) -> Option<()> {
        let at = Span::new(0, 0);
        let Repr::Scalar(s) = self.repr(t) else {
            return None;
        };
        // A `bool` is no integer to the IR: read its byte.
        let value = if s == IrTy::Bool {
            let slot = self.slot_for(t);
            self.store_at(slot, 0, value);
            self.load_at(slot, 0, IrTy::I8)
        } else {
            value
        };
        let v = self.resize(value, IrTy::I64, bits.signed, at);
        let width = u32::from(bits.width);
        if s != IrTy::Bool && width < s.size() * 8 {
            let back = self.bits_extend(v, bits.width, bits.signed)?;
            let bad = self.emit(Op::Cmp(CmpOp::Ne, back, v), Some(IrTy::Bool), at)?;
            self.stop_if(bad, "the value does not fit in the bit field");
        }
        for byte in bits.pos / 8..=(bits.pos + width - 1) / 8 {
            // The bits of this byte that belong to the field.
            let from = bits.pos.max(byte * 8) - byte * 8;
            let to = (bits.pos + width).min(byte * 8 + 8) - byte * 8;
            let mask = i64::from(((1u32 << (to - from)) - 1) << from);
            let part = self.bits_shift(v, i64::from(byte * 8) - i64::from(bits.pos))?;
            let m = self.i64c(mask);
            let mut part = self.bits_op(BinOp::And, part, m)?;
            if mask != 0xff {
                let old = self.load_at(base, byte, IrTy::I8);
                let old = self.resize(old, IrTy::I64, false, at);
                let keep = self.i64c(0xff & !mask);
                let old = self.bits_op(BinOp::And, old, keep)?;
                part = self.bits_op(BinOp::Or, old, part)?;
            }
            let b = self.resize(part, IrTy::I8, false, at);
            self.store_at(base, byte, b);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bf(size: u32, width: u8) -> Item {
        Item {
            size,
            align: size,
            width: Some(width),
            named: true,
            at_least: 0,
        }
    }

    const GNU: Rules = Rules {
        microsoft: false,
        unnamed_align: false,
        packed: false,
    };
    const MS: Rules = Rules {
        microsoft: true,
        unnamed_align: false,
        packed: false,
    };

    #[test]
    fn the_two_families_of_rules_differ_when_the_types_do() {
        // uint8 a : 4; uint32 b : 4;
        let items = [bf(1, 4), bf(4, 4)];
        assert_eq!(place(GNU, &items, 0), (vec![0, 4], 4, 4));
        assert_eq!(place(MS, &items, 0), (vec![0, 32], 8, 4));
    }

    #[test]
    fn a_field_does_not_cross_its_types_boundary_unless_packed() {
        let items = [bf(4, 30), bf(4, 4)];
        assert_eq!(place(GNU, &items, 0).0, [0, 32]);
        let packed = Rules {
            packed: true,
            ..GNU
        };
        assert_eq!(place(packed, &items, 0), (vec![0, 30], 5, 1));
    }
}
