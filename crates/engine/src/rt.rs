//! What every instruction set's runtime keeps for a vCPU while its translated code runs (the runtime functions
//! translated code imports are each instruction set's; these are their shared part): the linear memory and the
//! vCPU's block in it, the pages that hold translated code, the units by the physical address of their entries, the
//! remembered translations, the tables of indirect call targets.

use std::collections::HashMap;
use std::sync::Arc;

use tm_engine_api::PhysMem;

use crate::hash::FastMap;
use crate::layout::{CALLS, ctx};
use crate::tlb::TlbTables;
use crate::world::World;

pub struct Core<O> {
    pub mem: PhysMem,
    /// what the vCPUs of the engine share, and which of them this is
    pub world: Arc<World<O>>,
    pub me: usize,
    /// base of the linear memory in this process
    pub base: *mut u8,
    /// offset of the context block
    pub ctx: u64,
    /// physical pages that hold translated code: the units on each, with the bytes of the page they cover
    /// (offsets: first, one past the last)
    pub code_pages: HashMap<u64, Vec<(u32, u16, u16)>>,
    /// the unit translated most recently for a function entry, by the physical address of its entry and the
    /// privilege level, with the linear address the entry had when the unit was made
    pub by_pa: FastMap<(u64, u8), (u32, u64)>,
    /// units whose code was written since the dispatcher last looked
    pub dirty_units: Vec<u32>,
    /// Translations the runtime remembers, for the two privilege levels: what a processor's TLB holds.
    pub tlb: TlbTables,
    /// offsets of the tables of indirect call targets (kernel, user), and the table index of slot 0
    pub calls: [u64; 2],
    pub tbase: u32,
}

impl<O> Core<O> {
    pub fn ctx32(&self, off: u64) -> *mut u32 {
        self.base.wrapping_add((self.ctx + off) as usize) as *mut u32
    }
    pub fn ctx64(&self, off: u64) -> *mut u64 {
        self.base.wrapping_add((self.ctx + off) as usize) as *mut u64
    }

    /// Guest code at `pa..pa + len` may have been written: the units on it are noted, and true if there were any.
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

    /// The page at `pa` holds translated code now: no remembered translation may write it without the runtime.
    pub fn tlb_unwrite(&mut self, pa: u64) {
        let Some(off) = self.mem.locate(pa & !0xfff, 4096) else {
            return;
        };
        let in_memory = (self.mem.host_ptr() as u64).wrapping_sub(self.base as u64) + off;
        self.tlb.unwrite(in_memory);
    }

    /// The unit for the function whose entry is at linear address `va` (physical `pa`) at privilege level `level`
    /// (`user`: the lower one): its slot, put into the table of indirect call targets with the delta of its code;
    /// -1 if there is none.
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
