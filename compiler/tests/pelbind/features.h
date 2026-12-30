/* What pelbind's mapping has to get right, used by pelbind_cli.rs. */
#include <stddef.h>
#include <stdint.h>

#define F_LIMIT (1u << 4)
#define F_BIG 0xffffffffffffffffULL
#define F_NEGATIVE (-5)
#define F_HALF 0.5
#define F_NAME "feat" "ures"
#define F_QUOTES "a\"b#c\n"
#define F_SIZE sizeof(struct point)

enum colour { RED, GREEN = 4, BLUE };

struct point {
    int x, y;
};

/* A name that is a Pelago keyword, and fields that are too. */
struct type {
    int fn;
    int var;
    union {
        uint32_t word;
        float real;
    };
    struct {
        uint8_t low, high;
    } pair;
};

typedef struct handle handle_t;

struct flags {
    unsigned ready : 1;
    unsigned count : 7;
    unsigned : 3;
    int level : 5;
};

#pragma pack(push, 2)
struct narrow {
    char tag;
    int value;
    char last;
};
#pragma pack(pop)

struct packet {
    uint32_t length;
    uint16_t data[];
};

typedef int (*binary_fn)(int, int);

extern int f_calls;
int f_add(struct point a, struct point b);
struct point f_make(int x, int y);
int f_apply(binary_fn f, int a, int b);
int f_sum(const int *values, size_t n);
void f_set_flags(struct flags *f, unsigned count);
int f_narrow_value(const struct narrow *n);
struct packet *f_packet(unsigned n);
void f_free(void *p);
extern int pb_table[];
