//! The SATA controller of the q35 machine (the ICH9's AHCI, 8086:2922, at 00:1f.2 as on the real chipset and in QEMU)
//! with ATAPI CD/DVD drives on its ports. Written from the AHCI specification 1.3.1, ATA8
//! ACS and MMC-6, and checked against what OVMF (`MdeModulePkg/Bus/Ata/AtaAtapiPassThru/AhciMode.c`) and Linux
//! (`drivers/ata/libahci.c`) expect.
//!
//! Commands that need no image (identify, inquiry, mode sense, the table of contents, ...) are answered at once,
//! under the machine's lock. Reads of the image are handed to the thread that holds the machine's files, as the
//! virtio disk's requests are: [`Ahci::take_reads`] (under the lock), [`execute_read`] (without), [`Ahci::complete`]
//! (under the lock again).

use std::io;
use std::sync::Arc;

use crate::{Disk, Msi, Signal};
use tm_memory::PhysMem;

/// Ports of the controller (as the ICH9: six). A drive is on port k for the machine's k-th CD/DVD drive.
pub const PORTS: usize = 6;
/// The size of the controller's registers (BAR5).
pub const ABAR_SIZE: u64 = 0x1000;
/// A CD/DVD block.
pub const BLOCK: u64 = 2048;

const SLOTS: u32 = 32;
// generic host control
const CAP: u64 = 0x00;
const GHC: u64 = 0x04;
const IS: u64 = 0x08;
const PI: u64 = 0x0c;
const VS: u64 = 0x10;
const GHC_HR: u32 = 1 << 0;
const GHC_IE: u32 = 1 << 1;
const GHC_AE: u32 = 1 << 31;
// port registers (from 0x100, 0x80 each)
const PX_CLB: u64 = 0x00;
const PX_CLBU: u64 = 0x04;
const PX_FB: u64 = 0x08;
const PX_FBU: u64 = 0x0c;
const PX_IS: u64 = 0x10;
const PX_IE: u64 = 0x14;
const PX_CMD: u64 = 0x18;
const PX_TFD: u64 = 0x20;
const PX_SIG: u64 = 0x24;
const PX_SSTS: u64 = 0x28;
const PX_SCTL: u64 = 0x2c;
const PX_SERR: u64 = 0x30;
const PX_SACT: u64 = 0x34;
const PX_CI: u64 = 0x38;
const CMD_ST: u32 = 1 << 0;
const CMD_SUD: u32 = 1 << 1;
const CMD_POD: u32 = 1 << 2;
const CMD_FRE: u32 = 1 << 4;
const CMD_FRS: u32 = 1 << 14;
const CMD_CR: u32 = 1 << 15;
const CMD_ATAPI: u32 = 1 << 24;
const IS_DHRS: u32 = 1 << 0;
const IS_PSS: u32 = 1 << 1;
const IS_TFES: u32 = 1 << 30;
/// The signature of a packet (ATAPI) device, and the status of a ready one.
const SIG_ATAPI: u32 = 0xeb14_0101;
const STATUS_READY: u8 = 0x50;
const STATUS_ERR: u8 = 0x01;
const ERROR_ABRT: u8 = 0x04;
/// MSI capability in configuration space.
const MSI_CAP: usize = 0x80;

/// A sense: key, additional code, qualifier (MMC-6).
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
struct Sense(u8, u8, u8);
const NO_SENSE: Sense = Sense(0, 0, 0);
const NO_MEDIUM: Sense = Sense(2, 0x3a, 0);
const INVALID_COMMAND: Sense = Sense(5, 0x20, 0);
const OUT_OF_RANGE: Sense = Sense(5, 0x21, 0);
const INVALID_FIELD: Sense = Sense(5, 0x24, 0);
const REMOVAL_PREVENTED: Sense = Sense(5, 0x53, 2);

