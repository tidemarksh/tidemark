//! The RISC-V virt machine built from a machine's configuration ([`tm_machine::Build`]).

use tm_cpu_riscv64::ArchState;
use tm_devices::fw_cfg::Content;
use tm_devices::virtio::scsi::VirtioScsi;
use tm_devices::virtio::{
    VirtioBlk, VirtioConsole, VirtioGpu, VirtioInput, VirtioNet, VirtioSerial,
};
use tm_engine_api::Region;
use tm_machine::pci::Function;
use tm_machine::{Boot, Build, Config, Host, Screen};
use tm_memory::PhysMem;

use crate::{Model, Virt, WINDOWS, map};

/// The Vulkan renderer's pool in the store (after the RAM and the firmware's code), if the machine offers the guest's
/// Vulkan.
fn pool(cfg: &Config) -> u64 {
    if cfg.vulkan && cfg.screen == Screen::Virgl {
        tm_machine::VULKAN_POOL
    } else {
        0
    }
}

impl Build for Virt {
    const KERNEL_CONSOLE: &'static str = "console=ttyS0 earlycon=uart8250,mmio,0x10000000";

    fn info() -> tm_machine::info::Info {
        crate::info::info()
    }
    /// RAM, then the firmware's code (mapped at flash bank 0)
    fn memory(cfg: &Config) -> (u64, Vec<Region>) {
        let code = cfg.firmware().map_or(0, |(c, _)| c.len() as u64);
        (cfg.ram + code + pool(cfg), Virt::regions(cfg.ram, code))
    }

    fn build(
        cfg: Config,
        mem: PhysMem,
        mut host: Box<dyn Host>,
    ) -> Result<(Virt, ArchState, String), String> {
        let model = Model::of_name(&cfg.cpu_model)
            .ok_or_else(|| format!("{}: not a CPU model of this machine", cfg.cpu_model))?;
        let epoch = host.wall_ns();
        let (pool_size, pool_offset) = (
            pool(&cfg),
            cfg.ram + cfg.firmware().map_or(0, |(c, _)| c.len() as u64),
        );
        let mut virt = Virt::new(mem.clone(), cfg.ram, cfg.cpus, model, host.clock(), epoch);
        for (name, data) in cfg.fw_cfg {
            virt.fw_cfg.file(&name, Content::Bytes(data));
        }
        let w = &WINDOWS;
        // the disks, the seed (read only), then the network cards
        for &bytes in &cfg.disks {
            let bar = virt.pci.next_bar(w);
            virt.pci.add(Function::Blk(VirtioBlk::new(
                bytes,
                cfg.signal.clone(),
                bar,
                false,
            )));
        }
        if let Some(bytes) = cfg.seed {
            let bar = virt.pci.next_bar(w);
            virt.pci.add(Function::Blk(VirtioBlk::new(
                bytes,
                cfg.signal.clone(),
                bar,
                true,
            )));
        }
        for n in &cfg.nics {
            let bar = virt.pci.next_bar(w);
            virt.pci
                .add(Function::Net(VirtioNet::new(n.mac, bar, n.wake.clone())));
        }
        // the screen: a virtio GPU (with VirGL if asked; there is no standard VGA) and the tablet
        if cfg.screen != Screen::None {
            let bar = virt.pci.next_bar(w);
            virt.pci.add(Function::Gpu(VirtioGpu::new(
                bar,
                1280,
                800,
                cfg.screen == Screen::Virgl,
                (pool_size > 0).then(|| tm_devices::virtio::gpu::Venus {
                    mem: mem.clone(),
                    pool_offset,
                    pool: pool_size,
                    // (the host visible region, at the start of the high PCI window)
                    window: map::PCIE_MMIO_HIGH,
                }),
            )));
            let bar = virt.pci.next_bar(w);
            virt.pci.add(Function::Input(VirtioInput::new(bar)));
        }
        // the keyboard, with a screen or without one (its power key is the machine's power button)
        let bar = virt.pci.next_bar(w);
        virt.pci.add(Function::Input(VirtioInput::keyboard(bar)));
        // the CD/DVD drives, each a virtio SCSI host
        for &size in &cfg.cds {
            let bar = virt.pci.next_bar(w);
            virt.pci.add(Function::Scsi(VirtioScsi::new(
                size,
                cfg.signal.clone(),
                bar,
            )));
        }
        // what the firmware boots from, in order
        if !cfg.boot_order.is_empty() {
            let order = tm_machine::bootorder::boot_order(
                &cfg.boot_order,
                &virt.pci.bus,
                cfg.disks.len(),
                &format!("/pci@{:x}", map::PCIE_ECAM),
            );
            virt.fw_cfg.file("bootorder", Content::Bytes(order));
        }
        // the console with a size (the guest's hvc0): the terminal's keys go to it once the guest's driver is ready
        let bar = virt.pci.next_bar(w);
        virt.pci
            .add(Function::Console(VirtioConsole::new(bar, 80, 24)));
        // the guest agent's port
        let bar = virt.pci.next_bar(w);
        virt.pci.add(Function::Serial(VirtioSerial::new(bar)));
        let (cpus, ram_mib) = (cfg.cpus, cfg.ram >> 20);
        // (the kernel's random number generator is seeded through the device tree, as QEMU does)
        let rng_seed: Vec<u8> = (0..4).flat_map(|_| host.random().to_le_bytes()).collect();
        #[cfg(not(target_family = "wasm"))]
        let dtb_args: String = match &cfg.boot {
            Boot::Kernel { cmdline, .. } => cmdline.to_string(),
            Boot::Firmware { .. } => String::new(),
        };
        let (state, line) = match cfg.boot {
            Boot::Firmware { code, vars } => {
                if code.len() as u64 > map::FLASH_SIZE || mem.write(map::FLASH0, code).is_err() {
                    return Err("the firmware does not fit".into());
                }
                let st = virt.boot_firmware(vars.to_vec(), &rng_seed)?;
                (
                    st,
                    format!(
                        "{cpus} harts, {ram_mib} MiB, UEFI firmware of {} KiB",
                        code.len() >> 10
                    ),
                )
            }
            Boot::Kernel {
                kernel,
                initrd,
                cmdline,
            } => {
                let initrd = (!initrd.is_empty()).then_some(initrd);
                let st = virt.boot_linux(kernel, initrd, cmdline, &rng_seed)?;
                (
                    st,
                    format!(
                        "{cpus} harts, {ram_mib} MiB, kernel of {} KiB started directly",
                        kernel.len() >> 10
                    ),
                )
            }
        };
        // (natively, for diagnosis: the device tree written out)
        #[cfg(not(target_family = "wasm"))]
        if let Some(p) = std::env::var_os("TM_DUMP_DTB") {
            let _ = std::fs::write(p, virt.device_tree(&dtb_args, None, &rng_seed));
        }
        virt.host = Some(host);
        Ok((virt, state, line))
    }
}
