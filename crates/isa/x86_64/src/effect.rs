//! What the system semantics tell an engine.

/// An exception to deliver to the guest (vector, error code, and CR2 for a page fault).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception {
    pub vector: u8,
    pub error_code: Option<u32>,
    /// Page-fault linear address (the delivery writes it to CR2).
    pub cr2: Option<u64>,
}

impl Exception {
    pub const DE: u8 = 0;
    pub const DB: u8 = 1;
    pub const NMI: u8 = 2;
    pub const BP: u8 = 3;
    pub const OF: u8 = 4;
    pub const BR: u8 = 5;
    pub const UD: u8 = 6;
    pub const NM: u8 = 7;
    pub const DF: u8 = 8;
    pub const TS: u8 = 10;
    pub const NP: u8 = 11;
    pub const SS: u8 = 12;
    pub const GP: u8 = 13;
    pub const PF: u8 = 14;
    pub const MF: u8 = 16;
    pub const AC: u8 = 17;
    pub const MC: u8 = 18;
    pub const XM: u8 = 19;
    /// Not an x86 vector: the instruction would enter a state the model does not have (a call gate, a task switch,
    /// virtual-8086 mode). `cr2` carries the target. Never delivered to the guest.
    pub const UNMODELLED: u8 = 0xff;

    pub fn new(vector: u8, error_code: Option<u32>) -> Exception {
        Exception {
            vector,
            error_code,
            cr2: None,
        }
    }
    pub fn ud() -> Exception {
        Exception {
            vector: Self::UD,
            error_code: None,
            cr2: None,
        }
    }
    pub fn gp(error_code: u32) -> Exception {
        Exception {
            vector: Self::GP,
            error_code: Some(error_code),
            cr2: None,
        }
    }
    pub fn pf(addr: u64, error_code: u32) -> Exception {
        Exception {
            vector: Self::PF,
            error_code: Some(error_code),
            cr2: Some(addr),
        }
    }
}

/// The kind of a memory access, for paging permissions and the page-fault error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

/// A change of the system state that an engine may have cached something about. The system semantics return these;
/// the engine decides what to drop. Until an effect is returned, an engine may keep using what it cached: this is
/// the x86 rule that a translation stays usable until the instruction that invalidates it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SysEffect {
    /// All linear-to-physical translations of this processor, global ones included, are invalid
    /// (CR0.PG / CR4 paging bits / EFER.NXE changed, or CR4.PGE toggled).
    TlbFlushAll,
    /// The non-global translations are invalid (MOV to CR3).
    TlbFlushNonGlobal,
    /// The translations of one linear page are invalid (INVLPG).
    TlbFlushPage(u64),
    /// The privilege level, the operating mode or a segment base changed: whatever was assumed about CPL,
    /// 64-bit mode, CR0.WP, or FS/GS base no longer holds.
    ModeChanged,
    /// RFLAGS.IF or the interrupt shadow changed: a pending interrupt may now be deliverable.
    InterruptWindow,
}
