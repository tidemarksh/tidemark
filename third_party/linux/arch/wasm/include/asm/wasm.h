/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * What the kernel asks of the page that runs it (imports of the module
 * "host"), and what belongs to one CPU (kernel/cpu.S: wasm globals, one set
 * for each CPU's instance of the kernel).
 */
#ifndef _ASM_WASM_WASM_H
#define _ASM_WASM_WASM_H

#include <linux/types.h>

struct pt_regs;
struct task_struct;

#define WASM_HOST(name) __attribute__((import_module("host"), import_name(#name)))

/* text for the console (the boot console, before any device's) */
WASM_HOST(console_write) void wasm_host_console_write(const char *s, size_t n);
/* nanoseconds of a monotonic clock */
WASM_HOST(time_ns) u64 wasm_host_time_ns(void);
/* the wall clock: nanoseconds since 1970 */
WASM_HOST(wall_ns) u64 wasm_host_wall_ns(void);
/* up to n bytes the page's console typed (the number given) */
WASM_HOST(console_read) size_t wasm_host_console_read(char *s, size_t n);
/* the machine stops (0: power off, 1: halt, 2: restart); does not return */
WASM_HOST(stop) void wasm_host_stop(int how);
/* the wasm stack of the calling task, with its functions' names, to the console */
WASM_HOST(stack_trace) void wasm_host_stack_trace(void);
/*
 * Switch this CPU from task prev to task next (JavaScript Promise Integration
 * suspends prev's wasm stack); returns, on prev's stack, when a switch comes
 * back to prev, with the task this CPU ran last. dead: prev has exited, and
 * its stack is never resumed (its task_struct may be another task's later).
 */
WASM_HOST(switch_task) struct task_struct *wasm_host_switch_task(
	struct task_struct *prev, struct task_struct *next, int dead);
/*
 * What stopped the task's program in user mode (kernel/entry.c), which the
 * engine ran (the instruction set's wasm_isa_enter_user).
 */
struct wasm_user_event {
	u32 kind;		/* WASM_USER_* */
	u32 vector;		/* an exception's (the instruction set's number) */
	u64 code;		/* its error code */
	u64 addr;		/* a page fault's address */
};
#define WASM_USER_SYSCALL	1
#define WASM_USER_EXCEPTION	2
#define WASM_USER_INTERRUPT	3

/*
 * The page hands this thread what it has for it (the engine's translated code
 * compiled on other threads: tm_vcpu_inbox), which it can do only outside the
 * modules: this task's wasm stack is suspended meanwhile.
 */
WASM_HOST(take_sent) void wasm_host_take_sent(void);
/* start CPU `cpu` on its idle task: a worker with its own instance (kernel/smp.c) */
WASM_HOST(start_cpu) void wasm_host_start_cpu(unsigned int cpu, struct task_struct *idle);
/* this worker lets go of a task's wasm stack: the task has started again on another CPU */
WASM_HOST(drop_stack) void wasm_host_drop_stack(struct task_struct *task);
/*
 * Save the machine (every task parked, the other CPUs held: kernel/park.c):
 * 0, or why not (the page answers when it saved, or stops the machine
 * there); and the end of a request to save, with its result
 */
WASM_HOST(snapshot) int wasm_host_snapshot(void);
WASM_HOST(saved) void wasm_host_saved(int result);
/* start CPU `cpu` of a restored machine on its idle task */
WASM_HOST(resume_cpu) void wasm_host_resume_cpu(unsigned int cpu, struct task_struct *idle);

/* where the device tree is and the place shared with the engine, before start_kernel (kernel/setup.c) */
void wasm_set_boot(u64 dtb, u64 shared_at);

/* a task that has not run: its C stack, and its first run (kernel/process.c, from kernel/cpu.S) */
unsigned long wasm_task_stack(struct task_struct *p);
void wasm_task_entry(struct task_struct *last);

/* kernel/cpu.S */
struct task_struct *wasm_get_current(void);
void wasm_set_current(struct task_struct *task);
unsigned long wasm_get_irq_flags(void);
void wasm_set_irq_flags(unsigned long flags);
unsigned int wasm_get_cpu(void);
void wasm_set_cpu(unsigned int cpu);
unsigned long wasm_get_stack_pointer(void);
void wasm_set_stack_pointer(unsigned long sp);

#endif
