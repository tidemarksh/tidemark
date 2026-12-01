//! Starting the machine: with its firmware, or a Linux kernel started directly. Either starts hart 0 in S-mode with
//! a0 = its ID and a1 = the device tree, as M-mode firmware (OpenSBI) hands over to the next stage.

use tm_cpu_riscv64::ArchState;

use super::*;

impl Virt {
    /// Where the device tree of `len` bytes goes: as high as RAM goes below 3 GiB (QEMU's place: out of the way of
    /// the kernel and the initrd, and reachable by 32-bit code), on a 2 MiB boundary.
    fn dtb_at(&self, len: u64) -> u64 {
        let end = (map::RAM + self.ram).min(3 << 30);
        (end - len) & !((2 << 20) - 1)
    }

    /// Start the firmware: its code is at flash bank 0 (in `mem` already, as [`Virt::regions`] maps it), its
    /// variable store `vars` in flash bank 1; hart 0 at the code's start.
    pub fn boot_firmware(&mut self, vars: Vec<u8>, rng_seed: &[u8]) -> Result<ArchState, String> {
        if vars.len() as u64 > map::FLASH_SIZE {
            return Err("the variable store is larger than its flash bank".into());
        }
        self.flash = Some(Flash::new(map::FLASH1, vars, FLASH_BLOCK));
        let dtb = self.device_tree("", None, rng_seed);
        let at = self.dtb_at(dtb.len() as u64);
        self.mem
            .write(at, &dtb)
            .map_err(|_| "cannot write the device tree".to_string())?;
        Ok(self.start_state(0, map::FLASH0, at))
    }

    /// Linux's RISC-V boot protocol (`Documentation/arch/riscv/boot.rst`, `boot-image-header.rst`): the Image at the
    /// start of RAM (2 MiB aligned), the initrd after it, the device tree high; hart 0 at the Image's start with a0 =
    /// its ID and a1 = the device tree, in S-mode with translation and interrupts off.
    pub fn boot_linux(
        &mut self,
        kernel: &[u8],
        initrd: Option<&[u8]>,
        bootargs: &str,
        rng_seed: &[u8],
    ) -> Result<ArchState, String> {
        if kernel.len() < 64 || &kernel[48..56] != b"RISCV\0\0\0" || &kernel[56..60] != b"RSC\x05" {
            return Err("not a RISC-V Linux Image".into());
        }
        let image_size =
            u64::from_le_bytes(kernel[16..24].try_into().unwrap()).max(kernel.len() as u64);
        let load = map::RAM;
        let end_of = |a: u64, len: u64| (a + len).next_multiple_of(2 << 20);
        let initrd_at = end_of(load, image_size);
        let initrd_range = initrd.map(|i| (initrd_at, initrd_at + i.len() as u64));
        // (the device tree's size is known once its initrd range is: written, then placed)
        let dtb = self.device_tree(bootargs, initrd_range, rng_seed);
        let dtb_at = self.dtb_at(dtb.len() as u64);
        let used = initrd_range.map_or(end_of(load, image_size), |(_, e)| e);
        if used > dtb_at {
            return Err("the kernel and the initrd do not fit in RAM".into());
        }
        let put = |mem: &PhysMem, at: u64, bytes: &[u8]| {
            mem.write(at, bytes)
                .map_err(|_| format!("cannot write RAM at {at:#x}"))
        };
        put(&self.mem, load, kernel)?;
        if let Some(i) = initrd {
            put(&self.mem, initrd_at, i)?;
        }
        put(&self.mem, dtb_at, &dtb)?;
        Ok(self.start_state(0, load, dtb_at))
    }
}
