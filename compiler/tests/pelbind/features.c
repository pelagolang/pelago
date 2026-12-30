#include <stdlib.h>
#include "features.h"

int f_calls;

int f_add(struct point a, struct point b) { f_calls++; return a.x + a.y + b.x + b.y; }
struct point f_make(int x, int y) { struct point p = {x, y}; return p; }
int f_apply(binary_fn f, int a, int b) { return f(a, b); }
int f_sum(const int *values, size_t n) {
    int s = 0;
    for (size_t i = 0; i < n; i++) s += values[i];
    return s;
}
void f_set_flags(struct flags *f, unsigned count) { f->ready = 1; f->count = count; f->level = -3; }
int f_narrow_value(const struct narrow *n) { return n->tag + n->value + n->last; }
struct packet *f_packet(unsigned n) {
    struct packet *p = malloc(sizeof *p + n * sizeof p->data[0]);
    p->length = n;
    for (unsigned i = 0; i < n; i++) p->data[i] = (uint16_t)(i * 10);
    return p;
}
void f_free(void *p) { free(p); }

int pb_table[] = { 3, 5, 8 };
