// The comparison harness's fixed code (see probe.c). Linux arm64 at EL0, no C library.
//
// The code page at CODE is: the test's X30 (8 bytes), the prologue, the test's instructions, the stub and its
// literals. The prologue runs with SP at the block of the test's registers (probe.c's `struct block`) and leaves
// every register as the test asks; the stub saves them into `out` and returns to `enter`'s caller.

	.text
	.global _start
_start:
	mov x29, #0
	bl main
	mov x8, #93          // exit
	svc #0

// enter(block): run the code page with the registers of `block`
	.global enter
enter:
	adrp x9, save
	add x9, x9, :lo12:save
	mov x10, sp
	str x10, [x9]
	stp x19, x20, [x9, #8]
	stp x21, x22, [x9, #24]
	stp x23, x24, [x9, #40]
	stp x25, x26, [x9, #56]
	stp x27, x28, [x9, #72]
	stp x29, x30, [x9, #88]
	mov sp, x0
	movz x9, #0x7000, lsl #16
	add x9, x9, #8
	br x9

// where the signal handler sends a test that faulted
	.global recover
recover:
	adrp x9, save
	add x9, x9, :lo12:save
	ldr x10, [x9]
	mov sp, x10
	ldp x19, x20, [x9, #8]
	ldp x21, x22, [x9, #24]
	ldp x23, x24, [x9, #40]
	ldp x25, x26, [x9, #56]
	ldp x27, x28, [x9, #72]
	ldp x29, x30, [x9, #88]
	ret

	.global restorer
restorer:
	mov x8, #139         // rt_sigreturn
	svc #0

// copied to CODE + 8: the test's X30 is at CODE (8 bytes before)
	.global prologue_start
	.global prologue_end
prologue_start:
	ldr x0, [sp, #256]
	msr nzcv, x0
	ldr x0, [sp, #264]
	msr fpcr, x0
	ldr x0, [sp, #272]
	msr fpsr, x0
	ldp q0, q1, [sp, #288]
	ldp q2, q3, [sp, #320]
	ldp q4, q5, [sp, #352]
	ldp q6, q7, [sp, #384]
	ldp q8, q9, [sp, #416]
	ldp q10, q11, [sp, #448]
	ldp q12, q13, [sp, #480]
	ldp q14, q15, [sp, #512]
	ldp q16, q17, [sp, #544]
	ldp q18, q19, [sp, #576]
	ldp q20, q21, [sp, #608]
	ldp q22, q23, [sp, #640]
	ldp q24, q25, [sp, #672]
	ldp q26, q27, [sp, #704]
	ldp q28, q29, [sp, #736]
	ldp q30, q31, [sp, #768]
	ldp x0, x1, [sp, #0]
	ldp x2, x3, [sp, #16]
	ldp x4, x5, [sp, #32]
	ldp x6, x7, [sp, #48]
	ldp x8, x9, [sp, #64]
	ldp x10, x11, [sp, #80]
	ldp x12, x13, [sp, #96]
	ldp x14, x15, [sp, #112]
	ldp x16, x17, [sp, #128]
	ldp x18, x19, [sp, #144]
	ldp x20, x21, [sp, #160]
	ldp x22, x23, [sp, #176]
	ldp x24, x25, [sp, #192]
	ldp x26, x27, [sp, #208]
	ldp x28, x29, [sp, #224]
	ldr x30, [sp, #240]
	mov sp, x30
	ldr x30, prologue_start - 8
prologue_end:

// copied right after the test's instructions, with its literals
	.global stub_start
	.global stub_end
stub_start:
	msr tpidr_el0, x0
	ldr x0, lit_out
	stp x1, x2, [x0, #8]
	stp x3, x4, [x0, #24]
	stp x5, x6, [x0, #40]
	stp x7, x8, [x0, #56]
	stp x9, x10, [x0, #72]
	stp x11, x12, [x0, #88]
	stp x13, x14, [x0, #104]
	stp x15, x16, [x0, #120]
	stp x17, x18, [x0, #136]
	stp x19, x20, [x0, #152]
	stp x21, x22, [x0, #168]
	stp x23, x24, [x0, #184]
	stp x25, x26, [x0, #200]
	stp x27, x28, [x0, #216]
	stp x29, x30, [x0, #232]
	mrs x1, tpidr_el0
	str x1, [x0]
	mrs x1, nzcv
	str x1, [x0, #248]
	mov x1, sp
	str x1, [x0, #256]
	mrs x1, fpcr
	str x1, [x0, #264]
	mrs x1, fpsr
	str x1, [x0, #272]
	stp q0, q1, [x0, #288]
	stp q2, q3, [x0, #320]
	stp q4, q5, [x0, #352]
	stp q6, q7, [x0, #384]
	stp q8, q9, [x0, #416]
	stp q10, q11, [x0, #448]
	stp q12, q13, [x0, #480]
	stp q14, q15, [x0, #512]
	stp q16, q17, [x0, #544]
	stp q18, q19, [x0, #576]
	stp q20, q21, [x0, #608]
	stp q22, q23, [x0, #640]
	stp q24, q25, [x0, #672]
	stp q26, q27, [x0, #704]
	stp q28, q29, [x0, #736]
	stp q30, q31, [x0, #768]
	ldr x1, lit_save
	ldr x2, [x1]
	mov sp, x2
	ldp x19, x20, [x1, #8]
	ldp x21, x22, [x1, #24]
	ldp x23, x24, [x1, #40]
	ldp x25, x26, [x1, #56]
	ldp x27, x28, [x1, #72]
	ldp x29, x30, [x1, #88]
	ret
	.balign 8
lit_out:
	.quad out
lit_save:
	.quad save
stub_end:
