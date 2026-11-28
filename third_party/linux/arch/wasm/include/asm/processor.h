/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_PROCESSOR_H
#define _ASM_WASM_PROCESSOR_H

#include <asm/ptrace.h>

#ifndef __ASSEMBLY__

#include <linux/compiler.h>

struct task_struct;

/* the user address space: the instruction set's (asm/user-regs.h) */
/* (a 32-bit program's ends at 4 GiB, as x86's: TIF_ADDR32) */
#ifdef TASK_SIZE_32
#define TASK_SIZE		(test_thread_flag(TIF_ADDR32) ? TASK_SIZE_32 : TASK_SIZE_MAX)
#define TASK_SIZE_OF(tsk)	(test_tsk_thread_flag(tsk, TIF_ADDR32) ? TASK_SIZE_32 : TASK_SIZE_MAX)
#else
#define TASK_SIZE		TASK_SIZE_MAX
#define TASK_SIZE_OF(tsk)	TASK_SIZE
#endif
#define STACK_TOP		TASK_SIZE
#define STACK_TOP_MAX		TASK_SIZE
#define TASK_UNMAPPED_BASE	PAGE_ALIGN(TASK_SIZE / 3)

#include <asm/thread-isa.h>

/*
 * What a task leaves when it is switched out: C's stack pointer (the wasm
 * global __stack_pointer of its CPU's instance). Its wasm stack is kept by
 * the browser (JavaScript Promise Integration). A kernel thread's function
 * (copy_thread), and what the instruction set keeps beside the registers.
 */
struct thread_struct {
	unsigned long sp;
	int (*fn)(void *);
	void *fn_arg;
	/*
	 * The CPU whose worker holds the task's wasm stack (-1: none yet; it
	 * starts on the CPU that first runs it). A wasm stack cannot leave its
	 * worker: the task stays on that CPU (migrate_disable from its first
	 * run), but a kernel thread waiting at a restart point (restart_fn) may
	 * start again on another CPU on a fresh stack (kernel/process.c).
	 */
	int stack_cpu;
	void (*restart_fn)(void *);
	void *restart_arg;
	/* waits at a park point while the machine is saved (kernel/park.c) */
	bool parked;
	struct wasm_isa_thread isa;
};

#define INIT_THREAD	{ .stack_cpu = 0 }

/* a task leaves the CPU: what the instruction set's processor has of it goes to it (abi/<isa>/kernel/engine.c) */
void wasm_isa_switch_out(struct task_struct *prev);

/* a kernel thread that waits where it may start again on another CPU (kernel/kthread.c) */
void wasm_restart_point(void (*fn)(void *), void *arg);
void wasm_restart_cancel(void);
#define arch_kthread_restart_point(fn, arg)	wasm_restart_point((fn), (arg))
#define arch_kthread_restart_cancel()		wasm_restart_cancel()
/* a kernel thread whose affinity excludes its CPU now starts again in fn(arg) where it may run */
bool wasm_kthread_move(void (*fn)(void *), void *arg);
#define arch_kthread_move(fn, arg)		wasm_kthread_move((fn), (arg))
/* a kernel thread's park point while the machine is saved (kernel/park.c) */
void wasm_park_point(void (*fn)(void *), void *arg);
bool wasm_park_pending(void);
#define arch_kthread_park_point(fn, arg)	wasm_park_point((fn), (arg))
#define arch_kthread_park_pending()		wasm_park_pending()
/* a user task's, on its way to user mode */
struct pt_regs;
void wasm_park_user(struct pt_regs *regs);

#define task_pt_regs(tsk) \
	((struct pt_regs *)(task_stack_page(tsk) + THREAD_SIZE) - 1)
#define KSTK_EIP(tsk)	instruction_pointer(task_pt_regs(tsk))
#define KSTK_ESP(tsk)	user_stack_pointer(task_pt_regs(tsk))

/* a wasm loop needs no hint: the worker runs alone on its thread */
void wasm_cpu_relax(void);
/* (a spinning CPU takes its interrupts: kernel/irq.c) */
static inline void cpu_relax(void)
{
	wasm_cpu_relax();
}

unsigned long __get_wchan(struct task_struct *p);

/* the instruction set's part of a task (arch/wasm-abi/<isa>) */
struct kernel_clone_args;
void wasm_isa_copy_thread(struct task_struct *p, struct pt_regs *regs,
			  const struct pt_regs *parent,
			  const struct kernel_clone_args *args);
void wasm_isa_flush_thread(struct task_struct *p);
/* a new program's processor state (exec) */
void wasm_isa_new_state(struct task_struct *p);
void wasm_isa_show_regs(struct pt_regs *regs);
void wasm_isa_syscall(struct pt_regs *regs);
struct wasm_user_event;
/* run the task's program on the engine from these registers until it stops (they are its registers then) */
void wasm_isa_enter_user(struct pt_regs *regs, struct wasm_user_event *event);
void wasm_isa_exception(struct pt_regs *regs, int vector, long error_code,
			unsigned long addr);

/* the task's program, in user mode, from here on (kernel/entry.c) */
void __noreturn wasm_user_loop(struct pt_regs *regs);

/* the kernel runs on the task's stack only: there are no interrupt stacks */
static inline bool on_thread_stack(void)
{
	return true;
}

#endif /* !__ASSEMBLY__ */

#endif
