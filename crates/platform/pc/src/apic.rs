//! Interrupt controllers: the local APICs (xAPIC) and the I/O APIC.

use crate::cpuid::{CRYSTAL_HZ, TSC_HZ};

pub const LAPIC_BASE: u64 = 0xfee0_0000;
pub const IOAPIC_BASE: u64 = 0xfec0_0000;

// ------------------------------------------------------------------------------------------------------------
// local APIC (xAPIC)

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Lapic {
    pub id: u32,
    pub base_msr: u64,
    pub tpr: u32,
    ldr: u32,
    dfr: u32,
    svr: u32,
    irr: [u32; 8],
    isr: [u32; 8],
    tmr: [u32; 8],
    esr: u32,
    icr_lo: u32,
    icr_hi: u32,
    /// LVT: CMCI, timer, thermal, performance, LINT0, LINT1, error
    lvt: [u32; 7],
    timer_init: u32,
    timer_div: u32,
    /// count-down timer: when it reaches zero (ns), and its period for the periodic mode
    timer_expiry: Option<u64>,
    timer_period: u64,
    pub tsc_deadline: u64,
    /// vectors of level-triggered interrupts that got their EOI (for the I/O APIC)
    pub eoi_level: Vec<u8>,
    /// ICR writes waiting to be routed to their destinations (Lapics::route)
    pub out: Vec<(u32, u32)>,
    /// (threads) the guest time (ns) at which this LAPIC's timer needs attention, from the last device poll
    /// (u64::MAX: none)
    pub next_ns: u64,
    /// An INIT arrived that the processor has not taken yet (it then waits for a startup IPI).
    pub init: bool,
    /// The vector of a startup IPI the processor has not taken yet.
    pub sipi: Option<u8>,
}

const LVT_TIMER: usize = 1;
const LVT_MASK: u32 = 1 << 16;

fn bit(a: &[u32; 8], v: u8) -> bool {
    a[(v >> 5) as usize] & (1 << (v & 31)) != 0
}
fn set(a: &mut [u32; 8], v: u8) {
    a[(v >> 5) as usize] |= 1 << (v & 31);
}
fn clr(a: &mut [u32; 8], v: u8) {
    a[(v >> 5) as usize] &= !(1 << (v & 31));
}
fn highest(a: &[u32; 8]) -> Option<u8> {
    for k in (0..8).rev() {
        if a[k] != 0 {
            return Some((k as u32 * 32 + 31 - a[k].leading_zeros()) as u8);
        }
    }
    None
}

