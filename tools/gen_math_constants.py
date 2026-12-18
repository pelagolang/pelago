#!/usr/bin/env python3
"""Generates the constants block of compiler/core/core/math.pel and checks it.

Each constant is computed to about 1150 digits, written with 1024 significant digits (1000 for the two
Feigenbaum constants, whose digits come from published tables), and checked: for every float format from
float16 to a 2048-bit significand, rounding the written text (to nearest, ties to even) must give the same
value as rounding the full-precision number. `--sweep` repeats that for every significand width from 2 to 3000
bits, which proves the text is a correct source for every float format up to 3000 bits.

The four constants that need long computations (Khinchin, Glaisher-Kinkelin, Meissel-Mertens, twin prime) are
kept in tools/constants_cache.txt; `--recompute-hard` rebuilds that file (many minutes). The two Feigenbaum
constants are read from tools/reference/. `--verify` compares every cached or tabulated value with the
published digit tables in tools/reference/ (OEIS b-files and the Feigenbaum digit files).

Run:  python3 tools/gen_math_constants.py [--check | --verify | --sweep | --recompute-hard]
Without a flag it rewrites the block in math.pel. `--check` compares the block already in math.pel with the
generated one and exits 1 on a difference.
"""
import sys
from decimal import Decimal, getcontext
from fractions import Fraction
from pathlib import Path

DIGITS = 1024
DIGITS_FOR = {"feigenbaumDelta": 1000, "feigenbaumAlpha": 1000}  # digits that two published tables agree on
SWEEP_MAX = 3000
HERE = Path(__file__).resolve().parent
PRECISIONS = [11, 24, 53, 113, 237, 501, 1024, 2048]  # float16 up to a 2048-bit significand (616 digits)
getcontext().prec = DIGITS + 120


def pi():
    # Gauss-Legendre: quadratic convergence.
    a, b, t, p = Decimal(1), Decimal(1) / Decimal(2).sqrt(), Decimal(1) / 4, Decimal(1)
    for _ in range(14):
        an = (a + b) / 2
        b = (a * b).sqrt()
        t -= p * (a - an) ** 2
        a = an
        p *= 2
    return (a + b) ** 2 / (4 * t)


def agm(a, b):
    for _ in range(20):
        a, b = (a + b) / 2, (a * b).sqrt()
    return a


def euler_gamma():
    # Brent and McMillan's algorithm B1.
    n = int(getcontext().prec * 2.3026 / 4) + 10
    n2 = Decimal(n) ** 2
    a = -Decimal(n).ln()
    b = Decimal(1)
    u, v = a, Decimal(1)
    k = 1
    while True:
        b = b * n2 / (k * k)
        a = (a * n2 / k + b) / k
        u += a
        v += b
        if b < Decimal(10) ** -(getcontext().prec + 10) and a < Decimal(10) ** -(getcontext().prec + 10) and k > 4 * n:
            break
        k += 1
    return u / v


def binom_central(n):
    from math import comb
    return comb(2 * n, n)


def catalan(pi_v):
    # G = pi/8 ln(2 + sqrt 3) + 3/8 sum 1 / ((2n+1)^2 C(2n, n))
    total = Decimal(0)
    n = 0
    eps = Decimal(10) ** -(getcontext().prec + 5)
    while True:
        term = Decimal(1) / (Decimal((2 * n + 1) ** 2) * Decimal(binom_central(n)))
        total += term
        if term < eps:
            break
        n += 1
    return pi_v / 8 * (2 + Decimal(3).sqrt()).ln() + Decimal(3) / 8 * total


def apery():
    # zeta(3) = 5/2 sum (-1)^(n+1) / (n^3 C(2n, n))
    total = Decimal(0)
    n = 1
    eps = Decimal(10) ** -(getcontext().prec + 5)
    while True:
        term = Decimal(1) / (Decimal(n) ** 3 * Decimal(binom_central(n)))
        total += term if n % 2 == 1 else -term
        if term < eps:
            break
        n += 1
    return Decimal(5) / 2 * total


