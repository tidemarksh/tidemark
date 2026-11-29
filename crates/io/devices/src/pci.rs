//! A PCI bus's devices, whatever the machine kind: each function at its device number on bus 0, with configuration
//! space, BAR accesses, interrupts, saving and restoring dispatched to it. The machine kind decides the device numbers,
//! how configuration space is reached (ports, an ECAM window: [`crate::ecam`]) and how interrupts are signalled
//! (MSI to its interrupt controller, or INTx lines: [`crate::intx`]).

use crate::Msi;
use crate::vga::StdVga;
use crate::virtio::scsi::VirtioScsi;
use crate::virtio::{VirtioBlk, VirtioConsole, VirtioGpu, VirtioInput, VirtioNet, VirtioSerial};
use tm_memory::PhysMem;

/// A function on the bus.
#[derive(serde::Serialize, serde::Deserialize)]
pub enum Function {
    Blk(VirtioBlk),
    Net(VirtioNet),
    Console(VirtioConsole),
    /// the port of the guest agent (qemu-ga)
    Serial(VirtioSerial),
    Gpu(VirtioGpu),
    /// a tablet or a keyboard
    Input(VirtioInput),
    /// a virtio SCSI host with a CD/DVD drive
    Scsi(VirtioScsi),
    /// the standard VGA
    Vga(StdVga),
}

impl Function {
    /// What kind of device it is, for people (and to tell whether a saved state fits).
    pub fn kind(&self) -> &'static str {
        match self {
            Function::Blk(_) => "disk",
            Function::Net(_) => "network card",
            Function::Console(_) => "console",
            Function::Serial(_) => "guest agent port",
            Function::Gpu(_) => "virtio GPU",
            Function::Input(_) => "input device",
            Function::Scsi(_) => "CD/DVD drive",
            Function::Vga(_) => "standard VGA",
        }
    }
    pub fn cfg_read(&mut self, reg: u32) -> u32 {
        match self {
            Function::Blk(d) => d.cfg_read(reg),
            Function::Net(d) => d.cfg_read(reg),
            Function::Console(d) => d.cfg_read(reg),
            Function::Serial(d) => d.cfg_read(reg),
            Function::Gpu(d) => d.cfg_read(reg),
            Function::Input(d) => d.cfg_read(reg),
            Function::Scsi(d) => d.cfg_read(reg),
            Function::Vga(d) => d.cfg_read(reg),
        }
    }
    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        match self {
            Function::Blk(d) => d.cfg_write(reg, size, v),
            Function::Net(d) => d.cfg_write(reg, size, v),
            Function::Console(d) => d.cfg_write(reg, size, v),
            Function::Serial(d) => d.cfg_write(reg, size, v),
            Function::Gpu(d) => d.cfg_write(reg, size, v),
            Function::Input(d) => d.cfg_write(reg, size, v),
            Function::Scsi(d) => d.cfg_write(reg, size, v),
            Function::Vga(d) => d.cfg_write(reg, size, v),
        }
    }
    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        match self {
            Function::Blk(d) => d.mmio_read(pa, size),
            Function::Net(d) => d.mmio_read(pa, size),
            Function::Console(d) => d.mmio_read(pa, size),
            Function::Serial(d) => d.mmio_read(pa, size),
            Function::Gpu(d) => d.mmio_read(pa, size),
            Function::Input(d) => d.mmio_read(pa, size),
            Function::Scsi(d) => d.mmio_read(pa, size),
            Function::Vga(d) => d.mmio_read(pa, size),
        }
    }
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        msi: &mut dyn Msi,
    ) -> bool {
        match self {
            Function::Blk(d) => d.mmio_write(pa, size, v, msi),
            Function::Net(d) => d.mmio_write(pa, size, v, mem, msi),
            Function::Console(d) => d.mmio_write(pa, size, v, mem, msi),
            Function::Serial(d) => d.mmio_write(pa, size, v, mem, msi),
            Function::Gpu(d) => d.mmio_write(pa, size, v, mem, msi),
            Function::Input(d) => d.mmio_write(pa, size, v, mem, msi),
            Function::Scsi(d) => d.mmio_write(pa, size, v, mem, msi),
            Function::Vga(d) => d.mmio_write(pa, size, v),
        }
    }
    /// The function's queues as they stand, for diagnosis.
    pub fn describe(&self, mem: &PhysMem) -> String {
        match self {
            Function::Blk(d) => format!("blk: {}", d.describe(mem)),
            Function::Net(d) => format!("net: {}", d.describe(mem)),
            Function::Console(d) => format!("console: {}", d.describe(mem)),
            Function::Serial(d) => format!("serial: {}", d.describe(mem)),
            Function::Gpu(d) => format!("gpu: {}", d.describe(mem)),
            Function::Input(d) => format!("input: {}", d.describe(mem)),
            Function::Scsi(d) => format!("scsi: {}", d.describe(mem)),
            Function::Vga(_) => "vga".into(),
        }
    }
    /// Its INTx pin is asserted.
    pub fn intx(&self) -> bool {
        match self {
            Function::Blk(d) => d.intx(),
            Function::Net(d) => d.intx(),
            Function::Console(d) => d.intx(),
            Function::Serial(d) => d.intx(),
            Function::Gpu(d) => d.intx(),
            Function::Input(d) => d.intx(),
            Function::Scsi(d) => d.intx(),
            Function::Vga(_) => false,
        }
    }
    /// Take a saved state onto the function (of the same kind): it keeps what is not state (its signal, its wake).
    fn restore(&mut self, saved: Function, mem: &PhysMem) {
        match (self, saved) {
            (Function::Blk(m), Function::Blk(s)) => m.restore(s),
            (Function::Net(m), Function::Net(s)) => m.restore(s),
            (Function::Console(m), Function::Console(s)) => m.restore(s),
            (Function::Serial(m), Function::Serial(s)) => m.restore(s),
            // (the resources' pixels are made again from their backings in guest memory, restored before this; a
            // VirGL GPU keeps its link with the GPU worker)
            (Function::Gpu(m), Function::Gpu(s)) => m.restore(s, mem),
            (Function::Input(m), Function::Input(s)) => m.restore(s),
            (Function::Scsi(m), Function::Scsi(s)) => m.restore(s),
            (Function::Vga(m), Function::Vga(s)) => m.restore(s),
            _ => {}
        }
    }
}

