//! The part of the runtime that does not depend on the instruction set: where the vCPU's block is, the pages of
//! translated code, the remembered translations of guest pages (the TLB tables in the block) and the lists that keep
//! forgetting them cheap.

use std::collections::HashMap;

use tm_engine_api::PhysMem;

use crate::layout::{ATTN_CHECK, CALLS, EMPTY, NO_PAGE, TLB_SIZE, TlbEntry, ctx};

/// A guest page's translation as an instruction set's walk (or its own TLB) gives it to the shared runtime: the
/// physical address of the address looked up, where that address is in the RAM's backing store (`None`: not RAM, a
/// device's), the bytes the mapping covers, and whether it stays when the address space changes.
#[derive(Clone, Copy, Debug)]
pub struct Page {
    pub pa: u64,
    pub ram: Option<u64>,
    pub size: u64,
    pub global: bool,
}

/// What an instruction set's runtime gives the shared handling of translated code's loads and stores that missed the
/// inline tables ([`access`], [`remember`]): the reference's access, its page lookups, which table an access goes in.
/// (2026-12-01: AArch64's and RISC-V's runtimes each had the same `access` and `remember`; RISC-V's alone had x86's
/// rule for pages a write would not fault on, and its vector accesses by the reference did not remember their page.)
pub trait Misses {
    type Arch: crate::dispatch::Arch;
    /// How an access is checked besides reading or writing (AArch64's LDTR and STTR: as EL0's; RISC-V: nothing).
    type How: Copy;
    type Fault;
    fn core(&mut self) -> &mut Core<Self::Arch>;
    /// The access by the reference meaning, on the processor's state: done, or its fault; and whether it wrote a page
    /// that holds translated code.
    fn reference_access(
        &mut self,
        va: u64,
        buf: &mut [u8],
        write: bool,
        how: Self::How,
    ) -> (Result<(), Self::Fault>, bool);
    /// The fault of an access, delivered.
    fn fault(&mut self, f: Self::Fault);
    /// The page of `va` for a read (`write`: a write) in the processor's state now; `None`: such an access faults.
    /// (No side effect: a walk of an instruction set that sets accessed or dirty bits itself must not set them here.)
    fn page_of(&mut self, va: u64, write: bool, how: Self::How) -> Option<Page>;
    /// Whether the access goes in the table of user-mode accesses.
    fn user(&self, how: Self::How) -> bool;
    /// Just before the page of `va`, RAM, is remembered: false keeps it out (RISC-V: a user page reached through
    /// SUM, when its list of them is full; it notes the page here).
    fn may_remember(&mut self, _va: u64, _user: bool) -> bool {
        true
    }
}

/// A load or store of translated code that did not find its page in the inline tables: by the reference meaning, and
/// its page remembered after it ([`remember`]); code this vCPU runs written: translated code leaves after the
/// instruction. False: it faulted (delivered).
pub fn access<R: Misses + ?Sized>(
    r: &mut R,
    va: u64,
    buf: &mut [u8],
    write: bool,
    how: R::How,
) -> bool {
    let (res, code) = r.reference_access(va, buf, write, how);
    match res {
        Ok(()) => {
            let core = r.core();
            // SAFETY: the context block's word, in the linear memory
            if code && unsafe { *core.ctx32(ctx::EXC) } == 0 {
                unsafe { *core.ctx32(ctx::EXC) = 2 };
            }
            remember(r, va, buf.len() as u32, write, how);
            true
        }
        Err(f) => {
            r.fault(f);
            false
        }
    }
}

/// After an access of `size` bytes at `va` that succeeded (`write`: a store): its page remembered for translated
/// code if it is RAM and the access stays inside it, for writing too if the access wrote or a write through it would
/// not fault now (x86's X, 2026-11-17: the first store after loads from a page misses no more), and it holds no
/// translated code. A device was reached otherwise: the interrupts may have changed, translated code looks after the
/// instruction.
pub fn remember<R: Misses + ?Sized>(r: &mut R, va: u64, size: u32, write: bool, how: R::How) {
    if (va & 0xfff) + size as u64 > 4096 {
        return;
    }
    match r.page_of(va, write, how) {
        Some(p) if p.ram.is_some() => {
            let writable = write || r.page_of(va, true, how).is_some();
            let user = r.user(how);
            if !r.may_remember(va, user) {
                return;
            }
            let core = r.core();
            // (where the page starts in the store, and so in the guest's memory: a page need not start at a multiple
            // of 4 KiB there, as a device's memory shared with the guest does not)
            let in_memory = core.mem.store_at() + p.ram.unwrap() - (va & 0xfff);
            core.tlb_put_at(user, va, in_memory, p.pa, p.size, p.global, writable);
        }
        // SAFETY: the context block's word, in the linear memory
        _ => unsafe { *r.core().ctx32(ctx::ATTN) |= ATTN_CHECK },
    }
}

