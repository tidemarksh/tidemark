//! What the RISC-V virt machine offers, for whoever lets a user configure one (`machine.json`).

use tm_machine::info::Info;

/// The machine kind's name (`machine.json`, settings, the saved state's mark, files).
pub const KIND: &str = "riscv64-virt";
/// The names it had before.
pub const FORMERLY: &[&str] = &[];

pub(crate) fn info() -> Info {
    Info {
        kind: KIND,
        formerly: FORMERLY,
        name: "RISC-V (virt)",
        description: "RV64 on QEMU's virt machine",
        firmware: &["uefi"],
        screens: &["virtio", "virgl"],
        cpu_models: crate::model::NAMES,
        cpu_model: crate::model::DEFAULT,
        cpu_features: &[],
        kernel_console: <crate::Virt as tm_machine::Build>::KERNEL_CONSOLE,
        smbios: false,
        isa: "riscv64",
    }
}
