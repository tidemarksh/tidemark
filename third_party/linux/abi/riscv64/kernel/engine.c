// SPDX-License-Identifier: GPL-2.0-only
/*
 * RISC-V's programs on the engine: it runs a task's program on the task's own
 * registers, in place (its pt_regs, and the units' state: struct
 * wasm_isa_thread), until the program takes an exception, which the engine
 * does not take to S-mode but stops for (its scause and stval), or an
 * interrupt stops it. The engine keeps no task's state between runs; this
 * CPU's processor keeps what it knows of the address space it ran last, which
 * changes with tm_vcpu_set_pgd() (satp).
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
 * units' registers given back, another address space
 */
WASM_ENGINE(tm_vcpu_make_user) u32 tm_vcpu_make_user(u32 k, u64 controls, u64 places);
WASM_ENGINE(tm_vcpu_run_regs) u32 tm_vcpu_run_regs(u64 first, u64 second, u32 load_fpu);
WASM_ENGINE(tm_vcpu_store_fpu) void tm_vcpu_store_fpu(u64 first, u64 second);
WASM_ENGINE(tm_vcpu_set_pgd) void tm_vcpu_set_pgd(u64 satp);

/*
 * Where a task's registers are, in the engine's order of RISC-V's registers
 * (tm_cpu_riscv64::user::reg): the PC, x1..x31, f0..f31, fcsr, v0..v31,
 * vstart, vl, vtype, vcsr. The first block is the task's pt_regs (whose
 * first 32 words are those of user_regs_struct: pc, x1..x31), the second
 * (bit 31) its struct wasm_isa_thread.
 */
#define WASM_REGS	39
#define ISA(f)	((u32)offsetof(struct wasm_isa_thread, f) | 1U << 31)
static u32 wasm_places[WASM_REGS];

static int __init wasm_places_make(void)
{
	int i;

	for (i = 0; i < 32; i++)
		wasm_places[i] = i * sizeof(unsigned long);
	wasm_places[32] = ISA(f);
	wasm_places[33] = ISA(fcsr);
	wasm_places[34] = ISA(vregs);
	wasm_places[35] = ISA(vstart);
	wasm_places[36] = ISA(vl);
	wasm_places[37] = ISA(vtype);
	wasm_places[38] = ISA(vcsr);
	return 0;
}
early_initcall(wasm_places_make);
#undef ISA

/* both of task t's blocks (its pt_regs, its struct wasm_isa_thread), for the engine */
#define WASM_BLOCKS(t)	__pa(task_pt_regs(t)), __pa(&(t)->thread.isa)

/* the task whose units each CPU's processor has (NULL: none's; the task's block is the truth) */
static struct task_struct *wasm_fpu_owner[NR_CPUS];

/* task t's units' state as its program left it (t is current, or not running: then it is already) */
void wasm_fpu_sync(struct task_struct *t)
{
	unsigned int cpu = wasm_get_cpu();

	if (t == current && wasm_fpu_owner[cpu] == t && !t->thread.isa.fpu_changed)
		tm_vcpu_store_fpu(WASM_BLOCKS(t));
}

/* the kernel wrote task t's units' state: its program gets it at its next run */
void wasm_fpu_changed(struct task_struct *t)
{
	t->thread.isa.fpu_changed = true;
}

/* a task leaves this CPU: its units' state goes to its block (arch/wasm/kernel/process.c's __switch_to) */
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
static unsigned long wasm_last_pgd[NR_CPUS];

/* a restored machine: the processors are made again (arch/wasm/kernel/park.c) */
void wasm_isa_forget_cpus(void)
{
	memset(wasm_last_pgd, 0, sizeof(wasm_last_pgd));
	memset(wasm_fpu_owner, 0, sizeof(wasm_fpu_owner));
}

