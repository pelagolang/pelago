#include <stdint.h>
#include <stddef.h>
struct pair { int a; unsigned b; };
static inline unsigned rot(unsigned x, int n) { return (x << n) | (x >> (32 - n)); }
static inline uint32_t swap32(uint32_t x) { return __builtin_bswap32(x); }
static inline int bits(unsigned long long x) { return __builtin_popcountll(x) * 10000 + __builtin_clzll(x) * 100 + __builtin_ctzll(x); }
static inline int sum(const int *p, size_t n) { int s = 0; for (size_t i = 0; i < n; i++) { if (p[i] < 0) continue; s += p[i]; } return s; }
static inline void fill(unsigned char *p, int n) { int i = 0; do { *p++ = (unsigned char)(i * 100); } while (++i < n); }
static inline int count_down(int n) { int steps = 0; while (n) { n--; steps++; if (steps > 5) break; } return steps; }
static inline long long mix(signed char c, unsigned short s, long long w) { return c + s * 3 + (w >> 2) - (c < 0 ? 1 : 2); }
static inline uint64_t hash(const char *s) { uint64_t h = 14695981039346656037ULL; while (*s) { h ^= (unsigned char)*s++; h *= 1099511628211ULL; } return h; }
static inline void set_pair(struct pair *q, int v) { q->a = v; q->b += v; }
static inline int clamp(int v, int lo, int hi) { if (v < lo) return lo; else if (v > hi) return hi; return v; }
static inline int8_t narrow(int v) { return (int8_t)v; }
static inline int use(int v) { return clamp(v, 0, 10) && v > 1 || !v; }
static inline struct pair make(int x) { struct pair r; r.a = x; r.b = -x; return r; }
