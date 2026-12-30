#include <stdio.h>
#include "inline.h"
int main(void) {
    unsigned xs[] = {0, 1, 7, 0x80000000u, 0xdeadbeefu, 4294967295u};
    for (int i = 0; i < 6; i++) printf("%u %u %u %d\n", rot(xs[i], 5), swap32(xs[i]), (unsigned)narrow((int)xs[i]) & 255, bits(xs[i] | 1));
    int v[] = {3, -4, 5, 100, -1};
    printf("%d\n", sum(v, 5));
    unsigned char b[5]; fill(b, 5); printf("%d %d %d\n", b[0], b[2], b[4]);
    printf("%d %d\n", count_down(3), count_down(100));
    printf("%lld %lld\n", mix(-5, 65535, -100), mix(5, 1, 1000000000000));
    printf("%llu %llu\n", (unsigned long long)hash("pelago"), (unsigned long long)hash("\xff\x80"));
    struct pair p = {1, 4294967295u}; set_pair(&p, 9); printf("%d %u\n", p.a, p.b);
    for (int i = -1; i < 3; i++) printf("%d %d\n", use(i), clamp(i, 0, 1));
    struct pair m = make(4); printf("%d %u\n", m.a, m.b);
    return 0;
}
