// SPDX-License-Identifier: GPL-2.0-only
/*
 * AArch64's programs on the engine: it runs a task's program on the task's own
 * registers, in place (its pt_regs, and its TLS registers with the FPU's
 * state: struct wasm_isa_thread), until the program takes an exception, which
 * the engine does not run at EL1 but stops for (its ESR and FAR), or an
 * interrupt stops it. The engine keeps no task's state between runs; this
 * CPU's processor keeps what it knows of the address space it ran last, which
 * changes with tm_vcpu_set_pgd() (TTBR0_EL1).
 */
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/stddef.h>
#include <linux/string.h>
#include <asm/engine.h>
#include <asm/irq.h>
#include <asm/traps-isa.h>
#include <asm/wasm.h>

/* AArch64's: a processor at EL0, a run on a task's register blocks, the FPU's write-back, another address space */
WASM_ENGINE(tm_cpu_user_state) u32 tm_cpu_user_state(u32 k);
WASM_ENGINE(tm_vcpu_run_regs) u32 tm_vcpu_run_regs(u64 pt, u64 ext, u32 load_fpu);
WASM_ENGINE(tm_vcpu_store_fpu) void tm_vcpu_store_fpu(u64 ext);
WASM_ENGINE(tm_vcpu_set_pgd) void tm_vcpu_set_pgd(u64 ttbr0);

/* (the engine's layout of the blocks: user_pt_regs, 34 words, and the second) */
static_assert(offsetof(struct pt_regs, pstate) == 33 * 8);
static_assert(offsetof(struct wasm_isa_thread, tpidr) == 0);
static_assert(offsetof(struct wasm_isa_thread, tpidrro) == 8);
static_assert(offsetof(struct wasm_isa_thread, fpsr) == 16);
static_assert(offsetof(struct wasm_isa_thread, fpcr) == 20);
static_assert(offsetof(struct wasm_isa_thread, vregs) == 32);

/* the task whose FPU each CPU's processor has (NULL: none's; the task's block is the truth) */
static struct task_struct *wasm_fpu_owner[NR_CPUS];

/* task t's FPU state as its program left it (t is current, or not running: then it is already) */
void wasm_fpu_sync(struct task_struct *t)
{
	unsigned int cpu = wasm_get_cpu();

	if (t == current && wasm_fpu_owner[cpu] == t && !t->thread.isa.fpu_changed)
		tm_vcpu_store_fpu(__pa(&t->thread.isa));
}

/* the kernel wrote task t's FPU state: its program gets it at its next run */
void wasm_fpu_changed(struct task_struct *t)
{
	t->thread.isa.fpu_changed = true;
}

/* a task leaves this CPU: its FPU goes to its block (arch/wasm/kernel/process.c's __switch_to) */
void wasm_isa_switch_out(struct task_struct *prev)
{
	unsigned int cpu = wasm_get_cpu();

	if (wasm_fpu_owner[cpu] != prev)
		return;
	if (!prev->thread.isa.fpu_changed)
		tm_vcpu_store_fpu(__pa(&prev->thread.isa));
	wasm_fpu_owner[cpu] = NULL;
}

/* the page tables each CPU's processor ran with last (0: none yet) */
static unsigned long wasm_last_ttbr0[NR_CPUS];

/* a restored machine: the processors are made again (arch/wasm/kernel/park.c) */
void wasm_isa_forget_cpus(void)
{
	memset(wasm_last_ttbr0, 0, sizeof(wasm_last_ttbr0));
	memset(wasm_fpu_owner, 0, sizeof(wasm_fpu_owner));
}

/* whether CPU `cpu`'s processor may keep translations of `mm` (arch/wasm/mm/tlb.c) */
bool wasm_runs_mm(unsigned int cpu, struct mm_struct *mm)
{
	return READ_ONCE(wasm_last_ttbr0[cpu]) == __pa(mm->pgd);
}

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

/* this CPU's processor, made on its thread at its first program, at EL0 */
static void wasm_vcpu_make(unsigned int cpu)
{
	if (!tm_vcpu_make(cpu, tm_cpu_user_state(cpu)))
		panic("wasm: the engine took no processor %u", cpu);
	wasm_vcpu_made[cpu] = true;
}

/* the FPU and SIMD as a new program finds them: every register 0 (as arm64's fpsimd_flush_thread) */
void wasm_isa_fpu_init(struct task_struct *t)
{
	struct wasm_isa_thread *i = &t->thread.isa;

	wasm_fpu_changed(t);
	i->fpsr = 0;
	i->fpcr = 0;
	memset(i->vregs, 0, sizeof(i->vregs));
}

/* a new program (exec) */
void wasm_isa_new_state(struct task_struct *p)
{
	wasm_isa_fpu_init(p);
}

void wasm_isa_enter_user(struct pt_regs *regs, struct wasm_user_event *event)
{
	unsigned int cpu = wasm_get_cpu();
	unsigned long ttbr0 = __pa(current->mm->pgd);
	bool load_fpu;
	u8 *sh;
	u32 code;

	if (!wasm_vcpu_made[cpu])
		wasm_vcpu_make(cpu);
	sh = wasm_engine_shared(cpu);
	/*
	 * Another address space than at the last entry: the processor drops
	 * what it knows of the last one (as x86-64's: kernel/engine.c there).
	 */
	if (ttbr0 != wasm_last_ttbr0[cpu]) {
		cpumask_set_cpu(cpu, mm_cpumask(current->mm));
		tm_vcpu_set_pgd(ttbr0);
		WRITE_ONCE(wasm_last_ttbr0[cpu], ttbr0);
	}

	/* (the FPU's state from the block only if the processor does not have the task's own) */
	load_fpu = wasm_fpu_owner[cpu] != current || current->thread.isa.fpu_changed;
	wasm_fpu_owner[cpu] = current;
	current->thread.isa.fpu_changed = false;
	code = tm_vcpu_run_regs(__pa(regs), __pa(&current->thread.isa), load_fpu);

	*event = (struct wasm_user_event) { .kind = WASM_USER_INTERRUPT };
	switch (code) {
	case TM_EXIT_EXCEPTION: {
		/* an exception to EL1: its syndrome and address (a system call: SVC's class) */
		u64 esr = get64(sh + TM_SHARED_EXC_CODE);

		event->kind = ESR_ELx_EC(esr) == ESR_ELx_EC_SVC64 ?
			      WASM_USER_SYSCALL : WASM_USER_EXCEPTION;
		event->vector = ESR_ELx_EC(esr);
		event->code = esr;
		event->addr = get64(sh + TM_SHARED_EXC_ADDR);
		break;
	}
	case TM_EXIT_UNSUPPORTED: {
		u32 len = min_t(u32, get32(sh + TM_SHARED_TEXT_LEN),
				TM_SHARED_STATE - TM_SHARED_TEXT);

		/* an instruction the engine does not have: the program's, as an undefined one */
		pr_warn_ratelimited("wasm: %s[%d]: the engine does not have this: %.*s\n",
				    current->comm, task_pid_nr(current), (int)len,
				    sh + TM_SHARED_TEXT);
		event->kind = WASM_USER_EXCEPTION;
		event->vector = ESR_ELx_EC_UNKNOWN;
		event->code = 1UL << 25;
		break;
	}
	case TM_EXIT_SHUTDOWN:
		panic("wasm: the processor shut down in user mode");
	default:
		/*
		 * stopped: a kick (an interrupt may wait), or the page has
		 * modules for this thread (the engine stops for them only so)
		 */
		if (tm_vcpu_inbox())
			wasm_host_take_sent();
		break;
	}
}
