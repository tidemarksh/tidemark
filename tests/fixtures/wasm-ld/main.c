/* What the script's symbols say, as Linux reads them. */
typedef int (*initcall_t)(void);
extern initcall_t __initcall1_start[], __initcall_end[];
extern int order[16];
extern int n;
struct ksym { const char *name; };
extern const struct ksym __start___ksymtab[], __stop___ksymtab[];
extern char __per_cpu_start[], __per_cpu_end[], __bss_start[], __bss_stop[], _sdata[];
extern unsigned long long jiffies;
extern char __start___param[], __stop___param[];
/* the initcalls in order: their numbers, two digits each */
long run(void) {
	for (initcall_t *p = __initcall1_start; p < __initcall_end; p++)
		(*p)();
	long v = 0;
	for (int i = 0; i < n; i++)
		v = v * 100 + order[i];
	return v;
}
/* the exported symbols in order: alpha 1, mid 2, zeta 3 */
long ksyms(void) {
	long c = 0;
	for (const struct ksym *k = __start___ksymtab; k < __stop___ksymtab; k++)
		c = c * 10 + (k->name[0] == 'a' ? 1 : k->name[0] == 'm' ? 2 : k->name[0] == 'z' ? 3 : 9);
	return c;
}
long percpu_size(void) { return __per_cpu_end - __per_cpu_start; }
long percpu_big(void) { extern long long pc_big; return (char *)&pc_big - __per_cpu_start; }
long bss_size(void) { return __bss_stop - __bss_start; }
long jif(void) { return (long)jiffies; }
long params(void) { return __stop___param - __start___param; }
long sdata(void) { return (long)_sdata; }
