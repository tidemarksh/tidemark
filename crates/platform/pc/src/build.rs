//! The PC built from a machine's configuration ([`tm_machine::Build`]).

use tm_engine_api::Region;
use tm_isa_x86_64::ArchState;
use tm_machine::{Boot, Build, Config, Host, Screen};
use tm_memory::PhysMem;

use tm_machine::smbios;

use crate::{DiskSpec, Firmware, GuestData, Layout, NicSpec, Pc, ScreenDevice, boot};

/// The standard VGA's frame buffer (in the store after the firmware; a virtio GPU's resources are elsewhere).
const VRAM: u64 = 16 << 20;

fn layout(cfg: &Config) -> Layout {
    let (code, vars) = cfg
        .firmware()
        .map_or((0, 0), |(c, v)| (c.len() as u64, v.len() as u64));
    Layout::new(cfg.ram, code, vars).with_vram(if cfg.screen == Screen::Vga { VRAM } else { 0 })
}

impl Build for Pc {
    const KERNEL_CONSOLE: &'static str = "console=ttyS0";

    fn info() -> tm_machine::info::Info {
        tm_machine::info::Info {
            kind: "x86_64",
            name: "x86-64",
            description: "the q35 PC",
            firmware: &["uefi", "bios"],
            screens: &["vga", "virtio", "virgl"],
            cpu_models: &["x86-64-v1", "x86-64-v2", "x86-64-v3", "x86-64-v4"],
            cpu_model: "x86-64-v2",
            cpu_features: &["aes", "pclmulqdq", "sha"],
            kernel_console: Self::KERNEL_CONSOLE,
            smbios: true,
            runtime: "rt_",
        }
    }
    fn memory(cfg: &Config) -> (u64, Vec<Region>) {
        let l = layout(cfg);
        (l.backing(), l.regions())
    }

    fn build(
        cfg: Config,
        mem: PhysMem,
        host: Box<dyn Host>,
    ) -> Result<(Pc, ArchState, String), String> {
        let layout = layout(&cfg);
        let uuid = smbios::uuid_of(&cfg.id);
        let mut disks: Vec<DiskSpec> = cfg
            .disks
            .iter()
            .map(|&bytes| DiskSpec {
                bytes,
                read_only: false,
                seed: false,
            })
            .collect();
        if let Some(bytes) = cfg.seed {
            disks.push(DiskSpec {
                bytes,
                read_only: true,
                seed: true,
            });
        }
        let nics: Vec<NicSpec> = cfg
            .nics
            .iter()
            .map(|n| NicSpec {
                mac: n.mac,
                wake: n.wake.clone(),
            })
            .collect();
        let screen = match cfg.screen {
            Screen::None => None,
            Screen::Vga => Some(ScreenDevice::Vga),
            Screen::VirtioGpu => Some(ScreenDevice::VirtioGpu),
            Screen::Virgl => Some(ScreenDevice::VirglGpu),
        };
        let guest = GuestData {
            fw_cfg: cfg.fw_cfg,
            oem_strings: cfg.oem_strings,
        };
        let (cpus, ram_mib) = (cfg.cpus, cfg.ram >> 20);
        match cfg.boot {
            Boot::Firmware { code, vars } => {
                if mem.write(layout.code_base(), code).is_err() {
                    return Err("the firmware does not fit".into());
                }
                let firmware = Firmware {
                    vars: vars.to_vec(),
                    boot_order: cfg.boot_order,
                };
                let pc = Pc::new(
                    host,
                    mem,
                    layout,
                    cpus,
                    uuid,
                    &disks,
                    &cfg.cds,
                    cfg.signal,
                    &nics,
                    guest,
                    Some(firmware),
                    screen,
                );
                let line = format!(
                    "{cpus} processors, {ram_mib} MiB, UEFI firmware of {} KiB",
                    code.len() >> 10
                );
                Ok((pc, ArchState::default(), line))
            }
            Boot::Kernel {
                kernel,
                initrd,
                cmdline,
            } => {
                let pc = Pc::new(
                    host,
                    mem.clone(),
                    layout,
                    cpus,
                    uuid,
                    &disks,
                    &cfg.cds,
                    cfg.signal,
                    &nics,
                    guest,
                    None,
                    screen,
                );
                let (state, info) = boot::load_linux(
                    &mem,
                    &layout,
                    &pc.acpi_machine(),
                    &pc.smbios(),
                    kernel,
                    initrd,
                    cmdline,
                )?;
                let line = format!(
                    "{cpus} processors, {ram_mib} MiB, kernel at {:#x}, boot protocol {:#x}",
                    info.load_addr, info.protocol
                );
                Ok((pc, state, line))
            }
        }
    }
}
