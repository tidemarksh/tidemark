//! Where things are in the AArch64 virt machine: the physical address map (QEMU's virt with `highmem`), the interrupt
//! IDs, the processors' MPIDRs, the regions of the guest memory's store.

use tm_memory::Region;

use super::*;

pub mod map {
    /// the two flash banks: the firmware's code (read only), its variable store
    pub const FLASH0: u64 = 0x0000_0000;
    pub const FLASH1: u64 = 0x0400_0000;
    pub const FLASH_SIZE: u64 = 0x0400_0000;
    pub const GICD: u64 = 0x0800_0000;
    pub const GICR: u64 = 0x080a_0000;
    /// each processor's redistributor: the RD frame and the SGI frame
    pub const GICR_STRIDE: u64 = 0x2_0000;
    pub const UART: u64 = 0x0900_0000;
    pub const RTC: u64 = 0x0901_0000;
    pub const FW_CFG: u64 = 0x0902_0000;
    pub const FW_CFG_SIZE: u64 = 0x18;
    pub const GPIO: u64 = 0x0903_0000;
    pub const PCIE_MMIO: u64 = 0x1000_0000;
    pub const PCIE_MMIO_SIZE: u64 = 0x2eff_0000;
    pub const PCIE_PIO: u64 = 0x3eff_0000;
    pub const RAM: u64 = 0x4000_0000;
    pub const PCIE_ECAM: u64 = 0x40_1000_0000;
    pub const PCIE_ECAM_SIZE: u64 = 0x1000_0000;
    pub const PCIE_MMIO_HIGH: u64 = 0x80_0000_0000;
    pub const PCIE_MMIO_HIGH_SIZE: u64 = 0x80_0000_0000;
}

/// The interrupt IDs: SPI n is ID 32 + n.
pub mod irq {
    pub const UART: u32 = 1;
    pub const RTC: u32 = 2;
    /// the PL061 (the power button)
    pub const GPIO: u32 = 7;
    /// the PCIe host's INTA..INTD
    pub const PCIE: u32 = 3;
    /// the generic timer's private interrupts: virtual, physical (non-secure EL1)
    pub const TIMER_VIRT: u32 = 27;
    pub const TIMER_PHYS: u32 = 30;
}

/// The variable store's erase block (QEMU's virt flash: 256 KiB sectors).
pub const FLASH_BLOCK: usize = 0x4_0000;

/// MPIDR_EL1 of processor `k`: Aff0 = k, the RES1 bit 31.
pub fn mpidr(k: usize) -> u64 {
    (1 << 31) | k as u64
}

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
