"""Khinchin, Glaisher-Kinkelin, Meissel-Mertens and the twin prime constant to the working precision.

All four reduce to values of the Riemann zeta function at integers, which come from the Euler-Maclaurin
formula with exact Bernoulli numbers. Pure Python and the standard library only. Slow (many minutes at 1250
digits): `gen_math_constants.py` keeps the results in `constants_cache.txt` and only recomputes on request.

Methods:
- Khinchin: ln K = (1/ln 2) sum (zeta(2n) - 1)/n * (1 - 1/2 + ... - 1/(2n-1)); Bailey, Borwein and Crandall.
- Glaisher-Kinkelin: zeta'(2) = (pi^2 / 6)(gamma + ln(2 pi) - 12 ln A), with zeta'(2) from Euler-Maclaurin.
- Meissel-Mertens B1 and the twin prime constant: sums of P_M(k) = sum over primes p > M of p^-k, which come from
  ln zeta_M(s) with the Euler factors of the primes up to M removed (Moebius inversion).
"""
from decimal import Decimal, getcontext
from fractions import Fraction
from math import factorial


def bernoulli_even(m):
    """B_0, B_2, ..., B_2m as Fractions (index j holds B_2j), by the Akiyama-Tanigawa-free recurrence."""
    # B_n = -1/(n+1) sum_{k<n} C(n+1, k) B_k, computing every B_k up to 2m (odd ones are zero except B_1).
    n_max = 2 * m
    B = [Fraction(0)] * (n_max + 1)
    B[0] = Fraction(1)
    if n_max >= 1:
        B[1] = Fraction(-1, 2)
    for n in range(2, n_max + 1, 2):
        s = Fraction(0)
        c = 1  # C(n+1, 0)
        for k in range(n):
            if k == 0 or k == 1 or k % 2 == 0:
                s += c * B[k]
            c = c * (n + 1 - k) // (k + 1)
        B[n] = -s / (n + 1)
    return [B[2 * j] for j in range(m + 1)]


class Zeta:
    """zeta(s) and zeta'(s) at integers s >= 2 by Euler-Maclaurin; precision is the current decimal context."""

    def __init__(self):
        self.prec = getcontext().prec
        # Enough Bernoulli numbers for the largest N used below.
        self.J = int(self.prec * 0.31) + 40
        b = bernoulli_even(self.J)
        self.coef = [Decimal(x.numerator) / Decimal(x.denominator) / factorial(2 * j) for j, x in enumerate(b)]
        self.cache = {}

    def _n_for(self, s):
        # Pick N so that the Euler-Maclaurin remainder after J terms is below 10^-(prec + 10).
        target = Decimal(10) ** -(self.prec + 12)
        n = 8
        while True:
            term = self._term(s, n, self.J)
            if abs(term) < target:
                return n
            n = int(n * 1.4) + 1

    def _term(self, s, n, j):
        # size of the j-th correction term B_2j/(2j)! * s(s+1)...(s+2j-2) * n^(-s-2j+1)
        p = Decimal(1)
        for i in range(2 * j - 1):
            p *= s + i
        return self.coef[j] * p * Decimal(n) ** (-s - 2 * j + 1)

    def zeta(self, s):
        if s in self.cache:
            return self.cache[s]
        n = self._n_for(s)
        total = Decimal(0)
        for k in range(1, n):
            total += Decimal(k) ** -s
        nd = Decimal(n)
        total += nd ** (1 - s) / (s - 1) + nd ** -s / 2
        p = Decimal(s)  # s(s+1)...(s+2j-2) for j = 1 is s
        npow = nd ** (-s - 1)  # n^(-s-2j+1) for j = 1
        n2 = nd * nd
        for j in range(1, self.J + 1):
            total += self.coef[j] * p * npow
            p *= (s + 2 * j - 1) * (s + 2 * j)
            npow /= n2
        self.cache[s] = total
        return total

    def dzeta2(self):
        """zeta'(2)."""
        s = 2
        n = self._n_for(s) + 400  # extra headroom: the derivative terms are a little larger
        nd = Decimal(n)
        ln_n = nd.ln()
        total = Decimal(0)
        for k in range(2, n):
            total -= Decimal(k).ln() / Decimal(k * k)
        # N^(1-s)/(s-1) and N^-s/2, differentiated in s
        total += -ln_n * nd ** (1 - s) / (s - 1) - nd ** (1 - s) / Decimal((s - 1) ** 2)
        total += -ln_n * nd ** -s / 2
        p = Decimal(s)
        dp = Decimal(1)  # derivative of s(s+1)...(s+2j-2) at s = 2, built together with p
        logd = Decimal(1) / s  # P'/P for j = 1
        npow = nd ** (-s - 1)
        n2 = nd * nd
        for j in range(1, self.J + 1):
            total += self.coef[j] * (p * logd - ln_n * p) * npow
            # extend the product by the factors (s+2j-1)(s+2j)
            logd += Decimal(1) / (s + 2 * j - 1) + Decimal(1) / (s + 2 * j)
            p *= (s + 2 * j - 1) * (s + 2 * j)
            npow /= n2
        return total


