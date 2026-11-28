/*
 * The first process of the program product's tests (tests/user.rs): a static x86-64 program without a C library. It
 * writes a line and exits with 42, through x86-64's system calls (write 1, exit 60): the kernel then says how init
 * ended (exitcode=0x00002a00).
 */
static long sys3(long n, long a, long b, long c)
{
	long r;

	__asm__ volatile("syscall" : "=a"(r) : "a"(n), "D"(a), "S"(b), "d"(c) : "rcx", "r11", "memory");
	return r;
}

void _start(void)
{
	static const char m[] = "hello from x86-64 user mode\n";

	sys3(1, 1, (long)m, sizeof m - 1);
	sys3(60, 42, 0, 0);
	for (;;)
		;
}
