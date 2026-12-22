/* One bump arena: a node is a pointer step and freeing a tree is one reset. */
#include <stdio.h>
#include <stdlib.h>
typedef struct node { struct node *l, *r; } node;
static node *mem;
static size_t top;
static node *make(long long d){if(d==0)return NULL;node *l=make(d-1),*r=make(d-1),*n=&mem[top++];n->l=l;n->r=r;return n;}
static long long check(node *t){return t?1+check(t->l)+check(t->r):0;}
int main(void){mem=malloc(sizeof(node)<<20);long long total=0;for(long long it=0;it<20;it++){top=0;total+=check(make(16));}printf("%lld\n",total);return 0;}
