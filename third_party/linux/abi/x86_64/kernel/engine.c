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
#include <linux/sched/task_stack.h>
#include <linux/sched/signal.h>
#include <linux/stddef.h>
#include <linux/string.h>
#include <asm/desc.h>
#include <asm/engine.h>
#include <asm/pgtable.h>
#include <asm/irq.h>
#include <asm/traps-isa.h>
#include <asm/wasm.h>

/*
 * The engine's (crates/engine/wasm): the CPU's own CPUID leaves, a processor
 * for an operating system outside it, a run on a task's registers where the
 * kernel keeps them, its FPU's registers given back, another address space
 */
WASM_ENGINE(tm_cpu_cpuid) void tm_cpu_cpuid(u32 leaf, u32 subleaf, u64 at);
WASM_ENGINE(tm_vcpu_make_user) u32 tm_vcpu_make_user(u32 k, u64 controls, u64 places);
WASM_ENGINE(tm_vcpu_run_regs) u32 tm_vcpu_run_regs(u64 first, u64 second, u32 load_fpu);
WASM_ENGINE(tm_vcpu_store_fpu) void tm_vcpu_store_fpu(u64 first, u64 second);
WASM_ENGINE(tm_vcpu_set_pgd) void tm_vcpu_set_pgd(u64 cr3);

/*
 * Where a task's registers are, in the engine's order of x86-64's registers
 * (tm_cpu_x86_64::user::reg): RAX..R15 in encoding order, RIP, RFLAGS, the
 * selectors of CS, SS, DS, ES, FS and GS, FS's and GS's bases, the FXSAVE
 * image. The first block is the task's pt_regs, the second (bit 31) its
 * struct wasm_isa_thread.
 */
#define PT(f)	((u32)offsetof(struct pt_regs, f))
#define ISA(f)	((u32)offsetof(struct wasm_isa_thread, f) | 1U << 31)
static const u32 wasm_places[] = {
	PT(ax), PT(cx), PT(dx), PT(bx), PT(sp), PT(bp), PT(si), PT(di),
	PT(r8), PT(r9), PT(r10), PT(r11), PT(r12), PT(r13), PT(r14), PT(r15),
	PT(ip), PT(flags), PT(cs), PT(ss),
	ISA(ds), ISA(es), ISA(fsindex), ISA(gsindex),
	ISA(fs_base), ISA(gs_base), ISA(fxsave),
};
#undef PT
#undef ISA

/* x86's control registers' bits, as arch/x86/include/uapi/asm/processor-flags.h and msr-index.h name them */
#define X86_CR0_PE		(1UL << 0)
#define X86_CR0_MP		(1UL << 1)
#define X86_CR0_ET		(1UL << 4)
#define X86_CR0_NE		(1UL << 5)
#define X86_CR0_WP		(1UL << 16)
#define X86_CR0_AM		(1UL << 18)
#define X86_CR0_PG		(1UL << 31)
#define X86_CR4_PAE		(1UL << 5)
#define X86_CR4_PGE		(1UL << 7)
#define X86_CR4_OSFXSR		(1UL << 9)
#define X86_CR4_OSXMMEXCPT	(1UL << 10)
#define EFER_SCE		(1UL << 0)
#define EFER_LME		(1UL << 8)
#define EFER_LMA		(1UL << 10)
#define EFER_NX			(1UL << 11)

/* both of task t's blocks (its pt_regs, its struct wasm_isa_thread), for the engine */
#define WASM_BLOCKS(t)	__pa(task_pt_regs(t)), __pa(&(t)->thread.isa)

/* the task whose FPU each CPU's processor has (NULL: none's; fxsave is the truth) */
static struct task_struct *wasm_fpu_owner[NR_CPUS];