/// A CD/DVD drive and its medium.
#[derive(serde::Serialize, serde::Deserialize)]
struct Cd {
    /// the image's blocks; none: the drive is empty
    blocks: Option<u64>,
    sense: Sense,
    prevent: bool,
    /// a media event to report once (MMC GET EVENT STATUS NOTIFICATION): 3, the medium was removed
    event: u8,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Port {
    clb: u64,
    fb: u64,
    is: u32,
    ie: u32,
    cmd: u32,
    tfd: u32,
    serr: u32,
    sctl: u32,
    ci: u32,
    /// slots handed to the files thread
    busy: u32,
    /// counts resets: a read taken before one is not completed after it
    generation: u64,
}

/// A read of the image, to be run by [`execute_read`].
#[derive(serde::Serialize, serde::Deserialize)]
pub struct CdRead {
    pub port: usize,
    slot: u32,
    generation: u64,
    pub lba: u64,
    pub blocks: u32,
    /// the guest's buffers (address, length)
    prd: Vec<(u64, u32)>,
    pio: bool,
}

/// A read that was run.
pub struct CdDone {
    port: usize,
    slot: u32,
    generation: u64,
    bytes: u32,
    ok: bool,
    pio: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Ahci {
    #[serde(with = "crate::state::bytes")]
    cfg: [u8; 256],
    abar: u64,
    ghc: u32,
    is: u32,
    ports: Vec<Port>,
    cds: Vec<Cd>,
    /// reads asked for, not yet taken by the files thread
    pending: Vec<CdRead>,
    #[serde(skip)]
    signal: Arc<Signal>,
}

fn put16(b: &mut [u8], o: usize, v: u16) {
    b[o..o + 2].copy_from_slice(&v.to_le_bytes());
}
fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}
fn be16(b: &[u8], o: usize) -> u32 {
    u16::from_be_bytes([b[o], b[o + 1]]) as u32
}
fn be32(b: &[u8], o: usize) -> u32 {
    u32::from_be_bytes(b[o..o + 4].try_into().unwrap())
}

/// What a packet command asks for.
enum Outcome {
    /// data for the host (cut to what it allows)
    Data(Vec<u8>),
    /// done, no data
    Done,
    /// a read of the image
    Read {
        lba: u64,
        blocks: u32,
    },
    Error(Sense),
}

impl Ahci {
    /// Take a saved state (Suspend), keeping this controller's signal to the thread that serves it.
    pub fn restore(&mut self, mut saved: Ahci) {
        saved.signal = self.signal.clone();
        *self = saved;
    }

    /// The controller with drives holding images of these sizes in bytes (none: an empty drive), its registers at
    /// `abar` until the guest moves them; `signal` is raised when the guest asks for reads.
    pub fn new(drives: &[Option<u64>], abar: u64, signal: Arc<Signal>) -> Ahci {
        let mut c = [0u8; 256];
        put16(&mut c, 0x00, 0x8086);
        put16(&mut c, 0x02, 0x2922);
        put16(&mut c, 0x06, 0x0010); // capability list
        c[0x08] = 0x02; // revision
        c[0x09] = 0x01; // AHCI 1.0
        c[0x0a] = 0x06; // SATA
        c[0x0b] = 0x01; // mass storage
        put32(&mut c, 0x24, abar as u32); // BAR5, 32-bit memory
        put16(&mut c, 0x2c, 0x1af4);
        put16(&mut c, 0x2e, 0x1100);
        c[0x34] = MSI_CAP as u8;
        // (no INTx: the controller interrupts through MSI)
        c[MSI_CAP] = 0x05;
        put16(&mut c, MSI_CAP + 2, 1 << 7); // 64-bit address, one vector
        Ahci {
            cfg: c,
            abar,
            ghc: GHC_AE,
            is: 0,
            ports: (0..PORTS).map(|_| Port::default()).collect(),
            cds: drives
                .iter()
                .take(PORTS)
                .map(|d| Cd {
                    blocks: d.map(|bytes| bytes / BLOCK),
                    sense: NO_SENSE,
                    prevent: false,
                    event: 0,
                })
                .collect(),
            pending: Vec::new(),
            signal,
        }
        .reset_all()
    }

    fn reset_all(mut self) -> Self {
        for p in 0..PORTS {
            self.reset_port(p);
        }
        self
    }

    /// The CD/DVD drives (ports 0, 1, ...).
    pub fn drives(&self) -> usize {
        self.cds.len()
    }

    pub fn cfg_read(&self, reg: u32) -> u32 {
        let r = reg as usize;
        u32::from_le_bytes(self.cfg[r..r + 4].try_into().unwrap())
    }

    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        let r = reg as usize;
        let mut bytes = [0u8; 4];
        bytes[..size as usize].copy_from_slice(&v.to_le_bytes()[..size as usize]);
        for (k, &b) in bytes.iter().enumerate().take(size as usize) {
            let at = r + k;
            match at {
                // command: memory space, bus master, INTx disable
                0x04 => self.cfg[at] = b & 0x06,
                0x05 => self.cfg[at] = b & 0x04,
                // BAR5: 4 KiB aligned
                0x24 => self.cfg[at] = 0,
                0x25 => self.cfg[at] = b & 0xf0,
                0x26 | 0x27 => self.cfg[at] = b,
                0x3c => self.cfg[at] = b,
                // MSI: enable and messages enabled; address; data
                a if a == MSI_CAP + 2 => self.cfg[at] = (self.cfg[at] & !0x71) | (b & 0x71),
                a if (MSI_CAP + 4..MSI_CAP + 14).contains(&a) => self.cfg[at] = b,
                _ => {}
            }
        }
        self.abar = u32::from_le_bytes(self.cfg[0x24..0x28].try_into().unwrap()) as u64 & !0xfff;
    }

