// SPDX-License-Identifier: GPL-2.0-only
/*
 * A task in user mode: its program runs (the engine, on this CPU's thread)
 * until a system call, an exception or an interrupt stops it, which the kernel
 * then takes as an architecture's entry from user mode does, and goes back.
 */
#include <linux/sched.h>
#include <asm/irq.h>
#include <asm/processor.h>
#include <asm/syscall.h>
#include <asm/wasm.h>

void __noreturn wasm_user_loop(struct pt_regs *regs)
{
	struct wasm_user_event event;

	for (;;) {
		wasm_isa_enter_user(regs, &event);
		/* the kernel is entered with interrupts off, as x86's syscall and gates do */
		wasm_set_irq_flags(ARCH_IRQ_DISABLED);
		switch (event.kind) {
		case WASM_USER_SYSCALL:
			wasm_isa_syscall(regs);
			break;
		case WASM_USER_EXCEPTION:
			/* (not a system call: nothing to restart) */
			syscall_set_nr(current, regs, -1);
			wasm_isa_exception(regs, event.vector, event.code,
					   event.addr);
			break;
		case WASM_USER_INTERRUPT:
			syscall_set_nr(current, regs, -1);
			wasm_take_interrupts(regs);
			break;
		default:
			panic("wasm: the program stopped for no known reason (%u)",
			      event.kind);
		}
	}
}
