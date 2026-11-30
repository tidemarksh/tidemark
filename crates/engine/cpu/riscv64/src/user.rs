//! A processor whose operating system is outside it ([`crate::Platform::user_only`]): it runs U-mode only, with the
//! CSRs the system gives once ([`control`]), on a program's registers where the system keeps them ([`reg`],
//! [`load`], [`store`]). An exception it would take to S-mode is not taken but stops the run
//! ([`crate::step::Step::User`]), as the system's trap vector would find it: `scause` and `stval` in the exit
//! ([`stop`]), the processor where `sepc` would point (an ECALL's own address: the system steps over it).

use tm_engine_api::Exit;

use crate::arch::{ArchState, level, sstatus};
use crate::exc::{Exception, cause};

/// The CSRs the system gives a processor once, when it is made (u64 each, in this order): `sstatus` (its FS and VS:
/// the units on), `senvcfg`, `scounteren`.
pub mod control {
    pub const SSTATUS: usize = 0;
    pub const SENVCFG: usize = 1;
    pub const SCOUNTEREN: usize = 2;
    pub const COUNT: usize = 3;
}

/// A program's registers, in the order the system gives their places in (once, when the processor is made: where
/// each is in the two blocks of its memory a run is given): the PC at 0 and x1..x31 at 1..31 (Linux's `pt_regs`
/// order), then the ones named here; [`SIZES`] says each one's bytes. From [`reg::FPU`] on, the floating-point and
/// vector units': a run takes them only when asked, and gives them back only when asked (they stay in the processor
/// between runs of the same task).
pub mod reg {
    pub const PC: usize = 0;
    /// f0..f31, 8 bytes each
    pub const F: usize = 32;
    pub const FCSR: usize = 33;
    /// v0..v31, 16 bytes each
    pub const V: usize = 34;
    pub const VSTART: usize = 35;
    pub const VL: usize = 36;
    pub const VTYPE: usize = 37;
    pub const VCSR: usize = 38;
    pub const COUNT: usize = 39;
    pub const FPU: usize = F;
}

/// The bytes of each register's place ([`reg`]).
pub const SIZES: [u32; reg::COUNT] = {
    let mut s = [8; reg::COUNT];
    s[reg::F] = 256;
    s[reg::FCSR] = 4;
    s[reg::V] = 512;
    s[reg::VCSR] = 4;
    s
};

/// The bytes of the floating-point and vector units' state ([`load_fpu`]).
pub const FPU_BYTES: usize = 256 + 4 + 512 + 8 + 8 + 8 + 4;

/// A processor at U-mode with the system's CSRs (`c`: [`control`]), hart `k`, its page tables at `satp` 0 (which
/// the system sets): what a program starts on, before the system gives its registers.
pub fn user_mode(c: &[u64; control::COUNT], k: u32) -> ArchState {
    let mut csr = crate::arch::Csrs {
        sstatus: c[control::SSTATUS] & sstatus::WRITABLE,
        senvcfg: c[control::SENVCFG],
        ..Default::default()
    };
    csr.scounteren = c[control::SCOUNTEREN] as u32;
    ArchState {
        level: level::U,
        csr,
        hartid: k as u64,
        ..Default::default()
    }
}

/// The exit an exception the processor would take to S-mode is to the system: `scause` as the vector, `stval` as the
/// code, and as the address for a memory access's fault (0 otherwise).
pub fn stop(e: &Exception) -> Exit {
    let fault = matches!(
        e.cause,
        cause::INSN_MISALIGNED
            | cause::INSN_ACCESS
            | cause::LOAD_MISALIGNED
            | cause::LOAD_ACCESS
            | cause::STORE_MISALIGNED
            | cause::STORE_ACCESS
            | cause::INSN_PAGE
            | cause::LOAD_PAGE
            | cause::STORE_PAGE
    );
    Exit::Exception {
        vector: e.cause,
        code: e.tval,
        addr: if fault { e.tval } else { 0 },
    }
}

