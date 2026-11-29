//! What the x86-64 Q35 machine offers, for whoever lets a user configure one (`machine.json`).

use tm_machine::info::Info;

/// The machine kind's name (`machine.json`, settings, the saved state's mark, files).
pub const KIND: &str = "x86_64-q35";
/// The names it had before.
pub const FORMERLY: &[&str] = &["x86_64"];

pub(crate) fn info() -> Info {
    Info {
        kind: KIND,
        formerly: FORMERLY,
        name: "x86-64 (Q35)",
        description: "the q35 PC",
        firmware: &["uefi", "bios"],
        screens: &["vga", "virtio", "virgl"],
        // (the levels the CPU has; v3's and v4's AVX and features beyond them are not in it yet)
        cpu_models: &["x86-64-v1", "x86-64-v2"],
        cpu_model: "x86-64-v2",
        cpu_features: &[],
        kernel_console: <crate::Q35 as tm_machine::Build>::KERNEL_CONSOLE,
        smbios: true,
        isa: "x86_64",
    }
}
