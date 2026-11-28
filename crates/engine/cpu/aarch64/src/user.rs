//! A processor whose operating system is outside it ([`crate::Platform::user_only`]: the program product, whose
//! Linux kernel is wasm): its state at EL0 with the MMU on, the stop when it takes an exception to EL1 (the system
//! takes it, as its exception vector would: ESR_EL1, FAR_EL1), and a program's registers as the system keeps them.

use tm_engine_api::Exit;

use crate::arch::{ArchState, Pstate};

/// The bits of SCTLR_EL1 a program runs with, as Linux sets them at EL1 (INIT_SCTLR_EL1_MMU_ON, the Armv8.0 ones):
/// the MMU and caches on, the stack's alignment checked at EL0, EL0's cache maintenance, DC ZVA and CTR_EL0 allowed.
/// (WFI goes on, as Linux's trap of it does: `sys.rs`.)
pub const SCTLR: u64 = 0x30d0_0800 // RES1
    | 1 // M
    | 1 << 2 // C
    | 1 << 3 // SA
    | 1 << 4 // SA0
    | 1 << 12 // I
    | 1 << 14 // DZE
    | 1 << 15 // UCT
    | 1 << 26; // UCI

/// TCR_EL1: 48-bit addresses with 4 KiB pages through TTBR0_EL1 (write-back caches, inner shareable), none through
/// TTBR1_EL1 (EPD1: the system's own addresses are not the processor's), 40-bit physical addresses (the processor's:
/// ID_AA64MMFR0_EL1), the top byte of
/// an EL0 address ignored (TBI0, as Linux sets it).
pub const TCR: u64 = 16 // T0SZ
    | 1 << 8 // IRGN0
    | 1 << 10 // ORGN0
    | 3 << 12 // SH0
    | 16 << 16 // T1SZ
    | 1 << 23 // EPD1
    | 2 << 32 // IPS
    | 1 << 37; // TBI0

/// MAIR_EL1 as Linux has it (asm/memory.h's MT_*): 0 normal, 1 normal tagged, 2 normal non-cacheable, 3
/// device-nGnRnE, 4 device-nGnRE.
pub const MAIR: u64 = 0xff | 0xf0 << 8 | 0x44 << 16 | 0x00 << 24 | 0x04 << 32;

/// A processor at EL0 with the MMU on (its page tables at TTBR0_EL1 0, which the system sets), the FPU and SIMD on
/// (CPACR_EL1.FPEN), the virtual counter readable at EL0 (CNTKCTL_EL1.EL0VCTEN, as Linux allows it).
pub fn user_mode() -> ArchState {
    let mut st = ArchState::default();
    st.pstate = Pstate {
        nzcv: 0,
        daif: 0,
        el: 0,
        spsel: false,
    };
    st.sys.sctlr_el1 = SCTLR;
    st.sys.tcr_el1 = TCR;
    st.sys.mair_el1 = MAIR;
    st.sys.cpacr_el1 = 3 << 20;
    st.sys.cntkctl_el1 = 1 << 1;
    st
}

/// The processor took an exception to EL1 (its operating system is outside it: [`crate::Platform::user_only`]): the
/// run stops with it ([`Exit::Exception`]: vector 0, synchronous; the code is ESR_EL1, the address FAR_EL1), the
/// processor back where the exception left the program (PC from ELR_EL1, PSTATE from SPSR_EL1), as the system's
/// vector finds it. None: it is at EL0.
pub fn stop(st: &mut ArchState) -> Option<Exit> {
    if st.pstate.el == 0 {
        return None;
    }
    let e = Exit::Exception {
        vector: 0,
        code: st.sys.esr_el1,
        addr: st.sys.far_el1,
    };
    let spsr = st.sys.spsr_el1;
    if st.set_from_spsr(spsr).is_none() || st.pstate.el != 0 {
        st.pstate = Pstate {
            nzcv: (spsr as u32) & 0xf000_0000,
            daif: 0,
            el: 0,
            spsel: false,
        };
    }
    st.pc = st.sys.elr_el1;
    st.exclusive = None;
    Some(e)
}

/// A program's registers, as the operating system outside the processor keeps them for each task: two blocks in its
/// memory, which a run reads and writes in place.
///
/// The first is arm64's `struct user_pt_regs`: X0..X30, SP (SP_EL0), PC, PSTATE (34 u64: of PSTATE the condition
/// flags; a program runs at EL0 with no interrupt masked). The second: TPIDR_EL0, TPIDRRO_EL0, then from byte 16 the
/// FPU's and SIMD's state as arm64's `struct user_fpsimd_state` without its padding at the front: FPSR (u32), FPCR
/// (u32) at 16 and 20, V0..V31 from 32 (512 bytes), which a run takes only when asked and writes back only when asked
/// ([`load_fpu`], [`store_fpu`]): the FPU stays in the processor between runs of the same task.
pub mod regs {
    pub const PT_REGS_BYTES: usize = 34 * 8;
    pub const TPIDR: usize = 0;
    pub const TPIDRRO: usize = 8;
    /// (what a run reads and writes of the second block every time)
    pub const TLS_BYTES: usize = 16;
    pub const FPSR: usize = 16;
    pub const FPCR: usize = 20;
    pub const VREGS: usize = 32;
    pub const EXT_BYTES: usize = VREGS + 512;
}

