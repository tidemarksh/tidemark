/* SPDX-License-Identifier: GPL-2.0-only */
/* AArch64's exception classes (ESR_ELx.EC) and fault status codes a program meets (arch/arm64/include/asm/esr.h). */
#ifndef _ASM_WASM_AARCH64_TRAPS_ISA_H
#define _ASM_WASM_AARCH64_TRAPS_ISA_H

#define ESR_ELx_EC_SHIFT	26
#define ESR_ELx_EC(esr)		(((esr) >> ESR_ELx_EC_SHIFT) & 0x3f)
#define ESR_ELx_EC_UNKNOWN	0x00
#define ESR_ELx_EC_WFx		0x01
#define ESR_ELx_EC_FP_ASIMD	0x07
#define ESR_ELx_EC_ILL		0x0e
#define ESR_ELx_EC_SVC64	0x15
#define ESR_ELx_EC_SYS64	0x18
#define ESR_ELx_EC_IABT_LOW	0x20
#define ESR_ELx_EC_PC_ALIGN	0x22
#define ESR_ELx_EC_DABT_LOW	0x24
#define ESR_ELx_EC_SP_ALIGN	0x26
#define ESR_ELx_EC_FP_EXC64	0x2c
#define ESR_ELx_EC_BRK64	0x3c

/* a data or instruction abort's ISS: the fault status code, write not read, cache maintenance */
#define ESR_ELx_FSC(esr)	((esr) & 0x3f)
#define ESR_ELx_WNR		(1UL << 6)
#define ESR_ELx_CM		(1UL << 8)
#define ESR_ELx_FSC_TYPE(fsc)	((fsc) & 0x3c)
#define ESR_ELx_FSC_ADDRSZ	0x00
#define ESR_ELx_FSC_FAULT	0x04	/* translation */
#define ESR_ELx_FSC_ACCESS	0x08	/* access flag */
#define ESR_ELx_FSC_PERM	0x0c	/* permission */
#define ESR_ELx_FSC_ALIGN	0x21

#endif
