/* Self-contained C: tables of pointers, constants, zeroed and common data, a struct copy and a big frame. */
#include <stddef.h>
#include <stdint.h>

static const char *const names[] = {"ab", "cde", "fghi"};
static int (*const ops[2])(int, int);
static int counter = 5;
static char zeroes[100000];
int common_word;

struct big { long long v[64]; };

static int add(int a, int b) { return a + b; }
static int mul(int a, int b) { return a * b; }
int (*const table[2])(int, int) = {add, mul};
int *const counter_at = &counter;

int apply(int which, int a, int b) { return table[which & 1](a, b); }

int name_length(int i)
{
    const char *p = names[i % 3];
    int n = 0;
    while (p[n])
        n++;
    return n;
}

int bump(void)
{
    zeroes[99999] += 1;
    common_word += zeroes[99999];
    return ++*counter_at + common_word;
}

int64_t frame(int i)
{
    struct big a;
    volatile char page[20000];
    for (int k = 0; k < 64; k++)
        a.v[k] = k;
    struct big b = a;
    page[i] = 1;
    return b.v[i % 64] + page[i];
}

double half(double x) { return x * 0.5 + (float)x; }