def primes_upto(n):
    sieve = bytearray([1]) * (n + 1)
    sieve[0:2] = b"\x00\x00"
    for i in range(2, int(n**0.5) + 1):
        if sieve[i]:
            sieve[i * i :: i] = bytearray(len(sieve[i * i :: i]))
    return [i for i in range(2, n + 1) if sieve[i]]


def mobius(n):
    m, d = 1, 2
    while d * d <= n:
        if n % d == 0:
            n //= d
            if n % d == 0:
                return 0
            m = -m
        d += 1
    return -m if n > 1 else m


def khinchin(z, ln2):
    """ln K = (1/ln 2) sum_{n>=1} (zeta(2n) - 1)/n * sum_{k=1}^{2n-1} (-1)^(k+1)/k."""
    prec = getcontext().prec
    total = Decimal(0)
    h = Decimal(0)  # alternating harmonic partial sum up to 2n-1
    k = 0
    n = 0
    target = Decimal(10) ** -(prec + 5)
    while True:
        n += 1
        while k < 2 * n - 1:
            k += 1
            h += Decimal(1 if k % 2 == 1 else -1) / k
        term = (z.zeta(2 * n) - 1) / n * h
        total += term
        if abs(term) < target and n > 10:
            break
    return (total / ln2).exp()


def glaisher(z, pi_v, euler_gamma):
    """ln A = (gamma + ln(2 pi) - 6 zeta'(2) / pi^2) / 12."""
    dz = z.dzeta2()
    lnA = (euler_gamma + (2 * pi_v).ln() - 6 * dz / (pi_v * pi_v)) / 12
    return lnA.exp()


def mertens_and_twin(euler_gamma, cutoff=10000):
    """The Meissel-Mertens constant B1 and the twin prime constant, from P_M(k) = sum_{p > M} p^-k.

    The twin prime series weights P_M(k) by 2^k, so the zeta values are computed with extra digits.
    """
    prec = getcontext().prec
    kmax = int((prec + 5) / Decimal(cutoff / 2).log10()) + 8
    margin = int(0.31 * kmax) + 12
    getcontext().prec = prec + margin
    try:
        z = Zeta()
        ps = primes_upto(cutoff)
        smax = int((prec + margin + 5) / float(Decimal(cutoff + 1).log10())) + 4
        lnzm = {}
        for s in range(2, smax + 1):
            v = z.zeta(s)
            for p in ps:
                v *= 1 - Decimal(p) ** -s
            lnzm[s] = v.ln()
        mu = [0] + [mobius(i) for i in range(1, smax + 1)]

        def pm(k):
            tot = Decimal(0)
            n = 1
            while n * k <= smax:
                if mu[n]:
                    tot += Decimal(mu[n]) / n * lnzm[n * k]
                n += 1
            return tot

        b1_tail = Decimal(0)
        c2_tail = Decimal(0)
        for k in range(2, kmax + 1):
            v = pm(k)
            b1_tail += v / k
            c2_tail += (Decimal(2) ** k - 2) / k * v
        b1 = +euler_gamma
        lnc2 = Decimal(0)
        for p in ps:
            pd = Decimal(p)
            b1 += (1 - 1 / pd).ln() + 1 / pd
            if p >= 3:
                lnc2 += (1 - 2 / pd).ln() - 2 * (1 - 1 / pd).ln()
        b1 -= b1_tail
        lnc2 -= c2_tail
        c2 = lnc2.exp()
    finally:
        getcontext().prec = prec
    return +b1, +c2
