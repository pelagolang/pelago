// Probe: start threads with a raw Mach message (no libpthread, no libSystem calls in the thread).
#include <stdint.h>

static long sys6(long n, long a, long b, long c, long d, long e, long f, long g, long *carry) {
    register long x0 __asm__("x0") = a, x1 __asm__("x1") = b, x2 __asm__("x2") = c, x3 __asm__("x3") = d;
    register long x4 __asm__("x4") = e, x5 __asm__("x5") = f, x6 __asm__("x6") = g, x16 __asm__("x16") = n;
    long cf;
    __asm__ volatile("svc #0x80\n cset %1, cs" : "+r"(x0), "=r"(cf), "+r"(x1) :
        "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x6), "r"(x16) : "memory", "cc");
    if (carry) *carry = cf;
    return x0;
}
#define SYS(n, a, b, c, d, e, f) sys6(n, (long)(a), (long)(b), (long)(c), (long)(d), (long)(e), (long)(f), 0, 0)
static void say(const char *s) { long n = 0; while (s[n]) n++; SYS(4, 2, s, n, 0, 0, 0); }
static void num(const char *k, long v) {
    char b[32]; int i = 31; int neg = v < 0; unsigned long u = neg ? -v : v;
    b[i] = 0; b[--i] = '\n';
    do { b[--i] = '0' + u % 10; u /= 10; } while (u);
    if (neg) b[--i] = '-';
    say(k); say(b + i);
}
static void set_tsd(void *p) {
    register long x0 __asm__("x0") = (long)p, x3 __asm__("x3") = 2, x16 __asm__("x16") = 0x80000000L;
    __asm__ volatile("svc #0x80" : "+r"(x0), "+r"(x3) : "r"(x16) : "memory", "cc", "x1", "x2");
}
static long get_tsd(void) { long v; __asm__ volatile("mrs %0, tpidrro_el0" : "=r"(v)); return v; }

struct block { void *self; uint32_t done; uint32_t pad; long words[2]; long arg; long seen; };

__attribute__((noreturn, no_stack_protector)) static void start(struct block *b, long fault) {
    set_tsd(b);
    b->seen = ((get_tsd() & ~7L) == (long)b) ? b->arg + 1 : -(get_tsd());
    if (fault) *(volatile int *)16 = 1;
    __atomic_store_n(&b->done, 0, __ATOMIC_SEQ_CST);
    SYS(516, 0x01000101, &b->done, 0, 0, 0, 0);          // ulock_wake all
    SYS(361, 0, 0, 0, 0, 0, 0);                          // bsdthread_terminate
    say("terminate returned\n");
    for (;;) SYS(1, 99, 0, 0, 0, 0, 0);
}

static long msg2(long data, long opts, long bits_size, long ports, long voucher_id, long desc_rcv, long rsize, long timeout) {
    register long x0 __asm__("x0") = data, x1 __asm__("x1") = opts, x2 __asm__("x2") = bits_size, x3 __asm__("x3") = ports;
    register long x4 __asm__("x4") = voucher_id, x5 __asm__("x5") = desc_rcv, x6 __asm__("x6") = rsize, x7 __asm__("x7") = timeout;
    register long x16 __asm__("x16") = -47;
    __asm__ volatile("svc #0x80" : "+r"(x0), "+r"(x1) : "r"(x2), "r"(x3), "r"(x4), "r"(x5), "r"(x6), "r"(x7), "r"(x16) : "memory", "cc");
    return x0;
}
static int legacy, quiet;
static long mach(long n) { return sys6(n, 0, 0, 0, 0, 0, 0, 0, 0); }

static long spawn(void *stack_top, struct block *b, long fault) {
    static uint32_t m[160];
    for (int i = 0; i < 160; i++) m[i] = 0;
    long task = mach(-28), reply = mach(-26);
    m[0] = 0x1513; m[1] = 312; m[2] = (uint32_t)task; m[3] = (uint32_t)reply; m[4] = 0; m[5] = 3412;
    m[6] = 0; m[7] = 1;                                   // NDR record
    m[8] = 6; m[9] = 68;                                  // ARM_THREAD_STATE64
    uint64_t *st = (uint64_t *)&m[10];
    st[0] = (uint64_t)b; st[1] = fault;
    st[31] = (uint64_t)stack_top; st[32] = (uint64_t)&start;
    if (!quiet) { num("task port ", task); num("reply port ", reply); say("sending\n"); }
    long kr = legacy ? sys6(-31, (long)m, 3, 312, sizeof m, reply, 0, 0, 0)
        : msg2((long)m, 3 | (1L << 33), 0x1513 | (312L << 32), (uint32_t)task | ((long)reply << 32),
               0 | (3412L << 32), (long)reply << 32, sizeof m, 0);
    if (!quiet) { num("msg returned ", kr); num("reply id ", m[5]); num("retcode word ", (int32_t)m[8]); }
    quiet = 1;
    long code = 0;
    if (kr) code = kr;
    else if (!(m[0] & 0x80000000u)) code = (int32_t)m[8]; // error reply: NDR then RetCode
    sys6(-18, task, reply, 0, 0, 0, 0, 0, 0);             // drop the reply port (mod_refs best effort)
    return code;
}

int main(int argc, char **argv) {
    int fault = argc > 1 && argv[1][0] == 'f';
    legacy = argc > 1 && argv[1][0] == 'l';
    say("start\n");
    long stack = SYS(197, 0, 1 << 20, 3, 0x1002, -1, 0);
    long blk = SYS(197, 0, 16384, 3, 0x1002, -1, 0);
    struct block *b = (struct block *)blk;
    int ok = 0, n = fault ? 1 : 2000;
    for (int i = 0; i < n; i++) {
        b->self = b; b->done = 1; b->arg = i; b->seen = 0;
        long kr = spawn((void *)(stack + (1 << 20) - 64), b, fault);
        if (kr) { num("create failed ", kr); return 1; }
        while (__atomic_load_n(&b->done, __ATOMIC_SEQ_CST))
            SYS(515, 0x01000001, &b->done, 1, 100000, 0, 0);
        if (b->seen == i + 1) ok++; else if (i < 3) num("seen ", b->seen);
    }
    num("threads ok ", ok);
    num("main tsd nonzero ", get_tsd() != 0);
    return ok == n ? 0 : 2;
}
