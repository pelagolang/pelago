/* pelbind's stand-in for the compiler's <stddef.h>. A libc may ask for parts of it with __need_* macros. */
#if !defined(__need_size_t) && !defined(__need_ptrdiff_t) && !defined(__need_wchar_t) && !defined(__need_NULL) \
    && !defined(__need_wint_t)
#define __PELBIND_STDDEF_ALL
#endif
#if defined(__PELBIND_STDDEF_ALL) || defined(__need_ptrdiff_t)
#ifndef __PELBIND_PTRDIFF_T
#define __PELBIND_PTRDIFF_T
typedef __PTRDIFF_TYPE__ ptrdiff_t;
#endif
#undef __need_ptrdiff_t
#endif
#if defined(__PELBIND_STDDEF_ALL) || defined(__need_size_t)
#ifndef __PELBIND_SIZE_T
#define __PELBIND_SIZE_T
typedef __SIZE_TYPE__ size_t;
#endif
#undef __need_size_t
#endif
#if defined(__PELBIND_STDDEF_ALL) || defined(__need_wchar_t)
#ifndef __PELBIND_WCHAR_T
#define __PELBIND_WCHAR_T
typedef __WCHAR_TYPE__ wchar_t;
#endif
#undef __need_wchar_t
#endif
#if defined(__need_wint_t)
#ifndef _WINT_T
#define _WINT_T
typedef __WINT_TYPE__ wint_t;
#endif
#undef __need_wint_t
#endif
#if defined(__PELBIND_STDDEF_ALL) || defined(__need_NULL)
#undef NULL
#define NULL ((void *)0)
#undef __need_NULL
#endif
#ifdef __PELBIND_STDDEF_ALL
#undef __PELBIND_STDDEF_ALL
#ifndef __PELBIND_STDDEF_REST
#define __PELBIND_STDDEF_REST
#define offsetof(type, member) __builtin_offsetof(type, member)
#ifdef __APPLE__
typedef long double max_align_t;
#else
typedef struct {
  long long __max_align_ll __attribute__((__aligned__(__alignof__(long long))));
  long double __max_align_ld __attribute__((__aligned__(__alignof__(long double))));
} max_align_t;
#endif
#endif
#endif
