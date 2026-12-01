/*
 * The first process of the program product's test of RISC-V programs (tests/user.rs): a static RV64GC program without
 * a C library. Its system calls go through ECALL. It sets its TLS (tp) and reads it back after a system call; takes a
 * signal on a handler with SA_SIGINFO (riscv has no restorer: it returns through the kernel's [sigpage]), which
 * changes a floating-point register that must come back after; reads the time twice around a sleep; asks
 * riscv_hwprobe for the bit manipulation; forks, and the child exits with a code the parent reads (wait4); prints what
 * it saw, and exits with 42.
 */
typedef unsigned long u64;

static long sys(long n, long a, long b, long c, long d)
{
	register long a7 __asm__("a7") = n;
	register long a0 __asm__("a0") = a;
	register long a1 __asm__("a1") = b;
	register long a2 __asm__("a2") = c;
	register long a3 __asm__("a3") = d;
	/* (a fifth argument, 0: riscv_hwprobe's flags) */
	register long a4 __asm__("a4") = 0;

	__asm__ volatile("ecall" : "+r"(a0) : "r"(a7), "r"(a1), "r"(a2), "r"(a3), "r"(a4) : "memory");
	return a0;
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

/* (riscv's: no sa_restorer) */
struct k_sigaction {
	void (*handler)(int, void *, void *);
	u64 flags;
	u64 mask;
};

struct hwprobe {
	long key;
	u64 value;
};

static volatile int got_signal, got_code;

static void handler(int sig, void *info, void *uc)
{
	got_signal = sig;
	got_code = ((int *)info)[2];
	/* (fs0 is changed here: the program's value must come back after) */
	__asm__ volatile("li t0, 3\n\tfcvt.d.l fs0, t0" ::: "t0", "fs0");
}

void _start(void)
{
	struct k_sigaction sa = { .handler = handler, .flags = 4 /* SA_SIGINFO */ };
	struct hwprobe probe = { .key = 4 /* IMA_EXT_0 */ };
	u64 tls = 0, t0, t1;
	double kept = 1.25, after = 0;
	long pid;
	int status = 0;

	__asm__ volatile("mv tp, %0" : : "r"(0x7e57UL));
	sys(172, 0, 0, 0, 0);
	__asm__ volatile("mv %0, tp" : "=r"(tls));
	put("tls ");
	put_num(tls);
	/* a signal: rt_sigaction (134) of SIGUSR1 with SA_SIGINFO, then kill (129) of itself (getpid 172) */
	__asm__ volatile("fld fs0, %0" : : "m"(kept) : "fs0");
	sys(134, 10, (long)&sa, 0, 8);
	sys(129, sys(172, 0, 0, 0, 0), 10, 0, 0);
	__asm__ volatile("fsd fs0, %0" : "=m"(after));
	put(", signal ");
	put_num(got_signal);
	put(" code ");
	put_num(got_code);
	put(after == 1.25 ? " fpu kept" : " fpu lost");
	/* the time goes on */
	__asm__ volatile("rdtime %0" : "=r"(t0));
	sys(101, (long)(long[2]){ 0, 1000000 }, 0, 0, 0);
	__asm__ volatile("rdtime %0" : "=r"(t1));
	put(t1 > t0 ? ", time on" : ", time stopped");
	/* riscv_hwprobe (258): Zbb (bit 4 of IMA_EXT_0) */
	sys(258, (long)&probe, 1, 0, 0);
	put(probe.key == 4 && probe.value >> 4 & 1 ? ", zbb" : ", no zbb");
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
