# How `lanes` cross functions (version 1)

This is Pelago's own calling convention for `std.simd` values on x86-64 and ARM64. It does not depend on `--cpu`.
`ext "C"` follows C instead. A change to any rule here is a breaking change and gets a new version number.

| Value | Passed and returned as |
|---|---|
| `lanes<T, N>` of up to 16 bytes | one vector register (`xmm`, `v`); a shorter value is in its low bytes |
| `lanes<T, N>` of 32 or 64 bytes | 2 or 4 vector registers, 16 bytes each, lowest first |
| `lanes<bool, N>` | one integer register, lane `i` in bit `i` |
| `lanes<T>` | as the fixed width it has: 16 bytes on the baseline CPUs and `x86-64-v2`, 32 under `x86-64-v3` |
| `inout` lanes | by address, like other `inout` values |

- Arguments use `xmm0` to `xmm7` on x86-64 and `v0` to `v7` on ARM64, shared with float arguments. When they are
  used up, a 16-byte piece takes a stack slot aligned to 16 bytes. Masks share the integer argument registers.
- Results come back in the first one, two or four vector registers, or the first integer register for a mask.
- The unused bytes of a register are not defined.
- All vector registers are saved by the caller.