pub struct Core<A: crate::dispatch::Arch> {
    pub mem: PhysMem,
    /// what the vCPUs of the engine share, and which of them this is
    pub world: std::sync::Arc<crate::dispatch::World<A>>,
    pub me: usize,
    /// base of the linear memory in this process
    pub base: *mut u8,
    /// offset of the context block
    pub ctx: u64,
    /// physical pages that hold translated code: the units on each, with the bytes of the page they cover
    /// (offsets: first, one past the last)
    pub code_pages: HashMap<u64, Vec<(u32, u16, u16)>>,
    /// the unit translated most recently for a function entry (by linear address); by the physical address of its entry, with the linear
    /// address the entry had when the unit was made
    pub by_pa: HashMap<(u64, u8), (u32, u64)>,
    /// units whose code was written since the dispatcher last looked
    pub dirty_units: Vec<u32>,
    /// Translations the runtime remembers, for kernel-mode and for user-mode accesses: what a processor's TLB
    /// holds. Valid until the system semantics report a flush (`tlb_flush`).
    /// (offsets in linear memory of the two tables, `TLB_BYTES` each)
    pub tlb: [u64; 2],
    /// offsets of the tables of indirect call targets (kernel, user), and the table index of slot 0
    pub calls: [u64; 2],
    pub tbase: u32,
    pub tlb_used: [Vec<u32>; 2],
    /// The same for the entries of global pages, which a write of CR3 leaves alone. (2026-11-23: they were in the
    /// one list, and every write of CR3 went through all of them: the kernel's table fills up with global pages.
    /// Measured, Go at 16 processors, second run: 24% of the processors' time was in `apply_effects`, about a
    /// millisecond a flush.) What holds: the index of every entry in use that is not of a global page is in
    /// `tlb_used`, that of every entry of a global page in `tlb_used_global`; either list may also name entries
    /// that are empty by now or of the other kind.
    pub tlb_used_global: [Vec<u32>; 2],
    /// (2026-11-23) By table: a bit for each physical page (by its number) that some entry of the table may let be
    /// written: set when an entry is given the right to write, cleared when the page's entries have been looked
    /// through, or the table emptied. When a page gets code, every vCPU drops what lets it write the page
    /// directly; that went through every entry in use, for every such page (the kernel's table fills up with the
    /// direct mapping). Measured, Go at 16 processors, second run: 3.8% of the processors' time. With the bit, a
    /// vCPU that never wrote the page looks at nothing.
    pub tlb_wrote: [Vec<u64>; 2],
    /// (2026-11-23) By table: some entry in use was filled from a 2 MiB mapping; the 1 GiB regions (address >> 30)
    /// some entry was filled from a 1 GiB mapping of. An entry holds one 4 KiB piece of such a mapping (`_pad` bit
    /// 1: of 2 MiB, bit 2: of 1 GiB). INVLPG of any address of the mapping ends them all (Intel SDM 4.10.4.1: "if
    /// the paging structures map the linear address using a page larger than 4 KBytes and there are multiple TLB
    /// entries for that page, the instruction invalidates all of them"): Linux flushes a 2 MiB page with one
    /// INVLPG. Only the one 4 KiB entry was ended before: the other 511 kept pointing at the page's old place
    /// after it was moved (transparent huge pages are on in the test system, and its memory is compacted).
    /// Found by a run that did not end: a LOCK DEC read the old place through such an entry and compared with the
    /// new place, for ever.
    pub tlb_2m: [bool; 2],
    pub tlb_1g: [Vec<u64>; 2],
}

