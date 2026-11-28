// SPDX-License-Identifier: GPL-2.0-only
/*
 * x86-64's signal frames, as x86's kernel writes and reads them
 * (arch/x86/kernel/signal.c, signal_64.c): below the stack's red zone (or on
 * the alternate stack), the FPU's and SSE's state as FXSAVE writes it (the
 * processor the engine shows has no XSAVE), then the frame: the return
 * address (the handler's restorer), the ucontext with the registers, the
 * siginfo. The handler starts with the FPU as after FNINIT.
 */
#include <linux/elfcore.h>
#include <linux/entry-common.h>
#include <linux/resume_user_mode.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <linux/syscalls.h>
#include <linux/uaccess.h>
#include <linux/unaligned.h>
#include <asm/sigcontext.h>
#include <asm/syscall.h>
#include <asm/ucontext.h>
#include <asm/unistd.h>
#include <asm/user-regs.h>

/* (x86's asm/sigframe.h) */
struct rt_sigframe {
	char __user *pretcode;
	struct ucontext uc;
	struct siginfo info;
	/* the FPU's state is above */
};

#define FXSAVE_BYTES	512
#define FRAME_ALIGNMENT	16

/* RFLAGS's bits a signal handler's return may set (x86's FIX_EFLAGS) */
#define X86_FLAGS_CF	0x0001UL
#define X86_FLAGS_PF	0x0004UL
#define X86_FLAGS_AF	0x0010UL
#define X86_FLAGS_ZF	0x0040UL
#define X86_FLAGS_SF	0x0080UL
#define X86_FLAGS_TF	0x0100UL
#define X86_FLAGS_DF	0x0400UL
#define X86_FLAGS_OF	0x0800UL
#define X86_FLAGS_RF	0x10000UL
#define X86_FLAGS_AC	0x40000UL
#define FIX_EFLAGS	(X86_FLAGS_AC | X86_FLAGS_OF | X86_FLAGS_DF | \
			 X86_FLAGS_TF | X86_FLAGS_SF | X86_FLAGS_ZF | \
			 X86_FLAGS_AF | X86_FLAGS_PF | X86_FLAGS_CF | \
			 X86_FLAGS_RF)

/* the ucontext's flags (x86's uapi asm/ucontext.h) */
#ifndef UC_SIGCONTEXT_SS
#define UC_SIGCONTEXT_SS	0x2
#define UC_STRICT_RESTORE_SS	0x4
#endif

#define __USER_CS	0x33
#define __USER_DS	0x2b

/* the FPU as after FNINIT (kernel/engine.c) */
void wasm_isa_fpu_init(struct task_struct *t);
void wasm_fpu_sync(struct task_struct *t);
void wasm_fpu_changed(struct task_struct *t);

/* the frame's size at most, with the FPU's state and the alignments: AT_MINSIGSTKSZ */
unsigned long wasm_sigframe_size(void)
{
	return 128 + FXSAVE_BYTES + 64 + sizeof(struct rt_sigframe) +
	       FRAME_ALIGNMENT + 8;
}

static void __user *get_sigframe(struct ksignal *ksig, struct pt_regs *regs,
				 void __user **fpstate)
{
	bool nested = on_sig_stack(regs->sp), entering = false;
	/* (the red zone) */
	unsigned long sp = regs->sp - 128;
	if ((ksig->ka.sa.sa_flags & SA_ONSTACK) && sas_ss_flags(sp) == 0) {
		sp = current->sas_ss_sp + current->sas_ss_size;
		entering = true;
	}
	sp = round_down(sp - FXSAVE_BYTES, 64);
	*fpstate = (void __user *)sp;
	sp = round_down(sp - sizeof(struct rt_sigframe), FRAME_ALIGNMENT) - 8;
	if ((nested || entering) && !__on_sig_stack(sp)) {
		pr_info_ratelimited("%s[%d] overflowed sigaltstack\n",
				    current->comm, task_pid_nr(current));
		return (void __user *)-1L;
	}
	/* (the task's FXSAVE image: struct wasm_isa_thread) */
	wasm_fpu_sync(current);
	if (copy_to_user(*fpstate, current->thread.isa.fxsave, FXSAVE_BYTES))
		return (void __user *)-1L;
	return (void __user *)sp;
}

