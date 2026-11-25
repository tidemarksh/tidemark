//! Starting the machine: with its firmware, or a Linux kernel started directly.

use tm_isa_aarch64::arch::ArchState;

use super::*;

impl Virt {
    /// Start the firmware: its code is at flash bank 0 (in `mem` already, as [`Virt::regions`] maps it), its
    /// variable store `vars` in flash bank 1; the device tree at the start of RAM, where ArmVirtQemu looks for it
    /// (as QEMU puts it); the first processor at address 0.
    pub fn boot_firmware(&mut self, vars: Vec<u8>) -> Result<ArchState, String> {
        if vars.len() as u64 > map::FLASH_SIZE {
            return Err("the variable store is larger than its flash bank".into());
        }
        self.flash = Some(Flash::new(map::FLASH1, vars, FLASH_BLOCK));
        let dtb = self.device_tree("", None);
        self.mem
            .write(map::RAM, &dtb)
            .map_err(|_| "cannot write the device tree".to_string())?;
        let mut st = self.start_state(0, map::FLASH0, map::RAM);
        st.x[0] = map::RAM;
        Ok(st)
    }

    /// Linux's arm64 boot protocol (`Documentation/arch/arm64/booting.rst`): the Image `text_offset` from the start
    /// of RAM, the initrd after it, the device tree near the end of RAM; the first processor at the Image's start
    /// with X0 = the device tree, at EL1 with the MMU off and interrupts masked.
    pub fn boot_linux(
        &mut self,
        kernel: &[u8],
        initrd: Option<&[u8]>,
        bootargs: &str,
    ) -> Result<ArchState, String> {
        if kernel.len() < 64 || &kernel[56..60] != b"ARM\x64" {
            return Err("not an arm64 Linux Image".into());
        }
        let text_offset = u64::from_le_bytes(kernel[8..16].try_into().unwrap());
        let image_size =
            u64::from_le_bytes(kernel[16..24].try_into().unwrap()).max(kernel.len() as u64);
        let load = map::RAM + text_offset;
        let end_of = |a: u64, len: u64| (a + len).next_multiple_of(2 << 20);
        let initrd_at = end_of(load, image_size);
        let dtb_at = map::RAM + self.ram - (2 << 20);
        let initrd_range = initrd.map(|i| (initrd_at, initrd_at + i.len() as u64));
        if initrd_range.is_some_and(|(_, e)| e > dtb_at) || end_of(load, image_size) > dtb_at {
            return Err("the kernel and the initrd do not fit in RAM".into());
        }
        let dtb = self.device_tree(bootargs, initrd_range);
        let put = |mem: &PhysMem, at: u64, bytes: &[u8]| {
            mem.write(at, bytes)
                .map_err(|_| format!("cannot write RAM at {at:#x}"))
        };
        put(&self.mem, load, kernel)?;
        if let Some(i) = initrd {
            put(&self.mem, initrd_at, i)?;
        }
        put(&self.mem, dtb_at, &dtb)?;
        let mut st = self.start_state(0, load, dtb_at);
        st.x[0] = dtb_at;
        Ok(st)
    }
}
