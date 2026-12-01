//! The architectural state of one RV64 processor (a hart) at S-mode and U-mode.
//!
//! As for x86 and AArch64 (`tm_cpu_x86_64::arch`, `tm_cpu_aarch64::arch`), this is the only form in which CPU state
//! crosses the boundary of an execution engine, and it holds what the guest can observe. There is no M-mode: the
//! machine is the supervisor's execution environment (SBI), as AArch64's machine answers PSCI without EL2 or EL3.
//! What the machine provides (the time, the S-mode timer's comparator, the interrupt lines) is the machine's, not
//! here: the processor reaches it through [`crate::Platform`].

use serde::{Deserialize, Serialize};

/// What the processor is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Activity {
    #[default]
    Running,
    /// WFI completed: the processor waits for an interrupt.
    WaitForInterrupt,
    /// Stopped (a hart before SBI's HART_START, or after HART_STOP).
    Off,
}

/// The reservation of the last LR: its address and size, and the value it read. An SC succeeds when the bytes still
/// hold that value (compared and exchanged atomically with respect to the other processors, as QEMU does).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reservation {
    pub addr: u64,
    /// bytes: 4 or 8
    pub size: u32,
    pub value: u64,
}

/// The privilege levels the processor has.
pub mod level {
    pub const U: u8 = 0;
    pub const S: u8 = 1;
}

/// Bits of `sstatus`.
pub mod sstatus {
    pub const SIE: u64 = 1 << 1;
    pub const SPIE: u64 = 1 << 5;
    pub const SPP: u64 = 1 << 8;
    pub const VS: u64 = 3 << 9;
    pub const FS: u64 = 3 << 13;
    pub const SUM: u64 = 1 << 18;
    pub const MXR: u64 = 1 << 19;
    /// UXL: U-mode is 64-bit (read only)
    pub const UXL64: u64 = 2 << 32;
    pub const SD: u64 = 1 << 63;
    /// the bits software may write
    pub const WRITABLE: u64 = SIE | SPIE | SPP | VS | FS | SUM | MXR;
    /// FS and VS: off, initial, clean, dirty
    pub const OFF: u64 = 0;
    pub const DIRTY: u64 = 3;
}

/// Interrupt numbers (the bits of `sip` and `sie`, and `scause` with its top bit set).
pub mod irq {
    pub const SSI: u32 = 1;
    pub const STI: u32 = 5;
    pub const SEI: u32 = 9;
    /// the local counter-overflow interrupt (Sscofpmf)
    pub const LCOFI: u32 = 13;
    /// the bits of `sie` there are
    pub const MASK: u64 = (1 << SSI) | (1 << STI) | (1 << SEI) | (1 << LCOFI);
    /// the bits of `sip` software writes (the others are the machine's lines)
    pub const SOFT: u64 = (1 << SSI) | (1 << LCOFI);
}

/// The S-mode CSRs the processor itself keeps.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Csrs {
    /// its writable fields (`sstatus::WRITABLE`); UXL and SD are made when it is read
    pub sstatus: u64,
    pub stvec: u64,
    pub sscratch: u64,
    pub sepc: u64,
    pub scause: u64,
    pub stval: u64,
    pub satp: u64,
    pub sie: u64,
    /// the bits of `sip` software sets and clears (`irq::SOFT`); the machine's lines are added when it is read
    pub sip: u64,
    pub scounteren: u32,
    pub senvcfg: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchState {
    /// x0..x31 (x0 is always 0)
    pub x: [u64; 32],
    pub pc: u64,
    /// f0..f31: a single-precision or half-precision value is NaN-boxed (its upper bits all ones)
    pub f: [u64; 32],
    /// `fcsr`: fflags (bits 4..0), frm (bits 7..5)
    pub fcsr: u32,
    /// v0..v31 (VLEN 128)
    pub v: [u128; 32],
    pub vstart: u64,
    pub vl: u64,
    pub vtype: u64,
    /// `vcsr`: vxsat (bit 0), vxrm (bits 2..1)
    pub vcsr: u32,
    /// `level::U` or `level::S`
    pub level: u8,
    pub csr: Csrs,
    /// the hart's ID (fixed by the machine; S-mode learns it from the boot's a0 and the device tree)
    pub hartid: u64,
    pub activity: Activity,
    pub reservation: Option<Reservation>,
}

/// The bits of `vtype`'s `vill`: the configuration is not supported.
pub const VILL: u64 = 1 << 63;

impl Default for ArchState {
    /// The state a hart starts in: S-mode, translation off, interrupts off, the floating-point and vector units off.
    fn default() -> ArchState {
        ArchState {
            x: [0; 32],
            pc: 0,
            f: [0; 32],
            fcsr: 0,
            v: [0; 32],
            vstart: 0,
            vl: 0,
            vtype: VILL,
            vcsr: 0,
            level: level::S,
            csr: Csrs::default(),
            hartid: 0,
            activity: Activity::Running,
            reservation: None,
        }
    }
}

impl ArchState {
    /// `sstatus` as it reads: the writable fields, UXL, and SD (FS or VS dirty).
    pub fn sstatus(&self) -> u64 {
        let s = self.csr.sstatus & sstatus::WRITABLE;
        let dirty = (s & sstatus::FS) == sstatus::FS || (s & sstatus::VS) == sstatus::VS;
        s | sstatus::UXL64 | if dirty { sstatus::SD } else { 0 }
    }

    /// The floating-point unit's state (FS: 0 off, 1 initial, 2 clean, 3 dirty).
    pub fn fs(&self) -> u64 {
        (self.csr.sstatus & sstatus::FS) >> 13
    }
    pub fn vs(&self) -> u64 {
        (self.csr.sstatus & sstatus::VS) >> 9
    }
    /// A floating-point register or `fcsr` was written.
    pub fn fs_dirty(&mut self) {
        self.csr.sstatus |= sstatus::FS;
    }
    /// A vector register or vector CSR was written.
    pub fn vs_dirty(&mut self) {
        self.csr.sstatus |= sstatus::VS;
    }

    /// The translation mode of `satp` (0 bare, 8 Sv39, 9 Sv48, 10 Sv57) and its ASID.
    pub fn satp_mode(&self) -> u64 {
        self.csr.satp >> 60
    }
    pub fn asid(&self) -> u16 {
        (self.csr.satp >> 44) as u16
    }

    /// The rounding mode of `fcsr`.
    pub fn frm(&self) -> u32 {
        (self.fcsr >> 5) & 7
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_crosses_as_bytes_that_fit_their_place() {
        use tm_engine_api::shared;
        let mut s = ArchState::default();
        s.x[31] = 0x1122_3344_5566_7788;
        s.pc = 0xffff_ffff_8000_0000;
        s.v[31] = u128::MAX - 1;
        s.f[3] = 0xffff_ffff_3f80_0000;
        s.csr.satp = 8 << 60 | 0x80_000;
        s.level = level::U;
        s.activity = Activity::WaitForInterrupt;
        s.reservation = Some(Reservation {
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

    #[test]
    fn sstatus_reads_its_fixed_fields() {
        let mut s = ArchState::default();
        assert_eq!(s.sstatus(), sstatus::UXL64);
        s.fs_dirty();
        assert_eq!(s.sstatus(), sstatus::UXL64 | sstatus::FS | sstatus::SD);
        assert_eq!(s.fs(), 3);
    }
}
