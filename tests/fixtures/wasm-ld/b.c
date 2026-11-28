/* A second object: within a level, initcalls run in the order of the objects. */
typedef int (*initcall_t)(void);
#define __section(s) __attribute__((used, section(s)))
extern int order[16];
extern int n;
static int b6(void) { order[n++] = 60; return 0; }
static int b1(void) { order[n++] = 10; return 0; }
static initcall_t __initcall_b6 __section(".initcall6.init") = b6;
static initcall_t __initcall_b1 __section(".initcall1.init") = b1;
/* in no description of the script: an orphan */
static int orphan __section(".mystery") = 5;
struct ksym { const char *name; };
static const struct ksym __ksymtab_mid __section("___ksymtab+mid") = { "mid" };
