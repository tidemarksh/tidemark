//! What the AArch64 virt machine offers, for whoever lets a user configure one (`machine.json`).

use tm_machine::info::Info;

/// The machine kind's name (`machine.json`, settings, the saved state's mark, files).
pub const KIND: &str = "aarch64-virt";
/// The names it had before.
pub const FORMERLY: &[&str] = &["arm64"];

pub(crate) fn info() -> Info {
    Info {
        kind: KIND,
        formerly: FORMERLY,
        name: "AArch64 (virt)",
        description: "Armv8.0-A on QEMU's virt machine",
        firmware: &["uefi"],
        screens: &["virtio", "virgl"],
        cpu_models: &["Armv8.0-A"],
        cpu_model: "Armv8.0-A",
        cpu_features: &[],
        kernel_console: <crate::Virt as tm_machine::Build>::KERNEL_CONSOLE,
        smbios: false,
        runtime: "rta_",
    }
}
