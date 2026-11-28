// SPDX-License-Identifier: GPL-2.0-only
/*
 * AArch64's signal frames, as arm64's kernel writes and reads them
 * (arch/arm64/kernel/signal.c), without SVE, SME and the other extensions the
 * processor has not: below the stack (or on the alternate stack), a frame
 * record (x29 and x30, for unwinders), then the frame: the siginfo and the
 * ucontext, whose sigcontext holds the registers and, in its __reserved
 * space, the FPU's state (FPSIMD_MAGIC), the fault's syndrome where there was
 * one (ESR_MAGIC) and the terminator. The handler returns to its restorer, or
 * to the page of the kernel's that every program has ([sigpage]: arm64's
 * vDSO's sigtramp, whose two instructions are the same).
 */
#include <linux/elfcore.h>
#include <linux/entry-common.h>
#include <linux/mm.h>
#include <linux/resume_user_mode.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <linux/syscalls.h>
#include <linux/uaccess.h>
#include <asm/sigcontext.h>
#include <asm/syscall.h>
#include <asm/ucontext.h>
#include <asm/unistd.h>

void wasm_fpu_sync(struct task_struct *t);
void wasm_fpu_changed(struct task_struct *t);

struct rt_sigframe {
	struct siginfo info;
	struct ucontext uc;
};

struct frame_record {
	u64 fp;
	u64 lr;
};

/* (in sigcontext.__reserved: the FPU's state, the fault's syndrome, the terminator) */
#define FPSIMD_OFFSET	0
#define ESR_OFFSET	sizeof(struct fpsimd_context)
#define FRAME_BYTES	round_up(sizeof(struct rt_sigframe), 16)

/* the frame's size at most, with the frame record and the alignments: AT_MINSIGSTKSZ */
unsigned long wasm_sigframe_size(void)
{
	return FRAME_BYTES + sizeof(struct frame_record) + 16;
}

/* ---- the page a handler returns through ---- */

static struct page *wasm_sigpage;

static int wasm_sigpage_mremap(const struct vm_special_mapping *sm,
			       struct vm_area_struct *new_vma)
{
	current->mm->context.sigpage = (void __user *)new_vma->vm_start;
	return 0;
}

static struct vm_special_mapping wasm_sigpage_map = {
	.name	= "[sigpage]",
	.pages	= &wasm_sigpage,
	.mremap	= wasm_sigpage_mremap,
};

/* mov x8, #__NR_rt_sigreturn; svc #0 (as arm64's vDSO's __kernel_rt_sigreturn, which unwinders look for) */
static int __init wasm_sigpage_init(void)
{
	__le32 *code = (__le32 *)get_zeroed_page(GFP_KERNEL);

	if (!code)
		return -ENOMEM;
	code[0] = cpu_to_le32(0xd2800008 | __NR_rt_sigreturn << 5);
	code[1] = cpu_to_le32(0xd4000001);
	wasm_sigpage = virt_to_page(code);
	return 0;
}
arch_initcall(wasm_sigpage_init);

int arch_setup_additional_pages(struct linux_binprm *bprm, int uses_interp)
{
	struct mm_struct *mm = current->mm;
	unsigned long addr;
	void *ret;

	if (mmap_write_lock_killable(mm))
		return -EINTR;
	addr = get_unmapped_area(NULL, 0, PAGE_SIZE, 0, 0);
	if (IS_ERR_VALUE(addr)) {
		ret = ERR_PTR(addr);
		goto out;
	}
	ret = _install_special_mapping(mm, addr, PAGE_SIZE,
				       VM_READ | VM_EXEC | VM_MAYREAD |
				       VM_MAYWRITE | VM_MAYEXEC,
				       &wasm_sigpage_map);
	if (!IS_ERR(ret))
		mm->context.sigpage = (void __user *)addr;
out:
	mmap_write_unlock(mm);
	return PTR_ERR_OR_ZERO(ret);
}

/* ---- the frame ---- */

