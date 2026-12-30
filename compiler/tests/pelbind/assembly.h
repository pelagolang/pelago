static inline unsigned swap32(unsigned x) { __asm__("bswapl %0" : "=r"(x) : "0"(x)); return x; }
static inline unsigned addx(unsigned a, unsigned b) { unsigned r = a; __asm__ __volatile__("addl %1, %0" : "+r"(r) : "r"(b) : "cc"); return r; }
static inline unsigned long long ticks(void) { unsigned lo, hi; __asm__ __volatile__("rdtsc" : "=a"(lo), "=d"(hi)); return ((unsigned long long)hi << 32) | lo; }
static inline unsigned load(const unsigned *p) { unsigned v; __asm__("movl 4(%1), %0" : "=r"(v) : "r"(p) : "memory"); return v; }
static inline void pause_twice(void) { __asm__ __volatile__("pause"); }
