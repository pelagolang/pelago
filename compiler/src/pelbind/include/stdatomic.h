/* pelbind's stand-in for the compiler's <stdatomic.h>: the types. The operations are `std.ffi`'s. */
#ifndef __PELBIND_STDATOMIC_H
#define __PELBIND_STDATOMIC_H
#include <stddef.h>
#include <stdint.h>
typedef enum {
  memory_order_relaxed, memory_order_consume, memory_order_acquire,
  memory_order_release, memory_order_acq_rel, memory_order_seq_cst
} memory_order;
typedef _Atomic _Bool atomic_bool;
typedef _Atomic char atomic_char;
typedef _Atomic signed char atomic_schar;
typedef _Atomic unsigned char atomic_uchar;
typedef _Atomic short atomic_short;
typedef _Atomic unsigned short atomic_ushort;
typedef _Atomic int atomic_int;
typedef _Atomic unsigned int atomic_uint;
typedef _Atomic long atomic_long;
typedef _Atomic unsigned long atomic_ulong;
typedef _Atomic long long atomic_llong;
typedef _Atomic unsigned long long atomic_ullong;
typedef _Atomic size_t atomic_size_t;
typedef _Atomic ptrdiff_t atomic_ptrdiff_t;
typedef _Atomic intptr_t atomic_intptr_t;
typedef _Atomic uintptr_t atomic_uintptr_t;
typedef _Atomic int8_t atomic_int_least8_t;
typedef _Atomic int16_t atomic_int_least16_t;
typedef _Atomic int32_t atomic_int_least32_t;
typedef _Atomic int64_t atomic_int_least64_t;
typedef _Atomic uint8_t atomic_uint_least8_t;
typedef _Atomic uint16_t atomic_uint_least16_t;
typedef _Atomic uint32_t atomic_uint_least32_t;
typedef _Atomic uint64_t atomic_uint_least64_t;
typedef struct atomic_flag { atomic_bool _Value; } atomic_flag;
#endif