static int setup_sigframe(struct rt_sigframe __user *sf, struct pt_regs *regs,
			  sigset_t *set)
{
	struct wasm_isa_thread *t = &current->thread.isa;
	struct sigcontext __user *sc = &sf->uc.uc_mcontext;
	struct fpsimd_context __user *fp = (void __user *)sc->__reserved + FPSIMD_OFFSET;
	unsigned long end = FPSIMD_OFFSET + sizeof(struct fpsimd_context);
	struct _aarch64_ctx __user *term;
	int err = 0;

	err |= copy_to_user(sc->regs, regs->regs, sizeof(regs->regs));
	err |= put_user(regs->sp, &sc->sp);
	err |= put_user(regs->pc, &sc->pc);
	err |= put_user(regs->pstate, &sc->pstate);
	err |= put_user(t->fault_address, &sc->fault_address);
	err |= copy_to_user(&sf->uc.uc_sigmask, set, sizeof(*set));

	wasm_fpu_sync(current);
	err |= put_user(FPSIMD_MAGIC, &fp->head.magic);
	err |= put_user(sizeof(*fp), &fp->head.size);
	err |= put_user(t->fpsr, &fp->fpsr);
	err |= put_user(t->fpcr, &fp->fpcr);
	err |= copy_to_user(fp->vregs, t->vregs, sizeof(t->vregs));

	if (t->fault_code) {
		struct esr_context __user *e = (void __user *)sc->__reserved + ESR_OFFSET;

		err |= put_user(ESR_MAGIC, &e->head.magic);
		err |= put_user(sizeof(*e), &e->head.size);
		err |= put_user(t->fault_code, &e->esr);
		end = ESR_OFFSET + sizeof(*e);
	}
	term = (void __user *)sc->__reserved + end;
	err |= put_user(0, &term->magic);
	err |= put_user(0, &term->size);
	return err ? -EFAULT : 0;
}

static int setup_rt_frame(struct ksignal *ksig, sigset_t *set,
			  struct pt_regs *regs)
{
	unsigned long sp = sigsp(regs->sp, ksig), top = sp;
	struct frame_record __user *record;
	struct rt_sigframe __user *frame;
	void __user *restorer;

	sp = round_down(sp - sizeof(struct frame_record), 16);
	record = (struct frame_record __user *)sp;
	sp = round_down(sp, 16) - FRAME_BYTES;
	frame = (struct rt_sigframe __user *)sp;
	if (!access_ok(frame, top - sp))
		return -EFAULT;
	restorer = ksig->ka.sa.sa_flags & SA_RESTORER ?
		   (void __user *)ksig->ka.sa.sa_restorer : current->mm->context.sigpage;
	if (!restorer)
		return -EFAULT;
	if (put_user(0, &frame->uc.uc_flags) ||
	    put_user(NULL, &frame->uc.uc_link) ||
	    __save_altstack(&frame->uc.uc_stack, regs->sp) ||
	    put_user(regs->regs[29], &record->fp) ||
	    put_user(regs->regs[30], &record->lr) ||
	    setup_sigframe(frame, regs, set))
		return -EFAULT;
	if ((ksig->ka.sa.sa_flags & SA_SIGINFO) &&
	    copy_siginfo_to_user(&frame->info, &ksig->info))
		return -EFAULT;

	/* (as arm64's setup_return) */
	regs->regs[0] = ksig->sig;
	regs->sp = (unsigned long)frame;
	regs->regs[29] = (unsigned long)&record->fp;
	regs->pc = (unsigned long)ksig->ka.sa.sa_handler;
	regs->regs[30] = (unsigned long)restorer;
	if (ksig->ka.sa.sa_flags & SA_SIGINFO) {
		regs->regs[1] = (unsigned long)&frame->info;
		regs->regs[2] = (unsigned long)&frame->uc;
	}
	return 0;
}

static void handle_signal(struct ksignal *ksig, struct pt_regs *regs)
{
	bool failed;

	/* a system call that was stopped: restarted, or it fails with EINTR */
	if (syscall_get_nr(current, regs) != -1) {
		switch (syscall_get_error(current, regs)) {
		case -ERESTART_RESTARTBLOCK:
		case -ERESTARTNOHAND:
			regs->regs[0] = -EINTR;
			break;
		case -ERESTARTSYS:
			if (!(ksig->ka.sa.sa_flags & SA_RESTART)) {
				regs->regs[0] = -EINTR;
				break;
			}
			fallthrough;
		case -ERESTARTNOINTR:
			regs->regs[0] = regs->orig_x0;
			/* (back to the SVC) */
			regs->pc -= 4;
			break;
		}
	}
	failed = setup_rt_frame(ksig, sigmask_to_save(), regs) < 0;
	signal_setup_done(failed, ksig, false);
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
			regs->regs[0] = regs->orig_x0;
			regs->pc -= 4;
			break;
		case -ERESTART_RESTARTBLOCK:
			regs->regs[0] = regs->orig_x0;
			regs->regs[8] = __NR_restart_syscall;
			regs->pc -= 4;
			break;
		}
	}
	restore_saved_sigmask();
	wasm_park_user(regs);
}

