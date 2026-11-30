//! The generic PCI Express host of QEMU's virt (`tm_devices::ecam::Host`) where AArch64's virt has it: its windows,
//! its INTx lines on GIC SPIs as QEMU wires them (pin p of device d to SPI 3 + (p - 1 + d) % 4), the paths of the
//! firmware's boot order.

use tm_devices::ecam::{IntxMap, Windows};
use tm_machine::pci::Bus;

use crate::{irq, map};

pub use tm_devices::ecam::{Host as Pcie, NoMsi};

/// What the firmware tries to boot from (the fw_cfg `bootorder`), in the order given.
pub use tm_machine::BootKind;

/// The host's windows.
pub const WINDOWS: Windows = Windows {
    ecam: map::PCIE_ECAM,
    ecam_size: map::PCIE_ECAM_SIZE,
    pio: map::PCIE_PIO,
    mmio: map::PCIE_MMIO,
    mmio_size: map::PCIE_MMIO_SIZE,
    mmio_high: map::PCIE_MMIO_HIGH,
    mmio_high_size: map::PCIE_MMIO_HIGH_SIZE,
};

/// The INTx lines on the GIC (phandle 1, two address cells): SPI `irq::PCIE` + line, level-high.
pub const INTX: IntxMap = IntxMap {
    controller: 1,
    address_cells: 2,
    spec: |line| vec![0, irq::PCIE + line as u32, 4],
};

/// The fw_cfg `bootorder` for these kinds (ArmVirtQemu's `QemuBootOrderLib` reads the root node `pci`, not its unit
/// address).
pub fn boot_order(kinds: &[BootKind], bus: &Bus, disks: usize) -> Vec<u8> {
    tm_machine::bootorder::boot_order(kinds, bus, disks, "/pci@10000000")
}
