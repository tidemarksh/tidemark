//! Stage 1 translation of the EL1&0 regime (VMSAv8-64) with the 4 KiB granule: the walk of the guest's translation
//! tables for one virtual address, the permission checks, AT's result, and memory by virtual address that walks
//! every time ([`WalkMem`]).
//!
//! As for x86 (`tm_cpu_x86_64::paging`), this is the meaning of a translation; an engine may remember results (a
//! TLB) until the system semantics say they changed ([`crate::step::SysEffect`]).
//!
//! Armv8.0 without the hardware update of the access and dirty flags: a descriptor whose access flag is clear
//! faults. Without PAN. Top-byte-ignore (TCR_EL1.TBI0, TBI1) applies to data accesses.

use tm_memory::PhysMem;

use crate::arch::ArchState;
use crate::exc::{Fault, FaultKind};
use crate::mem::{Memory, Priv};
use crate::platform::Platform;

/// What an access is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub write: bool,
    pub fetch: bool,
    /// checked as EL0's
    pub el0: bool,
}

/// A translation: the physical address and whether it is device memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Translation {
    pub pa: u64,
    pub device: bool,
    /// the memory attributes (MAIR_EL1's byte) and shareability, for PAR_EL1
    pub attr: u8,
    pub sh: u8,
}

/// The most physical address bits (ID_AA64MMFR0_EL1.PARange: 40).
pub const PA_BITS: u32 = 40;

/// The virtual address with its tag removed when top-byte-ignore applies (data accesses).
pub fn untag(st: &ArchState, va: u64) -> u64 {
    let tcr = st.sys.tcr_el1;
    let upper = va >> 55 & 1 != 0;
    let tbi = if upper { tcr >> 38 & 1 } else { tcr >> 37 & 1 };
    if tbi != 0 {
        (((va << 8) as i64) >> 8) as u64
    } else {
        va
    }
}

fn fault(kind: FaultKind, va: u64, a: Access) -> Fault {
    Fault {
        kind,
        va,
        write: a.write,
        fetch: a.fetch,
    }
}