    fn ours(&self, pa: u64) -> bool {
        self.cfg[4] & 2 != 0 && pa >= self.abar && pa < self.abar + ABAR_SIZE
    }

    fn present(&self, p: usize) -> bool {
        p < self.cds.len()
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        if !self.ours(pa) {
            return None;
        }
        let off = pa - self.abar;
        let reg = off & !3;
        let v: u32 = match reg {
            // 64-bit addressing, staggered spin-up, AHCI only, 1.5 Gb/s, 32 command slots, the ports
            CAP => {
                (1 << 31)
                    | (1 << 27)
                    | (1 << 18)
                    | (1 << 20)
                    | ((SLOTS - 1) << 8)
                    | (PORTS as u32 - 1)
            }
            GHC => self.ghc,
            IS => self.is,
            PI => (1 << PORTS) - 1,
            VS => 0x0001_0300,
            0x100.. if (reg - 0x100) / 0x80 < PORTS as u64 => {
                let p = ((reg - 0x100) / 0x80) as usize;
                let present = self.present(p);
                let port = &self.ports[p];
                match (reg - 0x100) % 0x80 {
                    PX_CLB => port.clb as u32,
                    PX_CLBU => (port.clb >> 32) as u32,
                    PX_FB => port.fb as u32,
                    PX_FBU => (port.fb >> 32) as u32,
                    PX_IS => port.is,
                    PX_IE => port.ie,
                    PX_CMD => port.cmd,
                    PX_TFD => port.tfd,
                    PX_SIG => {
                        if present {
                            SIG_ATAPI
                        } else {
                            0xffff_ffff
                        }
                    }
                    // a device, communication established, 1.5 Gb/s, active
                    PX_SSTS => {
                        if present && port.sctl & 0xf != 1 {
                            0x113
                        } else {
                            0
                        }
                    }
                    PX_SCTL => port.sctl,
                    PX_SERR => port.serr,
                    PX_SACT => 0,
                    PX_CI => port.ci,
                    _ => 0,
                }
            }
            _ => 0,
        };
        let shift = (off & 3) * 8;
        let v = (v >> shift) as u64;
        Some(if size >= 4 {
            v
        } else {
            v & ((1u64 << (size * 8)) - 1)
        })
    }