def omega():
    # The root of w e^w = 1, by Newton's method.
    w = Decimal("0.5671432904097838729999686622")
    for _ in range(12):
        ew = w.exp()
        w -= (w * ew - 1) / (ew * (w + 1))
    return w


def plastic():
    x = Decimal("1.3247179572447460259609088544780973407344")
    for _ in range(12):
        x -= (x**3 - x - 1) / (3 * x * x - 1)
    return x


def champernowne():
    s = "".join(str(i) for i in range(1, 600))
    return Decimal("0." + s[: DIGITS + 130])


def liouville():
    from math import factorial
    t = Decimal(0)
    k = 1
    while factorial(k) < DIGITS + 130:
        t += Decimal(10) ** -factorial(k)
        k += 1
    return t


def copeland_erdos():
    limit = 4000
    sieve = bytearray([1]) * limit
    ps = []
    for i in range(2, limit):
        if sieve[i]:
            ps.append(i)
            for j in range(i * i, limit, i):
                sieve[j] = 0
    s = "".join(str(p) for p in ps)
    return Decimal("0." + s[: DIGITS + 130])


PI = pi()
E = Decimal(1).exp()
LN2 = Decimal(2).ln()
LN10 = Decimal(10).ln()
S2 = Decimal(2).sqrt()
S3 = Decimal(3).sqrt()
S5 = Decimal(5).sqrt()
SPI = PI.sqrt()
PHI = (1 + S5) / 2
AGM = agm(Decimal(1), S2)

def read_digits(name):
    """The significant digits of a published reference table (tools/reference/NAME.txt)."""
    lines = [l.strip() for l in (HERE / "reference" / f"{name}.txt").read_text().splitlines()]
    return [l for l in lines if l and not l.startswith("#")][0]


def from_digits(digits, first_exp):
    """The number 0.DIGITS scaled so its first digit has the decimal exponent `first_exp`."""
    return Decimal("0." + digits).scaleb(first_exp + 1)


def read_cache():
    path = HERE / "constants_cache.txt"
    out = {}
    if path.exists():
        for line in path.read_text().splitlines():
            if line and not line.startswith("#"):
                name, value = line.split()
                out[name] = Decimal(value)
    return out


CACHE = read_cache()


def cached(name):
    if "--recompute-hard" in sys.argv:
        return Decimal(1)  # being rebuilt
    if name not in CACHE:
        sys.exit(f"{name} is not in tools/constants_cache.txt; run with --recompute-hard")
    return CACHE[name]


