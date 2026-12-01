//! Traps: what goes wrong in an instruction, and the delivery of exceptions and interrupts to S-mode (every trap
//! goes to S-mode: there is no M-mode to take one, as if M-mode delegated them all).

use crate::arch::{Activity, ArchState, level, sstatus};

/// Exception causes (`scause` without its interrupt bit).
pub mod cause {
    pub const INSN_MISALIGNED: u32 = 0;
    pub const INSN_ACCESS: u32 = 1;
    pub const ILLEGAL: u32 = 2;
    pub const BREAKPOINT: u32 = 3;
    pub const LOAD_MISALIGNED: u32 = 4;
    pub const LOAD_ACCESS: u32 = 5;
    pub const STORE_MISALIGNED: u32 = 6;
    pub const STORE_ACCESS: u32 = 7;
    pub const ECALL_U: u32 = 8;
    pub const ECALL_S: u32 = 9;
    pub const INSN_PAGE: u32 = 12;
    pub const LOAD_PAGE: u32 = 13;
    pub const STORE_PAGE: u32 = 15;
}

/// `scause`'s interrupt bit.
pub const INTERRUPT: u64 = 1 << 63;

/// Why a memory access failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// the page tables do not allow it (a page fault)
    Page,
    /// nothing answers at the physical address, or the page tables cannot be read (an access fault)
    Access,
    /// an atomic access that is not naturally aligned
    Misaligned,
}

/// A failed memory access: at `va` (for an access that crosses into a page that faults, the first address in that
/// page).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    pub va: u64,
    /// a store or an AMO (whose faults are the store's)
    pub write: bool,
    pub fetch: bool,
}

/// A synchronous exception an instruction raises: its cause and `stval`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception {
    pub cause: u32,
    pub tval: u64,
}

impl Exception {
    /// An illegal instruction: `stval` holds its bits (the 16 bits of a compressed one).
    pub fn illegal(bits: u32) -> Exception {
        Exception {
            cause: cause::ILLEGAL,
            tval: bits as u64,
        }
    }

    pub fn from_fault(f: Fault) -> Exception {
        let cause = match (f.kind, f.fetch, f.write) {
            (FaultKind::Page, true, _) => cause::INSN_PAGE,
            (FaultKind::Page, false, false) => cause::LOAD_PAGE,
            (FaultKind::Page, false, true) => cause::STORE_PAGE,
            (FaultKind::Access, true, _) => cause::INSN_ACCESS,
            (FaultKind::Access, false, false) => cause::LOAD_ACCESS,
            (FaultKind::Access, false, true) => cause::STORE_ACCESS,
            (FaultKind::Misaligned, true, _) => cause::INSN_MISALIGNED,
            (FaultKind::Misaligned, false, false) => cause::LOAD_MISALIGNED,
            (FaultKind::Misaligned, false, true) => cause::STORE_MISALIGNED,
        };
        Exception { cause, tval: f.va }
    }
}

/// Take a trap to S-mode: `scause` (with its interrupt bit for an interrupt), `stval`, `sepc` = `return_pc` (the
/// instruction for an exception, the next one to run for an interrupt), the previous level and interrupt enable into
/// SPP and SPIE, interrupts off, the vector (`stvec`: its base, plus four times the cause for an interrupt when
/// vectored).
pub fn take(st: &mut ArchState, scause: u64, tval: u64, return_pc: u64) {
    let s = &mut st.csr.sstatus;
    let sie = *s & sstatus::SIE != 0;
    *s &= !(sstatus::SPIE | sstatus::SPP | sstatus::SIE);
    if sie {
        *s |= sstatus::SPIE;
    }
    if st.level == level::S {
        *s |= sstatus::SPP;
    }
    st.csr.scause = scause;
    st.csr.stval = tval;
    st.csr.sepc = return_pc;
    st.level = level::S;
    st.reservation = None;
    st.activity = Activity::Running;
    let base = st.csr.stvec & !3;
    st.pc = if st.csr.stvec & 3 == 1 && scause & INTERRUPT != 0 {
        base.wrapping_add(4 * (scause & !INTERRUPT))
    } else {
        base
    };
}

/// Take the exception `e` raised by the instruction at `pc`.
pub fn raise(st: &mut ArchState, e: Exception, pc: u64) {
    take(st, e.cause as u64, e.tval, pc);
}
