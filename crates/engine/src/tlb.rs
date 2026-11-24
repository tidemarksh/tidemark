//! The tables of remembered translations in a vCPU's block (kernel, user), which translated code reads inline
//! ([`crate::wasm::tlb_last_page`], [`crate::wasm::tlb_slot`]) and the runtime fills after an access it made the slow way.
//! What a translation is (the walk of the page tables) is the instruction set's; the tables are not.

use crate::layout::{EMPTY, NO_PAGE, TLB_BYTES, TLB_SIZE, TlbEntry};

/// The two tables of one vCPU, and which of their entries may hold something (so that forgetting everything is not a
/// pass over the whole tables).
pub struct TlbTables {
    /// base of the linear memory in this process
    pub base: *mut u8,
    /// offsets of the tables (kernel, user)
    pub tables: [u64; 2],
    pub used: [Vec<u32>; 2],
}

impl TlbTables {
    /// The tables at `at` (kernel) and right after it (user), emptied.
    pub fn new(base: *mut u8, at: u64) -> TlbTables {
        let mut t = TlbTables {
            base,
            tables: [at, at + TLB_BYTES],
            used: [Vec::new(), Vec::new()],
        };
        t.init();
        t
    }

    pub fn entry(&self, user: bool, va: u64) -> *mut TlbEntry {
        let k = (va >> 12) as usize & (TLB_SIZE - 1);
        (self.base.wrapping_add(self.tables[user as usize] as usize) as *mut TlbEntry)
            .wrapping_add(k)
    }

    /// Forget every remembered translation.
    pub fn flush(&mut self) {
        for (t, used) in self.tables.iter().zip(&mut self.used) {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            if used.len() >= TLB_SIZE {
                // (the list has grown past the table: entries were filled again after single-page flushes)
                for k in 0..TLB_SIZE {
                    // SAFETY: the tables are in the linear memory
                    unsafe { *p.add(k) = EMPTY };
                }
            } else {
                for &k in used.iter() {
                    unsafe { *p.add(k as usize) = EMPTY };
                }
            }
            used.clear();
        }
    }

    /// Every entry of both tables is made empty (when they are created).
    pub fn init(&mut self) {
        for t in self.tables {
            let p = self.base.wrapping_add(t as usize) as *mut TlbEntry;
            for k in 0..TLB_SIZE {
                unsafe { *p.add(k) = EMPTY };
            }
        }
    }

    /// Whatever is remembered that lets the page at `in_memory` (its offset in the linear memory) be written
    /// directly is forgotten (the page holds translated code from now on).
    pub fn unwrite(&mut self, in_memory: u64) {
        for (t, used) in self.tables.iter().zip(&self.used) {
            let p = self.base.wrapping_add(*t as usize) as *mut TlbEntry;
            for &k in used {
                // SAFETY: the tables are in the linear memory
                let e = unsafe { &mut *p.add(k as usize) };
                if e.write != NO_PAGE && e.write.wrapping_add(e.delta) == in_memory {
                    e.write = NO_PAGE;
                }
            }
        }
    }

    /// Forget the remembered translations of the page of `va`.
    pub fn flush_page(&mut self, va: u64) {
        for user in [false, true] {
            // SAFETY: the tables are in the linear memory
            unsafe { *self.entry(user, va) = EMPTY };
        }
    }

    /// Remember that the page of `va` may be read (and written, if `write`) by translated code, its bytes at
    /// `in_memory` in the linear memory.
    pub fn fill(&mut self, user: bool, va: u64, in_memory: u64, write: bool) {
        let page = va & !0xfff;
        // SAFETY: the tables are in the linear memory
        let e = unsafe { &mut *self.entry(user, va) };
        if e.read != page {
            if e.read == NO_PAGE {
                self.used[user as usize].push((va >> 12) as u32 & (TLB_SIZE as u32 - 1));
            }
            *e = TlbEntry {
                read: page,
                write: NO_PAGE,
                delta: in_memory.wrapping_sub(page),
                _pad: 0,
            };
        }
        if write {
            e.write = page;
        }
    }
}
