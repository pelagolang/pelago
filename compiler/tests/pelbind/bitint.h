struct S { _BitInt(12) a; unsigned _BitInt(40) b; _BitInt(100) c; unsigned _BitInt(200) d; char e; };
_BitInt(12) narrow(_BitInt(12) x);
unsigned _BitInt(5) low(unsigned x);
_BitInt(128) twice(_BitInt(128) v);
unsigned _BitInt(200) wide(long pad, unsigned _BitInt(200) v);
static inline int inl(_BitInt(12) x) { return x; }
typedef _BitInt(65) w65;
struct T { char c; w65 w; };
