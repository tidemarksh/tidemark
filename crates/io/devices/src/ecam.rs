//! The configuration window of a PCI Express host (ECAM): one 4 KiB page per bus, device and function.

/// (bus, device, function, register) of an offset in the window.
pub fn decode(off: u64) -> (u32, u32, u32, u32) {
    (
        (off >> 20) as u32,
        ((off >> 15) & 31) as u32,
        ((off >> 12) & 7) as u32,
        (off & 0xfff) as u32,
    )
}

/// The `size`-byte part at `reg` of a configuration dword.
pub fn part(dword: u32, reg: u32, size: u32) -> u32 {
    let v = dword >> ((reg & 3) * 8);
    if size >= 4 {
        v
    } else {
        v & ((1 << (8 * size)) - 1)
    }
}

use crate::pci::{Bus, Function};
use crate::{Msi, fdt::Fdt};
use tm_memory::PhysMem;

/// No MSI (a machine without an interrupt controller for messages): the devices fall back to INTx.
pub struct NoMsi;

impl Msi for NoMsi {
    fn msi(&mut self, _addr: u32, _data: u32) {}
}

/// Where a generic host's windows are in the guest-physical map.
#[derive(Clone, Copy, Debug)]
pub struct Windows {
    pub ecam: u64,
    pub ecam_size: u64,
    /// the I/O window (64 KiB), the 32-bit memory window, the 64-bit memory window
    pub pio: u64,
    pub mmio: u64,
    pub mmio_size: u64,
    pub mmio_high: u64,
    pub mmio_high_size: u64,
}

/// How a host's INTx lines reach the interrupt controller, for the device tree's `interrupt-map`.
#[derive(Clone, Copy, Debug)]
pub struct IntxMap {
    /// the interrupt controller's phandle, and the cells of its unit address (its `#address-cells`)
    pub controller: u32,
    pub address_cells: usize,
    /// the controller's interrupt specifier of line `k` (0..4)
    pub spec: fn(usize) -> Vec<u32>,
}

/// The generic PCI Express host of QEMU's `virt` machines (Linux's `pci-host-ecam-generic`, EDK2's
/// FdtPciHostBridgeLib): configuration through the ECAM window only, bus 0, QEMU's host bridge at 00:00.0
/// (1b36:0008), the devices from 00:01.0 on. Without MSI, each device's INTA pin is wired to one of four lines as
/// QEMU wires them (`crate::intx`).
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Host {
    /// the devices, from 00:01.0 on
    pub bus: Bus,
    bridge_command: u16,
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

impl Host {
    /// Add a function at the next device number.
    pub fn add(&mut self, f: Function) {
        let dev = self.bus.devices.len() as u8 + 1;
        self.bus.add(dev, f);
    }

    /// Take a saved state onto the functions (the same kinds, in the same order: checked by the caller): each keeps
    /// what is not state (its signal, its wake).
    pub fn restore(&mut self, saved: Host, mem: &PhysMem) {
        self.bridge_command = saved.bridge_command;
        self.bus.restore(saved.bus, mem);
    }

    /// Where the next device's BAR is placed until the guest moves it: inside the 32-bit window, one per device.
    pub fn next_bar(&self, w: &Windows) -> u64 {
        w.mmio + self.bus.devices.len() as u64 * crate::virtio::BAR_SIZE
    }

    /// A read of the ECAM window at `off`.
    pub fn ecam_read(&mut self, off: u64, size: u32) -> u64 {
        let (bus, dev, func, reg) = decode(off);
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
        part(word, reg, size) as u64 & all
    }

    pub fn ecam_write(&mut self, off: u64, size: u32, v: u64) {
        let (bus, dev, func, reg) = decode(off);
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

    /// The four INTx lines.
    pub fn lines(&self) -> [bool; 4] {
        crate::intx::lines(self.bus.asserted())
    }

    /// The host's device-tree node, named `name` (`pcie@...` on AArch64's virt, `pci@...` on RISC-V's).
    pub fn device_tree(&self, f: &mut Fdt, name: &str, w: &Windows, intx: &IntxMap) {
        f.begin(name);
        f.strings("compatible", &["pci-host-ecam-generic"]);
        f.string("device_type", "pci");
        f.u32s("#address-cells", &[3]);
        f.u32s("#size-cells", &[2]);
        f.u32s("#interrupt-cells", &[1]);
        f.u32s("bus-range", &[0, 0xff]);
        f.u32s("linux,pci-domain", &[0]);
        f.empty("dma-coherent");
        f.u32s(
            "reg",
            &[
                (w.ecam >> 32) as u32,
                w.ecam as u32,
                (w.ecam_size >> 32) as u32,
                w.ecam_size as u32,
            ],
        );
        let (hi, hs) = (w.mmio_high, w.mmio_high_size);
        f.u32s(
            "ranges",
            &[
                // I/O: PCI 0 at the I/O window, 64 KiB
                0x0100_0000,
                0,
                0,
                (w.pio >> 32) as u32,
                w.pio as u32,
                0,
                0x1_0000,
                // 32-bit memory: identity
                0x0200_0000,
                0,
                w.mmio as u32,
                (w.mmio >> 32) as u32,
                w.mmio as u32,
                0,
                w.mmio_size as u32,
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
        // INTx: devices 0..3 (and so on, by the mask) and pins 1..4 to the controller's lines
        let mut map_cells = Vec::new();
        for dev in 0..4u32 {
            for pin in 1..=4u32 {
                let line = crate::intx::line(dev as u8, pin);
                map_cells.extend_from_slice(&[dev << 11, 0, 0, pin, intx.controller]);
                map_cells.extend(std::iter::repeat_n(0, intx.address_cells));
                map_cells.extend((intx.spec)(line));
            }
        }
        f.u32s("interrupt-map", &map_cells);
        f.u32s("interrupt-map-mask", &[0x1800, 0, 0, 7]);
        f.end();
    }
}
