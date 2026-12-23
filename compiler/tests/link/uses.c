/* C that needs the C library, and another member of the same archive. */
#include <stddef.h>
extern size_t strlen(const char *);
#ifndef _WIN32
extern int snprintf(char *, size_t, const char *, ...);
#endif
extern int puts(const char *);
int helper(int);
static size_t (*const measure)(const char *) = strlen;

int report(int v)
{
    char buf[64];
#ifdef _WIN32
    /* `ucrtbase.dll` exports no `snprintf`: the headers build it inline. */
    int n = helper(v);
    const char *says = "c says ";
    int i = 0;
    for (; says[i]; i++)
        buf[i] = says[i];
    buf[i++] = (char)('0' + n / 10);
    buf[i++] = (char)('0' + n % 10);
    buf[i] = 0;
#else
    snprintf(buf, sizeof buf, "c says %d", helper(v));
#endif
    puts(buf);
    return (int)measure(buf);
}
