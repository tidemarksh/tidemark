//! The interpreter's memory: translations remembered per page (a TLB), forgotten when the system semantics say
//! translations changed (any TLB effect, a change of the translation registers or of the exception level).

use crate::arch::ArchState;
use crate::exc::{Fault, FaultKind};
use crate::mem::{Memory, Priv};
use crate::mmu::{Access, translate, untag};
use crate::platform::Platform;
use tm_memory::PhysMem;

/// (small enough to stay in the host's L2 cache: a larger one was slower)
const ENTRIES: usize = 512;
/// read, write, fetch, each at EL1 and at EL0
const KINDS: usize = 6;

#[derive(Clone, Copy)]
struct Entry {
    /// the virtual page + 1 (0: empty)
    tag: u64,
    /// the TLB's generation when it was made: older ones are forgotten
    generation: u64,
    pa_page: u64,
    device: bool,
    /// where the page is in the backing store (`NOT_RAM`: not RAM)
    ram: u64,
}

const NOT_RAM: u64 = u64::MAX;

const EMPTY: Entry = Entry {
    tag: 0,
    generation: 0,
    pa_page: 0,
    device: false,
    ram: NOT_RAM,
};

/// A translated address: physical, whether device memory, and the byte's place in the backing store.
#[derive(Clone, Copy)]
struct Hit {
    pa: u64,
    device: bool,
    ram: u64,
}

pub struct Tlb {
    entries: Vec<Entry>,
    /// forgetting every entry is a new generation (not a pass over the entries)
    generation: u64,
    /// the page instructions were last fetched from: (virtual page + 1, whether EL0's, the generation, its place in
    /// the backing store)
    fetch_page: (u64, bool, u64, u64),
}

impl Default for Tlb {
    fn default() -> Tlb {
        Tlb {
            entries: vec![EMPTY; ENTRIES * KINDS],
            generation: 1,
            fetch_page: (0, false, 0, 0),
        }
    }
}

impl Tlb {
    pub fn flush(&mut self) {
        self.generation += 1;
    }

    /// The physical address `va` is fetched from, as remembered or walked.
    pub fn fetch_pa(&mut self, st: &ArchState, mem: &PhysMem, va: u64) -> Result<u64, Fault> {
        let a = Access {
            write: false,
            fetch: true,
            el0: st.pstate.el == 0,
        };
        Ok(self.lookup(st, mem, va, a)?.pa)
    }

    fn slot(kind: usize, va: u64) -> usize {
        kind * ENTRIES + ((va >> 12) as usize & (ENTRIES - 1))
    }