impl<A: crate::dispatch::Arch> Core<A> {
    pub fn ctx32(&self, off: u64) -> *mut u32 {
        // SAFETY (of later uses): the context block lies inside the linear memory
        self.base.wrapping_add((self.ctx + off) as usize) as *mut u32
    }
    pub fn ctx64(&self, off: u64) -> *mut u64 {
        self.base.wrapping_add((self.ctx + off) as usize) as *mut u64
    }
    /// Guest RAM was written by this vCPU's translated code: if the page holds translated code, this vCPU's units
    /// there are dropped (it leaves translated code after the instruction) and the other vCPUs are told.
    pub fn wrote(&mut self, pa: u64, len: u64) {
        if !self.world.is_code(pa & !0xfff) {
            return;
        }
        if self.code_written(pa, len) && unsafe { *self.ctx32(ctx::EXC) } == 0 {
            unsafe { *self.ctx32(ctx::EXC) = 2 };
        }
        self.world.tell(Some(self.me), pa, len);
    }
    /// Whether a write of `len` bytes at `pa` (inside one page) overlaps the code of a unit of this vCPU.
    pub fn overlaps_code(&self, pa: u64, len: u64) -> bool {
        let Some(units) = self.code_pages.get(&(pa & !0xfff)) else {
            return false;
        };
        let (lo, hi) = (pa & 0xfff, (pa & 0xfff) + len);
        units
            .iter()
            .any(|&(_, first, end)| lo < end as u64 && (first as u64) < hi)
    }
    /// Note the units whose code overlaps a write of `len` bytes at `pa` (inside one page). True if there are any.
    pub fn code_written(&mut self, pa: u64, len: u64) -> bool {
        let Some(units) = self.code_pages.get(&(pa & !0xfff)) else {
            return false;
        };
        let (lo, hi) = (pa & 0xfff, (pa & 0xfff) + len);
        let mut any = false;
        for &(slot, first, end) in units {
            if lo < end as u64 && (first as u64) < hi {
                self.dirty_units.push(slot);
                any = true;
            }
        }
        any
    }
    /// Whether a tag of an entry lets nothing through: `NO_PAGE`, or 0 (an entry never written: the tables are not
    /// filled when they are made, so that only the pages of them in use take memory). A tag of 0 could only match page
    /// 0 (never remembered), which only the entries at index 0 and, for an access that wraps past the top of the
    /// address space, at the last index are compared with: those two are `EMPTY` from the start.
    pub fn vacant(tag: u64) -> bool {
        tag == NO_PAGE || tag == 0
    }
    pub fn tlb_entry(&self, user: bool, va: u64) -> *mut TlbEntry {
        let k = (va >> 12) as usize & (TLB_SIZE - 1);
        (self.base.wrapping_add(self.tlb[user as usize] as usize) as *mut TlbEntry).wrapping_add(k)
    }
    /// Forget every remembered translation.
    pub fn tlb_flush(&mut self) {
        for ((t, used), global) in self
            .tlb
            .iter()
            .zip(&mut self.tlb_used)
            .zip(&mut self.tlb_used_global)
        {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            if used.len() + global.len() >= TLB_SIZE {
                // (the lists have grown past the table: entries were filled again after single-page flushes; an
                // entry that lets nothing through is not written, so that pages of the table never used stay unused)
                for k in 0..TLB_SIZE {
                    // SAFETY: the tables are in the linear memory
                    let e = unsafe { &mut *p.add(k) };
                    if !Self::vacant(e.read) || !Self::vacant(e.write) {
                        *e = EMPTY;
                    }
                }
            } else {
                for &k in used.iter().chain(global.iter()) {
                    unsafe { *p.add(k as usize) = EMPTY };
                }
            }
            used.clear();
            global.clear();
        }
        for w in &mut self.tlb_wrote {
            w.fill(0);
        }
        self.tlb_2m = [false; 2];
        for r in &mut self.tlb_1g {
            r.clear();
        }
    }
    /// Forget the remembered translations that are not of global pages (a write of CR3). Only the entries filled
    /// since the last time are looked at.
    pub fn tlb_flush_nonglobal(&mut self) {
        for ((t, used), global) in self
            .tlb
            .iter()
            .zip(&mut self.tlb_used)
            .zip(&mut self.tlb_used_global)
        {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            for &k in used.iter() {
                // SAFETY: the tables are in the linear memory
                let e = unsafe { &mut *p.add(k as usize) };
                // (an entry of a global page here was filled over one that was not: its index is in the other list)
                if !Self::vacant(e.read) && e._pad & 1 == 0 {
                    *e = EMPTY;
                }
            }
            used.clear();
            if global.len() >= 2 * TLB_SIZE {
                // (the list of global entries has grown past the table, by entries filled again after single-page
                // flushes: it is made anew from the table)
                global.clear();
                for k in 0..TLB_SIZE {
                    let e = unsafe { &*p.add(k) };
                    if !Self::vacant(e.read) && e._pad & 1 != 0 {
                        global.push(k as u32);
                    }
                }
            }
        }
    }
    /// The tables, when they are created (in memory never used, all zero): the two entries a tag of 0 could be
    /// compared at are made empty (`vacant`); the others stay as they are, untouched until they are filled.
    /// (2026-11-30: filling both tables took 16 MiB of every vCPU's memory, most of it never used.)
    pub fn tlb_init(&mut self) {
        for t in self.tlb {
            let p = self.base.wrapping_add(t as usize) as *mut TlbEntry;
            // SAFETY: the tables are in the linear memory
            unsafe {
                *p = EMPTY;
                *p.add(TLB_SIZE - 1) = EMPTY;
            }
        }
    }
    /// Whatever is remembered that lets the physical page `pa` be written directly is forgotten (the page holds
    /// translated code from now on).
    pub fn tlb_unwrite(&mut self, pa: u64) {
        let Some(off) = self.mem.locate(pa & !0xfff, 4096) else {
            return;
        };
        // (the page's place in the guest's memory, as the entries say it)
        let in_memory = self.mem.store_at() + off;
        let pfn = (pa >> 12) as usize;
        for n in 0..2 {
            // (a page beyond the bits is looked for as before)
            if self.tlb_wrote[n]
                .get(pfn >> 6)
                .is_some_and(|w| w >> (pfn & 63) & 1 == 0)
            {
                continue;
            }
            let p = self.base.wrapping_add(self.tlb[n] as usize) as *mut TlbEntry;
            for &k in self.tlb_used[n]
                .iter()
                .chain(self.tlb_used_global[n].iter())
            {
                // SAFETY: the tables are in the linear memory
                let e = unsafe { &mut *p.add(k as usize) };
                if !Self::vacant(e.write) && e.write.wrapping_add(e.delta) == in_memory {
                    e.write = NO_PAGE;
                }
            }
            // (every entry in use is in one of the two lists: none lets the page be written now)
            if let Some(w) = self.tlb_wrote[n].get_mut(pfn >> 6) {
                *w &= !(1 << (pfn & 63));
            }
        }
    }
    /// Forget the remembered translations of the page of `va`.
    pub fn tlb_flush_page(&mut self, va: u64) {
        for n in 0..2 {
            let p = self.base.wrapping_add(self.tlb[n] as usize) as *mut TlbEntry;
            // SAFETY: the tables are in the linear memory
            let e = unsafe { &mut *self.tlb_entry(n == 1, va) };
            if !Self::vacant(e.read) || !Self::vacant(e.write) {
                *e = EMPTY;
            }
            if self.tlb_2m[n] {
                // the 512 places the pieces of the 2 MiB region of `va` have in the table
                let first = (va >> 12) & !511;
                for i in 0..512u64 {
                    let e = unsafe { &mut *p.add((first + i) as usize & (TLB_SIZE - 1)) };
                    if !Self::vacant(e.read) && e._pad & 2 != 0 && e.read >> 21 == va >> 21 {
                        *e = EMPTY;
                    }
                }
            }
            if self.tlb_1g[n].contains(&(va >> 30)) {
                for &k in self.tlb_used[n]
                    .iter()
                    .chain(self.tlb_used_global[n].iter())
                {
                    let e = unsafe { &mut *p.add(k as usize) };
                    if !Self::vacant(e.read) && e._pad & 4 != 0 && e.read >> 30 == va >> 30 {
                        *e = EMPTY;
                    }
                }
            }
        }
    }
    /// Remember the translation of the page of `va` (physical page `pa`, mapped by an entry of `size` bytes,
    /// `global`: it stays when the address space changes) in the table for user or kernel code; for writing too if
    /// `writable` and the page holds no translated code. The lists that keep forgetting cheap are kept up to date.
    pub fn tlb_put(
        &mut self,
        user: bool,
        va: u64,
        pa: u64,
        size: u64,
        global: bool,
        writable: bool,
    ) {
        let Some(off) = self.mem.locate(pa, 4096) else {
            return;
        };
        let in_memory = self.mem.store_at() + off;
        self.tlb_put_at(user, va, in_memory, pa, size, global, writable);
    }

