/* The rarer types: `__int128`, `__float128`, vectors, complex numbers and a `va_list` passed on. Included by
   structs.c. */
#include <stdarg.h>

typedef __int128 i128;
typedef float f4 __attribute__((vector_size(16)));
typedef float f2 __attribute__((vector_size(8)));

API i128 neg128(i128 x) { return -x; }
/* One integer register is free when `x` comes: System V puts it on the stack and `t` takes the register. */
API int64_t spill128(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, i128 x, int64_t t) {
    return a + b * 10 + c * 100 + d * 1000 + e * 10000 + (int64_t)(x >> 64) * 100000 + (int64_t)x * 1000000 +
           t * 10000000;
}
/* AArch64 skips an odd register (Apple does not). */
API int64_t odd128(int32_t a, i128 x, int64_t t) { return a + (int64_t)(x >> 64) * 10 + (int64_t)x * 100 + t * 1000; }
API i128 late128(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f, int64_t g, int64_t h, int64_t s,
                 i128 x) {
    return x + s + a + h;
}
API i128 (*neg128_address(void))(i128) { return neg128; }
API i128 apply128(i128 (*f)(i128), i128 x) { return f(x); }

API f4 add4(f4 a, f4 b) { return a + b; }
#ifdef _WIN32
/* Windows x64 has one 8-byte vector type, `__m64`, which travels in an integer register. (Clang passes its
   own 8-byte float vectors by address there, unlike GCC.) */
typedef long long m64 __attribute__((vector_size(8)));
API m64 add2(m64 a, m64 b) {
    union { m64 m; f2 f; } x = {a}, y = {b};
    x.f += y.f;
    return x.m;
}
#else
API f2 add2(f2 a, f2 b) { return a + b; }
#endif
/* The ninth vector goes on the stack. */
API float ninth(f4 a, f4 b, f4 c, f4 d, f4 e, f4 f, f4 g, f4 h, int32_t n, f4 i) {
    return a[0] + h[1] + i[3] * 100 + n * 1000;
}
API f4 apply4(f4 (*f)(f4, f4), f4 x) { return f(x, x); }

API double _Complex turned(double _Complex z) { return __builtin_complex(__imag__ z, __real__ z); }

API int32_t sum_list(void *ignored, va_list args) {
    (void)ignored;
    int32_t a = va_arg(args, int32_t);
    int32_t b = va_arg(args, int32_t);
    return a * 10 + b;
}
static int32_t with_list(int32_t (*f)(void *, va_list), ...) {
    va_list args;
    va_start(args, f);
    int32_t r = f(0, args);
    va_end(args);
    return r;
}
API int32_t pass_list(int32_t (*f)(void *, va_list)) { return with_list(f, 4, 2); }

#ifdef __linux__
#ifdef __aarch64__
typedef long double f128;
#else
typedef __float128 f128;
#endif
API f128 twice128(f128 x) { return x + x; }
#endif

API long double third(long double x) { return x / 3; }
API long double sum_long(int32_t a, long double x, long double y) { return a + x + y; }
API long double apply_long(long double (*f)(long double), long double x) { return f(x) + 1; }
