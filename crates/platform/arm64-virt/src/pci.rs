//! The generic PCI Express host of QEMU's virt (Linux's `pci-host-ecam-generic`, EDK2's FdtPciHostBridgeLib):
//! configuration through the ECAM window only, bus 0, QEMU's host bridge at 00:00.0 (1b36:0008), the virtio
//! devices of `tm_devices` from 00:01.0 on. Without an ITS there is no MSI: each device's INTA pin is wired to a GIC
//! SPI as QEMU wires them, pin p of device d to SPI 3 + (p - 1 + d) % 4.

use tm_devices::Msi;
use tm_devices::virtio::scsi::VirtioScsi;
use tm_devices::virtio::{VirtioBlk, VirtioConsole, VirtioGpu, VirtioInput, VirtioNet};
use tm_memory::PhysMem;

use crate::{irq, map};

/// No MSI here: the devices fall back to INTx.
pub struct NoMsi;

impl Msi for NoMsi {
    fn msi(&mut self, _addr: u32, _data: u32) {}
}

/// A function on the bus.
#[derive(serde::Serialize, serde::Deserialize)]
pub enum Function {
    Blk(VirtioBlk),
    Net(VirtioNet),
    Console(VirtioConsole),
    Gpu(VirtioGpu),
    /// the tablet or the keyboard
    Input(VirtioInput),
    /// a virtio SCSI host with a CD/DVD drive
    Scsi(VirtioScsi),
}

impl Function {
    fn cfg_read(&mut self, reg: u32) -> u32 {
        match self {
            Function::Blk(d) => d.cfg_read(reg),
            Function::Net(d) => d.cfg_read(reg),
            Function::Console(d) => d.cfg_read(reg),
            Function::Gpu(d) => d.cfg_read(reg),
            Function::Input(d) => d.cfg_read(reg),
            Function::Scsi(d) => d.cfg_read(reg),
        }
    }
    fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        match self {
            Function::Blk(d) => d.cfg_write(reg, size, v),
            Function::Net(d) => d.cfg_write(reg, size, v),
            Function::Console(d) => d.cfg_write(reg, size, v),
            Function::Gpu(d) => d.cfg_write(reg, size, v),
            Function::Input(d) => d.cfg_write(reg, size, v),
            Function::Scsi(d) => d.cfg_write(reg, size, v),
        }
    }
    fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        match self {
            Function::Blk(d) => d.mmio_read(pa, size),
            Function::Net(d) => d.mmio_read(pa, size),
            Function::Console(d) => d.mmio_read(pa, size),
            Function::Gpu(d) => d.mmio_read(pa, size),
            Function::Input(d) => d.mmio_read(pa, size),
            Function::Scsi(d) => d.mmio_read(pa, size),
        }
    }
    fn mmio_write(&mut self, pa: u64, size: u32, v: u64, mem: &PhysMem) -> bool {
        let m = &mut NoMsi;
        match self {
            Function::Blk(d) => d.mmio_write(pa, size, v, m),
            Function::Net(d) => d.mmio_write(pa, size, v, mem, m),
            Function::Console(d) => d.mmio_write(pa, size, v, mem, m),
            Function::Gpu(d) => d.mmio_write(pa, size, v, mem, m),
            Function::Input(d) => d.mmio_write(pa, size, v, mem, m),
            Function::Scsi(d) => d.mmio_write(pa, size, v, mem, m),
        }
    }
    /// The function's queues as they stand, for diagnosis.
    pub fn describe(&self, mem: &PhysMem) -> String {
        match self {
            Function::Blk(d) => format!("blk: {}", d.describe(mem)),
            Function::Net(d) => format!("net: {}", d.describe(mem)),
            Function::Console(d) => format!("console: {}", d.describe(mem)),
            Function::Gpu(d) => format!("gpu: {}", d.describe(mem)),
            Function::Input(d) => format!("input: {}", d.describe(mem)),
            Function::Scsi(d) => format!("scsi: {}", d.describe(mem)),
        }
    }

    pub fn intx(&self) -> bool {
        match self {
            Function::Blk(d) => d.intx(),
            Function::Net(d) => d.intx(),
            Function::Console(d) => d.intx(),
            Function::Gpu(d) => d.intx(),
            Function::Input(d) => d.intx(),
            Function::Scsi(d) => d.intx(),
        }
    }
}

