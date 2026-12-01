// The comparison harness: runs test cases of a few RISC-V instructions at U-mode and reports what they did, for
// tests/qemu.rs to compare with tm-cpu-riscv64's step. Built with clang (--target=riscv64-linux-gnu, freestanding)
// and rust-lld; run under qemu-riscv64 (or on riscv64 Linux).
//
// stdin: `struct in` records; stdout: one `struct out` for each. Linux system calls only, no C library.
//
// The registers after a case are taken from the signal frame: the case ends with an EBREAK, whose SIGTRAP hands
// the handler every register (RISC-V has no register user mode could save them through without changing one).

typedef unsigned long u64;
typedef unsigned int u32;
typedef unsigned char u8;
typedef long i64;

#define CODE 0x70000000UL
#define DATA 0x71000000UL
#define PAGE 4096UL

struct in {
	u64 x[32];
	u64 f[32];
	u64 fcsr;
	u64 v[64];
	u64 vl;
	u64 vtype;
	u64 vcsr;
	u64 seed;
	u32 n;
	u32 pad;
	u8 code[32];
};

// what the prologue reads (offsets in probe.S): the same layout as the input's first fields
struct block {
	u64 x[32];
	u64 f[32];
	u64 fcsr;
	u64 v[64];
	u64 vl;
	u64 vtype;
	u64 vcsr;
};

struct out {
	u64 x[32];
	u64 f[32];
	u64 fcsr;
	u64 sig;
	u64 addr;
	u64 pc;
	u64 v[64];
	u64 vl;
	u64 vtype;
	u64 vcsr;
	u64 vstart;
	u8 data[PAGE];
};

struct out out;
u64 save[16];
u64 stub_at;
static struct block block;
static struct in in;
static u8 altstack[16384];

extern char prologue_start[], prologue_end[];
extern void enter(struct block *b);
extern void recover(void);

static i64 sys6(i64 n, i64 a, i64 b, i64 c, i64 d, i64 e, i64 f) {
	register i64 a7 __asm__("a7") = n;
	register i64 a0 __asm__("a0") = a;
	register i64 a1 __asm__("a1") = b;
	register i64 a2 __asm__("a2") = c;
	register i64 a3 __asm__("a3") = d;
	register i64 a4 __asm__("a4") = e;
	register i64 a5 __asm__("a5") = f;
	__asm__ volatile("ecall" : "+r"(a0) : "r"(a7), "r"(a1), "r"(a2), "r"(a3), "r"(a4), "r"(a5) : "memory");
	return a0;
}

static void copy(void *d, const void *s, u64 n) {
	volatile u8 *dd = d;
	const volatile u8 *ss = s;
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

// ucontext: uc_mcontext at 176 (aligned to 16): sc_regs (pc, x1..x31), then the D extension's state: f[32], fcsr
#define MC 176

static void handler(int sig, void *si, void *uc) {
	u64 *regs = (u64 *)((u8 *)uc + MC);
	u64 pc = regs[0];
	if (sig == 5 && pc == stub_at) {
		// the case ran to its end: its registers
		out.x[0] = 0;
		for (int k = 1; k < 32; k++)
			out.x[k] = regs[k];
		u64 *f = regs + 32;
		for (int k = 0; k < 32; k++)
			out.f[k] = f[k];
		out.fcsr = *(u32 *)(f + 32);
		// (the vector state is the case's still: nothing between the EBREAK and here uses it)
		u64 *v = out.v;
		__asm__ volatile(".option push\n.option arch, +v\n"
				 "vs8r.v v0, (%0)\n"
				 "addi t0, %0, 128\nvs8r.v v8, (t0)\n"
				 "addi t0, %0, 256\nvs8r.v v16, (t0)\n"
				 "addi t0, %0, 384\nvs8r.v v24, (t0)\n"
				 "csrr t0, vl\nsd t0, 512(%0)\n"
				 "csrr t0, vtype\nsd t0, 520(%0)\n"
				 "csrr t0, vcsr\nsd t0, 528(%0)\n"
				 "csrr t0, vstart\nsd t0, 536(%0)\n"
				 ".option pop"
				 :
				 : "r"(v)
				 : "t0", "memory");
	} else {
		out.sig = (u64)sig;
		out.addr = *(u64 *)((u8 *)si + 16);
		out.pc = pc;
	}
	regs[0] = (u64)recover;
	regs[2] = save[0];
}

struct ksigaction {
	void *handler;
	u64 flags;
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
	// SA_SIGINFO | SA_ONSTACK | SA_NODEFER (riscv64's rt_sigaction has no restorer field: the vDSO's is used)
	struct ksigaction sa = {(void *)handler, 4 | 0x08000000 | 0x40000000, 0};
	int sigs[] = {4, 5, 7, 8, 11};
	for (int k = 0; k < 5; k++)
		sys6(134, sigs[k], (i64)&sa, 0, 8, 0, 0);
	// MAP_PRIVATE | MAP_ANONYMOUS | MAP_FIXED
	sys6(222, CODE, PAGE, 7, 0x02 | 0x20 | 0x10, -1, 0);
	sys6(222, DATA, PAGE, 3, 0x02 | 0x20 | 0x10, -1, 0);
	u64 plen = (u64)(prologue_end - prologue_start);
	while (read_all(&in, sizeof in)) {
		// n = ~0: report the fixed code (the prologue's length, then its bytes)
		if (in.n == 0xffffffffu) {
			write_all(&plen, sizeof plen);
			write_all(prologue_start, plen);
			continue;
		}
		u64 s = in.seed | 1;
		for (u64 k = 0; k < PAGE / 8; k++)
			((u64 *)DATA)[k] = next(&s);
		u8 *code = (u8 *)CODE;
		for (u64 k = 0; k < PAGE / 8; k++)
			((u64 *)CODE)[k] = 0;
		copy(code, prologue_start, plen);
		copy(code + plen, in.code, in.n);
		// the end: EBREAK
		u32 ebreak = 0x00100073;
		copy(code + plen + in.n, &ebreak, 4);
		stub_at = CODE + plen + in.n;
		__asm__ volatile("fence.i" ::: "memory");
		for (int k = 0; k < 32; k++) {
			block.x[k] = in.x[k];
			block.f[k] = in.f[k];
		}
		block.fcsr = in.fcsr;
		for (int k = 0; k < 64; k++)
			block.v[k] = in.v[k];
		block.vl = in.vl;
		block.vtype = in.vtype;
		block.vcsr = in.vcsr;
		out.sig = 0;
		out.addr = 0;
		out.pc = 0;
		enter(&block);
		copy(out.data, (void *)DATA, PAGE);
		write_all(&out, sizeof out);
	}
	return 0;
}
