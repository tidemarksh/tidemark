//! Where things are in the q35 machine's physical address space.
//!
//! RAM below 4 GiB (at most 2 GiB of it), the rest of RAM from 4 GiB; below 4 GiB, from the top down: the firmware's
//! code (read-only memory), its variable store (flash, a device), the local APIC, the I/O APIC, and the PCI windows
//! (the PCI Express configuration window at `PCIEXBAR_BASE`, where EDK2's OVMF and a kernel started directly find
//! it).

use tm_memory::Region;

const GIB4: u64 = 1 << 32;
/// The most RAM below 4 GiB.
pub const LOW_MEM_MAX: u64 = 0x8000_0000;
/// The PCI Express configuration window (256 buses, 256 MiB), as the firmware places it.
pub const PCIEXBAR_BASE: u64 = 0xe000_0000;
/// The power management block's ports, as the firmware places them.
pub const PM_BASE: u16 = 0x600;

#[derive(Clone, Copy, Debug)]
pub struct Layout {
    /// RAM in all
    pub ram: u64,
    /// RAM below 4 GiB (from 0) and above it (from 4 GiB)
    pub low: u64,
    pub high: u64,
    /// the firmware's code and variable store (0: no firmware)
    pub code: u64,
    pub vars: u64,
    /// the display's frame buffer (0: no display), in the store after the firmware's code; placed by the machine
    /// where the guest puts its PCI BAR
    pub vram: u64,
    /// the Vulkan renderer's pool of memory it shares with the guest (0: none), in the store after the frame buffer;
    /// what the guest maps of it is placed at its GPU's BAR
    pub pool: u64,
}

impl Layout {
    pub fn new(ram: u64, code: u64, vars: u64) -> Layout {
        let low = ram.min(LOW_MEM_MAX);
        Layout {
            ram,
            low,
            high: ram - low,
            code,
            vars,
            vram: 0,
            pool: 0,
        }
    }

    /// The same, with a display's frame buffer of `bytes`.
    pub fn with_vram(mut self, bytes: u64) -> Layout {
        self.vram = bytes;
        self
    }
    /// The same, with the Vulkan renderer's pool of `bytes`.
    pub fn with_pool(mut self, bytes: u64) -> Layout {
        self.pool = bytes;
        self
    }
    /// Where the pool is in the store.
    pub fn pool_offset(&self) -> u64 {
        self.ram + self.code + self.vram
    }

    /// Where the frame buffer is in the store.
    pub fn vram_offset(&self) -> u64 {
        self.ram + self.code
    }

    /// The firmware's code ends at 4 GiB; its variable store is right below it.
    pub fn code_base(&self) -> u64 {
        GIB4 - self.code
    }
    pub fn vars_base(&self) -> u64 {
        self.code_base() - self.vars
    }

    /// The end of RAM above 4 GiB (4 GiB when there is none).
    pub fn high_end(&self) -> u64 {
        GIB4 + self.high
    }

    /// The bytes of backing store the regions use: the RAM, then the firmware's code.
    pub fn backing(&self) -> u64 {
        self.ram + self.code + self.vram + self.pool
    }

    /// The guest-physical regions backed by memory, in address order.
    pub fn regions(&self) -> Vec<Region> {
        let mut r = vec![Region {
            guest: 0,
            len: self.low,
            offset: 0,
        }];
        if self.code > 0 {
            r.push(Region {
                guest: self.code_base(),
                len: self.code,
                offset: self.ram,
            });
        }
        if self.high > 0 {
            r.push(Region {
                guest: GIB4,
                len: self.high,
                offset: self.low,
            });
        }
        r
    }

    /// The memory map the firmware is given (fw_cfg `etc/e820`): (address, length, type 1 = RAM).
    pub fn e820_for_firmware(&self) -> Vec<(u64, u64, u32)> {
        let mut e = vec![(0, self.low, 1)];
        if self.high > 0 {
            e.push((GIB4, self.high, 1));
        }
        e
    }

    /// The memory map a kernel started directly is given: low RAM, the BIOS area (where the ACPI tables are), RAM
    /// from 1 MiB, the PCI Express window (reserved, as Linux wants it), RAM above 4 GiB.
    pub fn e820_for_kernel(&self) -> Vec<(u64, u64, u32)> {
        let mut e = vec![
            (0, 0x9_fc00, 1),
            (0x9_fc00, 0x10_0000 - 0x9_fc00, 2),
            (0x10_0000, self.low - 0x10_0000, 1),
            (PCIEXBAR_BASE, 256 << 20, 2),
        ];
        if self.high > 0 {
            e.push((GIB4, self.high, 1));
        }
        e
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regions_and_maps() {
        let l = Layout::new(3 << 30, 0x37_c000, 0x8_4000);
        assert_eq!((l.low, l.high), (2 << 30, 1 << 30));
        assert_eq!(l.vars_base(), 0xffc0_0000);
        let r = l.regions();
        assert_eq!((r[1].guest, r[1].offset), (0xffc8_4000, 3 << 30));
        assert_eq!(
            (r[2].guest, r[2].offset, r[2].len),
            (GIB4, 2 << 30, 1 << 30)
        );
        assert_eq!(l.backing(), (3 << 30) + 0x37_c000);
        assert_eq!(Layout::new(1 << 30, 0, 0).regions().len(), 1);
    }
}
