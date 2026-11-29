//! What a machine is built from ([`Config`]), what it reaches of the world outside ([`Host`]), and how a machine kind
//! builds itself from them ([`Build`]).

use std::sync::Arc;

/// The pool the Vulkan renderer takes the memory it shares with the guest from (its host visible memory, vkr's rings),
/// in the store of guest memory after everything else, when the machine offers the guest's Vulkan.
pub const VULKAN_POOL: u64 = 512 << 20;

use tm_devices::Signal;
use tm_engine_api::Region;
use tm_memory::PhysMem;

use crate::{Clock, Machine, State};

/// What the firmware tries to boot from, in order (the fw_cfg `bootorder`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BootKind {
    Disk,
    Cdrom,
    Network,
}

/// The machine's display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    None,
    /// the standard VGA (where the machine kind has one)
    Vga,
    /// a virtio GPU
    VirtioGpu,
    /// a virtio GPU with 3D: VirGL, drawn by the page's GPU worker
    Virgl,
}

/// A network card: its MAC address, and whom it tells when it has a frame to send.
#[derive(Clone)]
pub struct Nic {
    pub mac: [u8; 6],
    pub wake: Arc<dyn Fn() + Send + Sync>,
}

/// How the machine starts.
pub enum Boot<'a> {
    /// its firmware: the code (placed in the guest's memory) and the variable store (kept by the files thread)
    Firmware { code: &'a [u8], vars: &'a [u8] },
    /// a Linux kernel started directly
    Kernel {
        kernel: &'a [u8],
        initrd: &'a [u8],
        cmdline: &'a str,
    },
}

/// What a machine is built from.
pub struct Config<'a> {
    pub cpus: usize,
    /// the CPU model, one of the machine kind's (`Info::cpu_models`)
    pub cpu_model: String,
    /// RAM, bytes
    pub ram: u64,
    /// the disks' images' sizes (bytes)
    pub disks: Vec<u64>,
    /// the cloud-init seed's volume's size, a read-only disk after the others
    pub seed: Option<u64>,
    /// the CD/DVD drives: their images' sizes (none: empty)
    pub cds: Vec<Option<u64>>,
    pub boot_order: Vec<BootKind>,
    pub nics: Vec<Nic>,
    /// the user's fw_cfg files, as QEMU's `-fw_cfg name=…`
    pub fw_cfg: Vec<(String, Vec<u8>)>,
    /// SMBIOS OEM strings, as QEMU's `-smbios type=11,value=…`
    pub oem_strings: Vec<String>,
    pub screen: Screen,
    /// with a 3D screen: the host offers the guest's Vulkan (the page, when the browser has WebGPU). The store of
    /// guest memory then holds the pool the Vulkan renderer shares memory with the guest from ([`VULKAN_POOL`] bytes
    /// after everything else).
    pub vulkan: bool,
    /// the machine's ID (its SMBIOS UUID is made from it)
    pub id: String,
    pub boot: Boot<'a>,
    /// what the disks raise when the guest has requests (the files thread waits on it)
    pub signal: Arc<Signal>,
}

impl Config<'_> {
    /// The firmware's code and variable store, if the machine starts with its firmware.
    pub fn firmware(&self) -> Option<(&[u8], &[u8])> {
        match self.boot {
            Boot::Firmware { code, vars } => Some((code, vars)),
            Boot::Kernel { .. } => None,
        }
    }
}

/// What a machine reaches of the world outside it.
pub trait Host: Send {
    /// A monotonic clock (ns), callable from any thread.
    fn clock(&self) -> Clock;
    /// wall-clock time (ns since 1970)
    fn wall_ns(&mut self) -> u64;
    fn console_out(&mut self, b: &[u8]);
    /// console input available now (does not block)
    fn console_in(&mut self, buf: &mut [u8]) -> usize;
    fn random(&mut self) -> u64;
    /// What the guest agent (qemu-ga, on the machine's port `org.qemu.guest_agent.0`) wrote.
    fn agent_out(&mut self, _b: &[u8]) {}
    /// What the host has for the guest agent now (does not block).
    fn agent_in(&mut self, _buf: &mut [u8]) -> usize {
        0
    }
    /// The firmware's debug log, a line at a time (where the machine kind has one).
    fn firmware_log(&mut self, _line: &str) {}
}

/// How a machine kind builds itself.
pub trait Build: Machine + Sized {
    /// The kernel's arguments for its console on the machine's serial port (a kernel started directly, when none
    /// are given).
    const KERNEL_CONSOLE: &'static str;
    /// What the machine kind offers.
    fn info() -> crate::info::Info;
    /// The guest memory this configuration needs: the length of its store, and the guest-physical regions in it (for
    /// the engine, which makes the store).
    fn memory(cfg: &Config) -> (u64, Vec<Region>);
    /// Build the machine on `mem` (made from [`Build::memory`]): the machine, the state its first processor starts
    /// in, and a line for the log.
    fn build(
        cfg: Config,
        mem: PhysMem,
        host: Box<dyn Host>,
    ) -> Result<(Self, State<Self>, String), String>;
}
