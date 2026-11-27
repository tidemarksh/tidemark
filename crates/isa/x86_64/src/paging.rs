//! 4-level paging: the walk of the guest's paging structures for one linear address.
//!
//! This is the meaning of a translation. How an engine remembers the results (a software TLB or anything else) is
//! its own business; it may keep using a result until the system semantics return the `SysEffect` that invalidates
//! it.
//!
//! The model: MAXPHYADDR is [`PHYS_BITS`]; no SMEP, SMAP, protection keys or 5-level paging (the machine's CPUID
//! must not offer them).

use crate::arch::ArchState;
use crate::effect::{Access, Exception};
use tm_memory::PhysMem;

/// Width of a guest-physical address (CPUID leaf 0x8000_0008 must report the same).
pub const PHYS_BITS: u32 = 40;
const ADDR_MASK: u64 = ((1u64 << PHYS_BITS) - 1) & !0xfff;
const RSVD_HI: u64 = 0x000f_ffff_ffff_ffff & !((1u64 << PHYS_BITS) - 1);

/// Page-fault error code bits.
pub mod pf {
    pub const P: u32 = 1;
    pub const W: u32 = 2;
    pub const U: u32 = 4;
    pub const RSVD: u32 = 8;
    pub const I: u32 = 16;
}

/// The parts of the processor state a walk depends on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PagingMode {
    /// CR0.PG
    pub paging: bool,
    /// CR0.WP
    pub wp: bool,
    /// EFER.NXE
    pub nxe: bool,
    /// CR4.PGE
    pub pge: bool,
    pub cr3: u64,
}

impl PagingMode {
    pub fn of(s: &ArchState) -> PagingMode {
        PagingMode {
            paging: s.sys.cr0 & (1 << 31) != 0,
            wp: s.sys.cr0 & (1 << 16) != 0,
            nxe: s.sys.efer & (1 << 11) != 0,
            pge: s.sys.cr4 & (1 << 7) != 0,
            cr3: s.sys.cr3,
        }
    }
}

/// The result of a walk: the 4 KiB physical page that holds the address, and the rights of the path to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Leaf {
    /// Physical address of the 4 KiB page.
    pub page: u64,
    /// Bytes mapped by the entry the walk ended in (4 KiB, 2 MiB or 1 GiB).
    pub size: u64,
    pub writable: bool,
    pub user: bool,
    pub executable: bool,
    pub global: bool,
    /// The dirty bit of the entry is set (after this walk).
    pub dirty: bool,
}

pub fn canonical(a: u64) -> bool {
    let top = (a as i64) >> 47;
    top == 0 || top == -1
}

/// Walk the paging structures for `va`.
///
/// `user`: the access is made at CPL 3 and is not an implicit supervisor access (descriptor tables, TSS).
///
/// Each entry above the leaf gets its accessed bit as the walk uses it, also when the walk then faults. The leaf
/// gets its accessed bit (and its dirty bit, for a write) only when the access is allowed. The bits are set with a
/// compare-exchange; if another processor changed the entry meanwhile, the walk starts over.
///
/// An entry read from outside RAM reads as 0 (not present).
pub fn walk(
    mode: &PagingMode,
    mem: &PhysMem,
    va: u64,
    access: Access,
    user: bool,
) -> Result<Leaf, Exception> {
    loop {
        if let Some(l) = walk_once(mode, mem, va, access, user, true)? {
            return Ok(l);
        }
    }
}

fn set_bits(mem: &PhysMem, at: u64, old: u64, new: u64) -> bool {
    // an entry outside RAM has nowhere to keep the bits
    mem.compare_exchange_u64(at, old, new).unwrap_or(true)
}