    /// The translation of `va` (untagged already) for the access `a`, remembered or walked.
    fn lookup(&mut self, st: &ArchState, mem: &PhysMem, va: u64, a: Access) -> Result<Hit, Fault> {
        let kind = (if a.fetch { 2 } else { a.write as usize }) + if a.el0 { 3 } else { 0 };
        let i = Self::slot(kind, va);
        let e = self.entries[i];
        let page = va >> 12;
        let low = va & 0xfff;
        if e.tag == page + 1 && e.generation == self.generation {
            return Ok(Hit {
                pa: e.pa_page << 12 | low,
                device: e.device,
                ram: if e.ram == NOT_RAM {
                    NOT_RAM
                } else {
                    e.ram + low
                },
            });
        }
        let t = translate(st, mem, va, a)?;
        let pa_page = t.pa >> 12;
        let ram = mem.locate(pa_page << 12, 4096).unwrap_or(NOT_RAM);
        self.entries[i] = Entry {
            tag: page + 1,
            generation: self.generation,
            pa_page,
            device: t.device,
            ram,
        };
        Ok(Hit {
            pa: t.pa,
            device: t.device,
            ram: if ram == NOT_RAM { NOT_RAM } else { ram + low },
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

/// A page's translation as the runtime of translated code wants it: the physical address of `va`, whether it is
/// device memory, and where `va` is in the RAM's backing store (`None`: not RAM).
#[derive(Clone, Copy, Debug)]
pub struct PageHit {
    pub pa: u64,
    pub device: bool,
    pub ram: Option<u64>,
}

fn access(st: &ArchState, write: bool, fetch: bool, p: Priv) -> Access {
    Access {
        write,
        fetch,
        el0: st.pstate.el == 0 || p == Priv::Unprivileged,
    }
}

impl TlbMem<'_> {
    /// The translation of `va` (untagged) for a read (`write`: a write) at the processor's level, or as EL0's
    /// (`p`), as remembered or walked.
    pub fn page(
        &mut self,
        st: &ArchState,
        va: u64,
        write: bool,
        p: Priv,
    ) -> Result<PageHit, Fault> {
        let h = self
            .tlb
            .lookup(st, self.mem, va, access(st, write, false, p))?;
        Ok(PageHit {
            pa: h.pa,
            device: h.device,
            ram: (h.ram != NOT_RAM).then_some(h.ram),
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
        let va = if a.fetch { va } else { untag(st, va) };
        let first = (4096 - (va & 0xfff) as usize).min(len);
        let h0 = self.tlb.lookup(st, self.mem, va, a)?;
        if h0.device && va & (len.next_power_of_two() as u64 - 1) != 0 {
            return Err(Fault {
                kind: FaultKind::Alignment,
                va,
                write: a.write,
                fetch: a.fetch,
            });
        }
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
            // SAFETY: the page was located in the backing store when the entry was made, and the map has not
            // changed since (the TLB is flushed whenever the vCPU starts a run, after any change of the map)
            unsafe {
                std::ptr::copy_nonoverlapping(
                    self.mem.host_ptr().add(h.ram as usize),
                    out.as_mut_ptr(),
                    out.len(),
                )
            };
            return;
        }
        let pa = h.pa;
        if self.mem.read(pa, out).is_ok() {
            return;
        }
        let mut k = 0;
        while k < out.len() {
            let a = pa + k as u64;
            let n = [8usize, 4, 2, 1]
                .into_iter()
                .find(|n| a.is_multiple_of(*n as u64) && k + n <= out.len())
                .unwrap();
            let v = self.platform.mmio_read(a, n as u32);
            out[k..k + n].copy_from_slice(&v.to_le_bytes()[..n]);
            k += n;
        }
    }

    fn write_phys(&mut self, h: Hit, data: &[u8]) {
        if h.ram != NOT_RAM {
            // SAFETY: as in `read_phys`
            unsafe {
                std::ptr::copy_nonoverlapping(
                    data.as_ptr(),
                    self.mem.host_ptr().add(h.ram as usize),
                    data.len(),
                )
            };
            if let Some(w) = self.written {
                w(h.pa, data.len() as u64);
            }
            return;
        }
        let pa = h.pa;
        if self.mem.write(pa, data).is_ok() {
            return;
        }
        let mut k = 0;
        while k < data.len() {
            let a = pa + k as u64;
            let n = [8usize, 4, 2, 1]
                .into_iter()
                .find(|n| a.is_multiple_of(*n as u64) && k + n <= data.len())
                .unwrap();
            let mut b = [0u8; 8];
            b[..n].copy_from_slice(&data[k..k + n]);
            self.platform.mmio_write(a, n as u32, u64::from_le_bytes(b));
            k += n;
        }
    }
}

impl Memory for TlbMem<'_> {
    fn read(&mut self, st: &ArchState, va: u64, out: &mut [u8], p: Priv) -> Result<(), Fault> {
        let [(h0, n0), (h1, n1)] = self.pieces(st, va, out.len(), access(st, false, false, p))?;
        self.read_phys(h0, &mut out[..n0]);
        if n1 != 0 {
            self.read_phys(h1, &mut out[n0..]);
        }
        Ok(())
    }

    fn write(&mut self, st: &ArchState, va: u64, data: &[u8], p: Priv) -> Result<(), Fault> {
        let [(h0, n0), (h1, n1)] = self.pieces(st, va, data.len(), access(st, true, false, p))?;
        self.write_phys(h0, &data[..n0]);
        if n1 != 0 {
            self.write_phys(h1, &data[n0..]);
        }
        Ok(())
    }

    fn fetch(&mut self, st: &ArchState, va: u64) -> Result<u32, Fault> {
        let a = access(st, false, true, Priv::Current);
        let (page, el0, generation, ram) = self.tlb.fetch_page;
        if page == (va >> 12) + 1 && el0 == a.el0 && generation == self.tlb.generation {
            // SAFETY: as in `read_phys` (an aligned word inside the page)
            return Ok(unsafe {
                (self.mem.host_ptr().add((ram + (va & 0xfff)) as usize) as *const u32)
                    .read_unaligned()
            });
        }
        let h = self.tlb.lookup(st, self.mem, va, a)?;
        if h.ram != NOT_RAM {
            self.tlb.fetch_page = (
                (va >> 12) + 1,
                a.el0,
                self.tlb.generation,
                h.ram - (va & 0xfff),
            );
            // SAFETY: as in `read_phys` (an aligned word inside the page)
            return Ok(unsafe {
                (self.mem.host_ptr().add(h.ram as usize) as *const u32).read_unaligned()
            });
        }
        self.mem.read_u32(h.pa).map_err(|_| Fault {
            kind: FaultKind::External,
            va,
            write: false,
            fetch: true,
        })
    }

    fn compare_exchange(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u128,
        new: u128,
        p: Priv,
    ) -> Result<bool, Fault> {
        let a = access(st, true, false, p);
        let [(h0, n0), _] = self.pieces(st, va, size as usize, a)?;
        if size <= 8
            && n0 == size as usize
            && let Ok(done) = self
                .mem
                .compare_exchange(h0.pa, size, old as u64, new as u64)
        {
            return Ok(done);
        }
        // (a pair of 64-bit registers: LDXP and STXP, as Linux's cmpxchg_double; atomic with the other processors')
        if size == 16
            && n0 == 16
            && let Ok(done) = self.mem.compare_exchange_16(h0.pa, old, new)
        {
            return Ok(done);
        }
        let n = size as usize;
        let mut b = [0u8; 16];
        self.read(st, va, &mut b[..n], p)?;
        if u128::from_le_bytes(b) != old {
            return Ok(false);
        }
        self.write(st, va, &new.to_le_bytes()[..n], p)?;
        Ok(true)
    }

    fn platform(&mut self) -> &mut dyn Platform {
        self.platform
    }

    fn phys(&self) -> Option<&PhysMem> {
        Some(self.mem)
    }
}