/// Translate `va` (already untagged for a data access) for the access `a`.
pub fn translate(st: &ArchState, mem: &PhysMem, va: u64, a: Access) -> Result<Translation, Fault> {
    if !st.mmu_on() {
        // the MMU off: the address is the physical address; data is device memory, instructions normal memory
        if va >> PA_BITS != 0 {
            return Err(fault(FaultKind::AddressSize(0), va, a));
        }
        return Ok(Translation {
            pa: va,
            device: !a.fetch,
            attr: if a.fetch { 0xff } else { 0 },
            sh: 0,
        });
    }
    let tcr = st.sys.tcr_el1;
    let upper = va >> 63 != 0;
    let (tsz, epd, ttbr) = if upper {
        ((tcr >> 16 & 0x3f) as u32, tcr >> 23 & 1, st.sys.ttbr1_el1)
    } else {
        ((tcr & 0x3f) as u32, tcr >> 7 & 1, st.sys.ttbr0_el1)
    };
    let tsz = tsz.clamp(16, 39);
    let in_bits = 64 - tsz;
    // the bits above the input range must all equal the range's
    let top = va >> in_bits;
    let ok = if upper {
        top == (u64::MAX >> in_bits)
    } else {
        top == 0
    };
    if !ok || epd != 0 {
        return Err(fault(FaultKind::Translation(0), va, a));
    }
    let ips = match tcr >> 32 & 7 {
        0 => 32,
        1 => 36,
        _ => 40,
    }
    .min(PA_BITS);
    let mut level: u32 = match in_bits {
        40..=48 => 0,
        31..=39 => 1,
        22..=30 => 2,
        _ => 3,
    };
    // the table base: TTBR's BADDR, aligned to the table's size at the first level
    let first_bits = in_bits - (39 - 9 * level);
    let align = first_bits + 3;
    let mut table = ttbr & 0x0000_ffff_ffff_fffe & !((1u64 << align) - 1);
    if table >> ips != 0 {
        return Err(fault(FaultKind::AddressSize(level as u8), va, a));
    }
    // hierarchical limits from table descriptors: no EL0 access, read only, no EL0 execution, no EL1 execution
    let (mut ap_no_el0, mut ap_ro, mut uxn_t, mut pxn_t) = (false, false, false, false);
    loop {
        let shift = 39 - 9 * level;
        let index = (va >> shift) & 0x1ff;
        // (the first level's index has the bits of the input range only)
        let index = if shift + 9 <= in_bits {
            index
        } else {
            index & ((1 << (in_bits - shift)) - 1)
        };
        let at = table + index * 8;
        let desc = mem
            .read_u64(at)
            .map_err(|_| fault(FaultKind::External, va, a))?;
        if desc & 1 == 0 {
            return Err(fault(FaultKind::Translation(level as u8), va, a));
        }
        let is_table = desc & 2 != 0;
        if level < 3 && is_table {
            let next = desc & 0x0000_ffff_ffff_f000;
            if next >> ips != 0 {
                return Err(fault(FaultKind::AddressSize(level as u8), va, a));
            }
            ap_no_el0 |= desc >> 61 & 1 != 0;
            ap_ro |= desc >> 62 & 1 != 0;
            uxn_t |= desc >> 60 & 1 != 0;
            pxn_t |= desc >> 59 & 1 != 0;
            table = next;
            level += 1;
            continue;
        }
        // a block at level 0, or a "block" at level 3, is invalid
        if level == 0 || (level == 3 && !is_table) {
            return Err(fault(FaultKind::Translation(level as u8), va, a));
        }
        let oa_mask = !((1u64 << shift) - 1) & 0x0000_ffff_ffff_ffff;
        let oa = desc & oa_mask;
        if oa >> ips != 0 {
            return Err(fault(FaultKind::AddressSize(level as u8), va, a));
        }
        if desc >> 10 & 1 == 0 {
            return Err(fault(FaultKind::AccessFlag(level as u8), va, a));
        }
        let ap1 = desc >> 6 & 1 != 0 && !ap_no_el0;
        let ap2 = desc >> 7 & 1 != 0 || ap_ro;
        let uxn = desc >> 54 & 1 != 0 || uxn_t;
        let pxn = desc >> 53 & 1 != 0 || pxn_t;
        let wxn = st.sys.sctlr_el1 >> 19 & 1 != 0;
        let writable = !ap2;
        let el0_ok = ap1;
        let perm_ok = if a.fetch {
            if a.el0 {
                el0_ok && !uxn && !(wxn && writable)
            } else {
                // EL1 does not execute what EL0 may write
                !pxn && !(el0_ok && writable) && !(wxn && writable)
            }
        } else if a.el0 {
            el0_ok && (!a.write || writable)
        } else {
            !a.write || writable
        };
        if !perm_ok {
            return Err(fault(FaultKind::Permission(level as u8), va, a));
        }
        let attr = (st.sys.mair_el1 >> (8 * (desc >> 2 & 7))) as u8;
        return Ok(Translation {
            pa: oa | (va & !oa_mask & ((1u64 << shift) - 1)),
            device: attr >> 4 == 0,
            attr,
            sh: (desc >> 8 & 3) as u8,
        });
    }
}

/// AT S1E1R, S1E1W, S1E0R, S1E0W: the translation of `va` as PAR_EL1 holds it.
pub fn at<M: Memory + ?Sized>(
    st: &ArchState,
    mem: &mut M,
    va: u64,
    write: bool,
    user: bool,
) -> u64 {
    match mem.phys() {
        Some(pm) => par(st, pm, va, write, user),
        // (memory without physical memory behind it, as in tests: a translation fault at level 0)
        None => (FaultKind::Translation(0).status() as u64) << 1 | 1,
    }
}

