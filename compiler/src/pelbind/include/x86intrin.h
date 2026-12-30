/* The vector types that system headers mention. The intrinsics themselves are not declarations to bind. */
#ifndef _PELBIND_X86INTRIN_H
#define _PELBIND_X86INTRIN_H
#include <mmintrin.h>
typedef float __m128 __attribute__((__vector_size__(16), __may_alias__));
typedef double __m128d __attribute__((__vector_size__(16), __may_alias__));
typedef long long __m128i __attribute__((__vector_size__(16), __may_alias__));
typedef float __m256 __attribute__((__vector_size__(32), __may_alias__));
typedef double __m256d __attribute__((__vector_size__(32), __may_alias__));
typedef long long __m256i __attribute__((__vector_size__(32), __may_alias__));
#endif
