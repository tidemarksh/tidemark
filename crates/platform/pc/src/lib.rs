//! The machine around the CPUs: the q35 PC.

pub mod acpi;
pub mod apic;
pub mod boot;
pub mod cpuid;
pub mod flash;
pub mod fw_cfg;
pub mod hpet;
pub mod kbc;
pub mod layout;
pub mod pc;
pub mod pic;
pub mod pit;
pub mod q35;
pub mod smbios;

pub use layout::Layout;
pub use pc::{
    BootKind, DiskSpec, Firmware, GuestData, Host, NicSpec, Pc, PowerRequest, STATE_FORMAT,
    SavedState, ScreenDevice, Shown, slot,
};
