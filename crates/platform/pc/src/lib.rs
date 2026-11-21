//! The machine around the CPUs.

pub mod acpi;
pub mod apic;
pub mod boot;
pub mod cpuid;
pub mod pc;

pub use pc::{Host, Pc, PowerRequest};
