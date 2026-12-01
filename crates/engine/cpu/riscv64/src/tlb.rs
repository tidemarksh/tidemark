//! The reference's memory: translations remembered per page (a TLB), forgotten when the system semantics say
//! translations changed (SFENCE.VMA, a write of `satp`). SUM and MXR are part of what an entry is remembered for, so
//! that S-mode's frequent changes of SUM (around every access to user memory) forget nothing.

use crate::arch::ArchState;
use crate::exc::{Fault, FaultKind};
use crate::mem::{Memory, as_store};
use crate::mmu::{Access, translate};
use crate::platform::Platform;
use tm_engine::interp_tlb::{Hit, NOT_RAM, Table, Walked};
use tm_memory::PhysMem;

/// fetch (U, S); read (U, S, S with SUM) with and without MXR; write (U, S, S with SUM)
const KINDS: usize = 11;

fn kind(a: Access) -> usize {
    let who = if a.user { 0 } else { 1 + a.sum as usize };
    if a.fetch {
        a.user as usize
    } else if a.write {
        8 + who
    } else {
        2 + a.mxr as usize + 2 * who
    }
}

pub struct Tlb {
    table: Table,
    /// the page instructions were last fetched from: (virtual page + 1, whether U-mode's, the table's generation, its
    /// place in the backing store)
    fetch_page: (u64, bool, u64, u64),
}

impl Default for Tlb {
    fn default() -> Tlb {
        Tlb {
            table: Table::new(KINDS),
            fetch_page: (0, false, 0, 0),
        }
    }
}

impl Tlb {
    pub fn flush(&mut self) {
        self.table.flush();
    }

    /// The physical address `va` is fetched from, as remembered or walked.
    pub fn fetch_pa(&mut self, st: &ArchState, mem: &PhysMem, va: u64) -> Result<u64, Fault> {
        Ok(self.lookup(st, mem, va, Access::of(st, false, true))?.pa)
    }

    /// The translation of `va` for the access `a`, remembered or walked (a data access's address pointer-masked,
    /// `mmu::masked`; a faulting one is reported masked, as the walk saw it).
    pub fn lookup(
        &mut self,
        st: &ArchState,
        mem: &PhysMem,
        va: u64,
        a: Access,
    ) -> Result<Hit, Fault> {
        let va = if a.fetch {
            va
        } else {
            crate::mmu::masked(st, va)
        };
        self.table.lookup(kind(a), va, mem, || {
            translate(st, mem, va, a).map(|t| Walked {
                pa: t.pa,
                device: false,
                size: t.size,
                global: t.global,
            })
        })
    }
}

pub struct TlbMem<'a> {
    pub mem: &'a PhysMem,
    pub platform: &'a mut dyn Platform,
    pub tlb: &'a mut Tlb,
    /// told of every write made straight into the RAM (its physical address and length), which the memory's
    /// observer does not see: the translating engine notes writes to code
    pub written: Option<&'a dyn Fn(u64, u64)>,
}

/// A page's translation as the runtime of translated code wants it: the physical address of `va`, and where `va` is
/// in the RAM's backing store (`None`: not RAM).
#[derive(Clone, Copy, Debug)]
pub struct PageHit {
    pub pa: u64,
    pub ram: Option<u64>,
    pub size: u64,
    pub global: bool,
}

impl TlbMem<'_> {
    /// The translation of `va` for a read (`write`: a write) in the processor's state now, as remembered or walked.
    pub fn page(&mut self, st: &ArchState, va: u64, write: bool) -> Result<PageHit, Fault> {
        let h = self
            .tlb
            .lookup(st, self.mem, va, Access::of(st, write, false))?;
        Ok(PageHit {
            pa: h.pa,
            ram: (h.ram != NOT_RAM).then_some(h.ram),
            size: h.size,
            global: h.global,
        })
    }

    /// The physical pieces of `va..va + len` (two when it crosses a page).
    fn pieces(
        &mut self,
        st: &ArchState,
        va: u64,
        len: usize,
        a: Access,
    ) -> Result<[(Hit, usize); 2], Fault> {
        let first = tm_memory::in_page(va, len as u64) as usize;
        let h0 = self.tlb.lookup(st, self.mem, va, a)?;
        let h1 = if first < len {
            self.tlb
                .lookup(st, self.mem, va.wrapping_add(first as u64), a)?
        } else {
            h0
        };
        Ok([(h0, first), (h1, len - first)])
    }

    fn read_phys(&mut self, h: Hit, out: &mut [u8]) {
        if h.ram != NOT_RAM {
            // (the page was located in the store when the entry was made, and the map has not changed since: the
            // TLB is flushed whenever the vCPU starts a run, after any change of the map)
            self.mem.read_store(h.ram, out);
            return;
        }
        let pa = h.pa;
        if self.mem.read(pa, out).is_ok() {
            return;
        }
        tm_memory::device_read(pa, out, |a, n| self.platform.mmio_read(a, n));
    }

    fn write_phys(&mut self, h: Hit, data: &[u8]) {
        if h.ram != NOT_RAM {
            self.mem.write_store(h.ram, data);
            if let Some(w) = self.written {
                w(h.pa, data.len() as u64);
            }
            return;
        }
        let pa = h.pa;
        if self.mem.write(pa, data).is_ok() {
            return;
        }
        tm_memory::device_write(pa, data, |a, n, v| self.platform.mmio_write(a, n, v));
    }

    /// The physical address of an atomic access (aligned, inside one page), translated for a store.
    fn atomic_pa(&mut self, st: &ArchState, va: u64) -> Result<u64, Fault> {
        Ok(self
            .tlb
            .lookup(st, self.mem, va, Access::of(st, true, false))?
            .pa)
    }
}

