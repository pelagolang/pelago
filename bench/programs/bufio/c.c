#define _GNU_SOURCE
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
int main(){const char*p="pelago_bufio_bench.tmp";FILE*f=fopen(p,"w");for(long long i=0;i<3000000;i++)fputs("the quick brown fox jumps\n",f);fclose(f);
f=fopen(p,"r");char*line=NULL;size_t cap=0;ssize_t k;long long n=0,total=0;while((k=getline(&line,&cap,f))>0){if(line[k-1]=='\n')k--;n++;total+=k;}
fclose(f);free(line);remove(p);printf("%lld\n%lld\n",n,total);return 0;}
