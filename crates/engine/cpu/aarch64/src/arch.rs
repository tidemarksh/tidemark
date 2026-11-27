//! The architectural state of one AArch64 processor (Armv8.0-A, the 64-bit execution state, EL0 and EL1).
//!
//! As for x86 (`tm_cpu_x86_64::arch`), this is the only form in which CPU state crosses the boundary of an execution
//! engine, and it holds what the guest can observe. The registers the machine provides (the generic timer's, the GIC
//! CPU interface's) are the machine's, not here: the processor reaches them through [`crate::Platform`].

use serde::{Deserialize, Serialize};

/// What the processor is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activity {
    #[default]
    Running,
    /// WFI (or WFE) completed: the processor waits for an interrupt.
    WaitForInterrupt,
    /// Powered off (a secondary processor before PSCI's CPU_ON, or after CPU_OFF).
    Off,
}

/// The exclusive monitor of this processor (LDXR / STXR): the address and size of the last exclusive load, and the
/// value it read. A store exclusive succeeds when the bytes still hold that value (compared and exchanged
/// atomically with respect to the other processors, as QEMU does).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exclusive {
    pub addr: u64,
    /// bytes: 1, 2, 4, 8, or 16 for a pair of doublewords
    pub size: u32,
    pub value: u128,
}

/// The system registers the processor itself keeps (EL1 and EL0's).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysRegs {
    pub sctlr_el1: u64,
    pub tcr_el1: u64,
    pub ttbr0_el1: u64,
    pub ttbr1_el1: u64,
    pub mair_el1: u64,
    pub amair_el1: u64,
    pub vbar_el1: u64,
    pub elr_el1: u64,
    pub spsr_el1: u64,
    pub esr_el1: u64,
    pub far_el1: u64,
    pub par_el1: u64,
    pub afsr0_el1: u64,
    pub afsr1_el1: u64,
    pub contextidr_el1: u64,
    pub cpacr_el1: u64,
    pub csselr_el1: u64,
    pub tpidr_el0: u64,
    pub tpidrro_el0: u64,
    pub tpidr_el1: u64,
    pub cntkctl_el1: u64,
    pub mdscr_el1: u64,
    pub oslsr_el1: u64,
    /// MPIDR_EL1, fixed by the machine: the processor's affinity (Aff0 its number) and the RES1 bit 31
    pub mpidr_el1: u64,
}

/// The processor's state (PSTATE) fields that are not registers of their own.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pstate {
    /// the condition flags, as bits 31..28 (N, Z, C, V) of the NZCV register
    pub nzcv: u32,
    /// the interrupt masks, as bits 9..6 (D, A, I, F) of the DAIF register
    pub daif: u32,
    /// the exception level: 0 or 1
    pub el: u8,
    /// at EL1, the stack pointer is SP_EL1 (true) or SP_EL0
    pub spsel: bool,
}

pub mod nzcv {
    pub const N: u32 = 1 << 31;
    pub const Z: u32 = 1 << 30;
    pub const C: u32 = 1 << 29;
    pub const V: u32 = 1 << 28;
}

pub mod daif {
    pub const D: u32 = 1 << 9;
    pub const A: u32 = 1 << 8;
    pub const I: u32 = 1 << 7;
    pub const F: u32 = 1 << 6;
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchState {
    /// X0..X30
    pub x: [u64; 31],
    pub sp_el0: u64,
    pub sp_el1: u64,
    pub pc: u64,
    pub pstate: Pstate,
    /// V0..V31, the floating-point and SIMD registers
    pub v: [u128; 32],
    pub fpcr: u32,
    pub fpsr: u32,
    pub sys: SysRegs,
    pub activity: Activity,
    pub exclusive: Option<Exclusive>,
}

impl Default for ArchState {
    /// The state at reset: EL1 with SP_EL1, every interrupt masked, the MMU off.
    fn default() -> ArchState {
        ArchState {
            x: [0; 31],
            sp_el0: 0,
            sp_el1: 0,
            pc: 0,
            pstate: Pstate {
                nzcv: 0,
                daif: daif::D | daif::A | daif::I | daif::F,
                el: 1,
                spsel: true,
            },
            v: [0; 32],
            fpcr: 0,
            fpsr: 0,
            sys: SysRegs {
                // RES1 bits of SCTLR_EL1 in Armv8.0 (11, 20, 22, 23, 28, 29), the MMU and caches off
                sctlr_el1: 0x30d0_0800,
                ..SysRegs::default()
            },
            activity: Activity::Running,
            exclusive: None,
        }
    }
}

impl ArchState {
    /// The stack pointer in use.
    pub fn sp(&self) -> u64 {
        if self.pstate.el == 1 && self.pstate.spsel {
            self.sp_el1
        } else {
            self.sp_el0
        }
    }

    pub fn set_sp(&mut self, v: u64) {
        if self.pstate.el == 1 && self.pstate.spsel {
            self.sp_el1 = v;
        } else {
            self.sp_el0 = v;
        }
    }

    /// PSTATE as SPSR_EL1 holds it: NZCV, DAIF, M[3:0] (EL0t 0, EL1t 4, EL1h 5; M[4] 0: AArch64).
    pub fn spsr(&self) -> u64 {
        let m = match (self.pstate.el, self.pstate.spsel) {
            (0, _) => 0b0000,
            (_, false) => 0b0100,
            (_, true) => 0b0101,
        };
        (self.pstate.nzcv | self.pstate.daif | m) as u64
    }

    /// Take PSTATE from an SPSR value (ERET). `None`: a mode the processor does not have (AArch32, EL2, EL3).
    pub fn set_from_spsr(&mut self, spsr: u64) -> Option<()> {
        let (el, spsel) = match spsr & 0x1f {
            0b00000 => (0, false),
            0b00100 => (1, false),
            0b00101 => (1, true),
            _ => return None,
        };
        self.pstate.nzcv = spsr as u32 & 0xf000_0000;
        self.pstate.daif = spsr as u32 & 0x3c0;
        self.pstate.el = el;
        self.pstate.spsel = spsel;
        Some(())
    }

    /// Whether the MMU (stage 1 of the EL1&0 translation regime) is on.
    pub fn mmu_on(&self) -> bool {
        self.sys.sctlr_el1 & 1 != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_crosses_as_bytes_that_fit_their_place() {
        use tm_engine_api::shared;
        let mut s = ArchState::default();
        s.x[30] = 0x1122_3344_5566_7788;
        s.pc = 0xffff_8000_1000_0000;
        s.v[31] = u128::MAX - 1;
        s.sys.ttbr1_el1 = 0x4000_1000;
        s.pstate.el = 1;
        s.activity = Activity::WaitForInterrupt;
        s.exclusive = Some(Exclusive {
            addr: 0x1000,
            size: 8,
            value: 42,
        });
        let bytes = shared::state_bytes(&s);
        assert!(
            bytes.len() as u64 <= shared::STATE_MOST,
            "{} bytes",
            bytes.len()
        );
        assert_eq!(shared::state_from::<ArchState>(&bytes), Some(s));
    }
}