    /// True if the access was the controller's.
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) -> bool {
        if !self.ours(pa) {
            return false;
        }
        let off = pa - self.abar;
        if size != 4 || off & 3 != 0 {
            // (the registers are written whole)
            return true;
        }
        let v = v as u32;
        match off {
            GHC => {
                if v & GHC_HR != 0 {
                    self.ghc = GHC_AE;
                    self.is = 0;
                    for p in 0..PORTS {
                        let keep = (self.ports[p].clb, self.ports[p].fb);
                        self.ports[p] = Port {
                            clb: keep.0,
                            fb: keep.1,
                            generation: self.ports[p].generation,
                            ..Port::default()
                        };
                        self.reset_port(p);
                    }
                } else {
                    self.ghc = GHC_AE | (v & GHC_IE);
                    self.update_irq(lapic, false);
                }
            }
            IS => {
                self.is &= !v;
                self.update_irq(lapic, false);
            }
            0x100.. if (off - 0x100) / 0x80 < PORTS as u64 => {
                let p = ((off - 0x100) / 0x80) as usize;
                let present = self.present(p);
                let port = &mut self.ports[p];
                match (off - 0x100) % 0x80 {
                    PX_CLB => port.clb = (port.clb & !0xffff_ffff) | (v & !0x3ff) as u64,
                    PX_CLBU => port.clb = (port.clb & 0xffff_ffff) | ((v as u64) << 32),
                    PX_FB => port.fb = (port.fb & !0xffff_ffff) | (v & !0xff) as u64,
                    PX_FBU => port.fb = (port.fb & 0xffff_ffff) | ((v as u64) << 32),
                    PX_IS => {
                        port.is &= !v;
                        self.update_port(p, lapic, false);
                    }
                    PX_IE => {
                        port.ie = v;
                        self.update_port(p, lapic, false);
                    }
                    PX_CMD => {
                        let mut cmd = (port.cmd & (CMD_FRS | CMD_CR))
                            | (v & (CMD_ST | CMD_SUD | CMD_POD | CMD_FRE | 0xf000_0000));
                        if present {
                            cmd |= CMD_ATAPI;
                        }
                        // (command list override is done at once)
                        cmd = if cmd & CMD_FRE != 0 {
                            cmd | CMD_FRS
                        } else {
                            cmd & !CMD_FRS
                        };
                        if cmd & CMD_ST != 0 {
                            cmd |= CMD_CR;
                        } else {
                            cmd &= !CMD_CR;
                            // stopping clears the issued commands (a read in flight is not completed)
                            port.ci = 0;
                            port.busy = 0;
                            port.generation += 1;
                        }
                        let started = cmd & CMD_ST != 0 && port.cmd & CMD_ST == 0;
                        port.cmd = cmd;
                        if started {
                            self.run_port(p, mem, lapic);
                        }
                    }
                    PX_SCTL => {
                        let was_reset = port.sctl & 0xf == 1;
                        port.sctl = v & 0xfff;
                        // COMRESET ends: the device sends its signature
                        if was_reset && v & 0xf != 1 {
                            self.reset_port(p);
                            self.signature_fis(p, mem, lapic);
                        }
                    }
                    PX_SERR => port.serr &= !v,
                    PX_CI if port.cmd & CMD_ST != 0 => {
                        port.ci |= v;
                        self.run_port(p, mem, lapic);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        true
    }

    fn reset_port(&mut self, p: usize) {
        let port = &mut self.ports[p];
        port.is = 0;
        port.ci = 0;
        port.busy = 0;
        port.serr = 0;
        port.generation += 1;
        port.tfd = if p < self.cds.len() {
            STATUS_READY as u32
        } else {
            0x7f
        };
        if p < self.cds.len() {
            port.cmd |= CMD_ATAPI;
            self.cds[p].sense = NO_SENSE;
        }
    }

    /// The device's signature after a reset, as a register FIS.
    fn signature_fis(&mut self, p: usize, mem: &PhysMem, lapic: &mut dyn Msi) {
        if !self.present(p) {
            return;
        }
        let mut fis = [0u8; 20];
        fis[0] = 0x34;
        fis[2] = STATUS_READY;
        fis[4] = 0x01; // LBA low
        fis[5] = 0x14; // LBA mid
        fis[6] = 0xeb; // LBA high
        fis[12] = 0x01; // count
        self.post_fis(p, mem, 0x40, &fis);
        self.ports[p].tfd = STATUS_READY as u32;
        self.ports[p].is |= IS_DHRS;
        self.update_port(p, lapic, true);
    }

    fn post_fis(&self, p: usize, mem: &PhysMem, at: u64, fis: &[u8]) {
        let port = &self.ports[p];
        if port.cmd & CMD_FRE != 0 && port.fb != 0 {
            let _ = mem.write(port.fb + at, fis);
        }
    }

    /// The port's interrupt state into the controller's, and the controller's to the processors. `new`: an event
    /// happened (a message is sent for it).
    fn update_port(&mut self, p: usize, lapic: &mut dyn Msi, new: bool) {
        let port = &self.ports[p];
        if port.is & port.ie != 0 {
            self.is |= 1 << p;
        } else {
            self.is &= !(1 << p);
        }
        self.update_irq(lapic, new);
    }

    fn update_irq(&mut self, lapic: &mut dyn Msi, new: bool) {
        let msi_on = self.cfg[MSI_CAP + 2] & 1 != 0;
        if new && msi_on && self.ghc & GHC_IE != 0 && self.is != 0 {
            let addr = u32::from_le_bytes(self.cfg[MSI_CAP + 4..MSI_CAP + 8].try_into().unwrap());
            let data = u16::from_le_bytes([self.cfg[MSI_CAP + 12], self.cfg[MSI_CAP + 13]]) as u32;
            lapic.msi(addr, data);
        }
    }

    /// Run the commands issued on port `p` that are not running yet.
    fn run_port(&mut self, p: usize, mem: &PhysMem, lapic: &mut dyn Msi) {
        if !self.present(p) || self.ports[p].cmd & CMD_ST == 0 {
            return;
        }
        let waiting = self.ports[p].ci & !self.ports[p].busy;
        for slot in 0..SLOTS {
            if waiting & (1 << slot) != 0 {
                self.run_command(p, slot, mem, lapic);
            }
        }
    }

    fn run_command(&mut self, p: usize, slot: u32, mem: &PhysMem, lapic: &mut dyn Msi) {
        let header_at = self.ports[p].clb + slot as u64 * 32;
        let mut h = [0u8; 16];
        let _ = mem.read(header_at, &mut h);
        let dw0 = u32::from_le_bytes(h[0..4].try_into().unwrap());
        let prdtl = (dw0 >> 16) as usize;
        let table = u64::from_le_bytes(h[8..16].try_into().unwrap()) & !0x7f;
        let mut cfis = [0u8; 64];
        let _ = mem.read(table, &mut cfis);
        let mut acmd = [0u8; 16];
        let _ = mem.read(table + 0x40, &mut acmd);
        let mut prd = Vec::with_capacity(prdtl);
        for k in 0..prdtl.min(65535) {
            let mut e = [0u8; 16];
            let _ = mem.read(table + 0x80 + 16 * k as u64, &mut e);
            let addr = u64::from_le_bytes(e[0..8].try_into().unwrap());
            let len = (u32::from_le_bytes(e[12..16].try_into().unwrap()) & 0x3f_ffff) + 1;
            prd.push((addr, len));
        }
        if cfis[0] != 0x27 {
            return self.finish(p, slot, mem, lapic, Ok(0), false);
        }
        // a control FIS: soft reset; its end sends the signature
        if cfis[1] & 0x80 == 0 {
            self.ports[p].ci &= !(1 << slot);
            if cfis[15] & 0x04 == 0 {
                self.signature_fis(p, mem, lapic);
            }
            return;
        }
        let command = cfis[2];
        let dma = cfis[3] & 1 != 0;
        match command {
            0xa1 => {
                let n = write_prd(mem, &prd, &identify_packet());
                self.finish(p, slot, mem, lapic, Ok(n), true)
            }
            0xa0 => {
                let pio = !dma;
                match self.packet(p, &acmd) {
                    Outcome::Data(data) => {
                        let n = write_prd(mem, &prd, &data);
                        self.finish(p, slot, mem, lapic, Ok(n), pio)
                    }
                    Outcome::Done => self.finish(p, slot, mem, lapic, Ok(0), false),
                    Outcome::Error(sense) => {
                        self.cds[p].sense = sense;
                        self.finish(p, slot, mem, lapic, Err(sense.0 << 4), false)
                    }
                    Outcome::Read { lba, blocks } => {
                        self.ports[p].busy |= 1 << slot;
                        let generation = self.ports[p].generation;
                        self.pending.push(CdRead {
                            port: p,
                            slot,
                            generation,
                            lba,
                            blocks,
                            prd,
                            pio,
                        });
                        self.signal.raise();
                    }
                }
            }
            // IDENTIFY DEVICE to a packet device: aborted, with the signature in the registers (ATA8-ACS)
            0xec => self.finish(p, slot, mem, lapic, Err(ERROR_ABRT), false),
            // set features, check power mode, idle and standby, flush, device diagnostic, device reset, NOP-free
            0xef | 0xe5 | 0xe0..=0xe3 | 0xe7 | 0xea | 0x90 | 0x08 | 0x91 => {
                self.finish(p, slot, mem, lapic, Ok(0), false)
            }
            _ => self.finish(p, slot, mem, lapic, Err(ERROR_ABRT), false),
        }
    }

    /// A command is done: bytes moved (or an error register), the FISes the host reads, the slot freed, an interrupt.
    fn finish(
        &mut self,
        p: usize,
        slot: u32,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
        result: Result<u32, u8>,
        pio: bool,
    ) {
        let header_at = self.ports[p].clb + slot as u64 * 32;
        let (status, error, bytes) = match result {
            Ok(n) => (STATUS_READY, 0u8, n),
            Err(e) => (STATUS_READY | STATUS_ERR, e, 0),
        };
        let _ = mem.write(header_at + 4, &bytes.to_le_bytes());
        let mut d2h = [0u8; 20];
        d2h[0] = 0x34;
        d2h[1] = 0x40; // interrupt
        d2h[2] = status;
        d2h[3] = error;
        if result.is_err() {
            // (a packet device reports its signature in the registers)
            d2h[4] = 0x01;
            d2h[5] = 0x14;
            d2h[6] = 0xeb;
            d2h[12] = 0x01;
        }
        let mut is = IS_DHRS;
        if pio && result.is_ok() {
            // the PIO setup FIS of a data-in transfer: its ending status (E_Status) is what the host takes
            let mut ps = [0u8; 20];
            ps[0] = 0x5f;
            ps[1] = 0x60; // device to host, interrupt
            ps[2] = status;
            ps[15] = status;
            ps[16..18].copy_from_slice(&(bytes.min(0xffff) as u16).to_le_bytes());
            self.post_fis(p, mem, 0x20, &ps);
            is |= IS_PSS;
        }
        self.post_fis(p, mem, 0x40, &d2h);
        let port = &mut self.ports[p];
        port.tfd = ((error as u32) << 8) | status as u32;
        if result.is_err() {
            is |= IS_TFES;
        }
        port.is |= is;
        port.ci &= !(1 << slot);
        port.busy &= !(1 << slot);
        self.update_port(p, lapic, true);
    }

    /// Run a packet (SCSI/MMC) command on the drive at port `p`.
    fn packet(&mut self, p: usize, cdb: &[u8; 16]) -> Outcome {
        let cd = &mut self.cds[p];
        let blocks = cd.blocks;
        let need_medium = |o: Outcome| {
            if blocks.is_some() {
                o
            } else {
                Outcome::Error(NO_MEDIUM)
            }
        };
        match cdb[0] {
            // TEST UNIT READY
            0x00 => need_medium(Outcome::Done),
            // REQUEST SENSE
            0x03 => {
                let s = std::mem::replace(&mut cd.sense, NO_SENSE);
                let mut d = vec![0u8; 18];
                d[0] = 0x70;
                d[2] = s.0;
                d[7] = 10;
                d[12] = s.1;
                d[13] = s.2;
                d.truncate(cdb[4] as usize);
                Outcome::Data(d)
            }
            // INQUIRY
            0x12 => {
                let len = be16(cdb, 3) as usize;
                if cdb[1] & 1 != 0 {
                    // vital product data: only the list of pages
                    return if cdb[2] == 0 {
                        Outcome::Data(cut(vec![5, 0, 0, 1, 0], len))
                    } else {
                        Outcome::Error(INVALID_FIELD)
                    };
                }
                let mut d = vec![0u8; 36];
                d[0] = 0x05; // CD/DVD
                d[1] = 0x80; // removable
                d[2] = 0x05;
                d[3] = 0x02;
                d[4] = 31;
                d[8..16].copy_from_slice(b"TIDEMARK");
                d[16..32].copy_from_slice(b"DVD-ROM         ");
                d[32..36].copy_from_slice(b"1.0 ");
                Outcome::Data(cut(d, len))
            }
            // MODE SENSE (6) and (10)
            0x1a | 0x5a => {
                let page = cdb[2] & 0x3f;
                let mut pages = Vec::new();
                if page == 0x01 || page == 0x3f {
                    pages.extend_from_slice(&[0x01, 0x06, 0x00, 0x05, 0, 0, 0, 0]);
                }
                if page == 0x2a || page == 0x3f {
                    // capabilities: reads CD-R, CD-RW and DVD-ROM; no writing; ejects; a tray; speeds
                    let lock = if cd.prevent { 0x02 } else { 0 };
                    pages.extend_from_slice(&[
                        0x2a,
                        0x14,
                        0x3b,
                        0x00,
                        0x71,
                        0x60,
                        0x29 | lock,
                        0x00,
                        0x02,
                        0xc2,
                        0x00,
                        0x02,
                        0x02,
                        0x00,
                        0x02,
                        0xc2,
                        0x00,
                        0x00,
                        0x00,
                        0x00,
                        0x00,
                        0x00,
                    ]);
                }
                if pages.is_empty() {
                    return Outcome::Error(INVALID_FIELD);
                }
                if cdb[0] == 0x1a {
                    let mut d = vec![(3 + pages.len()) as u8, 0, 0, 0];
                    d.extend(pages);
                    Outcome::Data(cut(d, cdb[4] as usize))
                } else {
                    let mut d = vec![0u8; 8];
                    d[0..2].copy_from_slice(&((6 + pages.len()) as u16).to_be_bytes());
                    d.extend(pages);
                    Outcome::Data(cut(d, be16(cdb, 7) as usize))
                }
            }
            // START STOP UNIT: eject (the drive stays empty until the machine stops), load (nothing to load)
            0x1b => {
                let (load_eject, start) = (cdb[4] & 2 != 0, cdb[4] & 1 != 0);
                if load_eject && !start {
                    if cd.prevent {
                        return Outcome::Error(REMOVAL_PREVENTED);
                    }
                    if cd.blocks.take().is_some() {
                        cd.event = 3;
                    }
                }
                Outcome::Done
            }
            // PREVENT ALLOW MEDIUM REMOVAL
            0x1e => {
                cd.prevent = cdb[4] & 1 != 0;
                Outcome::Done
            }
            // READ CAPACITY
            0x25 => need_medium(match blocks {
                Some(b) => {
                    let mut d = (b.saturating_sub(1) as u32).to_be_bytes().to_vec();
                    d.extend_from_slice(&(BLOCK as u32).to_be_bytes());
                    Outcome::Data(d)
                }
                None => Outcome::Done,
            }),
            // READ (10), READ (12)
            0x28 | 0xa8 => {
                let lba = be32(cdb, 2) as u64;
                let count = if cdb[0] == 0x28 {
                    be16(cdb, 7)
                } else {
                    be32(cdb, 6)
                };
                match blocks {
                    None => Outcome::Error(NO_MEDIUM),
                    Some(b) if lba + count as u64 > b => Outcome::Error(OUT_OF_RANGE),
                    Some(_) if count == 0 => Outcome::Done,
                    Some(_) => Outcome::Read { lba, blocks: count },
                }
            }
            // READ TOC/PMA/ATIP: the table of contents (one data track) or the session
            0x43 => {
                let Some(b) = blocks else {
                    return Outcome::Error(NO_MEDIUM);
                };
                let msf = cdb[1] & 2 != 0;
                let format = match cdb[2] & 0x0f {
                    0 if cdb[9] >> 6 != 0 => cdb[9] >> 6,
                    f => f,
                };
                let addr = |lba: u64| -> [u8; 4] {
                    if msf {
                        let f = lba + 150;
                        [
                            0,
                            (f / (60 * 75)) as u8,
                            ((f / 75) % 60) as u8,
                            (f % 75) as u8,
                        ]
                    } else {
                        (lba as u32).to_be_bytes()
                    }
                };
                let mut d = vec![0, 0, 1, 1];
                match format {
                    0 => {
                        if cdb[6] <= 1 {
                            d.extend_from_slice(&[0, 0x14, 1, 0]);
                            d.extend_from_slice(&addr(0));
                        } else if cdb[6] != 0xaa {
                            return Outcome::Error(INVALID_FIELD);
                        }
                        d.extend_from_slice(&[0, 0x14, 0xaa, 0]);
                        d.extend_from_slice(&addr(b));
                    }
                    1 => {
                        d.extend_from_slice(&[0, 0x14, 1, 0]);
                        d.extend_from_slice(&addr(0));
                    }
                    _ => return Outcome::Error(INVALID_FIELD),
                }
                let n = (d.len() - 2) as u16;
                d[0..2].copy_from_slice(&n.to_be_bytes());
                Outcome::Data(cut(d, be16(cdb, 7) as usize))
            }
            // GET CONFIGURATION: the profiles (DVD-ROM, CD-ROM), the core feature, the removable medium
            0x46 => {
                let current: u16 = match blocks {
                    None => 0,
                    Some(b) if b * BLOCK > 900 << 20 => 0x0010,
                    Some(_) => 0x0008,
                };
                let features: Vec<(u16, Vec<u8>)> = vec![
                    (0x0000, {
                        let mut f = vec![0x00, 0x00, 0x03, 0x08];
                        for profile in [0x0010u16, 0x0008] {
                            f.extend_from_slice(&profile.to_be_bytes());
                            f.extend_from_slice(&[(profile == current) as u8, 0]);
                        }
                        f
                    }),
                    (0x0001, vec![0x00, 0x01, 0x0b, 0x08, 0, 0, 0, 2, 0, 0, 0, 0]),
                    (
                        0x0003,
                        vec![
                            0x00,
                            0x03,
                            // (persistent; current while a medium is in)
                            0x02 | (current != 0) as u8,
                            0x04,
                            0x29,
                            0,
                            0,
                            0,
                        ],
                    ),
                ];
                let rt = cdb[1] & 3;
                let start = be16(cdb, 2) as u16;
                let mut d = vec![0u8; 8];
                d[6..8].copy_from_slice(&current.to_be_bytes());
                for (code, f) in features {
                    if (rt == 2 && code == start) || (rt != 2 && code >= start) {
                        d.extend(f);
                    }
                }
                let n = (d.len() - 4) as u32;
                d[0..4].copy_from_slice(&n.to_be_bytes());
                Outcome::Data(cut(d, be16(cdb, 7) as usize))
            }
            // GET EVENT STATUS NOTIFICATION (polled): the media class
            0x4a => {
                if cdb[1] & 1 == 0 {
                    return Outcome::Error(INVALID_FIELD);
                }
                let len = be16(cdb, 7) as usize;
                if cdb[4] & 0x10 == 0 {
                    return Outcome::Data(cut(vec![0, 2, 0x80, 0x10], len));
                }
                let event = std::mem::take(&mut cd.event);
                let present = (blocks.is_some() as u8) << 1;
                Outcome::Data(cut(vec![0, 6, 0x04, 0x10, event, present, 0, 0], len))
            }
            // SET CD SPEED, MODE SELECT, ...: nothing to do
            0xbb | 0x55 | 0x15 => Outcome::Done,
            _ => Outcome::Error(INVALID_COMMAND),
        }
    }

    /// Take the reads the guest asked for (under the machine's lock).
    /// No read waits for the thread that serves the drives.
    pub fn reads_idle(&self) -> bool {
        self.pending.is_empty()
    }

    pub fn take_reads(&mut self) -> Vec<CdRead> {
        std::mem::take(&mut self.pending)
    }

    /// Finish reads that were run (under the machine's lock).
    pub fn complete(&mut self, mem: &PhysMem, done: &[CdDone], lapic: &mut dyn Msi) {
        for d in done {
            let port = &self.ports[d.port];
            if d.generation != port.generation || port.busy & (1 << d.slot) == 0 {
                continue;
            }
            if d.ok {
                self.finish(d.port, d.slot, mem, lapic, Ok(d.bytes), d.pio);
            } else {
                // (an image that cannot be read: a medium error)
                self.cds[d.port].sense = Sense(3, 0x11, 0);
                self.finish(d.port, d.slot, mem, lapic, Err(3 << 4), false);
            }
        }
    }
}

/// Write `data` into the guest's buffers; the bytes written.
fn write_prd(mem: &PhysMem, prd: &[(u64, u32)], data: &[u8]) -> u32 {
    let mut at = 0usize;
    for &(addr, len) in prd {
        if at >= data.len() {
            break;
        }
        let n = (len as usize).min(data.len() - at);
        let _ = mem.write(addr, &data[at..at + n]);
        at += n;
    }
    at as u32
}

fn cut(mut d: Vec<u8>, len: usize) -> Vec<u8> {
    d.truncate(len);
    d
}

/// Run a read against the drive's image (without the machine's lock).
pub fn execute_read(
    r: &CdRead,
    mem: &PhysMem,
    image: &mut dyn Disk,
) -> (CdDone, Option<io::Error>) {
    let total = r.blocks as u64 * BLOCK;
    let room: u64 = r.prd.iter().map(|&(_, l)| l as u64).sum();
    let mut done = CdDone {
        port: r.port,
        slot: r.slot,
        generation: r.generation,
        bytes: 0,
        ok: true,
        pio: r.pio,
    };
    let mut offset = r.lba * BLOCK;
    let mut left = total.min(room);
    let mut buf = Vec::new();
    for &(addr, len) in &r.prd {
        if left == 0 {
            break;
        }
        let n = (len as u64).min(left) as usize;
        buf.resize(n, 0);
        if let Err(e) = image.read(offset, &mut buf) {
            done.ok = false;
            return (done, Some(e));
        }
        let _ = mem.write(addr, &buf);
        offset += n as u64;
        left -= n as u64;
        done.bytes += n as u32;
    }
    (done, None)
}

/// IDENTIFY PACKET DEVICE: a removable CD/DVD drive with 12-byte packets, DMA and PIO, on SATA.
fn identify_packet() -> Vec<u8> {
    let mut w = [0u16; 256];
    let text = |w: &mut [u16; 256], at: usize, words: usize, s: &str| {
        let mut b = s.as_bytes().to_vec();
        b.resize(words * 2, b' ');
        for k in 0..words {
            w[at + k] = u16::from_be_bytes([b[2 * k], b[2 * k + 1]]);
        }
    };
    w[0] = 0x85c0;
    text(&mut w, 10, 10, "TIDEMARK-CD0");
    text(&mut w, 23, 4, "1.0");
    text(&mut w, 27, 20, "TIDEMARK DVD-ROM");
    w[49] = 0x0f00; // DMA, LBA, IORDY
    w[53] = 0x0007;
    w[62] = 0x0007;
    w[63] = 0x0007;
    w[64] = 0x0003;
    w[65] = 0x00b4;
    w[66] = 0x00b4;
    w[67] = 0x012c;
    w[68] = 0x00b4;
    w[76] = 0x0002; // SATA 1.5 Gb/s
    w[80] = 0x00f0; // ATA/ATAPI-4 to 7
    w[82] = 0x4014; // the packet feature set, NOP
    w[83] = 0x4000;
    w[84] = 0x4000;
    w[85] = 0x4014;
    w[86] = 0x0000;
    w[87] = 0x4000;
    w[88] = 0x203f; // UDMA 0-5, mode 5 selected
    w.iter().flat_map(|x| x.to_le_bytes()).collect()
}

#[cfg(test)]
mod tests;
