/* SPDX-License-Identifier: GPL-2.0-only */
#ifndef _ASM_WASM_CURRENT_H
#define _ASM_WASM_CURRENT_H

#ifndef __ASSEMBLY__

struct task_struct;

/*
 * The task this CPU runs: a wasm global of the CPU's instance of the kernel
 * (kernel/cpu.S), set by the task switch.
 */
struct task_struct *wasm_get_current(void);
void wasm_set_current(struct task_struct *task);

#define get_current()	wasm_get_current()
#define current		get_current()

#endif /* !__ASSEMBLY__ */

#endif
