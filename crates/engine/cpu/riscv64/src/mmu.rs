//! Address translation (Sv39, Sv48, Sv57, with Svnapot and Svpbmt): the walk of the page tables for one virtual
//! address and the permission checks.
//!
//! As for the other instruction sets, this is the meaning of a translation; an engine may remember results (a TLB)
//! until the system semantics say they changed ([`crate::step::SysEffect`]). The accessed and dirty bits are not set
//! by the processor (Svade): a page whose A bit is clear, or written while its D bit is clear, faults. The memory
//! types of Svpbmt are accepted and change nothing (in this machine a physical address is RAM or a device whatever
//! the page tables say).

use tm_memory::PhysMem;

use crate::arch::{ArchState, level, sstatus};
use crate::exc::{Fault, FaultKind};

/// What an access is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub write: bool,
    pub fetch: bool,
    /// made at U-mode
    pub user: bool,
    /// S-mode may reach U-mode pages (`sstatus.SUM`), and loads may read execute-only pages (`sstatus.MXR`)
    pub sum: bool,
    pub mxr: bool,
}

impl Access {
    /// An access made by the processor in its state now.
    pub fn of(st: &ArchState, write: bool, fetch: bool) -> Access {
        let s = st.csr.sstatus;
        Access {
            write,
            fetch,
            user: st.level == level::U,
            sum: s & sstatus::SUM != 0,
            mxr: s & sstatus::MXR != 0,
        }
    }
}

/// A translation: the physical address; the bytes the leaf maps, and whether it is global (it stays when the
/// address space changes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Translation {
    pub pa: u64,
    pub size: u64,
    pub global: bool,
}

/// The physical address bits.
pub const PA_BITS: u32 = 56;

/// Bits of a page table entry.
pub mod pte {
    pub const V: u64 = 1 << 0;
    pub const R: u64 = 1 << 1;
    pub const W: u64 = 1 << 2;
    pub const X: u64 = 1 << 3;
    pub const U: u64 = 1 << 4;
    pub const G: u64 = 1 << 5;
    pub const A: u64 = 1 << 6;
    pub const D: u64 = 1 << 7;
    /// Svpbmt's memory type (bits 62..61; 3 is reserved)
    pub const PBMT: u64 = 3 << 61;
    /// Svnapot's naturally aligned power-of-two range
    pub const N: u64 = 1 << 63;
    /// bits 60..54: reserved
    pub const RESERVED: u64 = 0x7f << 54;
    pub const PPN: u64 = ((1 << 44) - 1) << 10;
}

fn fault(va: u64, a: Access, kind: FaultKind) -> Fault {
    Fault {
        kind,
        va,
        write: a.write,
        fetch: a.fetch,
    }
}

/// The page table levels of a `satp` mode (Sv39, Sv48, Sv57); `None` for bare (and the modes there are not).
pub fn levels(mode: u64) -> Option<u32> {
    match mode {
        8 => Some(3),
        9 => Some(4),
        10 => Some(5),
        _ => None,
    }
}