/* task t's fxsave as its program left it (t is current, or not running: then it is already) */
void wasm_fpu_sync(struct task_struct *t)
{
	unsigned int cpu = wasm_get_cpu();

	if (t == current && wasm_fpu_owner[cpu] == t && !t->thread.isa.fpu_changed)
		tm_vcpu_store_fpu(WASM_BLOCKS(t));
}

/* the kernel wrote task t's fxsave: its program gets it at its next run */
void wasm_fpu_changed(struct task_struct *t)
{
	t->thread.isa.fpu_changed = true;
}

/* a task leaves this CPU: its FPU goes to its fxsave (arch/wasm/kernel/process.c's __switch_to) */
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
static unsigned long wasm_last_cr3[NR_CPUS];

/* a restored machine: the processors are made again (arch/wasm/kernel/park.c) */
void wasm_isa_forget_cpus(void)
{
	memset(wasm_last_cr3, 0, sizeof(wasm_last_cr3));
	memset(wasm_fpu_owner, 0, sizeof(wasm_fpu_owner));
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

/*
 * Each CPU's GDT, as Linux's on x86-64 (arch/x86/kernel/cpu/common.c's
 * gdt_page): its user segments, the TLS of the task it runs (as load_TLS),
 * and the one getcpu's LSL reads (CPUNODE: the CPU's number). Mapped for the
 * kernel only in every address space at WASM_GDT_AREA + cpu * PAGE_SIZE
 * (wasm_isa_pgd_init); every descriptor is accessed already, so the engine
 * writes none.
 */
static u64 wasm_gdt[NR_CPUS][PTRS_PER_PTE] __page_aligned_bss;
static pud_t wasm_gdt_pud[PTRS_PER_PUD] __page_aligned_bss;
static pmd_t wasm_gdt_pmd[PTRS_PER_PMD] __page_aligned_bss;
static pte_t wasm_gdt_pte[PTRS_PER_PTE] __page_aligned_bss;

static int __init wasm_gdt_init(void)
{
	unsigned long a = WASM_GDT_AREA;
	unsigned int cpu;

	BUILD_BUG_ON(NR_CPUS > PTRS_PER_PTE);
	for (cpu = 0; cpu < NR_CPUS; cpu++) {
		u64 *g = wasm_gdt[cpu];

		g[GDT_ENTRY_KERNEL32_CS] = 0x00cf9b000000ffffULL;
		g[GDT_ENTRY_KERNEL_CS] = 0x00af9b000000ffffULL;
		g[GDT_ENTRY_KERNEL_DS] = 0x00cf93000000ffffULL;
		g[GDT_ENTRY_DEFAULT_USER32_CS] = 0x00cffb000000ffffULL;
		g[GDT_ENTRY_DEFAULT_USER_DS] = 0x00cff3000000ffffULL;
		g[GDT_ENTRY_DEFAULT_USER_CS] = 0x00affb000000ffffULL;
		/* (read-only data, DPL 3, 32-bit: its limit the CPU's number, node 0) */
		g[GDT_ENTRY_CPUNODE] = (u64)(cpu & 0xffff) | 0xf5ULL << 40 |
				       (0x40ULL | ((cpu >> 16) & 0xf)) << 48;
		set_pte(&wasm_gdt_pte[cpu],
			__pte(__pa(g) | _PAGE_PRESENT | _PAGE_RW | _PAGE_ACCESSED |
			      _PAGE_DIRTY | _PAGE_GLOBAL | _PAGE_NX));
	}
	set_pmd(&wasm_gdt_pmd[pmd_index(a)], __pmd(wasm_table_entry(__pa(wasm_gdt_pte))));
	set_pud(&wasm_gdt_pud[pud_index(a)], __pud(wasm_table_entry(__pa(wasm_gdt_pmd))));
	set_pgd(&swapper_pg_dir[pgd_index(a)], __pgd(wasm_table_entry(__pa(wasm_gdt_pud))));
	return 0;
}
early_initcall(wasm_gdt_init);

void wasm_isa_pgd_init(pgd_t *pgd)
{
	pgd[pgd_index(WASM_GDT_AREA)] = swapper_pg_dir[pgd_index(WASM_GDT_AREA)];
}

#ifdef CONFIG_IA32_EMULATION
/* a selector of the task's TLS: its descriptor (0: another) */
static u64 wasm_tls_of(struct wasm_isa_thread *t, u16 sel)
{
	unsigned int idx = sel >> 3;

	if ((sel & 4) || idx < GDT_ENTRY_TLS_MIN || idx > GDT_ENTRY_TLS_MAX)
		return 0;
	return t->tls_array[idx - GDT_ENTRY_TLS_MIN];
}

/*
 * The task's TLS in this CPU's GDT, and the bases of its FS and GS where
 * their selectors are its TLS's (as x86 loads them again at a switch, and
 * set_thread_area for the task that runs)
 */
static void wasm_load_tls(unsigned int cpu, struct wasm_isa_thread *t)
{
	u64 d;

	memcpy(&wasm_gdt[cpu][GDT_ENTRY_TLS_MIN], t->tls_array, sizeof(t->tls_array));
	d = wasm_tls_of(t, t->fsindex);
	if (d)
		t->fs_base = wasm_desc_base(d);
	d = wasm_tls_of(t, t->gsindex);
	if (d)
		t->gs_base = wasm_desc_base(d);
}
#endif

/*
 * This CPU's processor, made on its thread at its first program, in 64-bit
 * user mode, with the control registers Linux sets on x86-64 that the model
 * allows (protection, paging, write protection, alignment checks; PAE,
 * global pages, FXSAVE and SSE's exceptions; system calls, long mode,
 * no-execute), STAR as syscall_init writes it (user code's selectors:
 * __USER32_CS, and from it __USER_DS and __USER_CS, as SYSRET makes them),
 * this CPU's GDT, and where the tasks' registers are (wasm_places).
 */
static void wasm_vcpu_make(unsigned int cpu)
{
	u64 controls[] = {
		X86_CR0_PE | X86_CR0_MP | X86_CR0_ET | X86_CR0_NE | X86_CR0_WP |
			X86_CR0_AM | X86_CR0_PG,
		X86_CR4_PAE | X86_CR4_PGE | X86_CR4_OSFXSR | X86_CR4_OSXMMEXCPT,
		EFER_SCE | EFER_LME | EFER_LMA | EFER_NX,
		(u64)__USER32_CS << 48 | (u64)(GDT_ENTRY_KERNEL_CS * 8) << 32,
		WASM_GDT_AREA + cpu * PAGE_SIZE,
		GDT_ENTRIES * 8 - 1,
	};

	if (!tm_vcpu_make_user(cpu, __pa(controls), __pa(wasm_places)))
		panic("wasm: the engine took no processor %u", cpu);
	wasm_vcpu_made[cpu] = true;
}

/* the FPU and SSE as after FNINIT, with MXCSR's reset value */
void wasm_isa_fpu_init(struct task_struct *t)
{
	u8 *x = t->thread.isa.fxsave;

	wasm_fpu_changed(t);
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
	bool load_fpu;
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

#ifdef CONFIG_IA32_EMULATION
	wasm_load_tls(cpu, &current->thread.isa);
#endif
	/* (the FPU's state from fxsave only if the processor does not have the task's own) */
	load_fpu = wasm_fpu_owner[cpu] != current || current->thread.isa.fpu_changed;
	wasm_fpu_owner[cpu] = current;
	current->thread.isa.fpu_changed = false;
	code = tm_vcpu_run_regs(WASM_BLOCKS(current), load_fpu);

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
		/*
		 * stopped: a kick (an interrupt may wait), or the page has
		 * modules for this thread (the engine stops for them only so)
		 */
		if (tm_vcpu_inbox())
			wasm_host_take_sent();
		break;
	}
}
