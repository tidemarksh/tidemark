//! The machine's device tree (what Linux and the firmware learn the machine from; the writer is
//! `tm_machine::fdt`).

use super::*;

impl Virt {
    /// The device tree of this machine.
    pub fn device_tree(&self, bootargs: &str, initrd: Option<(u64, u64)>) -> Vec<u8> {
        let mut f = tm_machine::fdt::Fdt::new();
        f.begin("");
        f.strings("compatible", &["linux,dummy-virt"]);
        f.u32s("#address-cells", &[2]);
        f.u32s("#size-cells", &[2]);
        f.u32s("interrupt-parent", &[1]);
        f.string("model", "tidemark aarch64-virt");

        f.begin("chosen");
        if !bootargs.is_empty() {
            f.string("bootargs", bootargs);
        }
        f.string("stdout-path", "/pl011@9000000");
        if let Some((start, end)) = initrd {
            f.u64("linux,initrd-start", start);
            f.u64("linux,initrd-end", end);
        }
        f.end();

        f.begin(&format!("memory@{:x}", map::RAM));
        f.string("device_type", "memory");
        f.u32s(
            "reg",
            &[0, map::RAM as u32, (self.ram >> 32) as u32, self.ram as u32],
        );
        f.end();

        f.begin("cpus");
        f.u32s("#address-cells", &[1]);
        f.u32s("#size-cells", &[0]);
        for (k, m) in self.mpidr.iter().enumerate() {
            f.begin(&format!("cpu@{k}"));
            f.string("device_type", "cpu");
            f.strings("compatible", &["arm,arm-v8"]);
            f.u32s("reg", &[(*m & 0xff_ffff) as u32]);
            f.string("enable-method", "psci");
            f.end();
        }
        f.end();

        f.begin("psci");
        f.strings("compatible", &["arm,psci-1.0", "arm,psci-0.2", "arm,psci"]);
        f.string("method", "hvc");
        f.u32s("cpu_suspend", &[0xc400_0001]);
        f.u32s("cpu_off", &[0x8400_0002]);
        f.u32s("cpu_on", &[0xc400_0003]);
        f.end();

        f.begin("timer");
        f.strings("compatible", &["arm,armv8-timer", "arm,armv7-timer"]);
        // the secure physical, non-secure physical, virtual and hypervisor timers (PPI, level-high)
        f.u32s("interrupts", &[1, 13, 4, 1, 14, 4, 1, 11, 4, 1, 10, 4]);
        f.empty("always-on");
        f.end();

        f.begin(&format!("intc@{:x}", map::GICD));
        f.u32s("phandle", &[1]);
        f.strings("compatible", &["arm,gic-v3"]);
        f.u32s("#interrupt-cells", &[3]);
        // (two address cells: the PCI host's interrupt-map names the GIC with a unit address of two cells)
        f.u32s("#address-cells", &[2]);
        f.u32s("#size-cells", &[2]);
        f.empty("ranges");
        f.empty("interrupt-controller");
        f.u32s("#redistributor-regions", &[1]);
        let rsize = map::GICR_STRIDE * self.mpidr.len() as u64;
        f.u32s(
            "reg",
            &[
                0,
                map::GICD as u32,
                0,
                0x1_0000,
                0,
                map::GICR as u32,
                0,
                rsize as u32,
            ],
        );
        f.end();

        f.begin("apb-pclk");
        f.u32s("phandle", &[2]);
        f.strings("compatible", &["fixed-clock"]);
        f.u32s("#clock-cells", &[0]);
        f.u32s("clock-frequency", &[24_000_000]);
        f.string("clock-output-names", "clk24mhz");
        f.end();

        f.begin(&format!("pl011@{:x}", map::UART));
        f.strings("compatible", &["arm,pl011", "arm,primecell"]);
        f.u32s("reg", &[0, map::UART as u32, 0, 0x1000]);
        f.u32s("interrupts", &[0, irq::UART, 4]);
        f.u32s("clocks", &[2, 2]);
        f.strings("clock-names", &["uartclk", "apb_pclk"]);
        f.end();

        f.begin(&format!("pl031@{:x}", map::RTC));
        f.strings("compatible", &["arm,pl031", "arm,primecell"]);
        f.u32s("reg", &[0, map::RTC as u32, 0, 0x1000]);
        f.u32s("interrupts", &[0, irq::RTC, 4]);
        f.u32s("clocks", &[2]);
        f.strings("clock-names", &["apb_pclk"]);
        f.end();

        f.begin(&format!("pl061@{:x}", map::GPIO));
        f.u32s("phandle", &[3]);
        f.strings("compatible", &["arm,pl061", "arm,primecell"]);
        f.u32s("reg", &[0, map::GPIO as u32, 0, 0x1000]);
        f.u32s("interrupts", &[0, irq::GPIO, 4]);
        f.empty("gpio-controller");
        f.u32s("#gpio-cells", &[2]);
        f.u32s("clocks", &[2]);
        f.strings("clock-names", &["apb_pclk"]);
        f.end();

        f.begin("gpio-keys");
        f.strings("compatible", &["gpio-keys"]);
        f.begin("poweroff");
        f.string("label", "GPIO Key Poweroff");
        // KEY_POWER
        f.u32s("linux,code", &[116]);
        f.u32s("gpios", &[3, pl061::POWER_LINE, 0]);
        f.end();
        f.end();

        self.pci.device_tree(
            &mut f,
            &format!("pcie@{:x}", map::PCIE_MMIO),
            &pci::WINDOWS,
            &pci::INTX,
        );

        f.begin(&format!("fw-cfg@{:x}", map::FW_CFG));
        f.strings("compatible", &["qemu,fw-cfg-mmio"]);
        f.u32s("reg", &[0, map::FW_CFG as u32, 0, map::FW_CFG_SIZE as u32]);
        f.empty("dma-coherent");
        f.end();

        if let Some(fl) = &self.flash {
            let _ = fl;
            f.begin("flash@0");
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
        f.finish()
    }
}
