//! Sizes, alignments and field offsets, by the GCC/Clang rules or Microsoft's.

use super::ctype::{Float, Int, Record, Type, Unit};
use super::target::{Arch, Os, Target};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    pub size: u64,
    pub align: u64,
}

/// Where a field landed. `bit` is the offset in bits from the start of the record.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub bit: u64,
    pub size: u64,
}

impl Place {
    pub fn byte(&self) -> u64 {
        self.bit / 8
    }
}

#[derive(Clone, Debug)]
pub struct RecordLayout {
    pub layout: Layout,
    /// One per field, in order.
    pub places: Vec<Place>,
}

fn round_up(n: u64, to: u64) -> u64 {
    if to <= 1 {
        n
    } else {
        n.div_ceil(to).saturating_mul(to)
    }
}

pub fn int_size(k: Int, t: Target) -> u64 {
    match k {
        Int::Char | Int::SChar | Int::UChar => 1,
        Int::Short | Int::UShort => 2,
        Int::Int | Int::UInt => 4,
        Int::Long | Int::ULong if t.os == Os::Windows => 4,
        Int::Long | Int::ULong | Int::LongLong | Int::ULongLong => 8,
        Int::Int128 | Int::UInt128 => 16,
    }
}

pub fn signed(k: Int, t: Target) -> bool {
    match k {
        // Plain `char` is unsigned on ARM Linux.
        Int::Char => !(t.arch == Arch::Aarch64 && t.os == Os::Linux),
        Int::SChar | Int::Short | Int::Int | Int::Long | Int::LongLong | Int::Int128 => true,
        _ => false,
    }
}

fn float_layout(f: Float, t: Target) -> Layout {
    let size = match f {
        Float::Half => 2,
        Float::Float => 4,
        Float::Double => 8,
        Float::Float128 => 16,
        Float::LongDouble if t.gnu => 16,
        Float::LongDouble => match (t.os, t.arch) {
            (Os::Windows, _) | (Os::MacOs, Arch::Aarch64) => 8,
            _ => 16,
        },
    };
    Layout { size, align: size }
}

/// The layout of a complete type, or why it has none.
pub fn of(unit: &Unit, ty: &Type, t: Target) -> Result<Layout, String> {
    of_at(unit, ty, t, 0)
}

fn of_at(unit: &Unit, ty: &Type, t: Target, depth: u32) -> Result<Layout, String> {
    if depth > 200 {
        return Err("types are nested too deeply".into());
    }
    let same = |size: u64| {
        Ok(Layout {
            size,
            align: size.max(1),
        })
    };
    match ty {
        Type::Void => Err("`void` has no size".into()),
        Type::Function(_) => Err("a function has no size".into()),
        Type::Bool => same(1),
        Type::Int(k) => same(int_size(*k, t)),
        Type::Float(f) => Ok(float_layout(*f, t)),
        Type::Complex(f) => {
            let l = float_layout(*f, t);
            Ok(Layout {
                size: l.size * 2,
                align: l.align,
            })
        }
        Type::Pointer(_) => same(8),
        Type::Array(elem, len) => {
            let e = of_at(unit, elem, t, depth + 1)?;
            let size = e
                .size
                .checked_mul(len.unwrap_or(0))
                .ok_or("the array is too large")?;
            Ok(Layout {
                size,
                align: e.align,
            })
        }
        Type::Record(id) => record_at(unit, &unit.records[*id], t, depth + 1).map(|r| r.layout),
        Type::Enum(id) => {
            let e = &unit.enums[*id];
            match &e.underlying {
                Some(u) => of_at(unit, u, t, depth + 1),
                None => same(enum_size(&e.values, e.packed, t)),
            }
        }
        Type::Vector(_, size) => Ok(Layout {
            size: *size,
            align: (*size).min(if t.arch == Arch::Aarch64 { 16 } else { 64 }),
        }),
        Type::Named(_, inner, align) => {
            let mut l = of_at(unit, inner, t, depth + 1)?;
            if let Some(a) = align {
                l.align = *a;
            }
            Ok(l)
        }
        Type::VaList => Ok(match (t.os, t.arch) {
            (Os::Linux, Arch::X86_64) => Layout { size: 24, align: 8 },
            (Os::Linux, Arch::Aarch64) => Layout { size: 32, align: 8 },
            _ => Layout { size: 8, align: 8 },
        }),
    }
}

