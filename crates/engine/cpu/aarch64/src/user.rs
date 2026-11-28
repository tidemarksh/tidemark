//! A processor whose operating system is outside it ([`crate::Platform::user_only`]): it runs EL0 only, with the
//! system registers the system gives once ([`control`]), on a program's registers where the system keeps them
//! ([`reg`], [`load`], [`store`]). An exception it would take to EL1 is not taken but stops the run
//! ([`crate::step::Step::User`]), as the system's vector would find it: ESR_EL1 and FAR_EL1 in the exit ([`stop`]),
//! the processor where the exception's ELR_EL1 and SPSR_EL1 would say.

use tm_engine_api::Exit;

use crate::arch::{ArchState, Pstate};
use crate::exc::Exception;

/// The system registers the system gives a processor once, when it is made (u64 each, in this order): SCTLR_EL1,
/// TCR_EL1, MAIR_EL1, CPACR_EL1, CNTKCTL_EL1.
pub mod control {
    pub const SCTLR: usize = 0;
    pub const TCR: usize = 1;
    pub const MAIR: usize = 2;
    pub const CPACR: usize = 3;
    pub const CNTKCTL: usize = 4;
    pub const COUNT: usize = 5;
}

/// A program's registers, in the order the system gives their places in (once, when the processor is made: where
/// each is in the two blocks of its memory a run is given). X0..X30 are 0..31, then the ones named here; [`SIZES`]
/// says each one's bytes. From [`reg::FPU`] on, the FPU's and SIMD's: a run takes them only when asked, and gives
/// them back only when asked (they stay in the processor between runs of the same task).
pub mod reg {
    /// SP_EL0
    pub const SP: usize = 31;
    pub const PC: usize = 32;
    /// PSTATE as an SPSR holds it (of which a program has the condition flags)
    pub const PSTATE: usize = 33;
    pub const TPIDR: usize = 34;
    pub const TPIDRRO: usize = 35;
    pub const FPSR: usize = 36;
    pub const FPCR: usize = 37;
    /// V0..V31, 16 bytes each
    pub const V: usize = 38;
    pub const COUNT: usize = 39;
    pub const FPU: usize = FPSR;
}

/// The bytes of each register's place ([`reg`]).
pub const SIZES: [u32; reg::COUNT] = {
    let mut s = [8; reg::COUNT];
    s[reg::FPSR] = 4;
    s[reg::FPCR] = 4;
    s[reg::V] = 512;
    s
};

/// A processor at EL0 with the system's registers (`c`: [`control`]) whose MPIDR_EL1 names processor `k`, its page
/// tables at TTBR0_EL1 0 (which the system sets): what a program starts on, before the system gives its registers.
pub fn user_mode(c: &[u64; control::COUNT], k: u32) -> ArchState {
    let mut st = ArchState::default();
    st.pstate = Pstate {
        nzcv: 0,
        daif: 0,
        el: 0,
        spsel: false,
    };
    st.sys.sctlr_el1 = c[control::SCTLR];
    st.sys.tcr_el1 = c[control::TCR];
    st.sys.mair_el1 = c[control::MAIR];
    st.sys.cpacr_el1 = c[control::CPACR];
    st.sys.cntkctl_el1 = c[control::CNTKCTL];
    st.sys.mpidr_el1 = 1 << 31 | k as u64;
    st
}

/// The exit an exception the processor would take to EL1 is to the system: vector 0 (synchronous), its syndrome
/// (ESR_EL1) as the code, FAR_EL1 as the address (0 if it sets none).
pub fn stop(e: &Exception) -> Exit {
    Exit::Exception {
        vector: 0,
        code: crate::exc::syndrome(e),
        addr: e.far.unwrap_or(0),
    }
}

/// Take a program's registers but the FPU's (`get`: register [`reg`]'s value): at EL0 with no exception masked, the
/// condition flags its PSTATE says.
pub fn load(st: &mut ArchState, get: impl Fn(usize) -> u64) {
    for (r, x) in st.x.iter_mut().enumerate() {
        *x = get(r);
    }
    st.sp_el0 = get(reg::SP);
    st.pc = get(reg::PC);
    st.pstate = Pstate {
        nzcv: (get(reg::PSTATE) as u32) & 0xf000_0000,
        daif: 0,
        el: 0,
        spsel: false,
    };
    st.sys.tpidr_el0 = get(reg::TPIDR);
    st.sys.tpidrro_el0 = get(reg::TPIDRRO);
    st.exclusive = None;
}

/// Give a program's registers but the FPU's, as [`load`] takes them (`put`: register [`reg`] and its value).
pub fn store(st: &ArchState, mut put: impl FnMut(usize, u64)) {
    for (r, &x) in st.x.iter().enumerate() {
        put(r, x);
    }
    put(reg::SP, st.sp_el0);
    put(reg::PC, st.pc);
    put(reg::PSTATE, st.pstate.nzcv as u64);
    put(reg::TPIDR, st.sys.tpidr_el0);
    put(reg::TPIDRRO, st.sys.tpidrro_el0);
}

/// Take the FPU's and SIMD's registers (from [`reg::FPU`] on, their bytes in order): FPSR, FPCR, V0..V31.
pub fn load_fpu(st: &mut ArchState, bytes: &[u8]) {
    st.fpsr = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
    st.fpcr = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    for (k, v) in st.v.iter_mut().enumerate() {
        *v = u128::from_le_bytes(bytes[8 + 16 * k..][..16].try_into().unwrap());
    }
}

/// Give the FPU's and SIMD's registers, as [`load_fpu`] takes them.
pub fn store_fpu(st: &ArchState, bytes: &mut [u8]) {
    bytes[0..4].copy_from_slice(&st.fpsr.to_le_bytes());
    bytes[4..8].copy_from_slice(&st.fpcr.to_le_bytes());
    for (k, v) in st.v.iter().enumerate() {
        bytes[8 + 16 * k..][..16].copy_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// System registers an operating system gives (the MMU on, 48-bit addresses through TTBR0, the FPU on).
    const CONTROLS: [u64; control::COUNT] =
        [0x34d5_d91d, 0x25_0080_3510, 0x0400_00ff_44f0_ff, 3 << 20, 2];

    #[test]
    fn registers_go_through_their_places_unchanged() {
        let mut st = user_mode(&CONTROLS, 3);
        for r in 0..31 {
            st.x[r] = 0x100 * (r as u64 + 1);
        }
        st.sp_el0 = 0x7fff_f000;
        st.pc = 0x40_0000;
        st.pstate.nzcv = 0x6000_0000;
        st.sys.tpidr_el0 = 0x1234;
        st.v[7] = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        st.fpcr = 0x0300_0000;
        let mut m = std::collections::HashMap::new();
        store(&st, |r, v| {
            m.insert(r, v);
        });
        let mut fpu = [0u8; 8 + 512];
        store_fpu(&st, &mut fpu);
        assert_eq!(m[&reg::PC], 0x40_0000);
        let mut back = user_mode(&CONTROLS, 3);
        load(&mut back, |r| m[&r]);
        load_fpu(&mut back, &fpu);
        assert_eq!(back, st);
        assert_eq!(back.sys.mpidr_el1, 1 << 31 | 3);
    }

    #[test]
    fn an_svc_stops_after_itself_with_its_syndrome() {
        let e = Exception {
            ec: crate::exc::ec::SVC64,
            iss: 0,
            far: None,
        };
        assert_eq!(
            stop(&e),
            Exit::Exception {
                vector: 0,
                code: (0x15 << 26) | (1 << 25),
                addr: 0
            }
        );
    }
}