/// A function at its device number.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Device {
    pub dev: u8,
    pub function: Function,
}

/// The devices of bus 0, in the order they were added (the order the machine's disks, cards, drives have).
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct Bus {
    pub devices: Vec<Device>,
}

/// Accessors for the functions of one kind: all of them, in order, and the first.
macro_rules! of_kind {
    ($all:ident, $all_mut:ident, $first:ident, $first_mut:ident, $variant:ident, $t:ty) => {
        pub fn $all(&self) -> impl Iterator<Item = &$t> {
            self.devices.iter().filter_map(|d| match &d.function {
                Function::$variant(x) => Some(x),
                _ => None,
            })
        }
        pub fn $all_mut(&mut self) -> impl Iterator<Item = &mut $t> {
            self.devices
                .iter_mut()
                .filter_map(|d| match &mut d.function {
                    Function::$variant(x) => Some(x),
                    _ => None,
                })
        }
        pub fn $first(&self) -> Option<&$t> {
            self.$all().next()
        }
        pub fn $first_mut(&mut self) -> Option<&mut $t> {
            self.$all_mut().next()
        }
    };
}

impl Bus {
    pub fn add(&mut self, dev: u8, function: Function) {
        self.devices.push(Device { dev, function });
    }

    of_kind!(blks, blks_mut, blk, blk_mut, Blk, VirtioBlk);
    of_kind!(nets, nets_mut, net, net_mut, Net, VirtioNet);
    of_kind!(
        consoles,
        consoles_mut,
        console,
        console_mut,
        Console,
        VirtioConsole
    );
    of_kind!(
        serials,
        serials_mut,
        serial,
        serial_mut,
        Serial,
        VirtioSerial
    );
    of_kind!(gpus, gpus_mut, gpu, gpu_mut, Gpu, VirtioGpu);
    of_kind!(inputs, inputs_mut, input, input_mut, Input, VirtioInput);
    of_kind!(scsis, scsis_mut, scsi, scsi_mut, Scsi, VirtioScsi);
    of_kind!(vgas, vgas_mut, vga, vga_mut, Vga, StdVga);

    /// The function at device `dev`.
    pub fn at(&self, dev: u8) -> Option<&Function> {
        self.devices
            .iter()
            .find(|d| d.dev == dev)
            .map(|d| &d.function)
    }
    pub fn at_mut(&mut self, dev: u8) -> Option<&mut Function> {
        self.devices
            .iter_mut()
            .find(|d| d.dev == dev)
            .map(|d| &mut d.function)
    }
    /// The device numbers of the functions `want` picks, in order.
    pub fn devs(&self, want: impl Fn(&Function) -> bool) -> Vec<u8> {
        self.devices
            .iter()
            .filter(|d| want(&d.function))
            .map(|d| d.dev)
            .collect()
    }

    /// The dword at `reg` (aligned) of device `dev`'s configuration space (function 0); None: no such device.
    pub fn cfg_read(&mut self, dev: u8, reg: u32) -> Option<u32> {
        let f = self.at_mut(dev)?;
        Some(if reg >= 0x100 {
            0
        } else {
            f.cfg_read(reg & !3)
        })
    }
    /// A write to device `dev`'s configuration space; the function written, if there is one.
    pub fn cfg_write(&mut self, dev: u8, reg: u32, size: u32, v: u32) -> Option<&mut Function> {
        let f = self.at_mut(dev)?;
        if reg < 0x100 {
            f.cfg_write(reg, size, v);
        }
        Some(f)
    }
    /// A BAR's register. None: no device's.
    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        self.devices
            .iter_mut()
            .find_map(|d| d.function.mmio_read(pa, size))
    }
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        msi: &mut dyn Msi,
    ) -> bool {
        self.devices
            .iter_mut()
            .any(|d| d.function.mmio_write(pa, size, v, mem, msi))
    }
    /// The devices with their INTx pins asserted.
    pub fn asserted(&self) -> impl Iterator<Item = u8> + '_ {
        self.devices
            .iter()
            .filter(|d| d.function.intx())
            .map(|d| d.dev)
    }
    /// Each function's kind, in order (a saved state fits a bus with the same).
    pub fn kinds(&self) -> Vec<&'static str> {
        self.devices.iter().map(|d| d.function.kind()).collect()
    }
    /// The functions' queues, for diagnosis.
    pub fn describe(&self, mem: &PhysMem) -> String {
        self.devices
            .iter()
            .map(|d| format!("{:02x}.0 {}\n", d.dev, d.function.describe(mem)))
            .collect()
    }
    /// Take a saved state onto the bus, built anew from the same configuration (the same kinds at the same places,
    /// which the caller checks with [`Bus::kinds`]).
    pub fn restore(&mut self, saved: Bus, mem: &PhysMem) {
        for (mine, s) in self.devices.iter_mut().zip(saved.devices) {
            mine.function.restore(s.function, mem);
        }
    }
}
