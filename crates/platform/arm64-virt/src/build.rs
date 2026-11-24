//! The arm64 virt machine built from a machine's configuration ([`tm_machine::Build`]).

use tm_devices::fw_cfg::Content;
use tm_devices::virtio::scsi::VirtioScsi;
use tm_devices::virtio::{VirtioBlk, VirtioConsole, VirtioGpu, VirtioInput, VirtioNet};
use tm_engine_api::Region;
use tm_isa_arm64::ArchState;
use tm_machine::{Boot, Build, Config, Host, Screen};
use tm_memory::PhysMem;

use crate::pci;
use crate::{Virt, map};
use tm_machine::pci::Function;

impl Build for Virt {
    const KERNEL_CONSOLE: &'static str = "console=ttyAMA0 earlycon=pl011,0x9000000";

    fn info() -> tm_machine::info::Info {
        tm_machine::info::Info {
            kind: "arm64",
            name: "arm64",
            description: "Armv8.0-A on QEMU's virt machine",
            firmware: &["uefi"],
            screens: &["virtio", "virgl"],
            cpu_models: &["Armv8.0-A"],
            cpu_model: "Armv8.0-A",
            cpu_features: &[],
            kernel_console: Self::KERNEL_CONSOLE,
            smbios: false,
            runtime: "rta_",
        }
    }
    /// RAM, then the firmware's code (mapped at flash bank 0)
    fn memory(cfg: &Config) -> (u64, Vec<Region>) {
        let code = cfg.firmware().map_or(0, |(c, _)| c.len() as u64);
        (cfg.ram + code, Virt::regions(cfg.ram, code))
    }

    fn build(
        cfg: Config,
        mem: PhysMem,
        mut host: Box<dyn Host>,
    ) -> Result<(Virt, ArchState, String), String> {
        let epoch = host.wall_ns() / 1_000_000_000;
        let mut virt = Virt::new(mem.clone(), cfg.ram, cfg.cpus, host.clock(), epoch);
        for (name, data) in cfg.fw_cfg {
            virt.fw_cfg.file(&name, Content::Bytes(data));
        }
        // the disks, the seed (read only), then the network cards
        for &bytes in &cfg.disks {
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Blk(VirtioBlk::new(
                bytes,
                cfg.signal.clone(),
                bar,
                false,
            )));
        }
        if let Some(bytes) = cfg.seed {
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Blk(VirtioBlk::new(
                bytes,
                cfg.signal.clone(),
                bar,
                true,
            )));
        }
        for n in &cfg.nics {
            let bar = virt.pci.next_bar();
            virt.pci
                .add(Function::Net(VirtioNet::new(n.mac, bar, n.wake.clone())));
        }
        // the screen: a virtio GPU (with VirGL if asked; there is no standard VGA), the tablet and the keyboard
        if cfg.screen != Screen::None {
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Gpu(VirtioGpu::new(
                bar,
                1280,
                800,
                cfg.screen == Screen::Virgl,
            )));
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Input(VirtioInput::new(bar)));
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Input(VirtioInput::keyboard(bar)));
        }
        // the CD/DVD drives, each a virtio SCSI host
        for &size in &cfg.cds {
            let bar = virt.pci.next_bar();
            virt.pci.add(Function::Scsi(VirtioScsi::new(
                size,
                cfg.signal.clone(),
                bar,
            )));
        }
        // what the firmware boots from, in order
        if !cfg.boot_order.is_empty() {
            let order = pci::boot_order(&cfg.boot_order, &virt.pci.bus, cfg.disks.len());
            virt.fw_cfg.file("bootorder", Content::Bytes(order));
        }
        // the console with a size (the guest's hvc0): the terminal's keys go to it once the guest's driver is ready
        let bar = virt.pci.next_bar();
        virt.pci
            .add(Function::Console(VirtioConsole::new(bar, 80, 24)));
        let (cpus, ram_mib) = (cfg.cpus, cfg.ram >> 20);
        // (the arguments a device tree dumped for diagnosis carries)
        #[cfg(not(target_arch = "wasm32"))]
        let dtb_args: String = match &cfg.boot {
            Boot::Kernel { cmdline, .. } => cmdline.to_string(),
            Boot::Firmware { .. } => Self::KERNEL_CONSOLE.into(),
        };
        let (state, line) = match cfg.boot {
            Boot::Firmware { code, vars } => {
                if mem.write(map::FLASH0, code).is_err() {
                    return Err("the firmware does not fit".into());
                }
                let st = virt.boot_firmware(vars.to_vec())?;
                (
                    st,
                    format!(
                        "{cpus} processors, {ram_mib} MiB, UEFI firmware of {} KiB",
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
                let st = virt.boot_linux(kernel, initrd, cmdline)?;
                (
                    st,
                    format!(
                        "{cpus} processors, {ram_mib} MiB, kernel of {} KiB started directly",
                        kernel.len() >> 10
                    ),
                )
            }
        };
        // (natively, for diagnosis: the flash's accesses counted, the device tree written out)
        #[cfg(not(target_arch = "wasm32"))]
        {
            if std::env::var_os("TM_TRACE_FLASH").is_some() {
                virt.flash_trace = Some(Default::default());
            }
            if let Some(p) = std::env::var_os("TM_DUMP_DTB") {
                let _ = std::fs::write(p, virt.device_tree(&dtb_args, None));
            }
        }
        virt.host = Some(host);
        Ok((virt, state, line))
    }
}
