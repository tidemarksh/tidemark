//! What the PC offers, for whoever lets a user configure one (`machine.json`).

use tm_machine::info::Info;

pub(crate) fn info() -> Info {
    Info {
        kind: "x86_64",
        name: "x86-64",
        description: "the q35 PC",
        firmware: &["uefi", "bios"],
        screens: &["vga", "virtio", "virgl"],
        cpu_models: &["x86-64-v1", "x86-64-v2", "x86-64-v3", "x86-64-v4"],
        cpu_model: "x86-64-v2",
        cpu_features: &["aes", "pclmulqdq", "sha"],
        kernel_console: <crate::Pc as tm_machine::Build>::KERNEL_CONSOLE,
        smbios: true,
        runtime: "rt_",
    }
}
