// SPDX-License-Identifier: GPL-2.0-only
/*
 * x86-64's programs on the engine: the task's state bytes, with its
 * registers from pt_regs put in (at the places the engine tells:
 * tm_cpu_user_state), run until they stop, and what stopped them.
 */
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/string.h>
#include <asm/engine.h>
#include <asm/irq.h>
#include <asm/traps-isa.h>
#include <asm/wasm.h>

/*
 * x86's: the CPU's own CPUID leaves; a processor in 64-bit user mode; the
 * FPU's state of a processor's state as FXSAVE writes it, and back
 * (crates/engine/wasm)
 */
WASM_ENGINE(tm_cpu_cpuid) void tm_cpu_cpuid(u32 leaf, u32 subleaf, u64 at);
WASM_ENGINE(tm_cpu_user_state) u32 tm_cpu_user_state(u32 k);
WASM_ENGINE(tm_cpu_fpu_save) void tm_cpu_fpu_save(u64 state, u32 len, u64 image);
WASM_ENGINE(tm_cpu_fpu_load) u32 tm_cpu_fpu_load(u64 state, u32 len, u64 image);

/* a new program's state (flush_thread), and where the registers are in such bytes */
static u8 wasm_user_template[WASM_ISA_STATE_BYTES];
static u32 wasm_state_len;
static u32 at_rax, at_rip, at_rflags, at_fs, at_gs, at_cr3;
/* the page tables each CPU's processor ran with last (0: none yet) */
static unsigned long wasm_last_cr3[NR_CPUS];

static u32 get32(const u8 *p)
{
	u32 v;

	memcpy(&v, p, 4);
	return v;
}

static u64 get64(const u8 *p)
{
	u64 v;

	memcpy(&v, p, 8);
	return v;
}

static void put64(u8 *p, u64 v)
{
	memcpy(p, &v, 8);
}

/*
 * This CPU's processor, made on its thread at its first program (and the
 * template, at the first CPU's).
 */
static void wasm_vcpu_make(unsigned int cpu)
{
	u8 *sh = wasm_engine_shared(cpu);
	u32 len = tm_cpu_user_state(cpu);

	if (!wasm_state_len) {
		if (len > WASM_ISA_STATE_BYTES)
			panic("wasm: the engine's state is %u bytes, more than a task keeps (%u)",
			      len, WASM_ISA_STATE_BYTES);
		memcpy(wasm_user_template, sh + TM_SHARED_STATE, len);
		at_rax = get32(sh + TM_SHARED_CALL + 0);
		at_rip = get32(sh + TM_SHARED_CALL + 4);
		at_rflags = get32(sh + TM_SHARED_CALL + 8);
		at_fs = get32(sh + TM_SHARED_CALL + 12);
		at_gs = get32(sh + TM_SHARED_CALL + 16);
		at_cr3 = get32(sh + TM_SHARED_CALL + 20);
		wasm_state_len = len;
	}
	if (!tm_vcpu_make(cpu, len))
		panic("wasm: the engine took no processor %u", cpu);
	wasm_vcpu_made[cpu] = true;
}

/* a new program (exec): the state of a processor just started in user mode */
void wasm_isa_new_state(struct task_struct *p)
{
	if (wasm_state_len)
		memcpy(p->thread.isa.state, wasm_user_template, wasm_state_len);
}

void wasm_isa_fpu_save(struct task_struct *t, u8 *image);
bool wasm_isa_fpu_load(struct task_struct *t, const u8 *image);
void wasm_isa_fpu_init(struct task_struct *t);

/* the task's FPU and SSE state, as the 512 bytes of FXSAVE (its signal frames) */
void wasm_isa_fpu_save(struct task_struct *t, u8 *image)
{
	if (!wasm_state_len) {
		memset(image, 0, 512);
		return;
	}
	tm_cpu_fpu_save(__pa(t->thread.isa.state), wasm_state_len, __pa(image));
}

/* false: the image is not one FXRSTOR takes (its MXCSR) */
bool wasm_isa_fpu_load(struct task_struct *t, const u8 *image)
{
	if (!wasm_state_len)
		return true;
	return tm_cpu_fpu_load(__pa(t->thread.isa.state), wasm_state_len,
			       __pa(image)) != 0;
}