/// As [`walk`], but nothing is written: no accessed or dirty bit is set (`dirty` in the result is the bit as it
/// is). For whoever looks at a mapping without being the processor that has these paging structures loaded now:
/// the thread that translates walks the structures a processor had when it asked, and by then they may have been
/// given back and hold the guest's data, whose words with bit 0 set would get bit 5.
pub fn walk_peek(
    mode: &PagingMode,
    mem: &PhysMem,
    va: u64,
    access: Access,
    user: bool,
) -> Result<Leaf, Exception> {
    walk_once(mode, mem, va, access, user, false)
        .map(|l| l.expect("a walk that writes nothing does not start over"))
}

fn walk_once(
    m: &PagingMode,
    mem: &PhysMem,
    va: u64,
    access: Access,
    user: bool,
    set: bool,
) -> Result<Option<Leaf>, Exception> {
    if !m.paging {
        return Ok(Some(Leaf {
            page: va & ADDR_MASK,
            size: 4096,
            writable: true,
            user: true,
            executable: true,
            global: false,
            dirty: true,
        }));
    }
    if !canonical(va) {
        return Err(Exception::gp(0));
    }
    let write = access == Access::Write;
    let fetch = access == Access::Execute;
    let errbase = (if write { pf::W } else { 0 })
        | (if user { pf::U } else { 0 })
        | (if fetch && m.nxe { pf::I } else { 0 });
    let nx_rsvd = if m.nxe { 0 } else { 1u64 << 63 };
    let mut table = m.cr3 & ADDR_MASK;
    let (mut w, mut u, mut nx) = (true, true, false);
    for level in 0..4u32 {
        let shift = 39 - 9 * level;
        let at = table + ((va >> shift) & 0x1ff) * 8;
        let e = mem.read_u64(at).unwrap_or(0);
        if e & 1 == 0 {
            return Err(Exception::pf(va, errbase));
        }
        let ps = e & 0x80 != 0;
        let mut rsvd = e & (RSVD_HI | nx_rsvd);
        if level == 0 && ps {
            rsvd |= 0x80;
        }
        if level == 1 && ps {
            rsvd |= e & 0x3fff_e000;
        }
        if level == 2 && ps {
            rsvd |= e & 0x1f_e000;
        }
        if rsvd != 0 {
            return Err(Exception::pf(va, errbase | pf::P | pf::RSVD));
        }
        w &= e & 2 != 0;
        u &= e & 4 != 0;
        if m.nxe {
            nx |= e >> 63 != 0;
        }
        let leaf = level == 3 || (ps && (level == 1 || level == 2));
        if !leaf {
            if set && e & 0x20 == 0 && !set_bits(mem, at, e, e | 0x20) {
                return Ok(None);
            }
            table = e & ADDR_MASK;
            continue;
        }
        let page = match level {
            1 => (e & ADDR_MASK & !0x3fff_ffff) | (va & 0x3fff_f000),
            2 => (e & ADDR_MASK & !0x1f_ffff) | (va & 0x1f_f000),
            _ => e & ADDR_MASK,
        };
        let denied = (user && !u) || (write && !w && (user || m.wp)) || (fetch && nx);
        if denied {
            return Err(Exception::pf(va, errbase | pf::P));
        }
        let mut n = e;
        if set {
            n |= 0x20;
            if write {
                n |= 0x40;
            }
            if n != e && !set_bits(mem, at, e, n) {
                return Ok(None);
            }
        }
        let size = match level {
            1 => 1u64 << 30,
            2 => 2u64 << 20,
            _ => 4096,
        };
        return Ok(Some(Leaf {
            page,
            size,
            writable: w,
            user: u,
            executable: !nx,
            global: e & 0x100 != 0 && m.pge,
            dirty: n & 0x40 != 0,
        }));
    }
    unreachable!()
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: u64 = 1;
    const W: u64 = 2;
    const U: u64 = 4;
    const A: u64 = 0x20;
    const D: u64 = 0x40;
    const PS: u64 = 0x80;
    const G: u64 = 0x100;
    const NX: u64 = 1 << 63;

    const PML4: u64 = 0x1000;
    const PDPT: u64 = 0x2000;
    const PD: u64 = 0x3000;
    const PT: u64 = 0x4000;
    const VA: u64 = 0x0000_7f12_3456_7000;

    fn idx(va: u64, level: u32) -> u64 {
        ((va >> (39 - 9 * level)) & 0x1ff) * 8
    }

    /// 4 KiB mapping of VA to 0x9000 with `leaf` flags; upper levels get `upper`.
    fn tables(upper: u64, leaf: u64) -> PhysMem {
        let m = PhysMem::flat(0x10_0000);
        m.write_u64(PML4 + idx(VA, 0), PDPT | upper).unwrap();
        m.write_u64(PDPT + idx(VA, 1), PD | upper).unwrap();
        m.write_u64(PD + idx(VA, 2), PT | upper).unwrap();
        m.write_u64(PT + idx(VA, 3), 0x9000 | leaf).unwrap();
        m
    }
    fn mode() -> PagingMode {
        PagingMode {
            paging: true,
            wp: true,
            nxe: true,
            pge: true,
            cr3: PML4,
        }
    }
    fn leaf_entry(m: &PhysMem) -> u64 {
        m.read_u64(PT + idx(VA, 3)).unwrap()
    }

    #[test]
    fn no_paging_is_identity() {
        let m = PhysMem::flat(0x1000);
        let md = PagingMode {
            paging: false,
            ..mode()
        };
        let l = walk(&md, &m, 0x1234_5678, Access::Write, false).unwrap();
        assert_eq!(l.page, 0x1234_5000);
        assert!(l.writable && l.user && l.executable);
    }

    #[test]
    fn read_sets_accessed_on_every_level_but_not_dirty() {
        let m = tables(P | W | U, P | W | U);
        let l = walk(&mode(), &m, VA + 0x123, Access::Read, true).unwrap();
        assert_eq!(
            l,
            Leaf {
                page: 0x9000,
                size: 4096,
                writable: true,
                user: true,
                executable: true,
                global: false,
                dirty: false
            }
        );
        assert_eq!(m.read_u64(PML4 + idx(VA, 0)).unwrap(), PDPT | P | W | U | A);
        assert_eq!(m.read_u64(PDPT + idx(VA, 1)).unwrap(), PD | P | W | U | A);
        assert_eq!(m.read_u64(PD + idx(VA, 2)).unwrap(), PT | P | W | U | A);
        assert_eq!(leaf_entry(&m), 0x9000 | P | W | U | A);
    }

    #[test]
    fn write_sets_dirty() {
        let m = tables(P | W | U, P | W | U);
        let l = walk(&mode(), &m, VA, Access::Write, true).unwrap();
        assert!(l.dirty);
        assert_eq!(leaf_entry(&m), 0x9000 | P | W | U | A | D);
    }

    #[test]
    fn not_present_reports_the_access_and_leaves_the_leaf_alone() {
        let m = tables(P | W | U, 0);
        assert_eq!(
            walk(&mode(), &m, VA, Access::Write, true),
            Err(Exception::pf(VA, pf::W | pf::U))
        );
        assert_eq!(
            walk(&mode(), &m, VA, Access::Read, false),
            Err(Exception::pf(VA, 0))
        );
        // the upper levels were used: accessed
        assert_eq!(m.read_u64(PD + idx(VA, 2)).unwrap() & A, A);
        assert_eq!(leaf_entry(&m), 0x9000);
    }

    #[test]
    fn protection_faults_do_not_touch_the_leaf() {
        // supervisor page, user access
        let m = tables(P | W | U, P | W);
        assert_eq!(
            walk(&mode(), &m, VA, Access::Read, true),
            Err(Exception::pf(VA, pf::P | pf::U))
        );
        assert_eq!(leaf_entry(&m), 0x9000 | P | W);
        // read-only page, user write
        let m = tables(P | W | U, P | U);
        assert_eq!(
            walk(&mode(), &m, VA, Access::Write, true),
            Err(Exception::pf(VA, pf::P | pf::W | pf::U))
        );
        assert_eq!(leaf_entry(&m), 0x9000 | P | U);
        // a read-only bit on an upper level denies too
        let m = tables(P | U, P | W | U);
        assert!(walk(&mode(), &m, VA, Access::Write, true).is_err());
    }

    #[test]
    fn supervisor_write_to_read_only_depends_on_wp() {
        let m = tables(P | W | U, P | U);
        assert_eq!(
            walk(&mode(), &m, VA, Access::Write, false),
            Err(Exception::pf(VA, pf::P | pf::W))
        );
        let l = walk(
            &PagingMode {
                wp: false,
                ..mode()
            },
            &m,
            VA,
            Access::Write,
            false,
        )
        .unwrap();
        assert!(!l.writable && l.dirty);
        assert_eq!(leaf_entry(&m), 0x9000 | P | U | A | D);
    }

    #[test]
    fn no_execute() {
        let m = tables(P | W | U, P | U | NX);
        assert_eq!(
            walk(&mode(), &m, VA, Access::Execute, true),
            Err(Exception::pf(VA, pf::P | pf::U | pf::I))
        );
        assert!(
            !walk(&mode(), &m, VA, Access::Read, true)
                .unwrap()
                .executable
        );
        // without EFER.NXE bit 63 is reserved
        let off = PagingMode {
            nxe: false,
            ..mode()
        };
        assert_eq!(
            walk(&off, &m, VA, Access::Read, true),
            Err(Exception::pf(VA, pf::P | pf::RSVD | pf::U))
        );
    }

    #[test]
    fn reserved_bits_and_non_canonical() {
        let m = tables(P | W | U, P | W | U | (1 << 45));
        assert_eq!(
            walk(&mode(), &m, VA, Access::Read, false),
            Err(Exception::pf(VA, pf::P | pf::RSVD))
        );
        assert_eq!(
            walk(&mode(), &m, 0x0000_8000_0000_0000, Access::Read, false),
            Err(Exception::gp(0))
        );
    }

    #[test]
    fn large_pages_and_global() {
        let m = PhysMem::flat(0x10_0000);
        m.write_u64(PML4 + idx(VA, 0), PDPT | P | W | U).unwrap();
        m.write_u64(PDPT + idx(VA, 1), PD | P | W | U).unwrap();
        m.write_u64(PD + idx(VA, 2), 0x4020_0000 | P | W | PS | G)
            .unwrap();
        let va = (VA & !0x1f_ffff) + 0x12_3456;
        let l = walk(&mode(), &m, va, Access::Read, false).unwrap();
        assert_eq!(
            (l.page, l.size, l.global),
            (0x4020_0000 + 0x12_3000, 2 << 20, true)
        );
        assert!(
            !walk(
                &PagingMode {
                    pge: false,
                    ..mode()
                },
                &m,
                va,
                Access::Read,
                false
            )
            .unwrap()
            .global
        );
        // 1 GiB
        m.write_u64(PDPT + idx(VA, 1), 0x8000_0000 | P | W | PS)
            .unwrap();
        let l = walk(&mode(), &m, va, Access::Read, false).unwrap();
        assert_eq!(
            (l.page, l.size),
            (0x8000_0000 + (va & 0x3fff_f000), 1 << 30)
        );
        // a 2 MiB entry with address bits below 2 MiB set is reserved
        m.write_u64(PDPT + idx(VA, 1), PD | P | W | U).unwrap();
        m.write_u64(PD + idx(VA, 2), 0x4020_0000 | 0x2000 | P | PS)
            .unwrap();
        assert_eq!(
            walk(&mode(), &m, va, Access::Read, false),
            Err(Exception::pf(va, pf::P | pf::RSVD))
        );
    }

    #[test]
    fn tables_outside_ram_read_as_not_present() {
        let m = PhysMem::flat(0x1000);
        let md = PagingMode {
            cr3: 0x5000_0000,
            ..mode()
        };
        assert_eq!(
            walk(&md, &m, VA, Access::Read, false),
            Err(Exception::pf(VA, 0))
        );
    }
}
