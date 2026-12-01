//! The machine's device tree (what Linux and the firmware learn the machine from; the writer is
//! `tm_machine::fdt`), as QEMU's virt writes it for a supervisor without M-mode firmware: no CLINT (the M-mode timer
//! and software interrupts), the PLIC's M-mode contexts listed but never raised.

use super::*;

pub const PLIC_PHANDLE: u32 = 1;
const TEST_PHANDLE: u32 = 2;
/// hart `k`'s interrupt controller, and its cpu node
const INTC_PHANDLE: u32 = 0x100;
const CPU_PHANDLE: u32 = 0x200;

/// The interrupts of the hart's local controller: S-mode external, M-mode external.
const IRQ_S_EXT: u32 = 9;
const IRQ_M_EXT: u32 = 11;

fn reg(f: &mut tm_machine::fdt::Fdt, at: u64, len: u64) {
    f.u32s(
        "reg",
        &[(at >> 32) as u32, at as u32, (len >> 32) as u32, len as u32],
    );
}

impl Virt {
    /// The device tree of this machine (`rng_seed`: bytes for the kernel's random number generator).
    pub fn device_tree(
        &self,
        bootargs: &str,
        initrd: Option<(u64, u64)>,
        rng_seed: &[u8],
    ) -> Vec<u8> {
        let harts = self.harts.len();
        let mut f = tm_machine::fdt::Fdt::new();
        f.begin("");
        f.u32s("#address-cells", &[2]);
        f.u32s("#size-cells", &[2]);
        f.strings("compatible", &["riscv-virtio"]);
        f.string("model", "tidemark riscv64-virt");

        f.begin("chosen");
        if !bootargs.is_empty() {
            f.string("bootargs", bootargs);
        }
        f.string("stdout-path", &format!("/soc/serial@{:x}", map::UART));
        if let Some((start, end)) = initrd {
            f.u64("linux,initrd-start", start);
            f.u64("linux,initrd-end", end);
        }
        if !rng_seed.is_empty() {
            f.prop("rng-seed", rng_seed);
        }
        f.end();

        f.begin(&format!("memory@{:x}", map::RAM));
        f.string("device_type", "memory");
        reg(&mut f, map::RAM, self.ram);
        f.end();

        f.begin("cpus");
        f.u32s("#address-cells", &[1]);
        f.u32s("#size-cells", &[0]);
        f.u32s("timebase-frequency", &[TIMEBASE as u32]);
        let isa = self.model.isa_string();
        let extensions = self.model.extensions();
        for k in 0..harts as u32 {
            f.begin(&format!("cpu@{k}"));
            f.u32s("phandle", &[CPU_PHANDLE + k]);
            f.string("device_type", "cpu");
            f.u32s("reg", &[k]);
            f.string("status", "okay");
            f.strings("compatible", &["riscv"]);
            f.string("riscv,isa", &isa);
            f.string("riscv,isa-base", "rv64i");
            f.strings("riscv,isa-extensions", extensions);
            f.string("mmu-type", "riscv,sv57");
            if extensions.contains(&"zicbom") {
                f.u32s("riscv,cbom-block-size", &[64]);
            }
            if extensions.contains(&"zicboz") {
                f.u32s("riscv,cboz-block-size", &[64]);
            }
            if extensions.contains(&"zicbop") {
                f.u32s("riscv,cbop-block-size", &[64]);
            }
            f.begin("interrupt-controller");
            f.u32s("#interrupt-cells", &[1]);
            f.empty("interrupt-controller");
            f.strings("compatible", &["riscv,cpu-intc"]);
            f.u32s("phandle", &[INTC_PHANDLE + k]);
            f.end();
            f.end();
        }
        f.begin("cpu-map");
        f.begin("cluster0");
        for k in 0..harts as u32 {
            f.begin(&format!("core{k}"));
            f.u32s("cpu", &[CPU_PHANDLE + k]);
            f.end();
        }
        f.end();
        f.end();
        f.end();

        f.begin("soc");
        f.u32s("#address-cells", &[2]);
        f.u32s("#size-cells", &[2]);
        f.strings("compatible", &["simple-bus"]);
        f.empty("ranges");

        f.begin(&format!("plic@{:x}", map::PLIC));
        f.u32s("phandle", &[PLIC_PHANDLE]);
        f.u32s("#interrupt-cells", &[1]);
        f.u32s("#address-cells", &[0]);
        f.empty("interrupt-controller");
        f.strings("compatible", &["sifive,plic-1.0.0", "riscv,plic0"]);
        reg(&mut f, map::PLIC, plic::size(harts));
        let mut ext = Vec::new();
        for k in 0..harts as u32 {
            ext.extend_from_slice(&[INTC_PHANDLE + k, IRQ_M_EXT, INTC_PHANDLE + k, IRQ_S_EXT]);
        }
        f.u32s("interrupts-extended", &ext);
        f.u32s("riscv,ndev", &[irq::SOURCES - 1]);
        f.end();

        f.begin(&format!("serial@{:x}", map::UART));
        f.strings("compatible", &["ns16550a"]);
        reg(&mut f, map::UART, 0x100);
        f.u32s("clock-frequency", &[3_686_400]);
        f.u32s("interrupt-parent", &[PLIC_PHANDLE]);
        f.u32s("interrupts", &[irq::UART]);
        f.end();

        f.begin(&format!("rtc@{:x}", map::RTC));
        f.strings("compatible", &["google,goldfish-rtc"]);
        reg(&mut f, map::RTC, 0x1000);
        f.u32s("interrupt-parent", &[PLIC_PHANDLE]);
        f.u32s("interrupts", &[irq::RTC]);
        f.end();

        f.begin(&format!("test@{:x}", map::TEST));
        f.u32s("phandle", &[TEST_PHANDLE]);
        f.strings("compatible", &["sifive,test1", "sifive,test0", "syscon"]);
        reg(&mut f, map::TEST, 0x1000);
        f.end();

        self.pci.device_tree(
            &mut f,
            &format!("pci@{:x}", map::PCIE_ECAM),
            &WINDOWS,
            &INTX,
        );

        f.begin(&format!("fw-cfg@{:x}", map::FW_CFG));
        f.strings("compatible", &["qemu,fw-cfg-mmio"]);
        reg(&mut f, map::FW_CFG, map::FW_CFG_SIZE);
        f.empty("dma-coherent");
        f.end();

        if self.flash.is_some() {
            f.begin(&format!("flash@{:x}", map::FLASH0));
            f.strings("compatible", &["cfi-flash"]);
            f.u32s("bank-width", &[4]);
            let z = map::FLASH_SIZE as u32;
            f.u32s(
                "reg",
                &[0, map::FLASH0 as u32, 0, z, 0, map::FLASH1 as u32, 0, z],
            );
            f.end();
        }
        f.end();

        f.begin("poweroff");
        f.strings("compatible", &["syscon-poweroff"]);
        f.u32s("regmap", &[TEST_PHANDLE]);
        f.u32s("offset", &[0]);
        f.u32s("value", &[0x5555]);
        f.end();

        f.begin("reboot");
        f.strings("compatible", &["syscon-reboot"]);
        f.u32s("regmap", &[TEST_PHANDLE]);
        f.u32s("offset", &[0]);
        f.u32s("value", &[0x7777]);
        f.end();

        f.end();
        f.finish()
    }
}
