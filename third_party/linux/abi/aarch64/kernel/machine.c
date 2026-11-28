// SPDX-License-Identifier: GPL-2.0-only
/*
 * The engine's questions to the machine around AArch64's processors
 * (crates/engine/wasm/src/machine.rs: their names and types, in this order).
 * The machine is the kernel: at EL0 a program reaches no device and no
 * firmware call (the processor faults first); it reads the generic timer's
 * frequency and virtual count (CNTKCTL_EL1 lets it: tm_cpu_aarch64::user),
 * which show the system product's machine's (crates/system/platform/
 * aarch64-virt/src/timer.rs: 62.5 MHz). Its interrupts are the kernel's (the
 * run stops for them): the processor's own lines are low.
 */
#include <linux/math64.h>
#include <linux/printk.h>
#include <linux/string.h>
#include <asm/engine.h>
#include <asm/machine-isa.h>
#include <asm/wasm.h>

#define TM_M(name) __attribute__((export_name(#name)))

#define CNTFRQ		62500000ULL

/* the system registers the machine answers: (op0, op1, CRn, CRm, op2) as MRS encodes them */
#define SYSREG(op0, op1, crn, crm, op2)	\
	((op0) << 14 | (op1) << 11 | (crn) << 7 | (crm) << 3 | (op2))
#define CNTFRQ_EL0	SYSREG(3, 3, 14, 0, 0)
#define CNTPCT_EL0	SYSREG(3, 3, 14, 0, 1)
#define CNTVCT_EL0	SYSREG(3, 3, 14, 0, 2)

static void unreachable_question(const char *what)
{
	pr_warn_once("wasm: the engine asked the machine about %s at EL0\n", what);
}

TM_M(tm_m_mmio_read) u64 tm_m_mmio_read(u64 addr, u32 size)
{
	unreachable_question("device memory");
	return 0;
}

TM_M(tm_m_mmio_write) void tm_m_mmio_write(u64 addr, u32 size, u64 value)
{
	unreachable_question("device memory");
}

/* a register the machine has: its value at this CPU's shared place, and 1 (0: the processor decides) */
TM_M(tm_m_sysreg_read) u32 tm_m_sysreg_read(u32 reg)
{
	u8 *at = wasm_engine_shared(wasm_get_cpu()) + TM_SHARED_CALL;
	u64 v;

	switch (reg) {
	case CNTFRQ_EL0:
		v = CNTFRQ;
		break;
	case CNTPCT_EL0:
	case CNTVCT_EL0:
		/* (the page's clock in the counter's ticks) */
		v = mul_u64_u32_div(wasm_host_time_ns(), CNTFRQ / 1000, 1000000);
		break;
	default:
		return 0;
	}
	memcpy(at, &v, sizeof(v));
	return 1;
}

/* (the timer's registers that EL0 may write are none: CNTKCTL_EL1 lets it read the counter only) */
TM_M(tm_m_sysreg_write) u32 tm_m_sysreg_write(u32 reg, u64 value)
{
	return 0;
}

/* HVC and SMC are undefined at EL0: no firmware call reaches the machine */
TM_M(tm_m_call) u32 tm_m_call(u32 kind, u32 imm)
{
	unreachable_question("a firmware call");
	return 1;
}

TM_M(tm_m_irq_pending) u32 tm_m_irq_pending(void)
{
	return 0;
}

TM_M(tm_m_fiq_pending) u32 tm_m_fiq_pending(void)
{
	return 0;
}
