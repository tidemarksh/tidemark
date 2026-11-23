//! Running vCPUs against the machine (see [`smp`] for x86's pc, [`arm64`] for the arm64 virt machine), and the
//! thread that serves the disk ([`disk`]).

pub mod arm64;
pub mod disk;
pub mod smp;

/// Why the machine stopped running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// the guest powered the machine off
    PowerOff,
    /// the guest asked for a reset
    Reset,
    /// the processor shut down (triple fault)
    Shutdown,
    /// halted with interrupts disabled: nothing can wake the processor
    Dead { rip: u64 },
    /// the engine met something it does not implement
    Unsupported { rip: u64, what: String },
    /// `keep_going` returned false
    Interrupted,
    /// the disk image could not be used
    Disk { what: String },
}
