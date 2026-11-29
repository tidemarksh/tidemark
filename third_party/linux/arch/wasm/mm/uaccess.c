// SPDX-License-Identifier: GPL-2.0-only
/*
 * The kernel's reads and writes of user memory: through the task's page tables
 * (the instruction set's format) to the physical page, a place in linear
 * memory. A page that is not there, or not writable for a write, is faulted in
 * as a processor's access would fault it in, and the walk is made again. Like
 * the processor, the walk sets the entry's accessed and dirty bits, or faults
 * where it has none to set (wasm_user_pte_access: the instruction set's).
 * A page outside the RAM (a device's memory a program maps: remap_pfn_range)
 * is where the engine's map places it, as the program's own access finds it.
 */
#include <linux/mm.h>
#include <linux/mmap_lock.h>
#include <linux/pgtable.h>
#include <linux/sched.h>
#include <linux/uaccess.h>
#include <asm/engine.h>

static void *wasm_user_page(unsigned long addr, bool write)
{
	struct mm_struct *mm = current->mm;
	pgd_t *pgd;
	p4d_t *p4d;
	pud_t *pud;
	pmd_t *pmd;
	pte_t *ptep, pte;

	if (!mm || addr >= TASK_SIZE)
		return NULL;
	pgd = pgd_offset(mm, addr);
	p4d = p4d_offset(pgd, addr);
	if (p4d_none(*p4d) || p4d_bad(*p4d))
		return NULL;
	pud = pud_offset(p4d, addr);
	if (pud_none(*pud) || pud_bad(*pud))
		return NULL;
	pmd = pmd_offset(pud, addr);
	if (pmd_none(*pmd) || pmd_bad(*pmd))
		return NULL;
	ptep = pte_offset_kernel(pmd, addr);
	pte = READ_ONCE(*ptep);
	/* (what the program's access would pass: the instruction set's, asm/pgtable-isa.h) */
	if (!wasm_user_pte_access(ptep, pte, write))
		return NULL;
	if (unlikely(!pfn_valid(pte_pfn(pte)))) {
		u64 at = tm_engine_locate(PFN_PHYS(pte_pfn(pte)), PAGE_SIZE);

		return at == U64_MAX ? NULL : (void *)(unsigned long)at + offset_in_page(addr);
	}
	return __va(PFN_PHYS(pte_pfn(pte))) + offset_in_page(addr);
}

static void *wasm_user_page_in(unsigned long addr, bool write)
{
	struct mm_struct *mm = current->mm;
	void *p = wasm_user_page(addr, write);
	int err;

	/* (a caller that may not sleep takes the fault itself: futexes, copy_*_nofault) */
	if (p || !mm || pagefault_disabled())
		return p;
	mmap_read_lock(mm);
	err = fixup_user_fault(mm, addr, write ? FAULT_FLAG_WRITE : 0, NULL);
	mmap_read_unlock(mm);
	return err ? NULL : wasm_user_page(addr, write);
}

/* kernel NULL: the user bytes are cleared */
static unsigned long wasm_copy_user(void *kernel, unsigned long user,
				    unsigned long n, bool write)
{
	while (n) {
		unsigned long chunk = min(n, PAGE_SIZE - offset_in_page(user));
		void *p = wasm_user_page_in(user, write);

		if (!p)
			break;
		if (!kernel)
			memset(p, 0, chunk);
		else if (write)
			memcpy(p, kernel, chunk);
		else
			memcpy(kernel, p, chunk);
		if (kernel)
			kernel += chunk;
		user += chunk;
		n -= chunk;
	}
	return n;
}

unsigned long __clear_user(void __user *to, unsigned long n)
{
	return wasm_copy_user(NULL, (unsigned long)to, n, true);
}

u32 *wasm_user_word(u32 __user *uaddr)
{
	unsigned long a = (unsigned long)uaddr;

	if (a & 3)
		return NULL;
	return wasm_user_page_in(a, true);
}

unsigned long raw_copy_from_user(void *to, const void __user *from,
				 unsigned long n)
{
	return wasm_copy_user(to, (unsigned long)from, n, false);
}

unsigned long raw_copy_to_user(void __user *to, const void *from,
			       unsigned long n)
{
	return wasm_copy_user((void *)from, (unsigned long)to, n, true);
}

/* the kernel's own memory that may be read without a fault: the RAM, but its first page (a null pointer's) */
bool copy_from_kernel_nofault_allowed(const void *unsafe_src, size_t size)
{
	unsigned long a = (unsigned long)unsafe_src;

	return a >= PAGE_SIZE && a + size >= a &&
	       a + size <= (unsigned long)high_memory;
}