impl Lapic {
    pub fn new(id: u32) -> Lapic {
        Lapic {
            id,
            base_msr: LAPIC_BASE | (1 << 11) | (1 << 8),
            tpr: 0,
            ldr: 0,
            dfr: 0xffff_ffff,
            svr: 0xff,
            irr: [0; 8],
            isr: [0; 8],
            tmr: [0; 8],
            esr: 0,
            icr_lo: 0,
            icr_hi: 0,
            lvt: [LVT_MASK; 7],
            timer_init: 0,
            timer_div: 0,
            timer_expiry: None,
            timer_period: 0,
            tsc_deadline: 0,
            eoi_level: Vec::new(),
            out: Vec::new(),
            next_ns: 0,
            init: false,
            sipi: None,
        }
    }
    /// an application processor's LAPIC (IA32_APIC_BASE without the BSP bit)
    pub fn new_ap(id: u32) -> Lapic {
        let mut l = Lapic::new(id);
        l.base_msr &= !(1 << 8);
        l
    }
    /// The interrupt of the 8259s reaches this processor: its local APIC is off (globally disabled), or LINT0 is
    /// unmasked in ExtINT mode (the virtual wire).
    pub fn accepts_extint(&self) -> bool {
        let lint0 = self.lvt[4];
        self.base_msr & (1 << 11) == 0
            || (self.svr & 0x100 != 0 && lint0 & LVT_MASK == 0 && (lint0 >> 8) & 7 == 7)
    }
    /// whether this LAPIC is a destination of `dest` (physical: the APIC ID or 0xff; logical: the flat LDR mask)
    pub fn matches(&self, dest: u32, logical: bool) -> bool {
        if logical {
            (self.ldr >> 24) & dest != 0
        } else {
            dest == 0xff || dest == self.id
        }
    }
    fn enabled(&self) -> bool {
        self.base_msr & (1 << 11) != 0 && self.svr & 0x100 != 0
    }
    fn ppr(&self) -> u32 {
        let isrv = highest(&self.isr).map(|v| v as u32).unwrap_or(0);
        if (self.tpr & 0xf0) >= (isrv & 0xf0) {
            self.tpr & 0xff
        } else {
            isrv & 0xf0
        }
    }
    pub fn pending(&self) -> Option<u8> {
        if !self.enabled() {
            return None;
        }
        let v = highest(&self.irr)?;
        if (v as u32 & 0xf0) > (self.ppr() & 0xf0) {
            Some(v)
        } else {
            None
        }
    }
    pub fn ack(&mut self, v: u8) {
        clr(&mut self.irr, v);
        set(&mut self.isr, v);
    }
    /// an interrupt arrives (from the timer, the I/O APIC, an MSI, an IPI)
    pub fn raise(&mut self, v: u8, level: bool) {
        if v < 16 {
            self.esr |= 1 << 6;
            return;
        }
        set(&mut self.irr, v);
        if level {
            set(&mut self.tmr, v);
        } else {
            clr(&mut self.tmr, v);
        }
    }
    fn eoi(&mut self) {
        if let Some(v) = highest(&self.isr) {
            clr(&mut self.isr, v);
            if bit(&self.tmr, v) {
                self.eoi_level.push(v);
            }
        }
    }
    fn divisor(&self) -> u64 {
        let b = (self.timer_div & 3) | ((self.timer_div >> 1) & 4);
        if b == 7 { 1 } else { 2u64 << b }
    }
    /// ns per timer tick (the timer counts the crystal clock divided by the divide configuration)
    fn tick_ns(&self) -> f64 {
        self.divisor() as f64 * 1e9 / CRYSTAL_HZ as f64
    }
    fn timer_mode(&self) -> u32 {
        (self.lvt[LVT_TIMER] >> 17) & 3
    }

