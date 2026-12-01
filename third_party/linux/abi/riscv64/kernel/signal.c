// SPDX-License-Identifier: GPL-2.0-only
/*
 * RISC-V's signal frames, as riscv's kernel writes and reads them
 * (arch/riscv/kernel/signal.c), without the vector unit's record (it is off
 * for programs) and the shadow stack's: below the stack (or on the alternate
 * stack), 16-byte aligned, the siginfo and the ucontext, whose sigcontext
 * holds the registers, the floating-point unit's state (__riscv_d_ext_state)
 * and, in the extension space, the terminator. The handler returns to the
 * page of the kernel's that every program has ([sigpage]: riscv's vDSO's
 * __vdso_rt_sigreturn, whose two instructions are the same); riscv has no
 * SA_RESTORER.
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

#define FRAME_BYTES	round_up(sizeof(struct rt_sigframe), 16)

/* the frame's size: AT_MINSIGSTKSZ */
unsigned long wasm_sigframe_size(void)
{
	return FRAME_BYTES;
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

/* li a7, __NR_rt_sigreturn; ecall (as riscv's vDSO's __vdso_rt_sigreturn, which unwinders look for) */
static int __init wasm_sigpage_init(void)
{
	__le32 *code = (__le32 *)get_zeroed_page(GFP_KERNEL);

	if (!code)
		return -ENOMEM;
	code[0] = cpu_to_le32(0x00000893 | __NR_rt_sigreturn << 20);
	code[1] = cpu_to_le32(0x00000073);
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

static int setup_sigcontext(struct rt_sigframe __user *sf, struct pt_regs *regs)
{
	struct wasm_isa_thread *t = &current->thread.isa;
	struct sigcontext __user *sc = &sf->uc.uc_mcontext;
	struct __riscv_d_ext_state __user *fp = &sc->sc_fpregs.d;
	int err = 0;

	err |= copy_to_user(&sc->sc_regs, &regs->user_regs, sizeof(sc->sc_regs));
	wasm_fpu_sync(current);
	err |= copy_to_user(fp->f, t->f, sizeof(t->f));
	err |= put_user(t->fcsr, &fp->fcsr);
	/* (as riscv's: the reserved word 0, then the terminator where the extensions begin) */
	err |= put_user(0, &sc->sc_extdesc.reserved);
	err |= put_user(END_MAGIC, &sc->sc_extdesc.hdr.magic);
	err |= put_user(END_HDR_SIZE, &sc->sc_extdesc.hdr.size);
	return err ? -EFAULT : 0;
}

static int setup_rt_frame(struct ksignal *ksig, sigset_t *set,
			  struct pt_regs *regs)
{
	unsigned long sp = round_down(sigsp(regs->sp, ksig) - FRAME_BYTES, 16);
	struct rt_sigframe __user *frame = (struct rt_sigframe __user *)sp;
	void __user *restorer = current->mm->context.sigpage;

	if (!access_ok(frame, FRAME_BYTES) || !restorer)
		return -EFAULT;
	if (copy_siginfo_to_user(&frame->info, &ksig->info) ||
	    put_user(0, &frame->uc.uc_flags) ||
	    put_user(NULL, &frame->uc.uc_link) ||
	    __save_altstack(&frame->uc.uc_stack, regs->sp) ||
	    setup_sigcontext(frame, regs) ||
	    copy_to_user(&frame->uc.uc_sigmask, set, sizeof(*set)))
		return -EFAULT;

	/* (as riscv's setup_rt_frame: the handler's arguments whether SA_SIGINFO or not) */
	regs->ra = (unsigned long)restorer;
	regs->epc = (unsigned long)ksig->ka.sa.sa_handler;
	regs->sp = sp;
	regs->a0 = ksig->sig;
	regs->a1 = (unsigned long)&frame->info;
	regs->a2 = (unsigned long)&frame->uc;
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
			regs->a0 = -EINTR;
			break;
		case -ERESTARTSYS:
			if (!(ksig->ka.sa.sa_flags & SA_RESTART)) {
				regs->a0 = -EINTR;
				break;
			}
			fallthrough;
		case -ERESTARTNOINTR:
			regs->a0 = regs->orig_a0;
			/* (back to the ECALL) */
			regs->epc -= 4;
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
			regs->a0 = regs->orig_a0;
			regs->epc -= 4;
			break;
		case -ERESTART_RESTARTBLOCK:
			regs->a0 = regs->orig_a0;
			regs->a7 = __NR_restart_syscall;
			regs->epc -= 4;
			break;
		}
	}
	restore_saved_sigmask();
	wasm_park_user(regs);
}

/* the frame's registers and floating-point state, then its extensions: only the terminator (as riscv's restore_sigcontext) */
static bool restore_sigcontext(struct pt_regs *regs, struct rt_sigframe __user *sf)
{
	struct sigcontext __user *sc = &sf->uc.uc_mcontext;
	struct __riscv_d_ext_state __user *fp = &sc->sc_fpregs.d;
	struct wasm_isa_thread *t = &current->thread.isa;
	u32 reserved, magic, size;
	sigset_t set;

	if (copy_from_user(&set, &sf->uc.uc_sigmask, sizeof(set)))
		return false;
	set_current_blocked(&set);
	if (copy_from_user(&regs->user_regs, &sc->sc_regs, sizeof(sc->sc_regs)))
		return false;
	/* (not a system call any more: no restart) */
	regs->syscallno = -1;
	if (copy_from_user(t->f, fp->f, sizeof(t->f)) || get_user(t->fcsr, &fp->fcsr))
		return false;
	wasm_fpu_changed(current);
	if (get_user(reserved, &sc->sc_extdesc.reserved) || reserved)
		return false;
	if (get_user(magic, &sc->sc_extdesc.hdr.magic) ||
	    get_user(size, &sc->sc_extdesc.hdr.size))
		return false;
	return magic == END_MAGIC && size == END_HDR_SIZE;
}

SYSCALL_DEFINE0(rt_sigreturn)
{
	struct pt_regs *regs = current_pt_regs();
	struct rt_sigframe __user *frame;

	/* (a pending restarted system call returns -EINTR) */
	current->restart_block.fn = do_no_restart_syscall;
	frame = (struct rt_sigframe __user *)regs->sp;
	if (!access_ok(frame, sizeof(*frame)) || !restore_sigcontext(regs, frame) ||
	    restore_altstack(&frame->uc.uc_stack))
		goto badframe;
	return regs->a0;

badframe:
	pr_info_ratelimited("%s[%d] bad frame in rt_sigreturn frame:%p pc:%lx sp:%lx\n",
			    current->comm, task_pid_nr(current), frame,
			    regs->epc, regs->sp);
	force_sig(SIGSEGV);
	return 0;
}

/* a core dump's floating-point registers: union __riscv_fp_state's d */
int elf_core_copy_task_fpregs(struct task_struct *t, elf_fpregset_t *fpu)
{
	wasm_fpu_sync(t);
	memset(fpu, 0, sizeof(*fpu));
	memcpy(fpu->d.f, t->thread.isa.f, sizeof(fpu->d.f));
	fpu->d.fcsr = t->thread.isa.fcsr;
	return 1;
}