    /// The same for a page whose place in the guest's memory is known (`in_memory`: where the page of `va` starts
    /// there; a device's memory shared with the guest need not start at a multiple of 4 KiB).
    #[allow(clippy::too_many_arguments)]
    pub fn tlb_put_at(
        &mut self,
        user: bool,
        va: u64,
        in_memory: u64,
        pa: u64,
        size: u64,
        global: bool,
        writable: bool,
    ) {
        let page = va & !0xfff;
        // (page 0 is never remembered: a tag of 0 is an entry never written, `vacant`)
        if page == 0 {
            return;
        }
        let e = unsafe { &mut *self.tlb_entry(user, va) };
        let moved = e.read == page && e.delta != in_memory.wrapping_sub(page);
        if e.read != page || moved {
            let k = (va >> 12) as u32 & (TLB_SIZE as u32 - 1);
            if !Self::vacant(e.read) {
                if (e._pad & 1 != 0) != global {
                    if global {
                        self.tlb_used_global[user as usize].push(k)
                    } else {
                        self.tlb_used[user as usize].push(k)
                    }
                }
            } else if global {
                self.tlb_used_global[user as usize].push(k);
            } else {
                self.tlb_used[user as usize].push(k);
            }
            // (an entry for a piece of a larger mapping says so: INVLPG of any of its addresses ends them all)
            let piece = if size >= 1 << 30 {
                4
            } else if size > 4096 {
                2
            } else {
                0
            };
            if piece == 2 {
                self.tlb_2m[user as usize] = true;
            } else if piece == 4 && !self.tlb_1g[user as usize].contains(&(page >> 30)) {
                self.tlb_1g[user as usize].push(page >> 30);
            }
            *e = TlbEntry {
                read: page,
                write: NO_PAGE,
                delta: in_memory.wrapping_sub(page),
                _pad: global as u64 | piece,
            };
            // (the lists name each entry once or a few times; past twice the table they are made anew from it)
            if self.tlb_used[user as usize].len() >= 2 * TLB_SIZE
                || self.tlb_used_global[user as usize].len() >= 2 * TLB_SIZE
            {
                let p = self.base.wrapping_add(self.tlb[user as usize] as usize) as *const TlbEntry;
                let (used, global) = (
                    &mut self.tlb_used[user as usize],
                    &mut self.tlb_used_global[user as usize],
                );
                used.clear();
                global.clear();
                for j in 0..TLB_SIZE {
                    // SAFETY: the tables are in the linear memory
                    let x = unsafe { &*p.add(j) };
                    if !Self::vacant(x.read) {
                        if x._pad & 1 != 0 {
                            global.push(j as u32)
                        } else {
                            used.push(j as u32)
                        }
                    }
                }
            }
        }
        if writable && !self.world.is_code(pa) {
            e.write = page;
            let pfn = (pa >> 12) as usize;
            if let Some(w) = self.tlb_wrote[user as usize].get_mut(pfn >> 6) {
                *w |= 1 << (pfn & 63);
            }
        }
    }

    /// The slot of the unit whose code is at physical address `pa` (at privilege level `level`), for an indirect
    /// call to `va`: the call is remembered in the table of recent calls (for user or kernel code) and the context
    /// block's `DELTA` says where the callee's code is now minus where it was translated. -1 if there is no unit.
    pub fn slot_at(&mut self, va: u64, pa: u64, level: u8, user: bool) -> i32 {
        match self.by_pa.get(&(pa, level)) {
            Some(&(slot, orig)) => {
                let delta = va.wrapping_sub(orig);
                let table = self.base.wrapping_add(self.calls[user as usize] as usize) as *mut u64;
                let k = (va as usize >> 2) & (CALLS - 1);
                // SAFETY: the table and the context block are in the linear memory
                unsafe {
                    *table.add(4 * k) = va;
                    *table.add(4 * k + 1) = (self.tbase + slot) as u64 + 1;
                    *table.add(4 * k + 2) = delta;
                    *self.ctx64(ctx::DELTA) = delta;
                }
                slot as i32
            }
            None => -1,
        }
    }
}
