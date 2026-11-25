//! What the arm64 virt machine offers, for whoever lets a user configure one (`machine.json`).

use tm_machine::info::Info;

pub(crate) fn info() -> Info {
    Info {
        kind: "arm64",
        name: "arm64",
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