/// Take a program's registers but the units' (`get`: register [`reg`]'s value): at U-mode.
pub fn load(st: &mut ArchState, get: impl Fn(usize) -> u64) {
    st.pc = get(reg::PC);
    for (r, x) in st.x.iter_mut().enumerate().skip(1) {
        *x = get(r);
    }
    st.level = level::U;
    st.reservation = None;
}

/// Give a program's registers but the units', as [`load`] takes them (`put`: register [`reg`] and its value).
pub fn store(st: &ArchState, mut put: impl FnMut(usize, u64)) {
    put(reg::PC, st.pc);
    for (r, &x) in st.x.iter().enumerate().skip(1) {
        put(r, x);
    }
}

/// Take the floating-point and vector units' registers (from [`reg::FPU`] on, their bytes in order).
pub fn load_fpu(st: &mut ArchState, bytes: &[u8]) {
    let q = |o: usize| u64::from_le_bytes(bytes[o..o + 8].try_into().unwrap());
    for (k, f) in st.f.iter_mut().enumerate() {
        *f = q(8 * k);
    }
    st.fcsr = u32::from_le_bytes(bytes[256..260].try_into().unwrap());
    for k in 0..32 {
        st.v[k] = u128::from_le_bytes(bytes[260 + 16 * k..][..16].try_into().unwrap());
    }
    let o = 260 + 512;
    st.vstart = q(o);
    st.vl = q(o + 8);
    st.vtype = q(o + 16);
    st.vcsr = u32::from_le_bytes(bytes[o + 24..o + 28].try_into().unwrap());
}

/// Give the units' registers, as [`load_fpu`] takes them.
pub fn store_fpu(st: &ArchState, bytes: &mut [u8]) {
    for k in 0..32 {
        bytes[8 * k..8 * k + 8].copy_from_slice(&st.f[k].to_le_bytes());
    }
    bytes[256..260].copy_from_slice(&st.fcsr.to_le_bytes());
    for k in 0..32 {
        bytes[260 + 16 * k..][..16].copy_from_slice(&st.v[k].to_le_bytes());
    }
    let o = 260 + 512;
    bytes[o..o + 8].copy_from_slice(&st.vstart.to_le_bytes());
    bytes[o + 8..o + 16].copy_from_slice(&st.vl.to_le_bytes());
    bytes[o + 16..o + 24].copy_from_slice(&st.vtype.to_le_bytes());
    bytes[o + 24..o + 28].copy_from_slice(&st.vcsr.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The CSRs an operating system gives (the floating-point and vector units on, initial).
    const CONTROLS: [u64; control::COUNT] = [(1 << 13) | (1 << 9), 0xf0, 7];

    #[test]
    fn registers_go_through_their_places_unchanged() {
        let mut st = user_mode(&CONTROLS, 3);
        for (r, x) in st.x.iter_mut().enumerate().skip(1) {
            *x = 0x100 * (r as u64 + 1);
        }
        st.pc = 0x1_0000;
        st.f[7] = 0xffff_ffff_3f80_0000;
        st.fcsr = 0x41;
        st.v[3] = 0x0102_0304_0506_0708_090a_0b0c_0d0e_0f10;
        st.vl = 4;
        st.vtype = 0xd0;
        let mut m = std::collections::HashMap::new();
        store(&st, |r, v| {
            m.insert(r, v);
        });
        let mut fpu = [0u8; FPU_BYTES];
        store_fpu(&st, &mut fpu);
        assert_eq!(m[&reg::PC], 0x1_0000);
        let mut back = user_mode(&CONTROLS, 3);
        load(&mut back, |r| m[&r]);
        load_fpu(&mut back, &fpu);
        assert_eq!(back, st);
        assert_eq!(back.hartid, 3);
    }

    #[test]
    fn an_ecall_stops_at_itself_with_its_cause() {
        let e = Exception {
            cause: cause::ECALL_U,
            tval: 0,
        };
        assert_eq!(
            stop(&e),
            Exit::Exception {
                vector: 8,
                code: 0,
                addr: 0
            }
        );
    }
}