/// Translate `va` for the access `a` with the page tables `satp` names.
pub fn translate_satp(satp: u64, mem: &PhysMem, va: u64, a: Access) -> Result<Translation, Fault> {
    let Some(n) = levels(satp >> 60) else {
        // bare: the virtual address is the physical address
        if va >> PA_BITS != 0 {
            return Err(fault(va, a, FaultKind::Access));
        }
        return Ok(Translation {
            pa: va,
            size: 4096,
            global: false,
        });
    };
    // the bits above the virtual address must all equal its top bit
    let va_bits = 12 + 9 * n;
    if (((va << (64 - va_bits)) as i64) >> (64 - va_bits)) as u64 != va {
        return Err(fault(va, a, FaultKind::Page));
    }
    let mut table = (satp & ((1 << 44) - 1)) << 12;
    let mut global = false;
    let mut l = n - 1;
    loop {
        let index = (va >> (12 + 9 * l)) & 0x1ff;
        let e = mem
            .read_u64(table + index * 8)
            .map_err(|_| fault(va, a, FaultKind::Access))?;
        let page = || fault(va, a, FaultKind::Page);
        if e & pte::V == 0 || e & pte::RESERVED != 0 || e & pte::PBMT == pte::PBMT {
            return Err(page());
        }
        global |= e & pte::G != 0;
        let ppn = (e & pte::PPN) >> 10;
        if e & (pte::R | pte::W | pte::X) == 0 {
            // a pointer to the next level: its D, A, U, N and memory type are reserved
            if e & (pte::D | pte::A | pte::U | pte::N | pte::PBMT) != 0 || l == 0 {
                return Err(page());
            }
            table = ppn << 12;
            l -= 1;
            continue;
        }
        // a leaf: write without read is reserved
        if e & pte::W != 0 && e & pte::R == 0 {
            return Err(page());
        }
        let mut size = 1u64 << (12 + 9 * l);
        let mut ppn = ppn;
        if e & pte::N != 0 {
            // Svnapot: only a 4 KiB leaf, whose PPN's low four bits say 64 KiB
            if l != 0 || ppn & 0xf != 0b1000 {
                return Err(page());
            }
            size = 64 << 10;
            ppn &= !0xf;
        } else if ppn & ((1 << (9 * l)) - 1) != 0 {
            // a misaligned superpage
            return Err(page());
        }
        let user_page = e & pte::U != 0;
        let allowed = if a.user {
            user_page
        } else {
            // S-mode never executes U-mode pages, and reaches their data only with SUM
            !user_page || (a.sum && !a.fetch)
        };
        let perm = if a.fetch {
            e & pte::X != 0
        } else if a.write {
            e & pte::W != 0
        } else {
            e & pte::R != 0 || (a.mxr && e & pte::X != 0)
        };
        if !allowed || !perm {
            return Err(page());
        }
        // Svade
        if e & pte::A == 0 || (a.write && e & pte::D == 0) {
            return Err(page());
        }
        let base = ppn << 12;
        return Ok(Translation {
            pa: (base & !(size - 1)) | (va & (size - 1)),
            size,
            global,
        });
    }
}

/// The address a U-mode data access (a load, a store, an AMO, a cache-block operation) of `va` uses, with
/// `senvcfg.PMM`'s pointer masking (Ssnpm, which gives U-mode Supm): its top PMLEN bits (7 or 16) replaced by copies
/// of the bit below them, as translated addresses are; else `va` itself. (No masking at S-mode: that would be the
/// machine's menvcfg, Smnpm.)
pub fn masked(st: &ArchState, va: u64) -> u64 {
    if st.level != level::U {
        return va;
    }
    let pmlen = match (st.csr.senvcfg >> 32) & 3 {
        2 => 7,
        3 => 16,
        _ => return va,
    };
    (((va << pmlen) as i64) >> pmlen) as u64
}

