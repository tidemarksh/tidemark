//! The PC built from a machine's configuration ([`tm_machine::Build`]).

use tm_cpu_x86_64::ArchState;
use tm_engine_api::Region;
use tm_machine::{Boot, Build, Config, Host, Screen};
use tm_memory::PhysMem;

use tm_machine::smbios;

use crate::{DiskSpec, Firmware, GuestData, Layout, NicSpec, Q35, ScreenDevice, boot};

/// The standard VGA's frame buffer (in the store after the firmware; a virtio GPU's resources are elsewhere).
const VRAM: u64 = 16 << 20;

fn layout(cfg: &Config) -> Layout {
    let (code, vars) = cfg
        .firmware()
        .map_or((0, 0), |(c, v)| (c.len() as u64, v.len() as u64));
    let vulkan = cfg.vulkan && cfg.screen == Screen::Virgl;
    Layout::new(cfg.ram, code, vars)
        .with_vram(if cfg.screen == Screen::Vga { VRAM } else { 0 })
        .with_pool(if vulkan { tm_machine::VULKAN_POOL } else { 0 })
}

impl Build for Q35 {
    const KERNEL_CONSOLE: &'static str = "console=ttyS0";

    fn info() -> tm_machine::info::Info {
        crate::info::info()
    }
    fn memory(cfg: &Config) -> (u64, Vec<Region>) {
        let l = layout(cfg);
        (l.backing(), l.regions())
    }

    fn build(
        cfg: Config,
        mem: PhysMem,
        host: Box<dyn Host>,
    ) -> Result<(Q35, ArchState, String), String> {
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
        let Some(level) = tm_cpu_x86_64::model::Level::of_name(&cfg.cpu_model) else {
            return Err(format!(
                "the CPU model {:?} is not one of this machine's",
                cfg.cpu_model
            ));
        };
        let guest = GuestData {
            fw_cfg: cfg.fw_cfg,
            oem_strings: cfg.oem_strings,
            level,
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
                let machine = Q35::new(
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
                Ok((machine, ArchState::default(), line))
            }
            Boot::Kernel {
                kernel,
                initrd,
                cmdline,
            } => {
                let machine = Q35::new(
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
                    &machine.acpi_machine(),
                    &machine.smbios(),
                    kernel,
                    initrd,
                    cmdline,
                )?;
                let line = format!(
                    "{cpus} processors, {ram_mib} MiB, kernel at {:#x}, boot protocol {:#x}",
                    info.load_addr, info.protocol
                );
                Ok((machine, state, line))
            }
        }
    }
}
