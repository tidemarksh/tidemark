// The comparison harness: runs test cases of a few AArch64 instructions at EL0 and reports what they did, for
// tests/qemu.rs to compare with tm-cpu-aarch64's step. Built with clang (--target=aarch64-linux-gnu, freestanding)
// and rust-lld; run under qemu-aarch64-static (or on arm64 Linux).
//
// stdin: `struct in` records; stdout: one `struct out` for each. Linux system calls only, no C library.

typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned char u8;
typedef long i64;

#define CODE 0x70000000UL
#define DATA 0x71000000UL
#define PAGE 4096UL

struct in {
	u64 x[31];
	u64 sp;
	u64 nzcv;
	u64 fpcr;
	u64 fpsr;
	u64 v[64];
	u64 seed;
	u32 n;
	u32 pad;
	u32 insn[8];
};

// what the prologue reads (offsets in probe.S)
struct block {
	u64 x[30];
	u64 sp;
	u64 pad0;
	u64 nzcv;
	u64 fpcr;
	u64 fpsr;
	u64 pad1;
	u64 v[64];
};

struct out {
	u64 x[31];
	u64 nzcv;
	u64 sp;
	u64 fpcr;
	u64 fpsr;
	u64 pad;
	u64 v[64];
	u64 sig;
	u64 addr;
	u64 pc;
	u64 pad2;
	u8 data[PAGE];
};

struct out out;
u64 save[16];
static struct block block;
static struct in in;
static u8 altstack[16384];

extern char prologue_start[], prologue_end[], stub_start[], stub_end[];
extern void enter(struct block *b);
extern void recover(void);
extern void restorer(void);

static i64 sys6(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
	register i64 x8 __asm__("x8") = n;
	register i64 x0 __asm__("x0") = a;
	register i64 x1 __asm__("x1") = b;
	register i64 x2 __asm__("x2") = c;
	register i64 x3 __asm__("x3") = d;
	register i64 x4 __asm__("x4") = e;
	register i64 x5 __asm__("x5") = f;
	__asm__ volatile("svc #0" : "+r"(x0) : "r"(x8), "r"(x1), "r"(x2), "r"(x3), "r"(x4), "r"(x5) : "memory");
	return x0;
}

static void copy(void *d, const void *s, u64 n) {
	u8 *dd = d;
	const u8 *ss = s;
	for (u64 i = 0; i < n; i++)
		dd[i] = ss[i];
}

static int read_all(void *buf, u64 n) {
	u8 *p = buf;
	u64 got = 0;
	while (got < n) {
		i64 r = sys6(63, 0, (i64)(p + got), (i64)(n - got), 0, 0, 0);
		if (r <= 0)
			return 0;
		got += (u64)r;
	}
	return 1;
}

static void write_all(const void *buf, u64 n) {
	const u8 *p = buf;
	u64 put = 0;
	while (put < n) {
		i64 r = sys6(64, 1, (i64)(p + put), (i64)(n - put), 0, 0, 0);
		if (r <= 0)
			sys6(93, 2, 0, 0, 0, 0, 0);
		put += (u64)r;
	}
}

// the same generator as tests/qemu.rs uses for the data page
static u64 next(u64 *s) {
	u64 x = *s;
	x ^= x << 13;
	x ^= x >> 7;
	x ^= x << 17;
	*s = x;
	return x;
}

static void handler(int sig, void *si, void *uc) {
	out.sig = (u64)sig;
	out.addr = *(u64 *)((u8 *)si + 16);
	// uc_mcontext at 176: fault_address, regs[31], sp (+256), pc (+264)
	out.pc = *(u64 *)((u8 *)uc + 176 + 264);
	*(u64 *)((u8 *)uc + 176 + 264) = (u64)recover;
	*(u64 *)((u8 *)uc + 176 + 256) = save[0];
}

struct ksigaction {
	void *handler;
	u64 flags;
	void *restorer;
	u64 mask;
};

int main(void) {
	struct {
		void *sp;
		int flags;
		int pad;
		u64 size;
	} ss = {altstack, 0, 0, sizeof altstack};
	sys6(132, (i64)&ss, 0, 0, 0, 0, 0);
	// SA_SIGINFO | SA_ONSTACK | SA_RESTORER | SA_NODEFER
	struct ksigaction sa = {(void *)handler, 4 | 0x08000000 | 0x04000000 | 0x40000000, (void *)restorer, 0};
	int sigs[] = {4, 5, 7, 8, 11};
	for (int k = 0; k < 5; k++)
		sys6(134, sigs[k], (i64)&sa, 0, 8, 0, 0);
	// MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED
	sys6(222, CODE, PAGE, 7, 0x02 | 0x20 | 0x10, -1, 0);
	sys6(222, DATA, PAGE, 3, 0x02 | 0x20 | 0x10, -1, 0);
	u64 plen = (u64)(prologue_end - prologue_start);
	u64 slen = (u64)(stub_end - stub_start);
	while (read_all(&in, sizeof in)) {
		// n = ~0: report the fixed code (the prologue's and the stub's lengths, then their bytes)
		if (in.n == 0xffffffffu) {
			u64 lens[2] = {plen, slen};
			write_all(lens, sizeof lens);
			write_all(prologue_start, plen);
			write_all(stub_start, slen);
			continue;
		}
		u64 s = in.seed | 1;
		for (u64 k = 0; k < PAGE / 8; k++)
			((u64 *)DATA)[k] = next(&s);
		u8 *code = (u8 *)CODE;
		for (u64 k = 0; k < PAGE / 8; k++)
			((u64 *)CODE)[k] = 0;
		*(u64 *)code = in.x[30];
		copy(code + 8, prologue_start, plen);
		copy(code + 8 + plen, in.insn, in.n * 4);
		copy(code + 8 + plen + in.n * 4, stub_start, slen);
		for (int k = 0; k < 30; k++)
			block.x[k] = in.x[k];
		block.sp = in.sp;
		block.nzcv = in.nzcv;
		block.fpcr = in.fpcr;
		block.fpsr = in.fpsr;
		for (int k = 0; k < 64; k++)
			block.v[k] = in.v[k];
		out.sig = 0;
		out.addr = 0;
		out.pc = 0;
		enter(&block);
		copy(out.data, (void *)DATA, PAGE);
		write_all(&out, sizeof out);
	}
	return 0;
}