impl Memory for TlbMem<'_> {
    fn read(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Fault> {
        let [(h0, n0), (h1, n1)] = self.pieces(st, va, out.len(), Access::of(st, false, false))?;
        self.read_phys(h0, &mut out[..n0]);
        if n1 != 0 {
            self.read_phys(h1, &mut out[n0..]);
        }
        Ok(())
    }

    fn write(&mut self, st: &ArchState, va: u64, data: &[u8]) -> Result<(), Fault> {
        let [(h0, n0), (h1, n1)] = self.pieces(st, va, data.len(), Access::of(st, true, false))?;
        self.write_phys(h0, &data[..n0]);
        if n1 != 0 {
            self.write_phys(h1, &data[n0..]);
        }
        Ok(())
    }

    fn fetch16(&mut self, st: &ArchState, va: u64) -> Result<u16, Fault> {
        let a = Access::of(st, false, true);
        let h = self.tlb.lookup(st, self.mem, va, a)?;
        if h.ram != NOT_RAM {
            let mut w = [0u8; 2];
            self.mem.read_store(h.ram, &mut w);
            return Ok(u16::from_le_bytes(w));
        }
        self.mem.read_u16(h.pa).map_err(|_| Fault {
            kind: FaultKind::Access,
            va,
            write: false,
            fetch: true,
        })
    }

    fn fetch(&mut self, st: &ArchState, va: u64) -> Result<(u32, u32), Fault> {
        let user = st.level == crate::arch::level::U;
        let (page, u, generation, ram) = self.tlb.fetch_page;
        let o = va & 0xfff;
        if page == (va >> 12) + 1 && u == user && generation == self.tlb.table.generation() {
            let mut w = [0u8; 2];
            self.mem.read_store(ram + o, &mut w);
            let lo = u16::from_le_bytes(w);
            if crate::rvc::length(lo) == 2 {
                return Ok((lo as u32, 2));
            }
            if o <= 0xffc {
                self.mem.read_store(ram + o + 2, &mut w);
                return Ok((lo as u32 | (u16::from_le_bytes(w) as u32) << 16, 4));
            }
        }
        let h = self
            .tlb
            .lookup(st, self.mem, va, Access::of(st, false, true))?;
        if h.ram != NOT_RAM {
            self.tlb.fetch_page = ((va >> 12) + 1, user, self.tlb.table.generation(), h.ram - o);
        }
        let lo = self.fetch16(st, va)?;
        if crate::rvc::length(lo) == 2 {
            return Ok((lo as u32, 2));
        }
        let hi = self.fetch16(st, va.wrapping_add(2))?;
        Ok((lo as u32 | (hi as u32) << 16, 4))
    }

    fn cas(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<u64, Fault> {
        let pa = self.atomic_pa(st, va)?;
        loop {
            let mut b = [0u8; 8];
            if self.mem.read(pa, &mut b[..size as usize]).is_err() {
                // (not RAM: a device's register, not atomically)
                return Err(as_store(Fault {
                    kind: FaultKind::Access,
                    va,
                    write: true,
                    fetch: false,
                }));
            }
            let v = u64::from_le_bytes(b);
            if v != old {
                return Ok(v);
            }
            match self.mem.compare_exchange(pa, size, old, new) {
                Ok(true) => return Ok(old),
                Ok(false) => continue,
                Err(_) => unreachable!("read as RAM just before"),
            }
        }
    }

    fn cas16(&mut self, st: &ArchState, va: u64, old: u128, new: u128) -> Result<u128, Fault> {
        let pa = self.atomic_pa(st, va)?;
        let not_ram = Fault {
            kind: FaultKind::Access,
            va,
            write: true,
            fetch: false,
        };
        loop {
            let mut b = [0u8; 16];
            self.mem.read(pa, &mut b).map_err(|_| not_ram)?;
            let v = u128::from_le_bytes(b);
            if v != old {
                return Ok(v);
            }
            if self
                .mem
                .compare_exchange_16(pa, old, new)
                .map_err(|_| not_ram)?
            {
                return Ok(old);
            }
        }
    }

    fn amo(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        f: &mut dyn FnMut(u64) -> u64,
    ) -> Result<u64, Fault> {
        let pa = self.atomic_pa(st, va)?;
        let mask = if size == 8 {
            u64::MAX
        } else {
            (1 << (8 * size)) - 1
        };
        loop {
            let mut b = [0u8; 8];
            if self.mem.read(pa, &mut b[..size as usize]).is_err() {
                return Err(Fault {
                    kind: FaultKind::Access,
                    va,
                    write: true,
                    fetch: false,
                });
            }
            let old = u64::from_le_bytes(b);
            if let Ok(true) = self.mem.compare_exchange(pa, size, old, f(old) & mask) {
                return Ok(old);
            }
        }
    }

    fn platform(&mut self) -> &mut dyn Platform {
        self.platform
    }

    fn phys(&self) -> Option<&PhysMem> {
        Some(self.mem)
    }
}
