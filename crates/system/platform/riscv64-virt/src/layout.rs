//! Where things are in the RISC-V virt machine: the physical address map (QEMU's `hw/riscv/virt.c`), the interrupt
//! sources, the regions of the guest memory's store.

use tm_memory::Region;

use super::*;

pub mod map {
    /// the test device (SiFive's: power off and reset)
    pub const TEST: u64 = 0x10_0000;
    pub const RTC: u64 = 0x10_1000;
    pub const PCIE_PIO: u64 = 0x300_0000;
    pub const PLIC: u64 = 0xc00_0000;
    pub const UART: u64 = 0x1000_0000;
    pub const FW_CFG: u64 = 0x1010_0000;
    pub const FW_CFG_SIZE: u64 = 0x18;
    /// the two flash banks: the firmware's code (read only), its variable store
    pub const FLASH0: u64 = 0x2000_0000;
    pub const FLASH1: u64 = 0x2200_0000;
    pub const FLASH_SIZE: u64 = 0x200_0000;
    pub const PCIE_ECAM: u64 = 0x3000_0000;
    pub const PCIE_ECAM_SIZE: u64 = 0x1000_0000;
    pub const PCIE_MMIO: u64 = 0x4000_0000;
    pub const PCIE_MMIO_SIZE: u64 = 0x4000_0000;
    pub const RAM: u64 = 0x8000_0000;
    /// the 64-bit window: above the most RAM a machine has (QEMU puts it after the RAM; a fixed place keeps the device
    /// tree the same for every size)
    pub const PCIE_MMIO_HIGH: u64 = 0x100_0000_0000;
    pub const PCIE_MMIO_HIGH_SIZE: u64 = 0x10_0000_0000;
}

/// The PLIC's interrupt sources.
pub mod irq {
    pub const UART: u32 = 10;
    pub const RTC: u32 = 11;
    /// the PCIe host's INTA..INTD
    pub const PCIE: u32 = 32;
    /// the sources there are (1..=95; 0 is none)
    pub const SOURCES: u32 = 96;
}

/// The variable store's erase block (QEMU's virt flash: 256 KiB sectors).
pub const FLASH_BLOCK: usize = 0x4_0000;

/// The time's frequency (QEMU's ACLINT's: 10 MHz).
pub const TIMEBASE: u64 = 10_000_000;

impl Virt {
    /// The guest-physical regions of RAM (for the engine's `new_ram`).
    pub fn ram_regions(ram: u64) -> Vec<Region> {
        Self::regions(ram, 0)
    }

    /// The regions of the backing store: RAM, then the firmware's code (`code` bytes, mapped at flash bank 0).
    pub fn regions(ram: u64, code: u64) -> Vec<Region> {
        let mut r = Vec::new();
        if code > 0 {
            r.push(Region {
                guest: map::FLASH0,
                len: code,
                offset: ram,
            });
        }
        r.push(Region {
            guest: map::RAM,
            len: ram,
            offset: 0,
        });
        r
    }
}