/* the frame's registers, and its FPU state from the records in __reserved (as arm64's restore_sigframe) */
static bool restore_sigframe(struct pt_regs *regs, struct rt_sigframe __user *sf)
{
	struct sigcontext __user *sc = &sf->uc.uc_mcontext;
	struct wasm_isa_thread *t = &current->thread.isa;
	unsigned long offset = 0;
	bool have_fpsimd = false;
	sigset_t set;
	u64 pstate;

	if (copy_from_user(&set, &sf->uc.uc_sigmask, sizeof(set)))
		return false;
	set_current_blocked(&set);
	if (copy_from_user(regs->regs, sc->regs, sizeof(regs->regs)) ||
	    get_user(regs->sp, &sc->sp) || get_user(regs->pc, &sc->pc) ||
	    get_user(pstate, &sc->pstate))
		return false;
	/* (not a system call any more: no restart) */
	regs->syscallno = -1;
	/* (as arm64's valid_user_regs: 64-bit EL0 with no exception masked, or a bad frame) */
	regs->pstate = pstate & (PSR_N_BIT | PSR_Z_BIT | PSR_C_BIT | PSR_V_BIT);
	if (pstate != regs->pstate)
		return false;

	while (offset + sizeof(struct _aarch64_ctx) <= sizeof(sc->__reserved)) {
		struct _aarch64_ctx __user *head = (void __user *)sc->__reserved + offset;
		u32 magic, size;

		if (get_user(magic, &head->magic) || get_user(size, &head->size))
			return false;
		if (!magic && !size)
			break;
		if (size < sizeof(*head) || size % 16 ||
		    offset + size > sizeof(sc->__reserved))
			return false;
		switch (magic) {
		case FPSIMD_MAGIC: {
			struct fpsimd_context __user *fp = (void __user *)head;

			if (have_fpsimd || size != sizeof(*fp))
				return false;
			if (get_user(t->fpsr, &fp->fpsr) || get_user(t->fpcr, &fp->fpcr) ||
			    copy_from_user(t->vregs, fp->vregs, sizeof(t->vregs)))
				return false;
			wasm_fpu_changed(current);
			have_fpsimd = true;
			break;
		}
		case ESR_MAGIC:
			/* (the fault's syndrome: written for the handler, nothing to restore) */
			break;
		default:
			return false;
		}
		offset += size;
	}
	return have_fpsimd;
}

SYSCALL_DEFINE0(rt_sigreturn)
{
	struct pt_regs *regs = current_pt_regs();
	struct rt_sigframe __user *frame;

	/* (a pending restarted system call returns -EINTR) */
	current->restart_block.fn = do_no_restart_syscall;
	/* (the handler returned with its stack where the frame is: 16-byte aligned) */
	if (regs->sp & 15)
		goto badframe;
	frame = (struct rt_sigframe __user *)regs->sp;
	if (!access_ok(frame, sizeof(*frame)) || !restore_sigframe(regs, frame) ||
	    restore_altstack(&frame->uc.uc_stack))
		goto badframe;
	return regs->regs[0];

badframe:
	pr_info_ratelimited("%s[%d] bad frame in rt_sigreturn frame:%p pc:%llx sp:%llx\n",
			    current->comm, task_pid_nr(current), frame,
			    regs->pc, regs->sp);
	force_sig(SIGSEGV);
	return 0;
}

/* a core dump's FPU registers: struct user_fpsimd_state */
int elf_core_copy_task_fpregs(struct task_struct *t, elf_fpregset_t *fpu)
{
	wasm_fpu_sync(t);
	memset(fpu, 0, sizeof(*fpu));
	memcpy(fpu->vregs, t->thread.isa.vregs, sizeof(fpu->vregs));
	fpu->fpsr = t->thread.isa.fpsr;
	fpu->fpcr = t->thread.isa.fpcr;
	return 1;
}