/// The size of an enum without a fixed type: `int` unless a value needs more (MSVC always says `int`).
pub fn enum_size(values: &[(String, i128)], packed: bool, t: Target) -> u64 {
    if t.os == Os::Windows {
        return 4;
    }
    let min = values.iter().map(|v| v.1).min().unwrap_or(0);
    let max = values.iter().map(|v| v.1).max().unwrap_or(0);
    let fits = |bits: u32| {
        if min < 0 {
            min >= -(1i128 << (bits - 1)) && max < 1i128 << (bits - 1)
        } else {
            max < 1i128 << bits
        }
    };
    let smallest: &[u32] = if packed { &[8, 16, 32, 64] } else { &[32, 64] };
    smallest
        .iter()
        .find(|b| fits(**b))
        .map_or(8, |b| u64::from(*b) / 8)
}

pub fn record(unit: &Unit, r: &Record, t: Target) -> Result<RecordLayout, String> {
    record_at(unit, r, t, 0)
}

fn record_at(unit: &Unit, r: &Record, t: Target, depth: u32) -> Result<RecordLayout, String> {
    if !r.complete {
        let name = r.tag.as_deref().or(r.alias.as_deref()).unwrap_or("?");
        return Err(format!("`{name}` is declared but not defined"));
    }
    let msvc = t.os == Os::Windows;
    let mut places = Vec::with_capacity(r.fields.len());
    // Positions are in bits.
    let (mut end, mut align) = (0u64, 1u64);
    // MSVC: the storage unit the last bit field opened, as (start, bits, used).
    let mut unit_open: Option<(u64, u64, u64)> = None;
    let count = r.fields.len();
    for (i, f) in r.fields.iter().enumerate() {
        let flexible = matches!(f.ty.resolved(), Type::Array(_, None)) && i + 1 == count;
        let natural = of_at(unit, &f.ty, t, depth + 1)?;
        let packed = r.packed || f.packed;
        let mut a = if packed { 1 } else { natural.align };
        if let Some(x) = f.align {
            a = a.max(x);
        }
        if let Some(p) = r.pack {
            a = a.min(p);
        }
        let start = if r.union { 0 } else { end };
        match f.bits {
            None => {
                unit_open = None;
                let at = round_up(start, a * 8);
                let size = if flexible { 0 } else { natural.size };
                places.push(Place { bit: at, size });
                end = end.max(at + size.saturating_mul(8));
                align = align.max(a);
            }
            Some(width) => {
                let width = u64::from(width);
                let whole = natural.size * 8;
                if width > whole {
                    return Err("a bit field is wider than its type".into());
                }
                let at;
                if msvc {
                    match unit_open {
                        _ if width == 0 => {
                            // Only meaningful after another bit field.
                            if let Some((s, bits, _)) = unit_open.take() {
                                end = end.max(s + bits);
                                align = align.max(a);
                            }
                            at = round_up(start, a * 8);
                        }
                        Some((s, bits, used))
                            if bits == whole && used + width <= bits && !r.union =>
                        {
                            at = s + used;
                            unit_open = Some((s, bits, used + width));
                        }
                        _ => {
                            at = round_up(start, a * 8);
                            unit_open = Some((at, whole, width));
                            end = end.max(at + whole);
                            align = align.max(a);
                        }
                    }
                } else if width == 0 {
                    at = round_up(start, natural.align * 8);
                    end = end.max(at);
                    if t.arch == Arch::Aarch64 {
                        align = align.max(natural.align);
                    }
                } else {
                    // A field does not cross a boundary of its type's storage, unless packed.
                    let mut pos = start;
                    if let Some(x) = f.align {
                        // `#pragma pack` caps what a field asks for.
                        pos = round_up(pos, r.pack.map_or(x, |p| x.min(p)) * 8);
                    }
                    let tight = packed || r.pack.is_some();
                    if !tight
                        && pos / (natural.align * 8) != (pos + width - 1) / (natural.align * 8)
                        && width + pos % (natural.align * 8) > whole
                    {
                        pos = round_up(pos, natural.align * 8);
                    }
                    at = pos;
                    end = end.max(at + width);
                    // An unnamed field does not align the record (except on ARM).
                    if f.name.is_some() || t.arch == Arch::Aarch64 {
                        // Under `#pragma pack` a bit field's type counts even in a packed struct.
                        align = align.max(a).max(r.pack.map_or(1, |p| natural.align.min(p)));
                    }
                }
                places.push(Place {
                    bit: at,
                    size: width,
                });
            }
        }
    }
    if let Some(x) = r.align {
        align = align.max(x);
    }
    let mut size = round_up(end, 8) / 8;
    size = round_up(size, align);
    // Microsoft has no empty struct.
    if msvc && size == 0 {
        size = align.max(4);
    }
    Ok(RecordLayout {
        layout: Layout { size, align },
        places,
    })
}
