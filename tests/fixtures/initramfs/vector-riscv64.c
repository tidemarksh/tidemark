/*
 * /init of tests/native.rs's vector test: a static RV64GCV program without a C library, whose loops the compiler
 * vectorizes (-O3 -march=rv64gcv: vsetvli loops over vector loads, stores, integer and floating-point arithmetic,
 * reductions, masks and widening). It mounts devtmpfs for /dev/console, prints what it computed, and powers off
 * (where it cannot, as under QEMU's user mode: it prints on its standard output and exits).
 */
typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned char u8;

static long sys(long n, long a, long b, long c, long d)
{
	register long a7 __asm__("a7") = n;
	register long a0 __asm__("a0") = a;
	register long a1 __asm__("a1") = b;
	register long a2 __asm__("a2") = c;
	register long a3 __asm__("a3") = d;
	register long a4 __asm__("a4") = 0;

	__asm__ volatile("ecall" : "+r"(a0) : "r"(a7), "r"(a1), "r"(a2), "r"(a3), "r"(a4) : "memory");
	return a0;
}

static int out = 1;

static void put(const char *s)
{
	long n = 0;

	while (s[n])
		n++;
	sys(64, out, (long)s, n, 0);
}

static void put_hex(u64 v)
{
	char b[17];

	for (int i = 15; i >= 0; i--, v >>= 4)
		b[i] = "0123456789abcdef"[v & 15];
	b[16] = 0;
	put(b);
}

#define N 1003

static u32 a[N], b[N], c[N];
static double x[N], y[N];
static u8 s[N], t[N];
static short w[N];

void _start(void)
{
	u64 sum = 0, mix = 0;
	double dot = 0;
	int over = 0;
	long fd;

	/* (/dev/console: devtmpfs, mounted (40) on /dev; openat (56)) */
	sys(40, (long)"devtmpfs", (long)"/dev", (long)"devtmpfs", 0);
	fd = sys(56, -100, (long)"/dev/console", 2, 0);
	if (fd >= 0)
		out = fd;
	for (int i = 0; i < N; i++) {
		a[i] = i * 2654435761u;
		b[i] = i ^ 0x5a5a;
		x[i] = i * 0.25 - 100;
		y[i] = 3.0 / (i + 1);
		s[i] = i * 7;
	}
	/* integer arithmetic, a compare and select, a reduction */
	for (int i = 0; i < N; i++)
		c[i] = (a[i] + b[i]) * 3 ^ (a[i] >> 5);
	for (int i = 0; i < N; i++)
		c[i] = c[i] > b[i] ? c[i] - b[i] : b[i];
	for (int i = 0; i < N; i++)
		sum += c[i];
	/* floating point: a fused multiply-add, a dot product (in order: -ffp-contract is the compiler's) */
	for (int i = 0; i < N; i++)
		y[i] = x[i] * 1.5 + y[i];
	for (int i = 0; i < N; i++)
		dot += x[i] * y[i];
	/* bytes: widening, narrowing, saturating */
	for (int i = 0; i < N; i++)
		w[i] = (short)s[i] * s[i] - 1000;
	for (int i = 0; i < N; i++) {
		int v = w[i] / 64;
		t[i] = v < 0 ? 0 : v > 255 ? 255 : v;
		over += v > 255;
	}
	for (int i = 0; i < N; i++)
		mix = mix * 31 + t[i];
	put("BEGIN-CHECK\nVECTOR ");
	put_hex(sum);
	put(" ");
	put_hex(*(u64 *)&dot);
	put(" ");
	put_hex(mix);
	put(" ");
	put_hex(over);
	put("\nEND-CHECK\n");
	/* reboot (142): power off */
	sys(142, 0xfee1dead, 672274793, 0x4321fedc, 0);
	sys(93, 0, 0, 0, 0);
}