# name, value, one-line doc
CONSTS = [
    ("pi", PI, "Archimedes' constant, the ratio of a circle's circumference to its diameter."),
    ("tau", 2 * PI, "The full turn, `2 * pi`."),
    ("e", E, "Euler's number."),
    ("halfPi", PI / 2, "A quarter turn, `pi / 2`."),
    ("quarterPi", PI / 4, "An eighth of a turn, `pi / 4`."),
    ("invPi", 1 / PI, "`1 / pi`."),
    ("twoOverPi", 2 / PI, "`2 / pi`."),
    ("invSqrtPi", 1 / SPI, "`1 / sqrt(pi)`."),
    ("twoOverSqrtPi", 2 / SPI, "`2 / sqrt(pi)`."),
    ("sqrtPi", SPI, "The square root of pi."),
    ("sqrt2", S2, "The square root of 2."),
    ("invSqrt2", 1 / S2, "`1 / sqrt(2)`, also the sine of 45 degrees."),
    ("sqrt3", S3, "The square root of 3."),
    ("sqrt5", S5, "The square root of 5."),
    ("cbrt2", Decimal(2) ** (Decimal(1) / 3), "The cube root of 2."),
    ("phi", PHI, "The golden ratio, `(1 + sqrt(5)) / 2`."),
    ("silver", 1 + S2, "The silver ratio, `1 + sqrt(2)`."),
    ("plastic", plastic(), "The plastic ratio, the real root of `x^3 = x + 1`."),
    ("ln2", LN2, "The natural logarithm of 2."),
    ("ln10", LN10, "The natural logarithm of 10."),
    ("lnPi", PI.ln(), "The natural logarithm of pi."),
    ("log2e", 1 / LN2, "The base 2 logarithm of `e`."),
    ("log10e", 1 / LN10, "The base 10 logarithm of `e`."),
    ("log2of10", LN10 / LN2, "The base 2 logarithm of 10."),
    ("log10of2", LN2 / LN10, "The base 10 logarithm of 2."),
    ("eulerGamma", euler_gamma(), "The Euler-Mascheroni constant, the limit of `1 + 1/2 + ... + 1/n - ln(n)`."),
    ("catalan", catalan(PI), "Catalan's constant, `1 - 1/9 + 1/25 - 1/49 + ...`."),
    ("apery", apery(), "Apery's constant, `zeta(3) = 1 + 1/8 + 1/27 + ...`."),
    ("zeta2", PI * PI / 6, "`zeta(2) = pi^2 / 6`, the sum of `1 / n^2`."),
    ("omega", omega(), "The omega constant, the solution of `w * e^w = 1`."),
    ("gauss", 1 / AGM, "Gauss's constant, `1 / agm(1, sqrt(2))`."),
    ("lemniscate", PI / AGM, "The lemniscate constant, `pi / agm(1, sqrt(2))`."),
    ("champernowne", champernowne(), "Champernowne's constant, `0.123456789101112...` (the whole numbers in order)."),
    ("copelandErdos", copeland_erdos(), "The Copeland-Erdos constant, `0.2357111317...` (the primes in order)."),
    ("liouville", liouville(), "Liouville's constant, the sum of `10^-(k!)`: `0.110001000000000000000001...`."),
    ("khinchin", cached("khinchin"), "Khinchin's constant, the geometric mean of the terms of almost every continued fraction."),
    ("glaisher", cached("glaisher"), "The Glaisher-Kinkelin constant, `exp(1/12 - zeta'(-1))`."),
    ("mertens", cached("mertens"), "The Meissel-Mertens constant, the limit of `1/2 + 1/3 + 1/5 + ... + 1/p - ln(ln(p))`."),
    ("twinPrime", cached("twinPrime"), "The twin prime constant, the product of `1 - 1/(p - 1)^2` over the odd primes."),
    ("feigenbaumDelta", from_digits(read_digits("feigenbaumDelta")[: DIGITS_FOR["feigenbaumDelta"] + 10], 0), "The first Feigenbaum constant, the limit ratio of successive period-doubling intervals."),
    ("feigenbaumAlpha", from_digits(read_digits("feigenbaumAlpha")[: DIGITS_FOR["feigenbaumAlpha"] + 10], 0), "The second Feigenbaum constant, the scaling factor of period doubling, written positive (many sources give it as `-2.5029...`)."),
]


def text(v, digits=DIGITS):
    """`v` with `digits` significant digits, rounded to nearest."""
    exp = v.adjusted()
    q = v.scaleb(-exp).quantize(Decimal(1).scaleb(-(digits - 1)))
    s = format(q, "f")
    assert exp == 0 and s.count(".") == 1, (v, s)  # every constant here lies in [1, 10)
    return s


def round_bits(x: Fraction, p: int) -> Fraction:
    """Round a positive fraction to p significant bits, nearest, ties to even."""
    e = x.numerator.bit_length() - x.denominator.bit_length()
    while Fraction(2) ** e > x:
        e -= 1
    while Fraction(2) ** (e + 1) <= x:
        e += 1
    scale = Fraction(2) ** (e - (p - 1))
    q = x / scale
    n = q.numerator // q.denominator
    r = q - n
    if r > Fraction(1, 2) or (r == Fraction(1, 2) and n % 2 == 1):
        n += 1
    return n * scale


