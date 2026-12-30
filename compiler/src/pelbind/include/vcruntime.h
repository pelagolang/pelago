/* Stand-in for MSVC's vcruntime.h, for an SDK without MSVC installed. */
#ifndef _PELBIND_VCRUNTIME_H
#define _PELBIND_VCRUNTIME_H
#include <sal.h>
typedef unsigned __int64 size_t;
typedef __int64 ptrdiff_t;
typedef __int64 intptr_t;
typedef unsigned __int64 uintptr_t;
typedef char *va_list;
#define _VCRTIMP
#define _CRT_BEGIN_C_HEADER
#define _CRT_END_C_HEADER
#define __CRTDECL __cdecl
#define _VCRT_NOALIAS
#define _VCRT_RESTRICT
#define _VCRT_DEPRECATE
#endif
