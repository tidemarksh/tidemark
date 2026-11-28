// SPDX-License-Identifier: GPL-2.0-only
/*
 * A user program's access that its page tables do not allow (the engine left
 * it at the access): Linux's page fault, as an architecture's do_page_fault
 * does for user mode (arch/x86/mm/fault.c's do_user_addr_fault, arch/arm64's
 * do_page_fault): find the mapping, check the access against it, and fault the
 * page in; or a signal. The kernel's own accesses never fault: they are not
 * translated (asm/page.h), and its reads and writes of user memory fault pages
 * in themselves (mm/uaccess.c).
 */
#include <linux/mm.h>
#include <linux/perf_event.h>
#include <linux/sched/signal.h>
#include <linux/signal.h>
#include <asm/fault.h>

static bool wasm_access_error(unsigned int access, struct vm_area_struct *vma)
{
	if (access & WASM_FAULT_WRITE)
		return !(vma->vm_flags & VM_WRITE);
	if (access & WASM_FAULT_EXEC)
		return !(vma->vm_flags & VM_EXEC);
	/* a read of a page that is there: a protection the read does not pass */
	if (access & WASM_FAULT_PRESENT)
		return !(vma->vm_flags & VM_READ);
	return !vma_is_accessible(vma);
}

void wasm_user_fault(struct pt_regs *regs, unsigned long addr,
		     unsigned int access)
{
	struct mm_struct *mm = current->mm;
	unsigned int flags = FAULT_FLAG_DEFAULT | FAULT_FLAG_USER;
	struct vm_area_struct *vma;
	vm_fault_t fault;
	int code = SEGV_MAPERR;

	if (access & WASM_FAULT_WRITE)
		flags |= FAULT_FLAG_WRITE;
	if (access & WASM_FAULT_EXEC)
		flags |= FAULT_FLAG_INSTRUCTION;
	perf_sw_event(PERF_COUNT_SW_PAGE_FAULTS, 1, regs, addr);

	if (addr >= TASK_SIZE)
		goto bad_area_nosemaphore;
retry:
	vma = lock_mm_and_find_vma(mm, addr, regs);
	if (unlikely(!vma))
		goto bad_area_nosemaphore;
	if (unlikely(wasm_access_error(access, vma))) {
		code = SEGV_ACCERR;
		mmap_read_unlock(mm);
		goto bad_area_nosemaphore;
	}

	fault = handle_mm_fault(vma, addr, flags, regs);
	if (fault_signal_pending(fault, regs))
		return;
	/* the lock is no longer held */
	if (fault & VM_FAULT_COMPLETED)
		return;
	if (unlikely(fault & VM_FAULT_RETRY)) {
		flags |= FAULT_FLAG_TRIED;
		goto retry;
	}
	mmap_read_unlock(mm);

	if (likely(!(fault & VM_FAULT_ERROR)))
		return;
	if (fault & VM_FAULT_OOM) {
		pagefault_out_of_memory();
		return;
	}
	if (fault & (VM_FAULT_SIGBUS | VM_FAULT_HWPOISON | VM_FAULT_HWPOISON_LARGE)) {
		force_sig_fault(SIGBUS, BUS_ADRERR, (void __user *)addr);
		return;
	}
	/* VM_FAULT_SIGSEGV */
	code = SEGV_MAPERR;

bad_area_nosemaphore:
	wasm_isa_fault_info(addr, access);
	force_sig_fault(SIGSEGV, code, (void __user *)addr);
}
