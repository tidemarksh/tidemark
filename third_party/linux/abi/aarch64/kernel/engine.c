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
#include <linux/sched/task_stack.h>
#include <linux/stddef.h>
#include <linux/string.h>
#include <asm/engine.h>
#include <asm/irq.h>
#include <asm/traps-isa.h>
#include <asm/wasm.h>

/*
 * The engine's (crates/engine/wasm): a processor for an operating system
 * outside it, a run on a task's registers where the kernel keeps them, its
 * FPU's registers given back, another address space
 */
WASM_ENGINE(tm_vcpu_make_user) u32 tm_vcpu_make_user(u32 k, u64 controls, u64 places);
WASM_ENGINE(tm_vcpu_run_regs) u32 tm_vcpu_run_regs(u64 first, u64 second, u32 load_fpu);
WASM_ENGINE(tm_vcpu_store_fpu) void tm_vcpu_store_fpu(u64 first, u64 second);
WASM_ENGINE(tm_vcpu_set_pgd) void tm_vcpu_set_pgd(u64 ttbr0);

/*
 * Where a task's registers are, in the engine's order of AArch64's registers
 * (tm_cpu_aarch64::user::reg): X0..X30, SP, PC, PSTATE, TPIDR_EL0,
 * TPIDRRO_EL0, FPSR, FPCR, V0..V31. The first block is the task's pt_regs,
 * the second (bit 31) its struct wasm_isa_thread.
 */
#define WASM_REGS	39
#define ISA(f)	((u32)offsetof(struct wasm_isa_thread, f) | 1U << 31)
static u32 wasm_places[WASM_REGS];

static int __init wasm_places_make(void)
{
	int i;

	for (i = 0; i < 31; i++)
		wasm_places[i] = offsetof(struct pt_regs, regs[i]);
	wasm_places[31] = offsetof(struct pt_regs, sp);
	wasm_places[32] = offsetof(struct pt_regs, pc);
	wasm_places[33] = offsetof(struct pt_regs, pstate);
	wasm_places[34] = ISA(tpidr);
	wasm_places[35] = ISA(tpidrro);
	wasm_places[36] = ISA(fpsr);
	wasm_places[37] = ISA(fpcr);
	wasm_places[38] = ISA(vregs);
	return 0;
}
early_initcall(wasm_places_make);
#undef ISA

/* both of task t's blocks (its pt_regs, its struct wasm_isa_thread), for the engine */
#define WASM_BLOCKS(t)	__pa(task_pt_regs(t)), __pa(&(t)->thread.isa)

/* the task whose FPU each CPU's processor has (NULL: none's; the task's block is the truth) */
static struct task_struct *wasm_fpu_owner[NR_CPUS];

/* task t's FPU state as its program left it (t is current, or not running: then it is already) */
void wasm_fpu_sync(struct task_struct *t)
{
	unsigned int cpu = wasm_get_cpu();

	if (t == current && wasm_fpu_owner[cpu] == t && !t->thread.isa.fpu_changed)
		tm_vcpu_store_fpu(WASM_BLOCKS(t));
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
		tm_vcpu_store_fpu(WASM_BLOCKS(prev));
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

/*
 * The system registers Linux sets on arm64 for EL0 (the Armv8.0 ones):
 * SCTLR_EL1 as INIT_SCTLR_EL1_MMU_ON (the MMU and caches on, the stack's
 * alignment checked, EL0's cache maintenance, DC ZVA and CTR_EL0 allowed),
 * TCR_EL1 with 48-bit addresses through TTBR0_EL1 and 4 KiB pages (TTBR1's
 * walks off: the kernel's own addresses are not the processor's), the
 * processor's 40-bit physical addresses (its ID_AA64MMFR0_EL1), the top byte
 * of an EL0 address ignored; MAIR_EL1's memory types (asm/memory.h's MT_*),
 * the FPU on (CPACR_EL1.FPEN), the virtual counter at EL0 (CNTKCTL_EL1).
 */
#define SCTLR_RES1	0x30d00800UL
#define SCTLR_M		(1UL << 0)
#define SCTLR_C		(1UL << 2)
#define SCTLR_SA	(1UL << 3)
#define SCTLR_SA0	(1UL << 4)
#define SCTLR_I		(1UL << 12)
#define SCTLR_DZE	(1UL << 14)
#define SCTLR_UCT	(1UL << 15)
#define SCTLR_UCI	(1UL << 26)
#define TCR_T0SZ_48	16UL
#define TCR_IRGN0_WBWA	(1UL << 8)
#define TCR_ORGN0_WBWA	(1UL << 10)
#define TCR_SH0_INNER	(3UL << 12)
#define TCR_T1SZ_48	(16UL << 16)
#define TCR_EPD1	(1UL << 23)
#define TCR_IPS_40	(2UL << 32)
#define TCR_TBI0	(1UL << 37)

/* this CPU's processor, made on its thread at its first program, at EL0 */
static void wasm_vcpu_make(unsigned int cpu)
{
	u64 controls[] = {
		SCTLR_RES1 | SCTLR_M | SCTLR_C | SCTLR_SA | SCTLR_SA0 | SCTLR_I |
			SCTLR_DZE | SCTLR_UCT | SCTLR_UCI,
		TCR_T0SZ_48 | TCR_IRGN0_WBWA | TCR_ORGN0_WBWA | TCR_SH0_INNER |
			TCR_T1SZ_48 | TCR_EPD1 | TCR_IPS_40 | TCR_TBI0,
		0xffUL | 0xf0UL << 8 | 0x44UL << 16 | 0x00UL << 24 | 0x04UL << 32,
		3UL << 20,
		1UL << 1,
	};

	if (!tm_vcpu_make_user(cpu, __pa(controls), __pa(wasm_places)))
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
	code = tm_vcpu_run_regs(WASM_BLOCKS(current), load_fpu);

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
