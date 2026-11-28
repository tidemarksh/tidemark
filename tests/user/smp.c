/*
 * The first process of the program product's test of several CPUs (tests/user.rs): a static x86-64 program without a
 * C library. It forks one child for each CPU it is given (argument 1, as a decimal digit string in its name's place:
 * CPUS below), each child pinned to its CPU (sched_setaffinity) adds to a counter in memory they share
 * (mmap MAP_SHARED) with an atomic add, many times, and spins until every child has started (so they run at once);
 * the parent waits for them all, prints the counter and the CPUs the children ran on (getcpu), and exits with 42.
 */
#define CPUS_MOST 64
#define ADDS 200000

typedef unsigned long u64;

static long sys6(long n, long a, long b, long c, long d, long e, long f)
{
	long r;
	register long r10 __asm__("r10") = d;
	register long r8 __asm__("r8") = e;
	register long r9 __asm__("r9") = f;
	__asm__ volatile("syscall"
			 : "=a"(r)
			 : "a"(n), "D"(a), "S"(b), "d"(c), "r"(r10), "r"(r8), "r"(r9)
			 : "rcx", "r11", "memory");
	return r;
}
#define sys3(n, a, b, c) sys6((n), (long)(a), (long)(b), (long)(c), 0, 0, 0)

static void put(const char *s)
{
	long n = 0;

	while (s[n])
		n++;
	sys3(1, 1, s, n);
}

static void put_num(u64 v)
{
	char b[24];
	int i = 23;

	b[i] = 0;
	do {
		b[--i] = '0' + v % 10;
		v /= 10;
	} while (v);
	put(b + i);
}

struct shared {
	u64 counter;
	u64 started;
	u64 cpu_of[CPUS_MOST];
};

void _start(void)
{
	/* the number of CPUs: sched_getaffinity's mask */
	u64 mask[16] = {0};
	long bytes = sys3(204, 0, sizeof(mask), mask);
	int cpus = 0, k, i;
	struct shared *sh;

	for (i = 0; i < bytes * 8 && i < CPUS_MOST; i++)
		if (mask[i / 64] >> (i % 64) & 1)
			cpus++;
	/* mmap(NULL, 4096, PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANONYMOUS, -1, 0) */
	sh = (struct shared *)sys6(9, 0, 4096, 3, 0x21, -1, 0);
	for (k = 0; k < cpus; k++) {
		if (sys3(57, 0, 0, 0) == 0) {
			u64 me[16] = {0};
			unsigned int cpu = 0;

			me[k / 64] = 1UL << (k % 64);
			sys3(203, 0, sizeof(me), me);
			__atomic_fetch_add(&sh->started, 1, __ATOMIC_SEQ_CST);
			while (__atomic_load_n(&sh->started, __ATOMIC_SEQ_CST) < (u64)cpus)
				;
			for (i = 0; i < ADDS; i++)
				__atomic_fetch_add(&sh->counter, 1, __ATOMIC_SEQ_CST);
			/* getcpu */
			sys3(309, &cpu, 0, 0);
			sh->cpu_of[k] = cpu + 1;
			sys3(60, 0, 0, 0);
		}
	}
	for (k = 0; k < cpus; k++)
		sys6(61, -1, 0, 0, 0, 0, 0);
	put("smp: ");
	put_num(cpus);
	put(" CPUs, counter ");
	put_num(sh->counter);
	put(", children on CPUs");
	for (k = 0; k < cpus; k++) {
		put(" ");
		put_num(sh->cpu_of[k] - 1);
	}
	put("\n");
	sys3(60, 42, 0, 0);
}