/// Where a device's BAR is placed until the guest moves it: inside the 32-bit window, one per device.
pub fn default_bar(k: usize) -> u64 {
    map::PCIE_MMIO + k as u64 * tm_devices::virtio::BAR_SIZE
}

/// The host bridge's configuration header.
fn bridge_cfg() -> [u8; 64] {
    let mut c = [0u8; 64];
    c[0..2].copy_from_slice(&0x1b36u16.to_le_bytes());
    c[2..4].copy_from_slice(&0x0008u16.to_le_bytes());
    // class: bridge, host bridge
    c[0x0b] = 0x06;
    c
}

/// What the firmware tries to boot from (the fw_cfg `bootorder`), in the order given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootKind {
    Disk,
    Cdrom,
    Network,
}

/// The fw_cfg `bootorder` for these kinds: OpenFirmware paths as QEMU writes them and ArmVirtQemu's
/// `QemuBootOrderLib` reads them (the root node's name is `pci`, its unit address is not looked at; device `d` is
/// function `d - 1`). `disks`: how many of the virtio disks are the guest's disks (those after them, the cloud-init
/// seed, are not booted from). A CD/DVD drive is LUN 0 of a virtio-scsi controller.
pub fn boot_order(kinds: &[BootKind], functions: &[Function], disks: usize) -> Vec<u8> {
    let mut paths = Vec::new();
    let devs = |want: fn(&Function) -> bool| -> Vec<usize> {
        functions
            .iter()
            .enumerate()
            .filter(|(_, f)| want(f))
            .map(|(k, _)| k + 1)
            .collect()
    };
    for kind in kinds {
        match kind {
            BootKind::Disk => {
                for d in devs(|f| matches!(f, Function::Blk(_)))
                    .into_iter()
                    .take(disks)
                {
                    paths.push(format!("/pci@10000000/scsi@{d:x}/disk@0,0"));
                }
            }
            BootKind::Cdrom => {
                for d in devs(|f| matches!(f, Function::Scsi(_))) {
                    paths.push(format!("/pci@10000000/scsi@{d:x}/channel@0/disk@0,0"));
                }
            }
            BootKind::Network => {
                for d in devs(|f| matches!(f, Function::Net(_))) {
                    paths.push(format!("/pci@10000000/ethernet@{d:x}/ethernet-phy@0"));
                }
            }
        }
    }
    let mut out = paths.join("\n").into_bytes();
    out.push(0);
    out
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Pcie {
    /// device d (from 1) is `functions[d - 1]`
    pub functions: Vec<Function>,
    bridge_command: u16,
}

impl Pcie {
    pub fn add(&mut self, f: Function) {
        self.functions.push(f);
    }

    /// Take a saved state onto the functions (the same kinds, in the same order: checked by the caller): each keeps
    /// what is not state (its signal, its wake).
    pub fn restore(&mut self, saved: Pcie, mem: &PhysMem) {
        self.bridge_command = saved.bridge_command;
        for (mine, s) in self.functions.iter_mut().zip(saved.functions) {
            match (mine, s) {
                (Function::Blk(m), Function::Blk(s)) => m.restore(s),
                (Function::Net(m), Function::Net(s)) => m.restore(s),
                (Function::Console(m), Function::Console(s)) => m.restore(s),
                (Function::Gpu(m), Function::Gpu(s)) => m.restore(s, mem),
                (Function::Input(m), Function::Input(s)) => m.restore(s),
                (Function::Scsi(m), Function::Scsi(s)) => m.restore(s),
                _ => {}
            }
        }
    }

    /// The next device's default BAR.
    pub fn next_bar(&self) -> u64 {
        default_bar(self.functions.len())
    }

    /// A read of the ECAM window at `off`.
    pub fn ecam_read(&mut self, off: u64, size: u32) -> u64 {
        let (bus, dev, func, reg) = (
            off >> 20,
            (off >> 15) & 31,
            (off >> 12) & 7,
            (off & 0xfff) as u32,
        );
        let all = u64::MAX >> (64 - 8 * size);
        if bus != 0 || func != 0 {
            return all;
        }
        let word = if dev == 0 {
            if reg >= 64 {
                0
            } else {
                let c = bridge_cfg();
                let r = (reg & !3) as usize;
                let mut w = u32::from_le_bytes(c[r..r + 4].try_into().unwrap());
                if r == 4 {
                    w |= self.bridge_command as u32;
                }
                w
            }
        } else {
            match self.functions.get_mut(dev as usize - 1) {
                None => return all,
                Some(_) if reg >= 0x100 => 0,
                Some(f) => f.cfg_read(reg & !3),
            }
        };
        ((word >> ((reg & 3) * 8)) as u64) & all
    }

    pub fn ecam_write(&mut self, off: u64, size: u32, v: u64) {
        let (bus, dev, func, reg) = (
            off >> 20,
            (off >> 15) & 31,
            (off >> 12) & 7,
            (off & 0xfff) as u32,
        );
        if bus != 0 || func != 0 || reg >= 0x100 {
            return;
        }
        if dev == 0 {
            if reg == 4 {
                self.bridge_command = v as u16 & 0x0006;
            }
            return;
        }
        if let Some(f) = self.functions.get_mut(dev as usize - 1) {
            f.cfg_write(reg, size, v as u32);
        }
    }

    /// A device BAR's register. None: no device's.
    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        self.functions
            .iter_mut()
            .find_map(|f| f.mmio_read(pa, size))
    }

    pub fn mmio_write(&mut self, pa: u64, size: u32, v: u64, mem: &PhysMem) -> bool {
        self.functions
            .iter_mut()
            .any(|f| f.mmio_write(pa, size, v, mem))
    }

    /// The four INTx lines (SPIs `irq::PCIE` + 0..3): device d's INTA is line d % 4.
    pub fn lines(&self) -> [bool; 4] {
        let mut l = [false; 4];
        for (k, f) in self.functions.iter().enumerate() {
            if f.intx() {
                l[(k + 1) % 4] = true;
            }
        }
        l
    }

    /// The host's device-tree node (`gic`: the interrupt controller's phandle).
    pub fn device_tree(&self, f: &mut crate::fdt::Fdt, gic: u32) {
        f.begin(&format!("pcie@{:x}", map::PCIE_MMIO));
        f.strings("compatible", &["pci-host-ecam-generic"]);
        f.string("device_type", "pci");
        f.u32s("#address-cells", &[3]);
        f.u32s("#size-cells", &[2]);
        f.u32s("#interrupt-cells", &[1]);
        f.u32s("bus-range", &[0, 0xff]);
        f.u32s("linux,pci-domain", &[0]);
        f.empty("dma-coherent");
        let e = map::PCIE_ECAM;
        f.u32s(
            "reg",
            &[(e >> 32) as u32, e as u32, 0, map::PCIE_ECAM_SIZE as u32],
        );
        let hi = map::PCIE_MMIO_HIGH;
        let hs = map::PCIE_MMIO_HIGH_SIZE;
        f.u32s(
            "ranges",
            &[
                // I/O: PCI 0 at the I/O window, 64 KiB
                0x0100_0000,
                0,
                0,
                0,
                map::PCIE_PIO as u32,
                0,
                0x1_0000,
                // 32-bit memory: identity
                0x0200_0000,
                0,
                map::PCIE_MMIO as u32,
                0,
                map::PCIE_MMIO as u32,
                0,
                map::PCIE_MMIO_SIZE as u32,
                // 64-bit memory: identity
                0x0300_0000,
                (hi >> 32) as u32,
                hi as u32,
                (hi >> 32) as u32,
                hi as u32,
                (hs >> 32) as u32,
                hs as u32,
            ],
        );
        // INTx: devices 0..3 (and so on, by the mask) and pins 1..4 to GIC SPIs
        let mut map_cells = Vec::new();
        for dev in 0..4u32 {
            for pin in 1..=4u32 {
                let spi = irq::PCIE + (pin - 1 + dev) % 4;
                map_cells.extend_from_slice(&[dev << 11, 0, 0, pin, gic, 0, 0, 0, spi, 4]);
            }
        }
        f.u32s("interrupt-map", &map_cells);
        f.u32s("interrupt-map-mask", &[0x1800, 0, 0, 7]);
        f.end();
    }
}