    pub fn read(&mut self, off: u32, now: u64) -> u32 {
        match off {
            0x20 => self.id << 24,
            0x30 => 0x0005_0014,
            0x80 => self.tpr,
            0x90 => 0,
            0xa0 => self.ppr(),
            0xd0 => self.ldr,
            0xe0 => self.dfr,
            0xf0 => self.svr,
            0x100..=0x170 => self.isr[((off - 0x100) >> 4) as usize],
            0x180..=0x1f0 => self.tmr[((off - 0x180) >> 4) as usize],
            0x200..=0x270 => self.irr[((off - 0x200) >> 4) as usize],
            0x280 => self.esr,
            0x2f0 => self.lvt[0],
            0x300 => self.icr_lo & !(1 << 12),
            0x310 => self.icr_hi,
            0x320..=0x370 => self.lvt[((off - 0x320) >> 4) as usize + 1],
            0x380 => self.timer_init,
            0x390 => match self.timer_expiry {
                Some(e) if self.timer_mode() != 2 && e > now => {
                    ((e - now) as f64 / self.tick_ns()).min(u32::MAX as f64) as u32
                }
                _ => 0,
            },
            0x3e0 => self.timer_div,
            _ => 0,
        }
    }
    pub fn write(&mut self, off: u32, v: u32, now: u64) {
        match off {
            0x20 => self.id = v >> 24,
            0x80 => self.tpr = v & 0xff,
            0xb0 => self.eoi(),
            0xd0 => self.ldr = v & 0xff00_0000,
            0xe0 => self.dfr = v | 0x0fff_ffff,
            0xf0 => self.svr = v & 0x13ff,
            0x280 => self.esr = 0,
            0x2f0 => self.lvt[0] = v,
            0x300 => {
                self.icr_lo = v;
                self.ipi();
            }
            0x310 => self.icr_hi = v,
            0x320..=0x370 => {
                let k = ((off - 0x320) >> 4) as usize + 1;
                let old_mode = self.timer_mode();
                self.lvt[k] = v;
                if k == LVT_TIMER && self.timer_mode() != old_mode {
                    // switching between the count-down and the TSC-deadline modes disarms the timer
                    self.timer_expiry = None;
                    self.tsc_deadline = 0;
                }
            }
            0x380 => {
                self.timer_init = v;
                if self.timer_mode() == 2 {
                    return;
                }
                if v == 0 {
                    self.timer_expiry = None;
                    return;
                }
                let p = (v as f64 * self.tick_ns()) as u64;
                self.timer_period = p.max(1);
                self.timer_expiry = Some(now + self.timer_period);
            }
            0x3e0 => self.timer_div = v & 0xb,
            _ => {}
        }
    }
    /// the ICR was written: the IPI goes to its destinations when the machine routes it (Lapics::route)
    fn ipi(&mut self) {
        self.out.push((self.icr_lo, self.icr_hi));
    }
    pub fn set_deadline(&mut self, tsc: u64) {
        self.tsc_deadline = tsc;
    }
    /// fire the timer if it is due; returns the next time it needs attention (ns)
    pub fn poll_timer(&mut self, now: u64, tsc_now: u64) -> Option<u64> {
        let lvt = self.lvt[LVT_TIMER];
        let vec = lvt as u8;
        let masked = lvt & LVT_MASK != 0;
        match self.timer_mode() {
            2 => {
                if self.tsc_deadline == 0 {
                    return None;
                }
                if tsc_now >= self.tsc_deadline {
                    self.tsc_deadline = 0;
                    if !masked {
                        self.raise(vec, false);
                    }
                    return None;
                }
                let dt = (self.tsc_deadline - tsc_now) as u128 * 1_000_000_000 / TSC_HZ as u128;
                Some(now + dt as u64)
            }
            mode => {
                let e = self.timer_expiry?;
                if now < e {
                    return Some(e);
                }
                if !masked {
                    self.raise(vec, false);
                }
                if mode == 1 {
                    // periodic: the next period after now
                    let n = (now - e) / self.timer_period + 1;
                    let ne = e + n * self.timer_period;
                    self.timer_expiry = Some(ne);
                    Some(ne)
                } else {
                    self.timer_expiry = None;
                    None
                }
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------------------
// The LAPICs of all vCPUs: the running vCPU's is `cur`; interrupts are routed by destination

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Lapics {
    pub v: Vec<Lapic>,
    /// the vCPU whose instructions run now (its LAPIC is the one at LAPIC_BASE, in CR8 and the APIC MSRs)
    pub cur: usize,
    /// vCPUs that got an interrupt or NMI since the machine last looked (bit per vCPU: wake from HLT)
    pub woken: u64,
}

/// The vectors whose bit is set in a 256-bit register (IRR, ISR).
fn vectors(r: &[u32; 8]) -> Vec<u32> {
    (0..256u32)
        .filter(|v| r[*v as usize / 32] >> (v % 32) & 1 != 0)
        .collect()
}

impl Lapic {
    /// The local APIC as it stands, for diagnosis: pending and in-service vectors, the task priority, the timer.
    pub fn describe(&self) -> String {
        format!(
            "lapic {}: irr {:x?} isr {:x?} tpr {:#x} svr {:#x} timer lvt {:#x} init {} div {:#x} expiry {:?} \
             deadline {} next {} init/sipi {}/{:?}",
            self.id,
            vectors(&self.irr),
            vectors(&self.isr),
            self.tpr,
            self.svr,
            self.lvt[LVT_TIMER],
            self.timer_init,
            self.timer_div,
            self.timer_expiry,
            self.tsc_deadline,
            self.next_ns,
            self.init,
            self.sipi
        )
    }
}

impl Lapics {
    pub fn new(n: usize) -> Lapics {
        let v = (0..n)
            .map(|k| {
                if k == 0 {
                    Lapic::new(0)
                } else {
                    Lapic::new_ap(k as u32)
                }
            })
            .collect();
        Lapics {
            v,
            cur: 0,
            woken: 0,
        }
    }
    fn hit(&mut self, k: usize, mode: u32, vector: u8, level: bool) {
        match mode {
            // (NMIs, by IPI or MSI, are not modelled yet)
            4 => return,
            5 => {
                // INIT: the local APIC is reset (its ID and base kept), the processor will wait for a startup IPI
                let l = &mut self.v[k];
                let (id, base) = (l.id, l.base_msr);
                *l = Lapic::new(id);
                l.base_msr = base;
                l.init = true;
            }
            6 => {
                if self.v[k].sipi.is_none() {
                    self.v[k].sipi = Some(vector);
                }
            }
            _ => self.v[k].raise(vector, level),
        }
        self.woken |= 1 << k;
    }
    #[inline]
    pub fn cur(&mut self) -> &mut Lapic {
        &mut self.v[self.cur]
    }
    /// an interrupt for `dest` (fixed: every match; lowest priority: the first match; NMI: every match)
    pub fn deliver(&mut self, dest: u32, logical: bool, mode: u32, vector: u8, level: bool) {
        for k in 0..self.v.len() {
            if !self.v[k].matches(dest, logical) {
                continue;
            }
            self.hit(k, mode, vector, level);
            if mode == 1 {
                break;
            }
        }
    }
    /// an MSI write (address 0xFEExxxxx: destination ID bits 12-19, logical bit 2; data: vector, delivery mode)
    pub fn msi(&mut self, addr: u32, data: u32) {
        if addr & 0xfff0_0000 != 0xfee0_0000 {
            return;
        }
        self.deliver(
            (addr >> 12) & 0xff,
            addr & 4 != 0,
            (data >> 8) & 7,
            data as u8,
            false,
        );
    }
    /// route the IPIs the running vCPU's ICR writes asked for (fixed, lowest priority, NMI, INIT, startup)
    pub fn route(&mut self) {
        let from = self.cur;
        for (lo, hi) in std::mem::take(&mut self.v[from].out) {
            let mode = (lo >> 8) & 7;
            if !matches!(mode, 0 | 1 | 4 | 5 | 6) {
                continue;
            }
            // an INIT level de-assert (level 0, level-triggered) has no effect on these processors
            if mode == 5 && lo & (1 << 14) == 0 && lo & (1 << 15) != 0 {
                continue;
            }
            let (vector, logical, dest) = (lo as u8, lo & (1 << 11) != 0, hi >> 24);
            match (lo >> 18) & 3 {
                1 => self.hit(from, mode, vector, false),
                s @ (2 | 3) => {
                    for k in 0..self.v.len() {
                        if s == 3 && k == from {
                            continue;
                        }
                        self.hit(k, mode, vector, false);
                    }
                }
                _ => self.deliver(dest, logical, mode, vector, false),
            }
        }
    }
}

// ------------------------------------------------------------------------------------------------------------
// I/O APIC

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Ioapic {
    sel: u32,
    id: u32,
    rte: [u64; 24],
    line: [bool; 24],
}

impl Ioapic {
    /// The pins that are unmasked or high, for diagnosis: (pin, line, entry).
    pub fn describe(&self) -> String {
        let mut s = String::from("ioapic:");
        for (k, (rte, line)) in self.rte.iter().zip(self.line).enumerate() {
            if rte & (1 << 16) == 0 || line {
                s += &format!(
                    " [pin {k} line {line} vector {:#x} {} remote-irr {} dest {}{}]",
                    rte & 0xff,
                    if rte & (1 << 15) != 0 {
                        "level"
                    } else {
                        "edge"
                    },
                    rte >> 14 & 1,
                    rte >> 56,
                    if rte & (1 << 16) != 0 { " masked" } else { "" }
                );
            }
        }
        s
    }

    pub fn new() -> Ioapic {
        Ioapic {
            sel: 0,
            id: 1,
            rte: [1 << 16; 24],
            line: [false; 24],
        }
    }
    pub fn id(&self) -> u32 {
        self.id
    }
    pub fn read(&mut self, off: u64) -> u32 {
        match off {
            0x00 => self.sel,
            0x10 => match self.sel {
                0 => self.id << 24,
                1 => (23 << 16) | 0x20,
                2 => self.id << 24,
                r @ 0x10..=0x3f => {
                    let n = ((r - 0x10) / 2) as usize;
                    let v = self.rte[n];
                    if r & 1 == 0 {
                        v as u32
                    } else {
                        (v >> 32) as u32
                    }
                }
                _ => 0,
            },
            _ => 0,
        }
    }
    pub fn write(&mut self, off: u64, v: u32, lapic: &mut Lapics) {
        match off {
            0x00 => self.sel = v & 0xff,
            0x10 => match self.sel {
                0 => self.id = (v >> 24) & 0xf,
                r @ 0x10..=0x3f => {
                    let n = ((r - 0x10) / 2) as usize;
                    let old = self.rte[n];
                    // delivery status (12) and remote IRR (14) are read-only
                    let ro = old & ((1 << 12) | (1 << 14));
                    self.rte[n] = if r & 1 == 0 {
                        (old & !0xffff_ffff) | (v as u64 & !((1 << 12) | (1 << 14))) | ro
                    } else {
                        (old & 0xffff_ffff) | ((v as u64) << 32)
                    };
                    self.service(n, lapic);
                }
                _ => {}
            },
            0x40 => self.eoi(v as u8, lapic),
            _ => {}
        }
    }
    fn deliver(&mut self, n: usize, lapic: &mut Lapics) {
        let r = self.rte[n];
        let level = r & (1 << 15) != 0;
        // destination: bits 56-63, logical mode bit 11; fixed and lowest-priority delivery
        lapic.deliver(
            (r >> 56) as u32,
            r & (1 << 11) != 0,
            (r >> 8) as u32 & 7,
            r as u8,
            level,
        );
        if level {
            self.rte[n] |= 1 << 14;
        }
    }
    /// level-triggered lines that are high and not waiting for an EOI are delivered (again)
    fn service(&mut self, n: usize, lapic: &mut Lapics) {
        let r = self.rte[n];
        if r & (1 << 16) == 0 && r & (1 << 15) != 0 && self.line[n] && r & (1 << 14) == 0 {
            self.deliver(n, lapic);
        }
    }
    pub fn set_line(&mut self, n: usize, high: bool, lapic: &mut Lapics) {
        let was = self.line[n];
        self.line[n] = high;
        let r = self.rte[n];
        if r & (1 << 16) != 0 {
            return;
        }
        if r & (1 << 15) == 0 {
            if high && !was {
                self.deliver(n, lapic);
            }
        } else {
            self.service(n, lapic);
        }
    }
    pub fn eoi(&mut self, v: u8, lapic: &mut Lapics) {
        for n in 0..24 {
            if self.rte[n] as u8 == v && self.rte[n] & (1 << 15) != 0 {
                self.rte[n] &= !(1 << 14);
                self.service(n, lapic);
            }
        }
    }
}

impl Default for Ioapic {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod init_sipi_tests {
    use super::*;

    /// INIT, then a startup IPI, as a firmware sends them to wake another processor: the target's local APIC is
    /// reset and holds the startup vector until the processor takes it.
    #[test]
    fn init_then_startup_ipi_reach_the_target() {
        let mut l = Lapics::new(2);
        l.v[1].tpr = 0x20;
        l.cur = 0;
        let send = |l: &mut Lapics, lo: u32, dest: u32| {
            l.cur().write(0x310, dest << 24, 0);
            l.cur().write(0x300, lo, 0);
            l.route();
        };
        // INIT, level assert, to APIC ID 1
        send(&mut l, 0x0000_4500, 1);
        assert!(
            l.v[1].init && l.v[1].tpr == 0,
            "INIT resets the target's local APIC"
        );
        assert_eq!(l.woken, 2);
        // INIT level de-assert: nothing
        l.v[1].init = false;
        send(&mut l, 0x0000_8500, 1);
        assert!(!l.v[1].init);
        // startup, vector 0x9f; a second one before the processor took the first is dropped
        send(&mut l, 0x0000_469f, 1);
        send(&mut l, 0x0000_4610, 1);
        assert_eq!(l.v[1].sipi, Some(0x9f));
        assert_eq!((l.v[0].init, l.v[0].sipi), (false, None));
    }
}
