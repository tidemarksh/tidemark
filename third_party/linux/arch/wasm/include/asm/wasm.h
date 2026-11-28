/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * What the kernel asks of the page that runs it (imports of the module
 * "host"), and what belongs to one CPU (kernel/cpu.S: wasm globals, one set
 * for each CPU's instance of the kernel).
 */
#ifndef _ASM_WASM_WASM_H
#define _ASM_WASM_WASM_H

#include <linux/types.h>

#define WASM_HOST(name) __attribute__((import_module("host"), import_name(#name)))

/* text for the console (the boot console, before any device's) */
WASM_HOST(console_write) void wasm_host_console_write(const char *s, size_t n);
/* nanoseconds of a monotonic clock */
WASM_HOST(time_ns) u64 wasm_host_time_ns(void);
/* the machine stops (0: power off, 1: halt, 2: restart); does not return */
WASM_HOST(stop) void wasm_host_stop(int how);
/* the wasm stack of the calling task, with its functions' names, to the console */
WASM_HOST(stack_trace) void wasm_host_stack_trace(void);
/*
 * Switch this CPU from task prev to task next (JavaScript Promise Integration
 * suspends prev's wasm stack); returns, on prev's stack, when a switch comes
 * back to prev, with the task this CPU ran last.
 */
WASM_HOST(switch_task) struct task_struct *wasm_host_switch_task(
	struct task_struct *prev, struct task_struct *next);
/*
 * The task goes to user mode with these registers: the engine runs it from
 * here (not yet: the page stops the machine and shows the registers)
 */
WASM_HOST(enter_user) void wasm_host_enter_user(struct pt_regs *regs);

/*
 * The size of the guest's memory and where the initramfs is in it, before
 * start_kernel (kernel/setup.c)
 */
void wasm_set_boot(u64 memory, u64 initrd_at, u64 initrd_size);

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
