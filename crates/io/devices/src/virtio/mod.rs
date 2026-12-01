//! virtio 1.x devices on PCI (the modern interface, MSI-X, split virtqueues): the transport they share, here, and the
//! devices: the block device ([`blk`]), the network card ([`net`]) and the tablet ([`input`]).
//!
//! The transport keeps what the virtio specification (1.2, 4.1) puts in PCI configuration space and in BAR 0: the
//! capabilities, the common configuration (features, status, the queues' setup), the notification and ISR registers,
//! the device's own configuration (given by the device) and the MSI-X table. A device reads and writes its queues
//! through the transport's ring operations. A device may also have a shared memory region (4.1.4.7): BAR 2, whose
//! reads and writes are the device's own.

pub mod blk;
pub mod console;
pub mod gpu;
pub mod input;
pub mod net;
pub mod scsi;
pub mod serial;

pub use blk::{Done, Request, VirtioBlk, execute};
pub use console::VirtioConsole;
pub use gpu::{GpuSave, VirtioGpu};
pub use input::{InputKind, VirtioInput, VirtioTablet};
pub use net::VirtioNet;
pub use serial::VirtioSerial;

use crate::Msi;
use tm_memory::PhysMem;

/// Where the first device's BAR is placed before the firmware places it (inside the 32-bit PCI window): a kernel
/// started directly finds the devices there. Device k's is `BAR_SIZE` x k above.
pub const BAR0_DEFAULT: u64 = 0xc000_0000;
pub const BAR_SIZE: u64 = 0x8000;
const COMMON: u64 = 0x0000;
const ISR: u64 = 0x1000;
const DEVCFG: u64 = 0x2000;
const NOTIFY: u64 = 0x3000;
const MSIX_TABLE: u64 = 0x4000;
const MSIX_PBA: u64 = 0x5000;
const NOTIFY_MULT: u32 = 4;
pub(crate) const QSIZE_MAX: u16 = 256;
pub(crate) const F_VERSION_1: u64 = 1 << 32;
/// No MSI-X vector.
const NO_VECTOR: u16 = 0xffff;

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Default)]
pub(crate) struct Queue {
    pub size: u16,
    msix: u16,
    pub enable: u16,
    pub desc: u64,
    pub driver: u64,
    pub device: u64,
    pub last_avail: u16,
    pub used_idx: u16,
}

impl Queue {
    /// After a reset: the size is the largest the device has (a driver may write a smaller one, or keep it, as
    /// EDK2's does), no interrupt vector.
    fn new() -> Queue {
        Queue {
            size: QSIZE_MAX,
            msix: NO_VECTOR,
            ..Default::default()
        }
    }
}

/// What a register write asked of the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Event {
    None,
    /// the driver made buffers available in this queue
    Notify(u16),
    /// the driver reset the device (the transport has reset itself)
    Reset,
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
pub(crate) fn rd16(m: &PhysMem, a: u64) -> u16 {
    let mut b = [0u8; 2];
    let _ = m.read(a, &mut b);
    u16::from_le_bytes(b)
}

/// A shared memory region (virtio 1.2, 2.10 and 4.1.4.7): its id, and its BAR (2, 64-bit, prefetchable) and size.
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SharedMemory {
    pub id: u8,
    /// where the guest placed it
    pub bar: u64,
    /// a power of two
    pub size: u64,
}

/// Where the shared memory region's capability is in configuration space (after MSI-X's).
const SHM_CAP: usize = 0x90;

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct Transport {
    #[serde(with = "crate::state::bytes")]
    cfg: [u8; 256],
    bar: u64,
    /// what the device offers
    features: u64,
    dev_feat_sel: u32,
    drv_feat_sel: u32,
    drv_features: u64,
    status: u8,
    config_msix: u16,
    qsel: u16,
    pub queues: Vec<Queue>,
    isr: u8,
    msix: Vec<[u32; 4]>,
    /// counts resets: work taken before a reset is not completed after it
    pub generation: u64,
    /// the configuration's generation (`config_generation`): moves when the device's configuration changes
    config_gen: u8,
    /// the shared memory region, if the device has one (states saved before it existed have none)
    #[serde(default)]
    shm: Option<SharedMemory>,
}

