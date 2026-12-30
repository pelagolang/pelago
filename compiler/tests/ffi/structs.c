/* The C side of the struct-by-value tests in `ffi_cli.rs`, built there by the system's C compiler. Every
 * function mixes up what it was given so that a wrong register or stack place shows in the result. */
#include <stddef.h>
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

/* Callbacks. The loops keep values live in registers across each call, so a callback that fails to keep
 * what C expects back shows in the sums. */
#include <stdbool.h>

API int32_t apply(int32_t (*f)(int32_t, int32_t), int32_t a, int32_t b) { return f(a, b) * 10; }
API double churn(double (*f)(double, double), int32_t n) {
    double a = 1, b = 2, c = 3, d = 4, e = 5, s = 0;
    int64_t i1 = 1, i2 = 2, i3 = 3, i4 = 4, i5 = 5;
    for (int32_t i = 0; i < n; i++) {
        s += f((double)i, 1);
        a += 1; b += 1; c += 1; d += 1; e += 1;
        i1 += i; i2 += i; i3 += i; i4 += i; i5 += i;
    }
    return s + a + b + c + d + e + (double)(i1 + i2 + i3 + i4 + i5);
}
API int32_t mixed_args(int32_t (*f)(int8_t, double, uint8_t, float)) { return f(-3, 2.5, 200, 0.5f); }
API int32_t count_if(bool (*pred)(int32_t), int32_t n) {
    int32_t k = 0;
    for (int32_t i = 0; i < n; i++) k += pred(i) ? 1 : 0;
    return k;
}
API void each(void (*f)(void *, int32_t), void *ud, int32_t n) {
    for (int32_t i = 1; i <= n; i++) f(ud, i);
}
/* More arguments than any target passes in registers. */
API double many(double (*f)(int64_t, double, int64_t, double, int64_t, int64_t, int64_t, int64_t, int64_t,
                            double, double, double, double, double, double, double, double, double)) {
    return f(1, 0.5, 2, 0.25, 3, 4, 5, 6, 7, 1, 2, 3, 4, 5, 6, 7, 8, 9);
}

/* A packed struct crosses by address. */
#pragma pack(push, 1)
typedef struct { uint8_t tag; uint32_t len; uint64_t stamp; } packed_head;
#pragma pack(pop)
API void packed_step(packed_head *h) { h->tag += 1; h->len += 10; h->stamp *= 100; }

/* A union crosses by address too. */
typedef union { uint64_t bits; double real; } word;
API void word_double(word *w) { w->real *= 2; }

/* Callbacks on threads that C makes: a few long-lived ones beside the caller, and many short ones. */
typedef void (*work_t)(int32_t);
typedef struct { work_t work; int32_t arg, times; } job;
#ifdef _WIN32
#include <windows.h>
static DWORD WINAPI run_job(void *p) { job *j = p; for (int i = 0; i < j->times; i++) j->work(j->arg); return 0; }
typedef HANDLE thread_t;
static void start(thread_t *t, job *j) { *t = CreateThread(0, 0, run_job, j, 0, 0); }
static void finish(thread_t t) { WaitForSingleObject(t, INFINITE); CloseHandle(t); }
#else
#include <pthread.h>
static void *run_job(void *p) { job *j = p; for (int i = 0; i < j->times; i++) j->work(j->arg); return 0; }
typedef pthread_t thread_t;
static void start(thread_t *t, job *j) { pthread_create(t, 0, run_job, j); }
static void finish(thread_t t) { pthread_join(t, 0); }
#endif

static thread_t threads[4];
static job jobs[4];
API void threads_start(work_t work, int32_t times) {
    for (int i = 0; i < 4; i++) {
        jobs[i] = (job){work, i, times};
        start(&threads[i], &jobs[i]);
    }
}
API void threads_join(void) { for (int i = 0; i < 4; i++) finish(threads[i]); }
API void threads_churn(work_t work, int32_t count) {
    for (int i = 0; i < count; i++) {
        thread_t t;
        job j = {work, i, 1};
        start(&t, &j);
        finish(t);
    }
}

/* Variables the program reads and writes in place. */
static int32_t triple(int32_t x) { return 3 * x; }
API int32_t g_count = 7;
API int32_t g_table[4] = {10, 20, 30, 40};
API pair64 g_pair = {3, 4};
API int32_t (*g_op)(int32_t) = triple;
API void pair_bump(pair64 *p) { p->a += 1; p->b += 1; }
API int64_t g_total(void) { return g_count + g_table[2] + 1000 * g_pair.b; }

