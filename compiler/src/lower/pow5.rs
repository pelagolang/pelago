//! The table behind the fast decimal to `float` conversion (Eisel-Lemire): for every power of ten a
//! `float` can need, the top 128 bits of the power of five, high word first. Exact for powers from 0 up;
//! negative powers are reciprocals (rounded up down to -27,
//! cut off below). It is computed here rather than written out, and becomes
//! static data of the programs that parse floats.

pub(crate) const MIN_POWER: i32 = -342;
pub(crate) const MAX_POWER: i32 = 308;

/// A big unsigned number, least significant word first.
type Big = Vec<u64>;

fn bit_len(a: &Big) -> usize {
    a.iter()
        .rposition(|&w| w != 0)
        .map_or(0, |i| i * 64 + 64 - a[i].leading_zeros() as usize)
}

fn times5(a: &mut Big) {
    let mut carry = 0u128;
    for w in a.iter_mut() {
        let p = *w as u128 * 5 + carry;
        *w = p as u64;
        carry = p >> 64;
    }
    if carry != 0 {
        a.push(carry as u64);
    }
}

/// The top 128 bits of `a`, shifted so the highest one is set.
fn top128(a: &Big) -> u128 {
    let n = bit_len(a);
    let mut r = 0u128;
    for k in 0..128 {
        r <<= 1;
        if n > k {
            let i = n - 1 - k;
            r |= ((a[i / 64] >> (i % 64)) & 1) as u128;
        }
    }
    r
}

/// The first 128 bits of `1 / d` (the highest one set), by long division.
fn reciprocal128(d: &Big) -> u128 {
    // The remainder starts as the largest power of two below `d`; every step doubles it.
    let mut rem = vec![0u64; d.len() + 1];
    let start = bit_len(d) - 1;
    rem[start / 64] = 1 << (start % 64);
    let mut q = 0u128;
    for _ in 0..128 {
        let mut carry = 0;
        for w in rem.iter_mut() {
            let next = *w >> 63;
            *w = (*w << 1) | carry;
            carry = next;
        }
        let ge = (0..rem.len())
            .rev()
            .map(|i| (rem[i], d.get(i).copied().unwrap_or(0)))
            .find(|(x, y)| x != y)
            .is_none_or(|(x, y)| x > y);
        q <<= 1;
        if ge {
            q |= 1;
            let mut borrow = false;
            for (i, w) in rem.iter_mut().enumerate() {
                let (a, b1) = w.overflowing_sub(d.get(i).copied().unwrap_or(0));
                let (b, b2) = a.overflowing_sub(borrow as u64);
                *w = b;
                borrow = b1 || b2;
            }
        }
    }
    q
}

/// The table as little-endian words: two for each power from `MIN_POWER` to `MAX_POWER`.
pub(crate) fn table() -> Vec<u8> {
    let mut powers: Vec<Big> = vec![vec![1]];
    for i in 1..=(-MIN_POWER).max(MAX_POWER) as usize {
        let mut next = powers[i - 1].clone();
        times5(&mut next);
        powers.push(next);
    }
    let mut out = Vec::new();
    for q in MIN_POWER..=MAX_POWER {
        let p = &powers[q.unsigned_abs() as usize];
        // Five to a power is never a power of two, so rounding the reciprocal up is adding one. Far down
        // the method wants it cut off instead.
        let v = if q < 0 {
            reciprocal128(p) + u128::from(q >= -27)
        } else {
            top128(p)
        };
        out.extend_from_slice(&((v >> 64) as u64).to_le_bytes());
        out.extend_from_slice(&(v as u64).to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_entries() {
        let t = table();
        let entry = |q: i32| {
            let at = (q - MIN_POWER) as usize * 16;
            let word = |o: usize| u64::from_le_bytes(t[at + o..at + o + 8].try_into().unwrap());
            (word(0), word(8))
        };
        assert_eq!(entry(0), (1 << 63, 0));
        assert_eq!(entry(1), (0xa000_0000_0000_0000, 0));
        assert_eq!(entry(-1), (0xcccc_cccc_cccc_cccc, 0xcccc_cccc_cccc_cccd));
        assert_eq!(
            entry(MIN_POWER),
            (0xeef4_53d6_923b_d65a, 0x113f_aa29_06a1_3b3f)
        );
    }
}
