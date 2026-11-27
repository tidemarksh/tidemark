//! The x86-64 machine: a PC with QEMU's q35 chipset (Intel Q35 and ICH9).

pub mod acpi;
pub mod apic;
pub mod boot;
mod build;
pub mod chipset;
pub mod cpu;
pub mod cpuid;
pub mod hpet;
mod info;
pub mod kbc;
pub mod layout;
mod machine;
pub mod pic;
pub mod pit;
pub mod q35;
pub mod state;

pub use layout::Layout;
pub use q35::{
    BootKind, DiskSpec, Firmware, GuestData, Host, NicSpec, PowerRequest, Q35, STATE_FORMAT,
    SavedState, ScreenDevice, Shown, slot,
};
/// (shared with the AArch64 machine: in `tm_devices`)
pub use tm_devices::{flash, fw_cfg};

/// This machine kind, for whoever runs it ([`tm_machine::Machine`], [`tm_machine::Build`]).
pub type Machine = Q35;
/// Its instruction set's interpreting engine.
pub use tm_cpu_x86_64::engine::interpreting::Interpreting;
/// Its instruction set's translating engine.
pub type TranslatingEngine = tm_cpu_x86_64::engine::TranslatingEngine<tm_cpu_x86_64::engine::X86>;