impl Transport {
    /// A device of virtio type `device_type` (PCI device 0x1040 + type) in PCI class `class`.`subclass`, its BAR at
    /// `bar` until the guest moves it, offering `features`, with `queues` queues and `vectors` MSI-X vectors.
    pub fn new(
        device_type: u16,
        class: u8,
        subclass: u8,
        bar: u64,
        features: u64,
        queues: usize,
        vectors: usize,
    ) -> Self {
        let mut c = [0u8; 256];
        put16(&mut c, 0x00, 0x1af4);
        put16(&mut c, 0x02, 0x1040 + device_type);
        put16(&mut c, 0x06, 0x0010); // capability list
        c[0x08] = 1; // revision
        c[0x0a] = subclass;
        c[0x0b] = class;
        put32(&mut c, 0x10, bar as u32 | 0x4); // 64-bit memory BAR
        put32(&mut c, 0x14, (bar >> 32) as u32);
        put16(&mut c, 0x2c, 0x1af4);
        put16(&mut c, 0x2e, 0x1100);
        c[0x34] = 0x40;
        c[0x3d] = 1; // INTA (not used: MSI-X)
        let vcap =
            |c: &mut [u8; 256], at: usize, next: u8, len: u8, ty: u8, off: u32, size: u32| {
                c[at] = 0x09;
                c[at + 1] = next;
                c[at + 2] = len;
                c[at + 3] = ty;
                c[at + 4] = 0; // BAR 0
                put32(c, at + 8, off);
                put32(c, at + 12, size);
            };
        vcap(&mut c, 0x40, 0x50, 16, 1, COMMON as u32, 0x1000);
        vcap(&mut c, 0x50, 0x64, 20, 2, NOTIFY as u32, 0x1000);
        put32(&mut c, 0x60, NOTIFY_MULT);
        vcap(&mut c, 0x64, 0x74, 16, 3, ISR as u32, 0x1000);
        vcap(&mut c, 0x74, 0x84, 16, 4, DEVCFG as u32, 0x1000);
        // MSI-X: the table and the pending bits in BAR 0
        c[0x84] = 0x11;
        c[0x85] = 0;
        put16(&mut c, 0x86, (vectors - 1) as u16);
        put32(&mut c, 0x88, MSIX_TABLE as u32);
        put32(&mut c, 0x8c, MSIX_PBA as u32);
        Transport {
            cfg: c,
            bar,
            features: features | F_VERSION_1,
            dev_feat_sel: 0,
            drv_feat_sel: 0,
            drv_features: 0,
            status: 0,
            config_msix: NO_VECTOR,
            qsel: 0,
            queues: vec![Queue::new(); queues],
            isr: 0,
            msix: vec![[0, 0, 0, 1]; vectors],
            generation: 0,
            config_gen: 0,
            shm: None,
        }
    }

    /// The device with a shared memory region `id` of `size` bytes (a power of two), placed at `bar` until the guest
    /// moves it: BAR 2 and its capability (`VIRTIO_PCI_CAP_SHARED_MEMORY_CFG`, after MSI-X's).
    pub fn with_shared_memory(mut self, id: u8, bar: u64, size: u64) -> Self {
        assert!(size.is_power_of_two() && bar.is_multiple_of(size));
        let c = &mut self.cfg;
        put32(c, 0x18, bar as u32 | 0xc); // 64-bit, prefetchable memory BAR
        put32(c, 0x1c, (bar >> 32) as u32);
        c[0x85] = SHM_CAP as u8;
        // struct virtio_pci_cap64: the cap (BAR 2, the region's id, offset 0 and length's low half), then the offset's
        // and the length's high halves
        let at = SHM_CAP;
        c[at] = 0x09;
        c[at + 1] = 0;
        c[at + 2] = 24;
        c[at + 3] = 8;
        c[at + 4] = 2;
        c[at + 5] = id;
        put32(c, at + 8, 0);
        put32(c, at + 12, size as u32);
        put32(c, at + 16, 0);
        put32(c, at + 20, (size >> 32) as u32);
        self.shm = Some(SharedMemory { id, bar, size });
        self
    }