/* Bit fields, laid out by this compiler's rules. */
struct version_length { uint32_t version : 4, length : 12, id : 16; };
struct mixed_bits { uint8_t a : 4; uint32_t b : 4; int32_t c : 12; uint32_t : 3; _Bool d : 1; uint64_t e : 40; uint16_t f; int64_t g : 7; uint32_t : 0; uint32_t h : 9; };
#pragma pack(push, 1)
struct tight_bits { uint8_t a : 3; uint32_t b : 30; uint64_t c : 64; int8_t d : 5; };
#pragma pack(pop)
API int32_t bits_size(int32_t which) {
    return which == 0 ? (int32_t)sizeof(struct version_length) : which == 1 ? (int32_t)sizeof(struct mixed_bits) : (int32_t)sizeof(struct tight_bits);
}
API void version_step(struct version_length *p) { p->version += 1; p->length += 100; p->id -= 1; }
API void mixed_step(struct mixed_bits *p) { p->a += 1; p->b += 2; p->c -= 1000; p->d = !p->d; p->e += 1; p->f += 1; p->g -= 1; p->h += 1; }
API void tight_step(struct tight_bits *p) { p->a ^= 7; p->b += 1; p->c += 1; p->d = -p->d; }
#include "rare.c"

/* `aligned` on a member raises its alignment. */
#define AT(n) __attribute__((aligned(n)))
struct at_eight { uint8_t x; AT(8) uint32_t y; };
struct at_four { uint8_t a; AT(4) uint8_t b; uint16_t c; };
struct at_floats { float f; AT(8) float g; };
struct __attribute__((packed)) at_packed { uint8_t a; AT(4) uint32_t b; uint16_t c; };
/* Microsoft's compiler gives a bit field no alignment of its own (MinGW's GCC does). */
#ifdef _WIN32
struct at_bits { uint8_t a : 3; uint8_t b : 4; uint8_t c; };
#else
struct at_bits { uint8_t a : 3; AT(4) uint8_t b : 4; uint8_t c; };
#endif
union at_union { uint8_t a; AT(8) uint32_t b; };
struct at_sixteen { uint8_t a; AT(16) uint64_t b; };

API int32_t at_info(int32_t which) {
#define INFO(t) (int32_t)(sizeof(t) * 100 + __alignof__(t))
    switch (which) {
    case 0: return INFO(struct at_eight);
    case 1: return INFO(struct at_four);
    case 2: return INFO(struct at_floats);
    case 3: return INFO(struct at_packed);
    case 4: return INFO(struct at_bits);
    case 5: return INFO(union at_union);
    default: return INFO(struct at_sixteen);
    }
}
API int32_t at_offset(int32_t which) {
    switch (which) {
    case 0: return (int32_t)offsetof(struct at_eight, y);
    case 1: return (int32_t)offsetof(struct at_four, c);
    case 2: return (int32_t)offsetof(struct at_packed, c);
    case 3: return (int32_t)offsetof(struct at_sixteen, b);
    default: return (int32_t)offsetof(union at_union, b);
    }
}
struct at_cell { uint64_t v; };
API int32_t at_address(struct at_cell *p) { p->v += 1; return (int32_t)((uintptr_t)p % 16); }
/* A frame far larger than a task's usual stack, as C libraries are free to use. */
API int32_t deep_frame(int32_t x) {
    volatile char buf[1000000];
    for (size_t i = 0; i < sizeof buf; i += 512) buf[i] = (char)x;
    return buf[0];
}
API struct at_eight at_next(struct at_eight v) { v.x += 1; v.y += 1; return v; }
API int64_t at_stacked(int64_t a, int64_t b, int64_t c, int64_t d, int64_t e, int64_t f, int64_t g, struct at_eight v) {
    return a + b + c + d + e + f + g + v.x * 1000 + (int64_t)v.y * 100000;
}
API int32_t at_small(struct at_four v) { return v.a + v.b * 100 + v.c * 10000; }
API float at_two(struct at_floats v) { return v.f + v.g * 10; }
API void at_packed_step(struct at_packed *p) { p->a += 1; p->b += 1; p->c += 1; }
API void at_bits_step(struct at_bits *p) { p->a += 1; p->b += 1; p->c += 1; }
API void at_union_step(union at_union *p) { p->b += 1; }
API void at_sixteen_step(struct at_sixteen *p) { p->a += 1; p->b += 1; }