fn word(b: &[u8], k: usize) -> u64 {
    u64::from_le_bytes(b[8 * k..8 * k + 8].try_into().unwrap())
}

/// Take a program's registers but the FPU's: user_pt_regs, and the second block's TLS registers (its first
/// [`regs::TLS_BYTES`]).
pub fn load_regs(st: &mut ArchState, pt: &[u8; regs::PT_REGS_BYTES], tls: &[u8; regs::TLS_BYTES]) {
    for r in 0..31 {
        st.x[r] = word(pt, r);
    }
    st.sp_el0 = word(pt, 31);
    st.pc = word(pt, 32);
    st.pstate = Pstate {
        nzcv: (word(pt, 33) as u32) & 0xf000_0000,
        daif: 0,
        el: 0,
        spsel: false,
    };
    st.sys.tpidr_el0 = word(tls, 0);
    st.sys.tpidrro_el0 = word(tls, 1);
}

/// Put a program's registers but the FPU's into its blocks, as [`load_regs`] takes them.
pub fn store_regs(
    st: &ArchState,
    pt: &mut [u8; regs::PT_REGS_BYTES],
    tls: &mut [u8; regs::TLS_BYTES],
) {
    let mut put =
        |b: &mut [u8], k: usize, v: u64| b[8 * k..8 * k + 8].copy_from_slice(&v.to_le_bytes());
    for r in 0..31 {
        put(pt, r, st.x[r]);
    }
    put(pt, 31, st.sp_el0);
    put(pt, 32, st.pc);
    put(pt, 33, st.pstate.nzcv as u64);
    put(tls, 0, st.sys.tpidr_el0);
    put(tls, 1, st.sys.tpidrro_el0);
}

/// The FPU's and SIMD's state from the second block's bytes from FPSR on (FPSR, FPCR, padding, V0..V31).
pub fn load_fpu(st: &mut ArchState, fpu: &[u8]) {
    let at = |o: usize| o - regs::FPSR;
    st.fpsr = u32::from_le_bytes(fpu[at(regs::FPSR)..][..4].try_into().unwrap());
    st.fpcr = u32::from_le_bytes(fpu[at(regs::FPCR)..][..4].try_into().unwrap());
    for (k, v) in st.v.iter_mut().enumerate() {
        *v = u128::from_le_bytes(fpu[at(regs::VREGS) + 16 * k..][..16].try_into().unwrap());
    }
}

/// The FPU's and SIMD's state into the second block's bytes from FPSR on, as [`load_fpu`] takes it.
pub fn store_fpu(st: &ArchState, fpu: &mut [u8]) {
    let at = |o: usize| o - regs::FPSR;
    fpu[at(regs::FPSR)..][..4].copy_from_slice(&st.fpsr.to_le_bytes());
    fpu[at(regs::FPCR)..][..4].copy_from_slice(&st.fpcr.to_le_bytes());
    for (k, v) in st.v.iter().enumerate() {
        fpu[at(regs::VREGS) + 16 * k..][..16].copy_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registers_go_through_their_blocks_unchanged() {
        let mut st = user_mode();
        for r in 0..31 {
            st.x[r] = 0x100 * (r as u64 + 1);
        }
        st.sp_el0 = 0x7fff_f000;
        st.pc = 0x40_0000;
        st.pstate.nzcv = 0x6000_0000;
        st.sys.tpidr_el0 = 0x1234;
        st.v[7] = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        st.fpcr = 0x0300_0000;
        let mut pt = [0u8; regs::PT_REGS_BYTES];
        let mut ext = [0u8; regs::EXT_BYTES];
        store_regs(
            &st,
            &mut pt,
            (&mut ext[..regs::TLS_BYTES]).try_into().unwrap(),
        );
        store_fpu(&st, &mut ext[regs::FPSR..]);
        assert_eq!(word(&pt, 32), 0x40_0000);
        let mut back = user_mode();
        load_regs(&mut back, &pt, ext[..regs::TLS_BYTES].try_into().unwrap());
        load_fpu(&mut back, &ext[regs::FPSR..]);
        assert_eq!(back, st);
    }

    #[test]
    fn an_exception_to_el1_stops_where_the_program_was() {
        let mut st = user_mode();
        st.pc = 0x40_1000;
        st.pstate.nzcv = 0x8000_0000;
        let e = crate::exc::Exception {
            ec: crate::exc::ec::SVC64,
            iss: 0,
            far: None,
        };
        crate::exc::take(&mut st, crate::exc::Kind::Sync, 0x40_1004, Some(e));
        assert_eq!(st.pstate.el, 1);
        let exit = stop(&mut st).unwrap();
        assert_eq!(
            exit,
            Exit::Exception {
                vector: 0,
                code: (0x15 << 26) | (1 << 25),
                addr: 0
            }
        );
        assert_eq!(
            (st.pc, st.pstate.el, st.pstate.nzcv),
            (0x40_1004, 0, 0x8000_0000)
        );
    }
}
