//! The methods of braids with a cycle of seven or more types.
//!
//! `core.braid` writes out the round methods (`first(r)`, `firstStrand()`, `asRounds()`, ...) for cycles of
//! two to six types. A longer cycle gets the same methods, written here when a program names that length:
//! the text is appended to `core.braid` and read with it. A program without such a braid pays nothing.

use std::fmt::Write;

/// The longest cycle that gets methods. The ordinals below stop at "ninety-ninth".
pub const LONGEST: usize = 99;

/// `seventh`, `eighth`, ..., `twentyFirst`, ... for `n` from 1 to 99.
fn ordinal(n: usize) -> String {
    const SMALL: [&str; 19] = [
        "first",
        "second",
        "third",
        "fourth",
        "fifth",
        "sixth",
        "seventh",
        "eighth",
        "ninth",
        "tenth",
        "eleventh",
        "twelfth",
        "thirteenth",
        "fourteenth",
        "fifteenth",
        "sixteenth",
        "seventeenth",
        "eighteenth",
        "nineteenth",
    ];
    const TENS: [&str; 8] = [
        "twent", "thirt", "fort", "fift", "sixt", "sevent", "eight", "ninet",
    ];
    if n < 20 {
        return SMALL[n - 1].to_string();
    }
    let ten = TENS[n / 10 - 2];
    match n % 10 {
        0 => format!("{ten}ieth"),
        unit => {
            let unit = SMALL[unit - 1];
            format!("{ten}y{}{}", unit[..1].to_uppercase(), &unit[1..])
        }
    }
}

/// The `impl` block for a cycle of `k` types.
pub fn methods(k: usize) -> String {
    let types: Vec<String> = (1..=k).map(|i| format!("T{i}")).collect();
    let list = types.join(", ");
    let round = format!("({list})");
    let mut out = String::new();
    let w = &mut out;
    // Writing to a `String` cannot fail.
    let _ = writeln!(
        w,
        "\n//~ A cycle of {k} types: the same as the cycle of three, with a longer round.\n\
         impl<{list}, meta N: int> ({list}; N) {{\n\
         \x20   //~ Slots, `N`.\n\
         \x20   fn len(self) -> int = N\n\n\
         \x20   //~ Full rounds: `N / {k}`, rounded down.\n\
         \x20   fn rounds(self) -> int = N / {k}\n\n\
         \x20   //~ The braid as an array of rounds, as a copy. `N` must be a multiple of {k}.\n\
         \x20   fn asRounds(self) -> [{round}; N / {k}] = rtClone<[{round}; N / {k}]>(rtAddrOf(self))"
    );
    for (i, ty) in types.iter().enumerate() {
        let name = ordinal(i + 1);
        let off = if i == 0 {
            "rtAddrOf(self)".to_string()
        } else {
            format!("rtOffset(rtAddrOf(self), rtSlotOff<{round}>({i}))")
        };
        let count = format!("(N + {}) / {k}", k - 1 - i);
        let stride = format!("rtSizeOf<{round}>()");
        let _ = writeln!(
            w,
            "\n    //~ Slot {i} of round `r`, counting from 0. A negative `r` counts from the end; an `r` outside\n\
             \x20   //~ the rounds stops the program.\n\
             \x20   fn {name}(self, r: int) -> {ty} {{\n\
             \x20       const at = rtPairAt(r, N / {k})\n\
             \x20       return rtClone<{ty}>(rtOffset({off}, at * {stride}))\n\
             \x20   }}\n\n\
             \x20   //~ A view of the slots of this type, without copying them. See `strand`.\n\
             \x20   fn {name}Strand(self) -> strand<{ty}> = strand {{ addr: {off}, stride: {stride}, count: {count} }}\n\n\
             \x20   //~ Like `{name}Strand`, but the slots can be changed through it (the braid must be `inout`).\n\
             \x20   fn {name}StrandMut(inout self) -> strand_mut<{ty}> = strand_mut {{ addr: {off}, stride: {stride}, count: {count} }}"
        );
    }
    out.push_str("}\n");
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn ordinals() {
        for (n, want) in [
            (1, "first"),
            (7, "seventh"),
            (19, "nineteenth"),
            (20, "twentieth"),
            (21, "twentyFirst"),
            (40, "fortieth"),
            (88, "eightyEighth"),
            (99, "ninetyNinth"),
        ] {
            assert_eq!(super::ordinal(n), want);
        }
    }
}
