// SPDX-License-Identifier: GPL-2.0-only
/*
 * x86-64's programs on the engine: it runs a task's program on the task's own
 * registers, in place (its pt_regs, and its FS and GS bases with the FPU's
 * state: struct wasm_isa_thread), until the program stops, as unkernel's
 * kw_run() does on its kw_regs. The engine keeps no task's state between
 * runs; this CPU's processor keeps what it knows of the address space it ran
 * last, which changes with tm_vcpu_set_pgd().
 */
#include <linux/mm.h>
#include <linux/printk.h>
#include <linux/sched.h>
#include <linux/sched/signal.h>
#include <linux/stddef.h>
#include <linux/string.h>
#include <asm/engine.h>
#include <asm/irq.h>
#include <asm/traps-isa.h>
#include <asm/wasm.h>

/*
 * x86's: the CPU's own CPUID leaves, a processor in 64-bit user mode, a run
 * on a task's register blocks, another address space (crates/engine/wasm)
 */
WASM_ENGINE(tm_cpu_cpuid) void tm_cpu_cpuid(u32 leaf, u32 subleaf, u64 at);
WASM_ENGINE(tm_cpu_user_state) u32 tm_cpu_user_state(u32 k);
WASM_ENGINE(tm_vcpu_run_regs) u32 tm_vcpu_run_regs(u64 pt, u64 ext);
WASM_ENGINE(tm_vcpu_set_pgd) void tm_vcpu_set_pgd(u64 cr3);

/* (the engine's layout of the blocks: x86's pt_regs, 21 words, and the second) */
static_assert(sizeof(struct pt_regs) == 21 * 8);
static_assert(offsetof(struct wasm_isa_thread, fs_base) == 0);
static_assert(offsetof(struct wasm_isa_thread, gs_base) == 8);
static_assert(offsetof(struct wasm_isa_thread, fxsave) == 16);

/* the page tables each CPU's processor ran with last (0: none yet) */
static unsigned long wasm_last_cr3[NR_CPUS];

/* a restored machine: the processors are made again (arch/wasm/kernel/park.c) */
void wasm_isa_forget_cpus(void)
{
	memset(wasm_last_cr3, 0, sizeof(wasm_last_cr3));
}

/* whether CPU `cpu`'s processor may keep translations of `mm` (arch/wasm/mm/tlb.c) */
bool wasm_runs_mm(unsigned int cpu, struct mm_struct *mm)
{
	return READ_ONCE(wasm_last_cr3[cpu]) == __pa(mm->pgd);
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

/* this CPU's processor, made on its thread at its first program, in 64-bit user mode */
static void wasm_vcpu_make(unsigned int cpu)
{
	if (!tm_vcpu_make(cpu, tm_cpu_user_state(cpu)))
		panic("wasm: the engine took no processor %u", cpu);
	wasm_vcpu_made[cpu] = true;
}

/* the FPU and SSE as after FNINIT, with MXCSR's reset value */
void wasm_isa_fpu_init(struct task_struct *t)
{
	u8 *x = t->thread.isa.fxsave;

	memset(x, 0, sizeof(t->thread.isa.fxsave));
	x[0] = 0x7f;
	x[1] = 0x03;
	x[24] = 0x80;
	x[25] = 0x1f;
}

/* a new program (exec) */
void wasm_isa_new_state(struct task_struct *p)
{
	wasm_isa_fpu_init(p);
}

void wasm_isa_enter_user(struct pt_regs *regs, struct wasm_user_event *event)
{
	unsigned int cpu = wasm_get_cpu();
	unsigned long cr3 = __pa(current->mm->pgd);
	u8 *sh;
	u32 code;

	if (!wasm_vcpu_made[cpu])
		wasm_vcpu_make(cpu);
	sh = wasm_engine_shared(cpu);
	/*
	 * Another address space than at the last entry: the processor drops
	 * what it knows of the last one. (The same one: it keeps it. The kernel
	 * told it of every change, mm/tlb.c; page tables freed and made again
	 * at the same place were flushed when they went.)
	 */
	if (cr3 != wasm_last_cr3[cpu]) {
		/* (other CPUs' changes of these page tables are told to this one from now on: mm/tlb.c) */
		cpumask_set_cpu(cpu, mm_cpumask(current->mm));
		tm_vcpu_set_pgd(cr3);
		WRITE_ONCE(wasm_last_cr3[cpu], cr3);
	}

	code = tm_vcpu_run_regs(__pa(regs), __pa(&current->thread.isa));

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
