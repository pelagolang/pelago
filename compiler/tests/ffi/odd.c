/* Structs that C passes by rules of their own: packed, over-aligned, unions and bit fields. */
#include <stdint.h>

#ifdef _WIN32
#define API __declspec(dllexport)
#else
#define API
#endif

#pragma pack(push, 1)
struct packed_small { uint8_t tag; uint32_t n; };
struct packed_large { uint8_t tag; uint64_t n; uint16_t m; };
#pragma pack(pop)
struct __attribute__((aligned(16))) wide { float a; };
struct paired { _Alignas(16) int64_t a; };
union word { uint32_t n; float f; };
union floats { float f[2]; float g; };
union either { double d; int64_t n[2]; };
struct flags { uint32_t a : 3; uint32_t b : 13; uint16_t c; };

API struct packed_small odd_small(struct packed_small v, int k) { v.tag += 1; v.n += k; return v; }
API struct packed_large odd_large(int k, struct packed_large v) { v.tag += 1; v.n += k; v.m += 2; return v; }
API struct wide odd_wide(struct wide v, float k) { v.a += k; return v; }
API int64_t odd_paired(int k, struct paired v, int j) { return v.a * 100 + k * 10 + j; }
API union word odd_word(union word v) { v.n += 1; return v; }
API union floats odd_floats(union floats v, float k) { v.f[0] += k; v.f[1] += 2 * k; return v; }
API union either odd_either(union either v) { v.n[0] += 1; v.n[1] += 2; return v; }
API struct flags odd_flags(struct flags v) { v.a += 1; v.b += 2; v.c += 3; return v; }
/* The registers run out before the structs do. */
API uint64_t odd_many(uint64_t a, uint64_t b, uint64_t c, uint64_t d, uint64_t e, struct paired p,
                      struct packed_small s, union word w, struct flags f, int last) {
    return (((((a + b + c + d + e) * 1000 + (uint64_t)p.a) * 1000 + s.n) * 1000 + w.n) * 1000 + f.b) * 1000
        + (uint64_t)last;
}
API uint32_t odd_callback(uint32_t (*take)(struct packed_small, union word, struct flags)) {
    struct packed_small s = {1, 20};
    union word w = {.n = 300};
    struct flags f = {4, 500, 6};
    return take(s, w, f);
}
