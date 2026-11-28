/* SPDX-License-Identifier: GPL-2.0-only */
/*
 * The generic entry's hooks (linux/entry-common.h). The engine leaves a user
 * program at a system call, an exception or an interrupt, and the kernel
 * goes back to it through the generic exit. The reschedule on the way there
 * lets the task go (its state is all in pt_regs and task_struct): picked on
 * another CPU, it starts there from its pt_regs (kernel/process.c).
 */
#ifndef _ASM_WASM_ENTRY_COMMON_H
#define _ASM_WASM_ENTRY_COMMON_H

struct pt_regs;
void wasm_exit_to_user_schedule(struct pt_regs *regs);
#define arch_exit_to_user_mode_schedule(regs)	wasm_exit_to_user_schedule(regs)

#endif
