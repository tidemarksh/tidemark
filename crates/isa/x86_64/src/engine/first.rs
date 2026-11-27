//! The first stage: code that is not translated (yet) is run by the reference meaning, but a straight line of
//! instructions at a time, without asking again what was found out before:
//!
//! - what the bytes at an address decode to is remembered, and used again while the bytes are the same;
//! - where the page of the instruction pointer is, is kept from one instruction to the next;
//! - memory is reached through the vCPU's table of remembered translations (the one translated code uses); only
//!   what the table does not cover walks the paging structures.

use crate::arch::ArchState;
use crate::effect::{Access, Exception};
use crate::platform::Platform;
use crate::{LinearMem, WalkMem};
use iced_x86::Instruction;
use tm_engine_api::PhysMem;

use super::rt::{TLB_SIZE, TlbEntry};

/// What the bytes at one place decode to.
#[derive(Clone, Copy)]
pub struct Remembered {
    /// physical address of the first byte (`u64::MAX`: nothing remembered), and the linear address it was decoded
    /// at (an instruction holds the addresses it refers to)
    pub pa: u64,
    pub rip: u64,
    /// the instruction's bytes (little-endian, the rest zero), and a mask of them
    pub raw: u128,
    pub mask: u128,
    /// not for this stage: a system instruction
    pub slow: bool,
    pub i: Instruction,
}

/// Where the page of the instruction pointer is.
pub struct CodePage {
    /// linear address of the page (`u64::MAX`: not known)
    pub va: u64,
    pub cpl: u8,
    pub pa: u64,
    /// where the page is in the store
    pub store: u64,
}

pub const REMEMBERED: usize = 1 << 16;

pub struct Warm {
    pub table: Vec<Remembered>,
    pub page: CodePage,
    /// accesses the table did not cover: (address, length, write)
    pub fills: Vec<(u64, u64, bool)>,
    pub decoded: u64,
    pub lines: u64,
}

impl Warm {
    pub fn new() -> Warm {
        let empty = Remembered {
            pa: u64::MAX,
            rip: 0,
            raw: 0,
            mask: 0,
            slow: false,
            i: Instruction::default(),
        };
        // (the table is not used since the first stage of `interp.rs`; it was 6 MB a vCPU)
        let _ = empty;
        Warm {
            table: Vec::new(),
            page: CodePage {
                va: u64::MAX,
                cpl: 0,
                pa: 0,
                store: 0,
            },
            fills: Vec::new(),
            decoded: 0,
            lines: 0,
        }
    }
    pub fn slot(pa: u64) -> usize {
        ((pa ^ (pa >> 16)) as usize) & (REMEMBERED - 1)
    }
}

impl Default for Warm {
    fn default() -> Self {
        Self::new()
    }
}

/// Linear memory through the table of remembered translations; what the table does not cover is done by the
/// definition (`WalkMem`) and noted in `fills`. The table is in the engine's memory; the guest's bytes it leads to
/// are in the guest's memory, reached through the store (`PhysMem`: design/memory-ja.md 0.2).
pub struct TableMem<'a> {
    /// what offsets in the engine's memory are relative to (the tables are there)
    pub base: *mut u8,
    /// offsets of the supervisor's and the user's table
    pub tlb: [u64; 2],
    pub walk: WalkMem<'a>,
    pub fills: &'a mut Vec<(u64, u64, bool)>,
}

impl<'a> TableMem<'a> {
    #[inline(always)]
    fn entry(&self, st: &ArchState, va: u64) -> &TlbEntry {
        let k = (va >> 12) as usize & (TLB_SIZE - 1);
        // SAFETY: the tables are in the linear memory, `TLB_SIZE` entries each
        unsafe {
            &*(self
                .base
                .wrapping_add(self.tlb[(st.cpl() == 3) as usize] as usize)
                as *const TlbEntry)
                .wrapping_add(k)
        }
    }
    /// Where `va` is in the store, for its entry (the entry has the page's place in the guest's memory).
    #[inline(always)]
    fn at(&self, va: u64, e: &TlbEntry) -> u64 {
        va.wrapping_add(e.delta)
            .wrapping_sub(self.walk.mem.store_at())
    }
}

impl<'a> LinearMem for TableMem<'a> {
    #[inline]
    fn read(
        &mut self,
        st: &ArchState,
        va: u64,
        out: &mut [u8],
        supervisor: bool,
    ) -> Result<(), Exception> {
        let n = out.len();
        if !supervisor && n != 0 {
            let e = self.entry(st, va);
            if e.read == va.wrapping_add(n as u64 - 1) & !0xfff {
                // (the entry says the page is in the store at this place and may be read)
                let at = self.at(va, e);
                self.walk.mem.read_store(at, out);
                return Ok(());
            }
        }
        self.walk.read(st, va, out, supervisor)?;
        if !supervisor {
            self.fills.push((va, n as u64, false));
        }
        Ok(())
    }
    #[inline]
    fn write(
        &mut self,
        st: &ArchState,
        va: u64,
        data: &[u8],
        supervisor: bool,
    ) -> Result<(), Exception> {
        let n = data.len();
        if !supervisor && n != 0 {
            let e = self.entry(st, va);
            if e.write == va.wrapping_add(n as u64 - 1) & !0xfff {
                // (the entry says the page may be written directly: it holds no translated code)
                let at = self.at(va, e);
                self.walk.mem.write_store(at, data);
                return Ok(());
            }
        }
        self.walk.write(st, va, data, supervisor)?;
        if !supervisor {
            self.fills.push((va, n as u64, true));
        }
        Ok(())
    }
    #[inline]
    fn read_for_write(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Exception> {
        let n = out.len();
        if n != 0 {
            let e = self.entry(st, va);
            if e.write == va.wrapping_add(n as u64 - 1) & !0xfff {
                // (as in `read`)
                let at = self.at(va, e);
                self.walk.mem.read_store(at, out);
                return Ok(());
            }
        }
        self.walk.read_for_write(st, va, out)?;
        self.fills.push((va, n as u64, true));
        Ok(())
    }
    fn compare_exchange(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<bool, Exception> {
        // (2026-11-23) Through the entry the load of the instruction used (`read_for_write`), as a processor uses
        // one translation for both: the load took the table's, this took the paging structures', and when the two
        // differed the instruction was executed again without end.
        let e = self.entry(st, va);
        if size != 0 && e.write == va.wrapping_add(size as u64 - 1) & !0xfff {
            let at = self.at(va, e);
            if self.walk.mem.store_aligned(at, size as u64) {
                // (the entry says the page is in the store at this place and may be written directly)
                return Ok(self.walk.mem.compare_exchange_store(at, size, old, new));
            }
        }
        self.walk.compare_exchange(st, va, size, old, new)
    }
    fn probe(
        &mut self,
        st: &ArchState,
        va: u64,
        len: u64,
        access: Access,
        supervisor: bool,
    ) -> Result<(), Exception> {
        self.walk.probe(st, va, len, access, supervisor)
    }
    fn fetch(&mut self, st: &ArchState, va: u64, out: &mut [u8; 15]) -> Result<usize, Exception> {
        self.walk.fetch(st, va, out)
    }
    fn platform(&mut self) -> &mut dyn Platform {
        self.walk.platform
    }
}

/// (kept for the type's users)
pub type Mem = PhysMem;
