//! Running vCPUs against a machine of any kind ([`smp`], on [`tm_machine::Machine`]), and the thread that holds its
//! files ([`files`]).

pub mod files;
pub mod smp;
mod time;

/// Why the machine stopped running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    /// the guest powered the machine off
    PowerOff,
    /// the guest asked for a reset
    Reset,
    /// the processor shut down (triple fault)
    Shutdown,
    /// every processor halted so that only a start wakes it, and none is left to start one
    Dead { rip: u64 },
    /// the engine met something it does not implement
    Unsupported { rip: u64, what: String },
    /// `keep_going` returned false
    Interrupted,
    /// the disk image could not be used
    Disk { what: String },
}