/// Translate `va` for the access `a` in the processor's state now.
pub fn translate(st: &ArchState, mem: &PhysMem, va: u64, a: Access) -> Result<Translation, Fault> {
    translate_satp(st.csr.satp, mem, va, a)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tm_memory::Region;

    fn mem() -> PhysMem {
        PhysMem::alloc(
            1 << 20,
            vec![Region {
                guest: 0x8000_0000,
                len: 1 << 20,
                offset: 0,
            }],
            None,
        )
    }

    const RWXAD: u64 = pte::V | pte::R | pte::W | pte::X | pte::A | pte::D;

    fn access(write: bool, fetch: bool, user: bool) -> Access {
        Access {
            write,
            fetch,
            user,
            sum: false,
            mxr: false,
        }
    }

    #[test]
    fn sv39_walks_a_4k_page_and_a_gigapage() {
        let m = mem();
        let root = 0x8000_0000u64;
        let mid = root + 0x1000;
        let leaf = root + 0x2000;
        // va 0x4000_1234 -> pa 0x8005_0234 through three levels; va 0x80_0000_0000 range: a 1 GiB leaf at index 2
        m.write_u64(root + 8, (mid >> 12) << 10 | pte::V).unwrap();
        m.write_u64(mid, (leaf >> 12) << 10 | pte::V).unwrap();
        m.write_u64(leaf + 8, (0x8005_0000u64 >> 12) << 10 | RWXAD | pte::U)
            .unwrap();
        m.write_u64(root + 16, (0x8000_0000u64 >> 12) << 10 | RWXAD)
            .unwrap();
        let satp = 8 << 60 | root >> 12;
        let t = translate_satp(satp, &m, 0x4000_1234, access(false, false, true)).unwrap();
        assert_eq!((t.pa, t.size), (0x8005_0234, 4096));
        let t = translate_satp(satp, &m, 0x8000_5678, access(true, false, false)).unwrap();
        assert_eq!((t.pa, t.size), (0x8000_5678, 1 << 30));
        // S-mode reaches the U page's data only with SUM, and never executes it
        let s = access(false, false, false);
        assert!(translate_satp(satp, &m, 0x4000_1234, s).is_err());
        let sum = Access { sum: true, ..s };
        assert!(translate_satp(satp, &m, 0x4000_1234, sum).is_ok());
        let fetch = Access { fetch: true, ..sum };
        assert!(translate_satp(satp, &m, 0x4000_1234, fetch).is_err());
        // a non-canonical address faults
        let e = translate_satp(satp, &m, 0x40_0000_0000, access(false, false, false)).unwrap_err();
        assert_eq!(e.kind, FaultKind::Page);
    }

    #[test]
    fn svade_faults_without_the_accessed_or_dirty_bit() {
        let m = mem();
        let root = 0x8000_0000u64;
        m.write_u64(
            root,
            (0x8000_0000u64 >> 12) << 10 | pte::V | pte::R | pte::W | pte::A,
        )
        .unwrap();
        let satp = 8 << 60 | root >> 12;
        assert!(translate_satp(satp, &m, 0x10, access(false, false, false)).is_ok());
        let e = translate_satp(satp, &m, 0x10, access(true, false, false)).unwrap_err();
        assert!(e.write && e.kind == FaultKind::Page);
    }

    #[test]
    fn senvcfg_pmm_masks_u_mode_data_addresses() {
        let m = mem();
        let root = 0x8000_0000u64;
        let (mid, leaf) = (root + 0x1000, root + 0x2000);
        m.write_u64(root + 8, (mid >> 12) << 10 | pte::V).unwrap();
        m.write_u64(mid, (leaf >> 12) << 10 | pte::V).unwrap();
        m.write_u64(leaf + 8, (0x8005_0000u64 >> 12) << 10 | RWXAD | pte::U)
            .unwrap();
        let mut st = ArchState {
            level: level::U,
            ..Default::default()
        };
        st.csr.satp = 8 << 60 | root >> 12;
        let mut tlb = crate::tlb::Tlb::default();
        let tagged = 0xfe00_0000_4000_1234u64;
        let data = Access::of(&st, false, false);
        // without masking a tagged pointer is not canonical; with PMLEN 7 or 16, its tag is ignored for data
        assert!(tlb.lookup(&st, &m, tagged, data).is_err());
        for pmm in [2u64, 3] {
            st.csr.senvcfg = pmm << 32;
            tlb.flush();
            assert_eq!(tlb.lookup(&st, &m, tagged, data).unwrap().pa, 0x8005_0234);
            // (not for instruction fetches)
            assert!(
                tlb.lookup(&st, &m, tagged, Access::of(&st, false, true))
                    .is_err()
            );
        }
        // PMLEN 7 keeps bit 56: a tag that reaches it is not ignored
        st.csr.senvcfg = 2 << 32;
        tlb.flush();
        assert!(tlb.lookup(&st, &m, 0x0100_0000_4000_1234, data).is_err());
        // (S-mode: no masking)
        st.level = level::S;
        st.csr.senvcfg = 3 << 32;
        tlb.flush();
        assert!(
            tlb.lookup(&st, &m, tagged, Access::of(&st, false, false))
                .is_err()
        );
    }
}