def fraction(d: Decimal) -> Fraction:
    return Fraction(d)


def block():
    lines = []
    for name, v, doc in CONSTS:
        lines.append(f"//~ {doc}")
        lines.append(f"pub const {name} = {literal(v, DIGITS_FOR.get(name, DIGITS))}")
    return "\n".join(lines) + "\n"


def literal(v, digits=DIGITS):
    if v >= 1:
        return text(v, digits)
    # Below 1: the first `digits` significant digits, written as a plain decimal.
    exp = v.adjusted()  # negative
    q = v.scaleb(-exp).quantize(Decimal(1).scaleb(-(digits - 1)))
    digits = format(q, "f").replace(".", "")
    return "0." + "0" * (-exp - 1) + digits


def check_all(precisions=PRECISIONS):
    for name, v, _ in CONSTS:
        t = Decimal(literal(v, DIGITS_FOR.get(name, DIGITS)))
        ft, fv = fraction(t), fraction(v)
        for p in precisions:
            assert round_bits(ft, p) == round_bits(fv, p), (name, p)


def verify_references():
    """Every digit of a published table (but its last, which may be rounded) must equal our digit."""
    getcontext().prec = 1400
    values = {n: v for n, v, _ in CONSTS}
    for name in ["khinchin", "glaisher", "mertens", "twinPrime", "feigenbaumDelta", "feigenbaumAlpha"]:
        ref = read_digits(name)
        ours = values[name]
        written = literal(ours, 1200) if ours < 1 else text(ours, 1200)
        sig = written.replace(".", "").lstrip("0")
        n = min(len(ref) - 1, DIGITS_FOR.get(name, DIGITS))
        assert sig[:n] == ref[:n], f"{name} differs from its reference table"
        print(f"{name}: the first {n} digits agree with the reference table")


BEGIN = "/// --- constants (generated by tools/gen_math_constants.py, do not edit by hand) ---\n"
END = "/// --- end of constants ---\n"

def recompute_hard():
    import hard_constants as hc

    getcontext().prec = 1250
    z = hc.Zeta()
    gam = euler_gamma()
    k = hc.khinchin(z, Decimal(2).ln())
    a = hc.glaisher(z, pi(), gam)
    b1, c2 = hc.mertens_and_twin(gam)
    lines = [
        "# Values of the constants that need long computations, to 1200 digits, by tools/hard_constants.py.",
        "# Rebuild with: python3 tools/gen_math_constants.py --recompute-hard (about 15 minutes).",
    ]
    for name, v in [("khinchin", k), ("glaisher", a), ("mertens", b1), ("twinPrime", c2)]:
        lines.append(f"{name} {text(v, 1200) if v >= 1 else literal(v, 1200)}")
    (HERE / "constants_cache.txt").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    if "--recompute-hard" in sys.argv:
        recompute_hard()
        sys.exit(0)
    if "--verify" in sys.argv:
        verify_references()
        sys.exit(0)
    if "--sweep" in sys.argv:
        check_all(range(2, SWEEP_MAX + 1))
        print(f"every constant rounds correctly at every significand width from 2 to {SWEEP_MAX} bits")
        sys.exit(0)
    check_all()
    out = BEGIN + block() + END
    path = Path(__file__).resolve().parent.parent / "compiler/core/core/math.pel"
    src = path.read_text()
    if BEGIN in src:
        head, rest = src.split(BEGIN, 1)
        tail = rest.split(END, 1)[1]
        new = head + out + tail
    else:
        new = src
    if "--check" in sys.argv:
        sys.exit(0 if new == src else 1)
    if BEGIN not in src:
        print(out)
    else:
        path.write_text(new)
