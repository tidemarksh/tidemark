//! What a machine kind offers, for whoever lets a user configure one (the web UI reads it from `machine.json`, which
//! `cargo xtask wasm` writes beside the kind's module).

use serde::Serialize;

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Info {
    /// the kind's name in files and settings (its module is in `public/<kind>/`): `<instruction set>-<QEMU's name of
    /// the machine>`
    pub kind: &'static str,
    /// the names it had before: a machine's settings or saved state under one of them are this kind's
    pub formerly: &'static [&'static str],
    /// its name for people
    pub name: &'static str,
    /// one line about it
    pub description: &'static str,
    /// the firmware it can start with: `uefi`, `bios`
    pub firmware: &'static [&'static str],
    /// the screens it can have, the usual one first: `vga` (the standard VGA), `virtio` (a virtio GPU), `virgl` (with
    /// 3D)
    pub screens: &'static [&'static str],
    /// the CPU models it can present, the usual one, and the features it may add to them
    pub cpu_models: &'static [&'static str],
    pub cpu_model: &'static str,
    pub cpu_features: &'static [&'static str],
    /// the kernel's arguments for its console on the serial port, for a kernel started directly
    pub kernel_console: &'static str,
    /// it gives the guest SMBIOS tables (OEM strings reach the guest)
    pub smbios: bool,
    /// its instruction set, as Rust and QEMU name it: the engine's module it runs on
    /// (`packages/webui/public/engine/<isa>/`)
    pub isa: &'static str,
}