/* whether CPU `cpu`'s processor may keep translations of `mm` (arch/wasm/mm/tlb.c) */
bool wasm_runs_mm(unsigned int cpu, struct mm_struct *mm)
{
	return READ_ONCE(wasm_last_pgd[cpu]) == __pa(mm->pgd);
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
 * The CSRs riscv's Linux gives U-mode: sstatus with the floating-point unit
 * on (FS Initial; the vector unit off, VS), senvcfg with CBO.ZERO, CLEAN and
 * FLUSH allowed (as riscv with Zicboz and Zicbom: CBZE, CBCFE), scounteren
 * with the time only (TM, as riscv_pmu_sbi without perf_user_access).
 */
#define SR_FS_INITIAL	(1UL << 13)
#define ENVCFG_CBCFE	(1UL << 6)
#define ENVCFG_CBZE	(1UL << 7)
#define SCOUNTEREN_TM	(1UL << 1)
/* satp: Sv48, ASID 0 */
#define SATP_SV48	(9UL << 60)

/* this CPU's processor, made on its thread at its first program, at U-mode */
static void wasm_vcpu_make(unsigned int cpu)
{
	u64 controls[] = { SR_FS_INITIAL, ENVCFG_CBZE | ENVCFG_CBCFE, SCOUNTEREN_TM };

	if (!tm_vcpu_make_user(cpu, __pa(controls), __pa(wasm_places)))
		panic("wasm: the engine took no processor %u", cpu);
	wasm_vcpu_made[cpu] = true;
}

/* the units as a new program finds them: every register 0 (as riscv's fstate_off, riscv_v_vstate_off) */
void wasm_isa_fpu_init(struct task_struct *t)
{
	struct wasm_isa_thread *i = &t->thread.isa;

	wasm_fpu_changed(t);
	memset(i->f, 0, sizeof(i->f));
	i->fcsr = 0;
	memset(i->vregs, 0, sizeof(i->vregs));
	i->vstart = 0;
	i->vl = 0;
	/* (vill: no vector configuration) */
	i->vtype = 1UL << 63;
	i->vcsr = 0;
}

/* a new program (exec) */
void wasm_isa_new_state(struct task_struct *p)
{
	wasm_isa_fpu_init(p);
}

void wasm_isa_enter_user(struct pt_regs *regs, struct wasm_user_event *event)
{
	unsigned int cpu = wasm_get_cpu();
	unsigned long pgd = __pa(current->mm->pgd);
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
	if (pgd != wasm_last_pgd[cpu]) {
		cpumask_set_cpu(cpu, mm_cpumask(current->mm));
		tm_vcpu_set_pgd(SATP_SV48 | pgd >> PAGE_SHIFT);
		WRITE_ONCE(wasm_last_pgd[cpu], pgd);
	}

	/* (the units' state from the block only if the processor does not have the task's own) */
	load_fpu = wasm_fpu_owner[cpu] != current || current->thread.isa.fpu_changed;
	wasm_fpu_owner[cpu] = current;
	current->thread.isa.fpu_changed = false;
	code = tm_vcpu_run_regs(WASM_BLOCKS(current), load_fpu);

	*event = (struct wasm_user_event) { .kind = WASM_USER_INTERRUPT };
	switch (code) {
	case TM_EXIT_EXCEPTION: {
		/* an exception to S-mode: its scause and stval (a system call: ECALL's, the PC at the ECALL) */
		u32 cause = get32(sh + TM_SHARED_EXC_VECTOR);

		event->kind = cause == EXC_SYSCALL ? WASM_USER_SYSCALL : WASM_USER_EXCEPTION;
		event->vector = cause;
		event->code = get64(sh + TM_SHARED_EXC_CODE);
		event->addr = get64(sh + TM_SHARED_EXC_ADDR);
		break;
	}
	case TM_EXIT_UNSUPPORTED: {
		u32 len = min_t(u32, get32(sh + TM_SHARED_TEXT_LEN),
				TM_SHARED_STATE - TM_SHARED_TEXT);

		/* an instruction the engine does not have: the program's, as an illegal one */
		pr_warn_ratelimited("wasm: %s[%d]: the engine does not have this: %.*s\n",
				    current->comm, task_pid_nr(current), (int)len,
				    sh + TM_SHARED_TEXT);
		event->kind = WASM_USER_EXCEPTION;
		event->vector = EXC_INST_ILLEGAL;
		event->code = 0;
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
