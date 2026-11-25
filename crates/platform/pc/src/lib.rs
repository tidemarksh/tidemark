//! The machine around the CPUs: the q35 PC.

pub mod acpi;
pub mod apic;
pub mod boot;
mod build;
pub mod cpu;
pub mod cpuid;
pub mod hpet;
mod info;
pub mod kbc;
pub mod layout;
mod machine;
pub mod pc;
pub mod pic;
pub mod pit;
pub mod q35;
pub mod state;

pub use layout::Layout;
pub use pc::{
    BootKind, DiskSpec, Firmware, GuestData, Host, NicSpec, Pc, PowerRequest, STATE_FORMAT,
    SavedState, ScreenDevice, Shown, slot,
};
/// (shared with the arm64 machine: in `tm_devices`)
pub use tm_devices::{flash, fw_cfg};

/// This machine kind, for whoever runs it ([`tm_machine::Machine`], [`tm_machine::Build`]).
pub type Machine = Pc;
/// Its instruction set's interpreting engine.
pub use tm_isa_x86_64::engine::Interpreting;
/// Its instruction set's translating engine.
pub use tm_isa_x86_64::engine::Translating;