static int setup_sigcontext(struct sigcontext __user *sc, void __user *fpstate,
			    struct pt_regs *regs, unsigned long mask)
{
	struct wasm_isa_thread *t = &current->thread.isa;
	struct sigcontext c = {
		.r8 = regs->r8, .r9 = regs->r9, .r10 = regs->r10,
		.r11 = regs->r11, .r12 = regs->r12, .r13 = regs->r13,
		.r14 = regs->r14, .r15 = regs->r15,
		.di = regs->di, .si = regs->si, .bp = regs->bp, .bx = regs->bx,
		.dx = regs->dx, .ax = regs->ax, .cx = regs->cx, .sp = regs->sp,
		.ip = regs->ip, .flags = regs->flags,
		.cs = regs->cs, .gs = 0, .fs = 0, .ss = regs->ss,
		.err = t->error_code, .trapno = t->trap_nr,
		.oldmask = mask, .cr2 = t->cr2,
		.fpstate = (unsigned long)fpstate,
	};

	return copy_to_user(sc, &c, sizeof(c)) ? -EFAULT : 0;
}

static int setup_rt_frame(struct ksignal *ksig, struct pt_regs *regs)
{
	sigset_t *set = sigmask_to_save();
	struct rt_sigframe __user *frame;
	void __user *fp = NULL;

	/* x86-64's programs always give a restorer */
	if (!(ksig->ka.sa.sa_flags & SA_RESTORER))
		return -EFAULT;
	frame = get_sigframe(ksig, regs, &fp);
	if (frame == (void __user *)-1L || !access_ok(frame, sizeof(*frame)))
		return -EFAULT;
	if (put_user(UC_SIGCONTEXT_SS | UC_STRICT_RESTORE_SS, &frame->uc.uc_flags) ||
	    put_user(0, &frame->uc.uc_link) ||
	    __save_altstack(&frame->uc.uc_stack, regs->sp) ||
	    put_user((char __user *)ksig->ka.sa.sa_restorer, &frame->pretcode) ||
	    setup_sigcontext(&frame->uc.uc_mcontext, fp, regs, set->sig[0]) ||
	    copy_to_user(&frame->uc.uc_sigmask, set, sizeof(*set)))
		return -EFAULT;
	if ((ksig->ka.sa.sa_flags & SA_SIGINFO) &&
	    copy_siginfo_to_user(&frame->info, &ksig->info))
		return -EFAULT;

	regs->di = ksig->sig;
	/* (for handlers declared without prototypes) */
	regs->ax = 0;
	regs->si = (unsigned long)&frame->info;
	regs->dx = (unsigned long)&frame->uc;
	regs->ip = (unsigned long)ksig->ka.sa.sa_handler;
	regs->sp = (unsigned long)frame;
	regs->cs = __USER_CS;
	regs->ss = __USER_DS;
	return 0;
}

int wasm_ia32_setup_frame(struct ksignal *ksig, struct pt_regs *regs);
int wasm_ia32_setup_rt_frame(struct ksignal *ksig, struct pt_regs *regs);

static void handle_signal(struct ksignal *ksig, struct pt_regs *regs)
{
	bool failed;

	/* a system call that was stopped: restarted, or it fails with EINTR */
	if (syscall_get_nr(current, regs) != -1) {
		switch (syscall_get_error(current, regs)) {
		case -ERESTART_RESTARTBLOCK:
		case -ERESTARTNOHAND:
			regs->ax = -EINTR;
			break;
		case -ERESTARTSYS:
			if (!(ksig->ka.sa.sa_flags & SA_RESTART)) {
				regs->ax = -EINTR;
				break;
			}
			fallthrough;
		case -ERESTARTNOINTR:
			regs->ax = regs->orig_ax;
			/* (back to the SYSCALL instruction, or int 0x80: both 2 bytes) */
			regs->ip -= 2;
			break;
		}
	}
#ifdef CONFIG_IA32_EMULATION
	/* a handler a 32-bit program set: its frame (kernel/ia32.c) */
	if (ksig->ka.sa.sa_flags & SA_IA32_ABI)
		failed = (ksig->ka.sa.sa_flags & SA_SIGINFO ?
			  wasm_ia32_setup_rt_frame(ksig, regs) :
			  wasm_ia32_setup_frame(ksig, regs)) < 0;
	else
#endif
	failed = setup_rt_frame(ksig, regs) < 0;
	if (!failed) {
		regs->flags &= ~(X86_FLAGS_DF | X86_FLAGS_RF | X86_FLAGS_TF);
		wasm_isa_fpu_init(current);
	}
	signal_setup_done(failed, ksig, false);
}