    /// Where `pa` is in the shared memory region, if it is in it (the region answers only while memory decoding is
    /// on, as the BAR's other side does).
    /// Where the shared memory region is now, if the guest decodes it.
    pub fn shm_base(&self) -> Option<u64> {
        let m = self.shm?;
        self.mem_enabled().then_some(m.bar)
    }

    pub fn shm_offset(&self, pa: u64) -> Option<u64> {
        let m = self.shm?;
        (self.mem_enabled() && pa >= m.bar && pa - m.bar < m.size).then(|| pa - m.bar)
    }

    pub fn cfg_read(&self, reg: u32) -> u32 {
        let r = reg as usize;
        u32::from_le_bytes(self.cfg[r..r + 4].try_into().unwrap())
    }

    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        let r = reg as usize;
        let aligned = reg & !3;
        match aligned {
            // command (memory, bus master, INTx disable)
            0x04 if r == 4 => put16(&mut self.cfg, 4, (v as u16) & 0x0406),
            0x18 | 0x1c if self.shm.is_some() => {
                // BAR 2: the region's; its size's low bits are hard-wired to zero
                let region = self.shm.unwrap().size;
                let cur = u32::from_le_bytes(
                    self.cfg[aligned as usize..aligned as usize + 4]
                        .try_into()
                        .unwrap(),
                );
                let nv = if size == 4 {
                    v
                } else {
                    let sh = (reg & 3) * 8;
                    let m = ((1u64 << (size * 8)) - 1) as u32;
                    (cur & !(m << sh)) | ((v & m) << sh)
                };
                let mask = !(region - 1);
                let nv = if aligned == 0x18 {
                    (nv & mask as u32) | 0xc
                } else {
                    nv & (mask >> 32) as u32
                };
                put32(&mut self.cfg, aligned as usize, nv);
                let lo = u32::from_le_bytes(self.cfg[0x18..0x1c].try_into().unwrap()) as u64 & !0xf;
                let hi = u32::from_le_bytes(self.cfg[0x1c..0x20].try_into().unwrap()) as u64;
                if let Some(m) = self.shm.as_mut() {
                    m.bar = (hi << 32) | lo;
                }
            }
            0x10 | 0x14 => {
                // BAR sizing: the low bits of the size are hard-wired to zero
                let cur = u32::from_le_bytes(
                    self.cfg[aligned as usize..aligned as usize + 4]
                        .try_into()
                        .unwrap(),
                );
                let nv = if size == 4 {
                    v
                } else {
                    let sh = (reg & 3) * 8;
                    let m = ((1u64 << (size * 8)) - 1) as u32;
                    (cur & !(m << sh)) | ((v & m) << sh)
                };
                let nv = if aligned == 0x10 {
                    (nv & !(BAR_SIZE as u32 - 1)) | 0x4
                } else {
                    nv
                };
                put32(&mut self.cfg, aligned as usize, nv);
                let lo = u32::from_le_bytes(self.cfg[0x10..0x14].try_into().unwrap()) as u64 & !0xf;
                let hi = u32::from_le_bytes(self.cfg[0x14..0x18].try_into().unwrap()) as u64;
                self.bar = (hi << 32) | lo;
            }
            0x3c if r == 0x3c => self.cfg[0x3c] = v as u8,
            // MSI-X message control: enable (15) and function mask (14)
            0x84 if r <= 0x86 && r + size as usize > 0x86 => {
                let off = 0x86 - r;
                let mc = (v >> (off * 8)) as u16 & 0xc000;
                let cur = u16::from_le_bytes([self.cfg[0x86], self.cfg[0x87]]) & 0x07ff;
                put16(&mut self.cfg, 0x86, cur | mc);
            }
            _ => {}
        }
    }

    fn mem_enabled(&self) -> bool {
        self.cfg[4] & 2 != 0
    }

    /// The level of the device's INTA pin (PCI 3.0, 6.8; virtio 1.2, 4.1.4.5): up while the ISR holds a bit, when
    /// MSI-X is off and the command register does not disable INTx. Reading the ISR clears it, which takes the line
    /// down. (A machine without MSI, as the AArch64 one without an ITS, wires these lines to its interrupt controller.)
    pub fn intx(&self) -> bool {
        self.isr != 0 && !self.msix_enabled() && self.cfg[5] & 0x04 == 0
    }
    fn msix_enabled(&self) -> bool {
        self.cfg[0x87] & 0x80 != 0
    }
    fn ours(&self, pa: u64) -> bool {
        self.mem_enabled() && pa >= self.bar && pa < self.bar + BAR_SIZE
    }

    /// Where a write at `pa` lands in the device's own configuration, if it does.
    pub fn devcfg_offset(&self, pa: u64) -> Option<u64> {
        (self.ours(pa) && (DEVCFG..NOTIFY).contains(&(pa - self.bar)))
            .then(|| pa - self.bar - DEVCFG)
    }

    /// The driver set DRIVER_OK.
    /// The features the driver took.
    pub fn driver_features(&self) -> u64 {
        self.drv_features
    }

    pub fn driver_ok(&self) -> bool {
        self.status & 4 != 0
    }

    /// Queue `q` can be used.
    pub fn ready(&self, q: usize) -> bool {
        self.driver_ok() && self.queues[q].enable != 0 && self.queues[q].size != 0
    }

    /// A read of BAR 0; `devcfg` is the device's configuration. None: not this device's.
    pub fn mmio_read(&mut self, pa: u64, size: u32, devcfg: &[u8]) -> Option<u64> {
        if !self.ours(pa) {
            return None;
        }
        let off = pa - self.bar;
        let n = size as usize;
        let mut x = [0u8; 8];
        match off {
            COMMON..=0x3f => {
                let mut b = [0u8; 0x40];
                put32(&mut b, 0x00, self.dev_feat_sel);
                let f = match self.dev_feat_sel {
                    0 => self.features as u32,
                    1 => (self.features >> 32) as u32,
                    _ => 0,
                };
                put32(&mut b, 0x04, f);
                put32(&mut b, 0x08, self.drv_feat_sel);
                let d = match self.drv_feat_sel {
                    0 => self.drv_features as u32,
                    1 => (self.drv_features >> 32) as u32,
                    _ => 0,
                };
                put32(&mut b, 0x0c, d);
                put16(&mut b, 0x10, self.config_msix);
                put16(&mut b, 0x12, self.queues.len() as u16);
                b[0x14] = self.status;
                b[0x15] = self.config_gen;
                put16(&mut b, 0x16, self.qsel);
                if let Some(q) = self.queues.get(self.qsel as usize) {
                    put16(&mut b, 0x18, q.size);
                    put16(&mut b, 0x1a, q.msix);
                    put16(&mut b, 0x1c, q.enable);
                    // the queue's notification offset: queue k notifies at NOTIFY + k x NOTIFY_MULT
                    put16(&mut b, 0x1e, self.qsel);
                    b[0x20..0x28].copy_from_slice(&q.desc.to_le_bytes());
                    b[0x28..0x30].copy_from_slice(&q.driver.to_le_bytes());
                    b[0x30..0x38].copy_from_slice(&q.device.to_le_bytes());
                }
                let o = off as usize;
                x[..n].copy_from_slice(&b[o..o + n]);
            }
            ISR..=0x1fff => {
                x[0] = self.isr;
                self.isr = 0;
            }
            DEVCFG..=0x2fff => {
                let o = (off - DEVCFG) as usize;
                if o + n <= devcfg.len() {
                    x[..n].copy_from_slice(&devcfg[o..o + n]);
                }
            }
            MSIX_TABLE..=0x4fff => {
                let o = (off - MSIX_TABLE) as usize;
                let (e, w) = (o / 16, (o % 16) / 4);
                if let Some(entry) = self.msix.get(e) {
                    x[..4].copy_from_slice(&entry[w].to_le_bytes());
                }
            }
            _ => {}
        }
        Some(u64::from_le_bytes(x))
    }

    /// A write to BAR 0. None: not this device's.
    pub fn mmio_write(&mut self, pa: u64, size: u32, v: u64) -> Option<Event> {
        if !self.ours(pa) {
            return None;
        }
        let off = pa - self.bar;
        let qsel = self.qsel as usize;
        let lo = |old: u64| {
            if size == 8 {
                v
            } else {
                (old & !0xffff_ffff) | (v & 0xffff_ffff)
            }
        };
        let hi = |old: u64| (old & 0xffff_ffff) | ((v & 0xffff_ffff) << 32);
        match off {
            0x00 => self.dev_feat_sel = v as u32,
            0x08 => self.drv_feat_sel = v as u32,
            0x0c => match self.drv_feat_sel {
                0 => self.drv_features = (self.drv_features & !0xffff_ffff) | (v & 0xffff_ffff),
                1 => {
                    self.drv_features =
                        (self.drv_features & 0xffff_ffff) | ((v & 0xffff_ffff) << 32)
                }
                _ => {}
            },
            0x10 => self.config_msix = v as u16,
            0x14 => {
                let mut s = v as u8;
                if s == 0 {
                    self.reset();
                    return Some(Event::Reset);
                }
                // features must be a subset of what is offered and include VERSION_1
                if s & 8 != 0
                    && (self.drv_features & !self.features != 0
                        || self.drv_features & F_VERSION_1 == 0)
                {
                    s &= !8;
                }
                self.status = s;
            }
            0x16 => self.qsel = v as u16,
            _ if qsel >= self.queues.len() && (0x18..0x38).contains(&off) => {}
            0x18 => {
                let n = v as u16;
                self.queues[qsel].size = if n.is_power_of_two() && n <= QSIZE_MAX {
                    n
                } else {
                    QSIZE_MAX
                };
            }
            0x1a => self.queues[qsel].msix = v as u16,
            0x1c => self.queues[qsel].enable = v as u16,
            0x20 => self.queues[qsel].desc = lo(self.queues[qsel].desc),
            0x24 => self.queues[qsel].desc = hi(self.queues[qsel].desc),
            0x28 => self.queues[qsel].driver = lo(self.queues[qsel].driver),
            0x2c => self.queues[qsel].driver = hi(self.queues[qsel].driver),
            0x30 => self.queues[qsel].device = lo(self.queues[qsel].device),
            0x34 => self.queues[qsel].device = hi(self.queues[qsel].device),
            NOTIFY..=0x3fff => {
                let q = ((off - NOTIFY) / NOTIFY_MULT as u64) as u16;
                if (q as usize) < self.queues.len() {
                    return Some(Event::Notify(q));
                }
            }
            MSIX_TABLE..=0x4fff => {
                let o = (off - MSIX_TABLE) as usize;
                let (e, w) = (o / 16, (o % 16) / 4);
                if let Some(entry) = self.msix.get_mut(e) {
                    entry[w] = v as u32;
                    if size == 8 && w + 1 < 4 {
                        entry[w + 1] = (v >> 32) as u32;
                    }
                }
            }
            _ => {}
        }
        Some(Event::None)
    }

    fn reset(&mut self) {
        self.status = 0;
        self.drv_features = 0;
        self.dev_feat_sel = 0;
        self.drv_feat_sel = 0;
        self.config_msix = NO_VECTOR;
        for q in &mut self.queues {
            *q = Queue::new();
        }
        self.isr = 0;
        self.generation += 1;
    }

    /// The device's configuration changed: its generation moves, and the driver is interrupted (the ISR's
    /// configuration bit; the configuration's MSI-X vector, if any).
    pub fn config_changed(&mut self, lapic: &mut dyn Msi) {
        self.config_gen = self.config_gen.wrapping_add(1);
        self.isr |= 2;
        if !self.driver_ok() || !self.msix_enabled() || self.cfg[0x87] & 0x40 != 0 {
            return;
        }
        let Some(e) = self.msix.get(self.config_msix as usize) else {
            return;
        };
        if e[3] & 1 != 0 {
            return;
        }
        lapic.msi(e[0], e[2]);
    }

    /// Interrupt the driver for queue `q` (the ISR's queue bit; the queue's MSI-X vector, if any).
    pub fn interrupt(&mut self, q: usize, lapic: &mut dyn Msi) {
        self.isr |= 1;
        if !self.msix_enabled() || self.cfg[0x87] & 0x40 != 0 {
            return;
        }
        let Some(e) = self.msix.get(self.queues[q].msix as usize) else {
            return;
        };
        if e[3] & 1 != 0 {
            return;
        }
        // MSI: address 0xFEExxxxx, data = vector (fixed delivery)
        lapic.msi(e[0], e[2]);
    }

    /// The queues as they stand, for diagnosis: for each, the driver's available index and flags, how far the device
    /// took it, the used index; then the ISR and the status.
    pub fn describe(&self, mem: &PhysMem) -> String {
        let mut s = String::new();
        for (k, q) in self.queues.iter().enumerate() {
            if q.enable == 0 {
                continue;
            }
            s += &format!(
                "q{k}: avail {} (flags {}) taken {} used {} (in memory {}); ",
                rd16(mem, q.driver + 2),
                rd16(mem, q.driver),
                q.last_avail,
                q.used_idx,
                rd16(mem, q.device + 2)
            );
        }
        s + &format!(
            "isr {} status {:#x} msix {}",
            self.isr,
            self.status,
            self.msix_enabled()
        )
    }

    /// The driver wants an interrupt when queue `q`'s used ring moves (its available ring does not say otherwise).
    pub fn wants_interrupt(&self, mem: &PhysMem, q: usize) -> bool {
        // (the used index just written must be seen before the flag is read: the driver clears the flag, then reads
        // the used index; without a full fence on both sides, each can see the other's old value, and the driver waits
        // for an interrupt that never comes. A guest's barrier is a full fence too.)
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        rd16(mem, self.queues[q].driver) & 1 == 0
    }

    /// The driver made chains available in queue `q` that the device has not taken.
    pub fn has_available(&self, mem: &PhysMem, q: usize) -> bool {
        self.ready(q) && rd16(mem, self.queues[q].driver + 2) != self.queues[q].last_avail
    }

    /// The next descriptor chain the driver made available in queue `q`: its head.
    pub fn pop(&mut self, mem: &PhysMem, q: usize) -> Option<u16> {
        if !self.ready(q) {
            return None;
        }
        let queue = &mut self.queues[q];
        let avail = rd16(mem, queue.driver + 2);
        if queue.last_avail == avail {
            return None;
        }
        let head = rd16(
            mem,
            queue.driver + 4 + 2 * (queue.last_avail % queue.size) as u64,
        );
        queue.last_avail = queue.last_avail.wrapping_add(1);
        Some(head)
    }

    /// The buffers of the chain at `head` in queue `q`: (guest address, length, written by the device). Indirect
    /// descriptors are followed.
    pub fn chain(&self, mem: &PhysMem, q: usize, head: u16) -> Vec<(u64, u32, bool)> {
        let queue = self.queues[q];
        let mut chain = Vec::new();
        let desc = |a: u64| -> (u64, u32, u16, u16) {
            let mut b = [0u8; 16];
            let _ = mem.read(a, &mut b);
            (
                u64::from_le_bytes(b[..8].try_into().unwrap()),
                u32::from_le_bytes(b[8..12].try_into().unwrap()),
                u16::from_le_bytes([b[12], b[13]]),
                u16::from_le_bytes([b[14], b[15]]),
            )
        };
        let mut i = head;
        for _ in 0..queue.size {
            let (a, l, f, n) = desc(queue.desc + 16 * (i % queue.size) as u64);
            if f & 4 != 0 {
                let mut j = 0u16;
                for _ in 0..l / 16 {
                    let (a2, l2, f2, n2) = desc(a + 16 * j as u64);
                    chain.push((a2, l2, f2 & 2 != 0));
                    if f2 & 1 == 0 {
                        break;
                    }
                    j = n2;
                }
                break;
            }
            chain.push((a, l, f & 2 != 0));
            if f & 1 == 0 {
                break;
            }
            i = n;
        }
        chain
    }

    /// Put the chain at `head` into queue `q`'s used ring, with the bytes the device wrote into it.
    pub fn push_used(&mut self, mem: &PhysMem, q: usize, head: u16, written: u32) {
        let queue = &mut self.queues[q];
        let entry = queue.device + 4 + 8 * (queue.used_idx % queue.size) as u64;
        let mut b = [0u8; 8];
        b[..4].copy_from_slice(&(head as u32).to_le_bytes());
        b[4..].copy_from_slice(&written.to_le_bytes());
        let _ = mem.write(entry, &b);
        queue.used_idx = queue.used_idx.wrapping_add(1);
        let _ = mem.write(queue.device + 2, &queue.used_idx.to_le_bytes());
    }
}
