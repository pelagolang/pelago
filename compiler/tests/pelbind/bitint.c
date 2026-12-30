#include "bitint.h"
_BitInt(12) narrow(_BitInt(12) x) { return x + 1; }
unsigned _BitInt(5) low(unsigned x) { return x; }
_BitInt(128) twice(_BitInt(128) v) { return v * 2; }
unsigned _BitInt(200) wide(long pad, unsigned _BitInt(200) v) { return v + pad; }
