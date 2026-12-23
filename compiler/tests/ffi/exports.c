/* The C side of the export tests in `ffi_cli.rs`, built there against the header `pelago build --lib`
 * writes. With an argument it makes the library stop on an overflow. */
#include <inttypes.h>
#include <pthread.h>
#include <stdio.h>
#include <string.h>
#include "calc.h"

static void *work(void *p) {
    int64_t sum = 0;
    for (int64_t i = 0; i < 100000; i++) sum += many(i, 0, 0, 0, 0, 0, 0, 0, 0, 0, false);
    *(int64_t *)p = sum;
    return 0;
}
static int32_t minus(int32_t a, int32_t b) { return a - b; }

static vec2 doubled(vec2 v) { v.x *= 2; v.y *= 2; return v; }

int main(int argc, char **argv) {
    (void)argv;
    if (argc > 1) many(INT64_MAX, 1, 0, 0, 0, 0, 0, 0, 0, 0, false);
    printf("%lld\n", (long long)many(1, 2, 3, 4, 5, 6, 7, 8, 9, -1, true));
    printf("%g\n", floats(1, 2, 3, 4, 5, 6, 7, 8, 9, 10));
    vec2 a = {1, 2}, b = {10, 20}, c = add2(a, b);
    printf("%g %g\n", c.x, c.y);
    big g = {1, 2, {1, 2, 3, 4}, {5, 6}}, r = bump(g);
    printf("%d %lld %d%d %g %g\n", r.a, (long long)r.b, r.tag[0], r.tag[3], r.pos.x, r.pos.y);
    mixed m = {7, 2.5}, s = swap(m);
    printf("%lld %g\n", (long long)s.n, s.f);
    char *h = greet("bob");
    printf("[%s] %lld %lld\n", h, (long long)count("four"), (long long)count(""));
    greet_free(h);
    char name[8];
    strcpy(name, "first");
    keep(name);
    strcpy(name, "second");
    keep(name);
    strcpy(name, "xxxxx");
    for (int i = 0; i < 2; i++) { char *t = recall(i); printf("%s ", t); recall_free(t); }
    printf("\n");
    int64_t xs[] = {1, 2, 3};
    int32_t ys[] = {1, 2, 3};
    vec2 ps[] = {{1, 2}, {3, 4}};
    twice(ys, 3);
    printf("%lld %lld %d %d %d %g\n", (long long)total(xs, 3), (long long)total(xs, 0), ys[0], ys[1], ys[2], lengths(ps, 2));
    for (int i = 0; i < 100000; i++) { char *t = greet("leak check"); greet_free(t); }
    pthread_t t[4];
    int64_t sum[4];
    for (int i = 0; i < 4; i++) pthread_create(&t[i], 0, work, &sum[i]);
    for (int i = 0; i < 4; i++) pthread_join(t[i], 0);
    for (int i = 0; i < 4; i++) printf("%lld\n", (long long)sum[i]);
    printf("%d %d\n", apply(minus, 10, 3), multiplier()(6, 7));
    vec2 s1 = through(doubled, (vec2){1, 2});
    vec2 s2 = swapper()((vec2){1, 2});
    printf("%g %g %g %g\n", s1.x, s1.y, s2.x, s2.y);
    __int128 big = negated(((__int128)3 << 64) + 7);
    lanes e = ends((lanes){1, 2, 3, 4}, (lanes){10, 20, 30, 40});
    printf("%lld %lld %g %g %g %g\n", (long long)(big >> 64), (long long)big, e[0], e[1], e[2], e[3]);
    puts("done");
    return 0;
}
