//! The generic PCI Express host of QEMU's virt (Linux's `pci-host-ecam-generic`, EDK2's FdtPciHostBridgeLib):
//! configuration through the ECAM window only, bus 0, QEMU's host bridge at 00:00.0 (1b36:0008), the virtio
//! devices of `tm_devices` from 00:01.0 on. Without an ITS there is no MSI: each device's INTA pin is wired to a GIC
//! SPI as QEMU wires them, pin p of device d to SPI 3 + (p - 1 + d) % 4.

use tm_devices::Msi;
use tm_machine::pci::{Bus, Function};
use tm_memory::PhysMem;

use crate::{irq, map};

/// No MSI here: the devices fall back to INTx.
pub struct NoMsi;

impl Msi for NoMsi {
    fn msi(&mut self, _addr: u32, _data: u32) {}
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
pub use tm_machine::BootKind;

/// The fw_cfg `bootorder` for these kinds: OpenFirmware paths as QEMU writes them and ArmVirtQemu's
/// `QemuBootOrderLib` reads them (the root node's name is `pci`, its unit address is not looked at; device `d` is
/// function `d - 1`). `disks`: how many of the virtio disks are the guest's disks (those after them, the cloud-init
/// seed, are not booted from). A CD/DVD drive is LUN 0 of a virtio-scsi controller.
pub fn boot_order(kinds: &[BootKind], bus: &Bus, disks: usize) -> Vec<u8> {
    let mut paths = Vec::new();
    for kind in kinds {
        match kind {
            BootKind::Disk => {
                for d in bus
                    .devs(|f| matches!(f, Function::Blk(_)))
                    .into_iter()
                    .take(disks)
                {
                    paths.push(format!("/pci@10000000/scsi@{d:x}/disk@0,0"));
                }
            }
            BootKind::Cdrom => {
                for d in bus.devs(|f| matches!(f, Function::Scsi(_))) {
                    paths.push(format!("/pci@10000000/scsi@{d:x}/channel@0/disk@0,0"));
                }
            }
            BootKind::Network => {
                for d in bus.devs(|f| matches!(f, Function::Net(_))) {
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
    /// the devices, from 00:01.0 on
    pub bus: Bus,
    bridge_command: u16,
}

impl Pcie {
    /// Add a function at the next device number.
    pub fn add(&mut self, f: Function) {
        let dev = self.bus.devices.len() as u8 + 1;
        self.bus.add(dev, f);
    }

    /// Take a saved state onto the functions (the same kinds, in the same order: checked by the caller): each keeps
    /// what is not state (its signal, its wake).
    pub fn restore(&mut self, saved: Pcie, mem: &PhysMem) {
        self.bridge_command = saved.bridge_command;
        self.bus.restore(saved.bus, mem);
    }

    /// The next device's default BAR.
    pub fn next_bar(&self) -> u64 {
        default_bar(self.bus.devices.len())
    }

    /// A read of the ECAM window at `off`.
    pub fn ecam_read(&mut self, off: u64, size: u32) -> u64 {
        let (bus, dev, func, reg) = tm_machine::ecam::decode(off);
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
            match self.bus.cfg_read(dev as u8, reg) {
                None => return all,
                Some(w) => w,
            }
        };
        tm_machine::ecam::part(word, reg, size) as u64 & all
    }

    pub fn ecam_write(&mut self, off: u64, size: u32, v: u64) {
        let (bus, dev, func, reg) = tm_machine::ecam::decode(off);
        if bus != 0 || func != 0 || reg >= 0x100 {
            return;
        }
        if dev == 0 {
            if reg == 4 {
                self.bridge_command = v as u16 & 0x0006;
            }
            return;
        }
        self.bus.cfg_write(dev as u8, reg, size, v as u32);
    }

    /// A device BAR's register. None: no device's.
    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        self.bus.mmio_read(pa, size)
    }

    pub fn mmio_write(&mut self, pa: u64, size: u32, v: u64, mem: &PhysMem) -> bool {
        self.bus.mmio_write(pa, size, v, mem, &mut NoMsi)
    }

    /// The four INTx lines (SPIs `irq::PCIE` + 0..3).
    pub fn lines(&self) -> [bool; 4] {
        tm_machine::intx::lines(self.bus.asserted())
    }

    /// The host's device-tree node (`gic`: the interrupt controller's phandle).
    pub fn device_tree(&self, f: &mut tm_machine::fdt::Fdt, gic: u32) {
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
                let spi = irq::PCIE + tm_machine::intx::line(dev as u8, pin) as u32;
                map_cells.extend_from_slice(&[dev << 11, 0, 0, pin, gic, 0, 0, 0, spi, 4]);
            }
        }
        f.u32s("interrupt-map", &map_cells);
        f.u32s("interrupt-map-mask", &[0x1800, 0, 0, 7]);
        f.end();
    }
}