/* the restart system call's number in the program's table (x86's get_nr_restart_syscall) */
static long nr_restart_syscall(void)
{
	if (IS_ENABLED(CONFIG_IA32_EMULATION) && (current->restart_block.arch_data & 0x0002))
		return 0;	/* (__NR_ia32_restart_syscall) */
	return __NR_restart_syscall;
}

void arch_do_signal_or_restart(struct pt_regs *regs)
{
	struct ksignal ksig;

	if (get_signal(&ksig)) {
		handle_signal(&ksig, regs);
		/* (the machine may be saved now: its state is all in regs and the task) */
		wasm_park_user(regs);
		return;
	}
	if (syscall_get_nr(current, regs) != -1) {
		switch (syscall_get_error(current, regs)) {
		case -ERESTARTNOHAND:
		case -ERESTARTSYS:
		case -ERESTARTNOINTR:
			regs->ax = regs->orig_ax;
			regs->ip -= 2;
			break;
		case -ERESTART_RESTARTBLOCK:
			regs->ax = nr_restart_syscall();
			regs->ip -= 2;
			break;
		}
	}
	restore_saved_sigmask();
	wasm_park_user(regs);
}

static bool restore_sigcontext(struct pt_regs *regs,
			       struct sigcontext __user *usc)
{
	struct sigcontext sc;
	u8 image[FXSAVE_BYTES];

	current->restart_block.fn = do_no_restart_syscall;
	if (copy_from_user(&sc, usc, offsetof(struct sigcontext, reserved1)))
		return false;
	regs->bx = sc.bx;
	regs->cx = sc.cx;
	regs->dx = sc.dx;
	regs->si = sc.si;
	regs->di = sc.di;
	regs->bp = sc.bp;
	regs->ax = sc.ax;
	regs->sp = sc.sp;
	regs->ip = sc.ip;
	regs->r8 = sc.r8;
	regs->r9 = sc.r9;
	regs->r10 = sc.r10;
	regs->r11 = sc.r11;
	regs->r12 = sc.r12;
	regs->r13 = sc.r13;
	regs->r14 = sc.r14;
	regs->r15 = sc.r15;
	/* (64-bit user code: the only kind the engine is given) */
	regs->cs = __USER_CS;
	regs->ss = __USER_DS;
	regs->flags = (regs->flags & ~FIX_EFLAGS) | (sc.flags & FIX_EFLAGS);
	/* (not a system call any more: no restart) */
	regs->orig_ax = -1;

	/* no FPU state: as after FNINIT (x86's fpu__restore_sig) */
	if (!sc.fpstate) {
		wasm_isa_fpu_init(current);
		return true;
	}
	if (copy_from_user(image, (void __user *)sc.fpstate, FXSAVE_BYTES))
		return false;
	/* (an MXCSR with reserved bits: FXRSTOR's #GP, a bad frame) */
	if (get_unaligned_le32(image + 24) & ~0xffffU)
		return false;
	memcpy(current->thread.isa.fxsave, image, FXSAVE_BYTES);
	wasm_fpu_changed(current);
	return true;
}

SYSCALL_DEFINE0(rt_sigreturn)
{
	struct pt_regs *regs = current_pt_regs();
	/* (the handler's ret took the return address) */
	struct rt_sigframe __user *frame =
		(struct rt_sigframe __user *)(regs->sp - sizeof(long));
	sigset_t set;

	if (!access_ok(frame, sizeof(*frame)) ||
	    copy_from_user(&set, &frame->uc.uc_sigmask, sizeof(set)))
		goto badframe;
	set_current_blocked(&set);
	if (restore_altstack(&frame->uc.uc_stack) ||
	    !restore_sigcontext(regs, &frame->uc.uc_mcontext))
		goto badframe;
	return regs->ax;

badframe:
	/* (as x86's signal_fault) */
	pr_info_ratelimited("%s[%d] bad frame in rt_sigreturn frame:%p ip:%lx sp:%lx\n",
			    current->comm, task_pid_nr(current), frame,
			    regs->ip, regs->sp);
	force_sig(SIGSEGV);
	return 0;
}

/* a core dump's FPU registers: the FXSAVE image (x86's user_i387_struct) */
int elf_core_copy_task_fpregs(struct task_struct *t, elf_fpregset_t *fpu)
{
	wasm_fpu_sync(t);
	memcpy(fpu, t->thread.isa.fxsave, sizeof(*fpu));
	return 1;
}
