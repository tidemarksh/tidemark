//! Running vCPUs against the machine (see [`smp`]).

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
}
