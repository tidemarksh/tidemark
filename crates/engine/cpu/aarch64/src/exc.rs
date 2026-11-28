//! Exceptions: what goes wrong in an instruction, and its delivery to EL1.

use crate::arch::{Activity, ArchState, daif};

/// Exception classes (ESR_ELx.EC) the processor raises.
pub mod ec {
    pub const UNKNOWN: u32 = 0x00;
    pub const WFX: u32 = 0x01;
    pub const FP_ACCESS: u32 = 0x07;
    pub const ILLEGAL_STATE: u32 = 0x0e;
    pub const SVC64: u32 = 0x15;
    pub const HVC64: u32 = 0x16;
    pub const SMC64: u32 = 0x17;
    pub const SYS64: u32 = 0x18;
    pub const IABT_LOWER: u32 = 0x20;
    pub const IABT_SAME: u32 = 0x21;
    pub const PC_ALIGN: u32 = 0x22;
    pub const DABT_LOWER: u32 = 0x24;
    pub const DABT_SAME: u32 = 0x25;
    pub const SP_ALIGN: u32 = 0x26;
    pub const BRK64: u32 = 0x3c;
}

/// Why a memory access failed (the fault status codes of ESR's DFSC and IFSC).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FaultKind {
    /// address size fault at a level of the walk (the address beyond the configured range)
    AddressSize(u8),
    Translation(u8),
    AccessFlag(u8),
    Permission(u8),
    Alignment,
    /// a synchronous external abort (nothing answers at the physical address)
    External,
}

impl FaultKind {
    pub fn status(self) -> u32 {
        match self {
            FaultKind::AddressSize(l) => l as u32,
            FaultKind::Translation(l) => 0b000100 | l as u32,
            FaultKind::AccessFlag(l) => 0b001000 | l as u32,
            FaultKind::Permission(l) => 0b001100 | l as u32,
            FaultKind::Alignment => 0b100001,
            FaultKind::External => 0b010000,
        }
    }
}

/// A failed memory access.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fault {
    pub kind: FaultKind,
    pub va: u64,
    pub write: bool,
    pub fetch: bool,
}

/// A synchronous exception an instruction raises: its class and syndrome (ESR_EL1's EC and ISS), and the fault
/// address (FAR_EL1) where there is one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception {
    pub ec: u32,
    pub iss: u32,
    pub far: Option<u64>,
}

impl Exception {
    pub fn undefined() -> Exception {
        Exception {
            ec: ec::UNKNOWN,
            iss: 0,
            far: None,
        }
    }

    /// The exception a failed access raises, taken from the exception level `el`.
    pub fn from_fault(f: Fault, el: u8) -> Exception {
        let lower = el == 0;
        let ec = match (f.fetch, lower) {
            (true, true) => ec::IABT_LOWER,
            (true, false) => ec::IABT_SAME,
            (false, true) => ec::DABT_LOWER,
            (false, false) => ec::DABT_SAME,
        };
        let wnr = if f.write && !f.fetch { 1 << 6 } else { 0 };
        Exception {
            ec,
            iss: f.kind.status() | wnr,
            far: Some(f.va),
        }
    }
}

/// The offset of an exception's vector from VBAR_EL1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Sync = 0x000,
    Irq = 0x080,
    Fiq = 0x100,
    SError = 0x180,
}

/// An exception's syndrome as ESR_EL1 holds it: its class, IL (a 32-bit instruction: always, without AArch32), its
/// ISS.
pub fn syndrome(e: &Exception) -> u64 {
    ((e.ec as u64) << 26) | (1 << 25) | e.iss as u64
}

/// Take an exception to EL1: the return state into ELR_EL1 and SPSR_EL1, the syndrome into ESR_EL1 (and FAR_EL1),
/// every interrupt masked, SP_EL1, the vector. `return_pc` is where an ERET goes back to (the faulting
/// instruction for an abort, the next one for SVC, HVC, SMC).
pub fn take(st: &mut ArchState, kind: Kind, return_pc: u64, exc: Option<Exception>) {
    let base = match (st.pstate.el, st.pstate.spsel) {
        (0, _) => 0x400,
        (_, false) => 0x000,
        (_, true) => 0x200,
    };
    st.sys.spsr_el1 = st.spsr();
    st.sys.elr_el1 = return_pc;
    if let Some(e) = exc {
        // IL: a 32-bit instruction (always, without AArch32), except for the unknown class whose IL is that of
        // the instruction too
        st.sys.esr_el1 = syndrome(&e);
        if let Some(far) = e.far {
            st.sys.far_el1 = far;
        }
    }
    st.pstate.el = 1;
    st.pstate.spsel = true;
    st.pstate.daif = daif::D | daif::A | daif::I | daif::F;
    st.exclusive = None;
    st.activity = Activity::Running;
    st.pc = (st.sys.vbar_el1 & !0x7ff) + base + kind as u64;
}
