/*
 * The first process of the program product's test of AArch64 programs (tests/user.rs): a static AArch64 program
 * without a C library. Its system calls go through SVC. It sets its TLS (TPIDR_EL0) and reads it back; takes a signal
 * on a handler with SA_SIGINFO and no restorer (it returns through the kernel's [sigpage]), which changes a V register
 * that must come back after; reads the generic timer's counter; forks, and the child exits with a code the parent reads
 * (wait4); prints what it saw, and exits with 42.
 */
typedef unsigned long u64;

static long sys(long n, long a, long b, long c, long d)
{
	register long x8 __asm__("x8") = n;
	register long x0 __asm__("x0") = a;
	register long x1 __asm__("x1") = b;
	register long x2 __asm__("x2") = c;
	register long x3 __asm__("x3") = d;

	__asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3) : "memory");
	return x0;
}

static void put(const char *s)
{
	long n = 0;

	while (s[n])
		n++;
	sys(64, 1, (long)s, n, 0);
}

static void put_num(long v)
{
	char b[24];
	int i = 23;
	int neg = v < 0;

	if (neg)
		v = -v;
	b[i] = 0;
	do {
		b[--i] = '0' + v % 10;
		v /= 10;
	} while (v);
	if (neg)
		b[--i] = '-';
	put(b + i);
}

struct k_sigaction {
	void (*handler)(int, void *, void *);
	u64 flags;
	void (*restorer)(void);
	u64 mask;
};

static volatile int got_signal, got_code;

static void handler(int sig, void *info, void *uc)
{
	got_signal = sig;
	got_code = ((int *)info)[2];
	/* (V8 is changed here: the program's value must come back after) */
	__asm__ volatile("fmov d8, #3.0" ::: "d8");
}

void _start(void)
{
	struct k_sigaction sa = { .handler = handler, .flags = 4 /* SA_SIGINFO */ };
	u64 tls = 0, cnt0, cnt1;
	double kept = 1.25, after = 0;
	long pid;
	int status = 0;

	__asm__ volatile("msr tpidr_el0, %0" : : "r"(0x7e57UL));
	__asm__ volatile("mrs %0, tpidr_el0" : "=r"(tls));
	put("tls ");
	put_num(tls);
	/* a signal: rt_sigaction (134) of SIGUSR1 with SA_SIGINFO, then kill (129) of itself (getpid 172) */
	__asm__ volatile("fmov d8, %d0" : : "w"(kept) : "d8");
	sys(134, 10, (long)&sa, 0, 8);
	sys(129, sys(172, 0, 0, 0, 0), 10, 0, 0);
	__asm__ volatile("fmov %d0, d8" : "=w"(after));
	put(", signal ");
	put_num(got_signal);
	put(" code ");
	put_num(got_code);
	put(after == 1.25 ? " fpu kept" : " fpu lost");
	/* the virtual counter goes on */
	__asm__ volatile("mrs %0, cntvct_el0" : "=r"(cnt0));
	sys(101, (long)(long[2]){ 0, 1000000 }, 0, 0, 0);
	__asm__ volatile("mrs %0, cntvct_el0" : "=r"(cnt1));
	put(cnt1 > cnt0 ? ", counter on" : ", counter stopped");
	/* clone (220) as fork (SIGCHLD), the child exits with 7; wait4 (260) */
	pid = sys(220, 17, 0, 0, 0);
	if (pid == 0)
		sys(93, 7, 0, 0, 0);
	sys(260, pid, (long)&status, 0, 0);
	put(", child ");
	put_num((status >> 8) & 0xff);
	put("\n");
	sys(93, 42, 0, 0, 0);
}