/* as after FNINIT, with MXCSR's reset value (a signal handler's start) */
void wasm_isa_fpu_init(struct task_struct *t)
{
	u8 image[512] = {};

	image[0] = 0x7f;
	image[1] = 0x03;
	image[24] = 0x80;
	image[25] = 0x1f;
	wasm_isa_fpu_load(t, image);
}

/* the general registers in their encoding order (rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8..r15) */
#define WASM_GPRS(r) {							\
	&(r)->ax, &(r)->cx, &(r)->dx, &(r)->bx, &(r)->sp, &(r)->bp,	\
	&(r)->si, &(r)->di, &(r)->r8, &(r)->r9, &(r)->r10, &(r)->r11,	\
	&(r)->r12, &(r)->r13, &(r)->r14, &(r)->r15 }

void wasm_isa_enter_user(struct pt_regs *regs, struct wasm_user_event *event)
{
	unsigned int cpu = wasm_get_cpu();
	struct wasm_isa_thread *t = &current->thread.isa;
	unsigned long *gpr[16] = WASM_GPRS(regs);
	u8 *sh, *st = t->state;
	unsigned long cr3;
	u32 code, n;
	int i;

	if (!wasm_vcpu_made[cpu]) {
		wasm_vcpu_make(cpu);
		/* (a task that came to user mode before the template: init's first program) */
		if (!get64(st + at_rflags))
			wasm_isa_new_state(current);
	}
	sh = wasm_engine_shared(cpu);

	for (i = 0; i < 16; i++)
		put64(st + at_rax + 8 * i, *gpr[i]);
	put64(st + at_rip, regs->ip);
	put64(st + at_rflags, regs->flags);
	put64(st + at_fs, t->fs_base);
	put64(st + at_gs, t->gs_base);
	cr3 = __pa(current->mm->pgd);
	put64(st + at_cr3, cr3);
	memcpy(sh + TM_SHARED_STATE, st, wasm_state_len);
	/*
	 * The same page tables as at the last entry: only the registers, and the
	 * engine keeps what it knows of the mapping (the kernel told it of each
	 * change: mm/tlb.c; page tables freed and made again at the same place
	 * were flushed when they went). Another address space: a whole state,
	 * which drops it, as a write of CR3 does.
	 */
	if (cr3 == wasm_last_cr3[cpu] ? !tm_vcpu_set_registers(wasm_state_len) :
					!tm_vcpu_set_state(wasm_state_len))
		panic("wasm: the engine refused a task's state");
	wasm_last_cr3[cpu] = cr3;

	code = tm_vcpu_run();

	n = tm_vcpu_state();
	memcpy(st, sh + TM_SHARED_STATE, min_t(u32, n, WASM_ISA_STATE_BYTES));
	for (i = 0; i < 16; i++)
		*gpr[i] = get64(st + at_rax + 8 * i);
	regs->ip = get64(st + at_rip);
	regs->flags = get64(st + at_rflags);

	*event = (struct wasm_user_event) { .kind = WASM_USER_INTERRUPT };
	switch (code) {
	case TM_EXIT_SYSCALL:
		event->kind = WASM_USER_SYSCALL;
		break;
	case TM_EXIT_EXCEPTION:
		event->kind = WASM_USER_EXCEPTION;
		event->vector = get32(sh + TM_SHARED_EXC_VECTOR);
		event->code = get64(sh + TM_SHARED_EXC_CODE);
		event->addr = get64(sh + TM_SHARED_EXC_ADDR);
		break;
	case TM_EXIT_UNSUPPORTED: {
		u32 len = min_t(u32, get32(sh + TM_SHARED_TEXT_LEN),
				TM_SHARED_STATE - TM_SHARED_TEXT);

		/* an instruction the engine does not have: the program's, as an invalid one */
		pr_warn_ratelimited("wasm: %s[%d]: the engine does not have this: %.*s\n",
				    current->comm, task_pid_nr(current), (int)len,
				    sh + TM_SHARED_TEXT);
		event->kind = WASM_USER_EXCEPTION;
		event->vector = X86_TRAP_UD;
		break;
	}
	case TM_EXIT_SHUTDOWN:
		panic("wasm: the processor shut down in user mode");
	default:
		/* stopped (a kick: an interrupt may wait) */
		break;
	}
	if (tm_vcpu_inbox())
		wasm_host_take_sent();
}
