/*
 * The first process of the program product's test of 32-bit x86 programs (tests/user.rs): a static i386 program
 * without a C library. Its system calls go through int 0x80. It sets a TLS segment (set_thread_area), loads GS with
 * it and reads through it; takes a signal on a handler with SA_SIGINFO (its frame, its siginfo, the FPU's state kept:
 * an x87 value survives the handler, which changes it), returns from it (rt_sigreturn); forks, and the child execs
 * nothing but exits with a code the parent reads (waitpid); gets its own file's size with fstat64; prints what it saw,
 * and exits with 42.
 */
typedef unsigned int u32;

static long sys(long n, long a, long b, long c)
{
	long r;

	__asm__ volatile("int $0x80" : "=a"(r) : "a"(n), "b"(a), "c"(b), "d"(c) : "memory");
	return r;
}

static long sys4(long n, long a, long b, long c, long d)
{
	long r;

	__asm__ volatile("int $0x80" : "=a"(r) : "a"(n), "b"(a), "c"(b), "d"(c), "S"(d) : "memory");
	return r;
}

static void put(const char *s)
{
	long n = 0;

	while (s[n])
		n++;
	sys(4, 1, (long)s, n);
}

static void put_num(long v)
{
	char b[16];
	int i = 15;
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

struct user_desc {
	u32 entry_number;
	u32 base_addr;
	u32 limit;
	u32 flags; /* seg_32bit:1 contents:2 read_exec_only:1 limit_in_pages:1 seg_not_present:1 useable:1 */
};

static u32 tls_block[4] = { 0x7e57, 0, 0, 0 };
static volatile int got_signal, got_code;

struct k_sigaction {
	void (*handler)(int, void *, void *);
	u32 flags;
	void (*restorer)(void);
	u32 mask[2];
};

/* rt_sigreturn: 173 (the frame is at the stack: the handler's return address popped) */
__asm__(".globl restore_rt\nrestore_rt:\n\tmovl $173, %eax\n\tint $0x80\n");
void restore_rt(void);

static void handler(int sig, void *info, void *uc)
{
	double x = 2.5;

	got_signal = sig;
	got_code = ((int *)info)[2];
	/* (the x87's registers are changed here: the program's value must come back after) */
	__asm__ volatile("fldl %0; fstp %%st(0)" : : "m"(x));
}

struct stat64 {
	unsigned long long st_dev;
	unsigned char pad0[4];
	u32 st_ino32, st_mode, st_nlink, st_uid, st_gid;
	unsigned long long st_rdev;
	unsigned char pad3[4];
	long long st_size;
	u32 st_blksize;
	long long st_blocks;
	u32 times[6];
	unsigned long long st_ino;
} __attribute__((packed));

void _start(void)
{
	struct user_desc d = { .entry_number = -1, .base_addr = (u32)tls_block, .limit = 0xfffff, .flags = 1 | 1 << 4 };
	struct k_sigaction sa = { .handler = handler, .flags = 4 | 0x04000000, .restorer = restore_rt };
	struct stat64 st;
	u32 via_gs = 0, sel;
	double kept = 1.25, after = 0;
	long pid, status = 0;

	/* the TLS: set_thread_area (243), GS loaded with its selector */
	if (sys(243, (long)&d, 0, 0) == 0) {
		sel = d.entry_number * 8 + 3;
		__asm__ volatile("movw %w1, %%gs; movl %%gs:0, %0" : "=r"(via_gs) : "r"(sel));
	}
	put("tls ");
	put_num(d.entry_number);
	put(" ");
	put_num(via_gs);
	/* a signal: rt_sigaction (174) of SIGUSR1 with SA_SIGINFO | SA_RESTORER, then kill (37) of itself */
	__asm__ volatile("fldl %0" : : "m"(kept));
	sys4(174, 10, (long)&sa, 0, 8);
	sys(37, sys(20, 0, 0, 0), 10, 0);
	__asm__ volatile("fstpl %0" : "=m"(after));
	put(", signal ");
	put_num(got_signal);
	put(" code ");
	put_num(got_code);
	put(after == 1.25 ? " fpu kept" : " fpu lost");
	/* fork (2), the child exits with 7; waitpid (7) */
	pid = sys(2, 0, 0, 0);
	if (pid == 0)
		sys(1, 7, 0, 0);
	sys(7, pid, (long)&status, 0);
	put(", child ");
	put_num((status >> 8) & 0xff);
	/* fstat64 (197) of the console */
	put(", fstat64 ");
	put_num(sys(197, 1, (long)&st, 0));
	put(" mode ");
	put_num(st.st_mode >> 12);
	put("\n");
	sys(1, 42, 0, 0);
}
