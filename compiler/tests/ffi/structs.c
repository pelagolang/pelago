/* The C side of the struct-by-value tests in `ffi_cli.rs`, built there by the system's C compiler. Every
 * function mixes up what it was given so that a wrong register or stack place shows in the result. */
#include <stdint.h>

#ifdef _WIN32
#define API __declspec(dllexport)
#else
#define API __attribute__((visibility("default")))
#endif

typedef struct { double x, y; } point;
typedef struct { int32_t a; float b; int64_t n; } mixed;
typedef struct { float x, y, z, w; } quad;
typedef struct { int32_t x, y; } pair32;
typedef struct { uint8_t r, g, b; } rgb;
typedef struct { int64_t a, b, c; } big;
typedef struct { int32_t v[3]; } arr3;
typedef struct { int64_t a, b; } pair64;
typedef struct { pair32 p; float f; } nest;

API point p_add(point a, point b) { point r = {a.x + b.x, a.y + 2 * b.y}; return r; }
API double mixed_sum(mixed m) { return m.a + 10 * m.b + 100 * (double)m.n; }
API mixed mixed_make(int32_t a, float b, int64_t n) { mixed m = {a + 1, b + 1, n + 1}; return m; }
API float quad_sum(quad q) { return q.x + 10 * q.y + 100 * q.z + 1000 * q.w; }
API quad quad_make(float s) { quad q = {s, s + 1, s + 2, s + 3}; return q; }
API pair32 pair_swap(pair32 p) { pair32 r = {p.y, p.x}; return r; }
API int32_t rgb_sum(rgb c) { return c.r + 1000 * c.g + 1000000 * c.b; }
API rgb rgb_make(uint8_t x) { rgb c = {x, (uint8_t)(x + 1), (uint8_t)(x + 2)}; return c; }
API big big_make(int64_t a) { big b = {a, a * 2, a * 3}; return b; }
API int64_t big_sum(big b, int64_t k) { return b.a + 10 * b.b + 100 * b.c + 1000 * k; }
API arr3 arr_make(int32_t s) { arr3 r = {{s, s + 1, s + 2}}; return r; }
API int32_t arr_sum(arr3 a) { return a.v[0] + 10 * a.v[1] + 100 * a.v[2]; }
API double nest_sum(nest n) { return n.p.x + 10 * n.p.y + 100 * n.f; }

API int64_t spill(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f, int64_t g,
                  pair64 p, int64_t h) {
    return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 100 * p.a + 1000 * p.b + 10000 * h;
}
API double fspill(double a, double b, double c, double d, double e, double f, double g, point p,
                  double h) {
    return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 100 * p.x + 1000 * p.y + 10000 * h;
}
API float qspill(float a, float b, float c, float d, float e, float f, float g, quad q, float h) {
    return a + b + c + d + e + f + g + 10 * q.x + 20 * q.y + 30 * q.z + 40 * q.w + 1000 * h;
}
API int64_t narrow(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f, int64_t g,
                   int64_t h, int8_t i, uint8_t j, int16_t k, int32_t l, int64_t m) {
    return a + b + c + d + e + f + g + h + 10 * i + 1000 * j + 100000 * k + 10000000LL * l
           + 1000000000LL * m;
}
API float nine(float a, float b, float c, float d, float e, float f, float g, float h, float i,
               float j) {
    return a + b + c + d + e + f + g + h + 10 * i + 100 * j;
}
API void bump(pair32 *p) { p->x += 1; p->y += 2; }