/// AT's result for a translation done with physical memory at hand.
pub fn par(st: &ArchState, mem: &PhysMem, va: u64, write: bool, user: bool) -> u64 {
    let a = Access {
        write,
        fetch: false,
        el0: user,
    };
    match translate(st, mem, untag(st, va), a) {
        Ok(t) => ((t.attr as u64) << 56) | (t.pa & 0x0000_ffff_ffff_f000) | ((t.sh as u64) << 7),
        Err(f) => (f.kind.status() as u64) << 1 | 1,
    }
}

/// Memory by virtual address with nothing cached: every access walks.
pub struct WalkMem<'a> {
    pub mem: &'a PhysMem,
    pub platform: &'a mut dyn Platform,
}

impl WalkMem<'_> {
    fn access(st: &ArchState, write: bool, fetch: bool, p: Priv) -> Access {
        Access {
            write,
            fetch,
            el0: st.pstate.el == 0 || p == Priv::Unprivileged,
        }
    }

    /// The translated pieces of `va..va + len` (at most two: an access crosses one page boundary at most).
    fn pieces(
        &self,
        st: &ArchState,
        va: u64,
        len: usize,
        a: Access,
    ) -> Result<[(Translation, usize); 2], Fault> {
        let va = if a.fetch { va } else { untag(st, va) };
        let first = (4096 - (va & 0xfff) as usize).min(len);
        let t0 = translate(st, self.mem, va, a)?;
        // device memory: every access must be aligned
        if t0.device && va & (len.next_power_of_two() as u64 - 1) != 0 {
            return Err(fault(FaultKind::Alignment, va, a));
        }
        let t1 = if first < len {
            translate(st, self.mem, va.wrapping_add(first as u64), a)?
        } else {
            t0
        };
        Ok([(t0, first), (t1, len - first)])
    }

    fn read_phys(&mut self, pa: u64, out: &mut [u8]) {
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

    fn write_phys(&mut self, pa: u64, data: &[u8]) {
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

impl Memory for WalkMem<'_> {
    fn read(&mut self, st: &ArchState, va: u64, out: &mut [u8], p: Priv) -> Result<(), Fault> {
        let [(t0, n0), (t1, n1)] =
            self.pieces(st, va, out.len(), Self::access(st, false, false, p))?;
        self.read_phys(t0.pa, &mut out[..n0]);
        if n1 != 0 {
            self.read_phys(t1.pa, &mut out[n0..]);
        }
        Ok(())
    }

    fn write(&mut self, st: &ArchState, va: u64, data: &[u8], p: Priv) -> Result<(), Fault> {
        let [(t0, n0), (t1, n1)] =
            self.pieces(st, va, data.len(), Self::access(st, true, false, p))?;
        self.write_phys(t0.pa, &data[..n0]);
        if n1 != 0 {
            self.write_phys(t1.pa, &data[n0..]);
        }
        Ok(())
    }

    fn fetch(&mut self, st: &ArchState, va: u64) -> Result<u32, Fault> {
        let t = translate(
            st,
            self.mem,
            va,
            Self::access(st, false, true, Priv::Current),
        )?;
        let mut b = [0u8; 4];
        self.mem.read(t.pa, &mut b).map_err(|_| {
            fault(
                FaultKind::External,
                va,
                Self::access(st, false, true, Priv::Current),
            )
        })?;
        Ok(u32::from_le_bytes(b))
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
        let a = Self::access(st, true, false, p);
        let [(t0, n0), _] = self.pieces(st, va, size as usize, a)?;
        if size <= 8
            && n0 == size as usize
            && let Ok(done) = self
                .mem
                .compare_exchange(t0.pa, size, old as u64, new as u64)
        {
            return Ok(done);
        }
        // a pair of doublewords, a page-crossing or device access: compared and written (not atomic with respect
        // to other processors)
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
