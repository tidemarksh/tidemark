/* Data placed the way Linux places its own: initcalls by level, exported symbols, per-CPU data, boot parameters, data
 * only for the kernel's end (discarded), zero-initialized data. */
typedef int (*initcall_t)(void);
#define __section(s) __attribute__((used, section(s)))
int order[16];
int n;
static int a6(void) { order[n++] = 6; return 0; }
static int a1(void) { order[n++] = 1; return 0; }
static initcall_t __initcall_a6 __section(".initcall6.init") = a6;
static initcall_t __initcall_a1 __section(".initcall1.init") = a1;
struct ksym { const char *name; };
static const struct ksym __ksymtab_zeta __section("___ksymtab+zeta") = { "zeta" };
static const struct ksym __ksymtab_alpha __section("___ksymtab+alpha") = { "alpha" };
int pc_small __section(".data..percpu..hot.small") = 1;
long long pc_big __attribute__((aligned(64))) __section(".data..percpu..hot.big") = 2;
int pc_plain __section(".data..percpu") = 3;
struct kparam { const char *name; };
static const struct kparam __param_x __section("__param") = { "x" };
static int exit_only __section(".exit.data") = 7;
static char big_bss[8192];
unsigned long long jiffies_64 = 42;
char *bss_ptr(void) { return big_bss; }
