//! The part of the runtime that does not depend on the instruction set: where the vCPU's block is, the pages of
//! translated code, the remembered translations of guest pages (the TLB tables in the block) and the lists that keep
//! forgetting them cheap.

use std::collections::HashMap;

use tm_engine_api::PhysMem;

use super::rt::{EMPTY, NO_PAGE, TLB_SIZE, TlbEntry, ctx};

pub struct Core<A: super::Arch> {
    pub mem: PhysMem,
    /// what the vCPUs of the engine share, and which of them this is
    pub world: std::sync::Arc<super::World<A>>,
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

impl<A: super::Arch> Core<A> {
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
                // (the lists have grown past the table: entries were filled again after single-page flushes)
                for k in 0..TLB_SIZE {
                    // SAFETY: the tables are in the linear memory
                    unsafe { *p.add(k) = EMPTY };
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
                if e.read != NO_PAGE && e._pad & 1 == 0 {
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
                    if e.read != NO_PAGE && e._pad & 1 != 0 {
                        global.push(k as u32);
                    }
                }
            }
        }
    }
    /// Every entry of both tables is made empty (when they are created).
    pub fn tlb_init(&mut self) {
        for t in self.tlb {
            let p = self.base.wrapping_add(t as usize) as *mut TlbEntry;
            for k in 0..TLB_SIZE {
                unsafe { *p.add(k) = EMPTY };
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
                if e.write != NO_PAGE && e.write.wrapping_add(e.delta) == in_memory {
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
            unsafe { *self.tlb_entry(n == 1, va) = EMPTY };
            if self.tlb_2m[n] {
                // the 512 places the pieces of the 2 MiB region of `va` have in the table
                let first = (va >> 12) & !511;
                for i in 0..512u64 {
                    let e = unsafe { &mut *p.add((first + i) as usize & (TLB_SIZE - 1)) };
                    if e.read != NO_PAGE && e._pad & 2 != 0 && e.read >> 21 == va >> 21 {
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
                    if e.read != NO_PAGE && e._pad & 4 != 0 && e.read >> 30 == va >> 30 {
                        *e = EMPTY;
                    }
                }
            }
        }
    }
}
