// The comparison harness's fixed code (see probe.c). Linux riscv64 at U-mode, no C library.
//
// The code page at CODE is: the prologue, the test's instructions, an EBREAK. The prologue runs with a0 at the block
// of the test's registers (probe.c's `struct block`) and leaves every register as the test asks; the EBREAK's
// SIGTRAP hands them to the handler, which sends execution to `recover`.

	.option norvc
	.text
	.global _start
_start:
	li s0, 0
	call main
	li a7, 93            // exit
	ecall

// enter(block): run the code page with the registers of `block`
	.global enter
enter:
	la t0, save
	sd sp, 0(t0)
	sd s0, 8(t0)
	sd s1, 16(t0)
	sd s2, 24(t0)
	sd s3, 32(t0)
	sd s4, 40(t0)
	sd s5, 48(t0)
	sd s6, 56(t0)
	sd s7, 64(t0)
	sd s8, 72(t0)
	sd s9, 80(t0)
	sd s10, 88(t0)
	sd s11, 96(t0)
	sd ra, 104(t0)
	sd gp, 112(t0)
	sd tp, 120(t0)
	li t0, 0x70000000
	jr t0

// where the signal handler sends a case (with sp as `enter` found it)
	.global recover
recover:
	la t0, save
	ld s0, 8(t0)
	ld s1, 16(t0)
	ld s2, 24(t0)
	ld s3, 32(t0)
	ld s4, 40(t0)
	ld s5, 48(t0)
	ld s6, 56(t0)
	ld s7, 64(t0)
	ld s8, 72(t0)
	ld s9, 80(t0)
	ld s10, 88(t0)
	ld s11, 96(t0)
	ld ra, 104(t0)
	ld gp, 112(t0)
	ld tp, 120(t0)
	ret

// copied to CODE
	.global prologue_start
	.global prologue_end
prologue_start:
	.option push
	.option arch, +v
	// (a case that faulted in the middle of a vector access left vstart there)
	csrwi vstart, 0
	addi t0, a0, 520
	vl8re8.v v0, (t0)
	addi t0, a0, 648
	vl8re8.v v8, (t0)
	addi t0, a0, 776
	vl8re8.v v16, (t0)
	addi t0, a0, 904
	vl8re8.v v24, (t0)
	ld t0, 1032(a0)
	ld t1, 1040(a0)
	vsetvl x0, t0, t1
	ld t0, 1048(a0)
	csrw vcsr, t0
	.option pop
	ld t0, 512(a0)
	fscsr t0
	fld f0, 256(a0)
	fld f1, 264(a0)
	fld f2, 272(a0)
	fld f3, 280(a0)
	fld f4, 288(a0)
	fld f5, 296(a0)
	fld f6, 304(a0)
	fld f7, 312(a0)
	fld f8, 320(a0)
	fld f9, 328(a0)
	fld f10, 336(a0)
	fld f11, 344(a0)
	fld f12, 352(a0)
	fld f13, 360(a0)
	fld f14, 368(a0)
	fld f15, 376(a0)
	fld f16, 384(a0)
	fld f17, 392(a0)
	fld f18, 400(a0)
	fld f19, 408(a0)
	fld f20, 416(a0)
	fld f21, 424(a0)
	fld f22, 432(a0)
	fld f23, 440(a0)
	fld f24, 448(a0)
	fld f25, 456(a0)
	fld f26, 464(a0)
	fld f27, 472(a0)
	fld f28, 480(a0)
	fld f29, 488(a0)
	fld f30, 496(a0)
	fld f31, 504(a0)
	ld x1, 8(a0)
	ld x2, 16(a0)
	ld x3, 24(a0)
	ld x4, 32(a0)
	ld x5, 40(a0)
	ld x6, 48(a0)
	ld x7, 56(a0)
	ld x8, 64(a0)
	ld x9, 72(a0)
	ld x11, 88(a0)
	ld x12, 96(a0)
	ld x13, 104(a0)
	ld x14, 112(a0)
	ld x15, 120(a0)
	ld x16, 128(a0)
	ld x17, 136(a0)
	ld x18, 144(a0)
	ld x19, 152(a0)
	ld x20, 160(a0)
	ld x21, 168(a0)
	ld x22, 176(a0)
	ld x23, 184(a0)
	ld x24, 192(a0)
	ld x25, 200(a0)
	ld x26, 208(a0)
	ld x27, 216(a0)
	ld x28, 224(a0)
	ld x29, 232(a0)
	ld x30, 240(a0)
	ld x31, 248(a0)
	ld x10, 80(a0)
prologue_end:
