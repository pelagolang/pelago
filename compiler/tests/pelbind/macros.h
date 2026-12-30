#include <stdint.h>
#define HTONS(x) ((uint16_t)((((uint16_t)(x) & 0xff) << 8) | ((uint16_t)(x) >> 8)))
#define SQUARE(x) ((x) * (x))
#define MAKE_ID(a, b) (((a) << 16) | (b))
#define SWAP(a, b) do { int t = (a); (a) = (b); (b) = t; } while (0)
#define INC(x) ((x)++)
#define CLAMP(v, lo, hi) ((v) < (lo) ? (lo) : (v) > (hi) ? (hi) : (v))
#define NAME(x) #x
#define DECL(x) int x##_var
#define MIN(a, b) ((a) < (b) ? (a) : (b))
#define IS_DIR(m) (((m) & 0xF000) == 0x4000)
