//! The interrupt controller: GICv3 (the GIC Architecture Specification, IHI 0069) with one security state and
//! affinity routing, without an ITS (no LPIs, no MSIs): the distributor (shared peripheral interrupts), a
//! redistributor per processor (its software-generated and private peripheral interrupts), and the CPU interface's
//! system registers (ICC_*). Five bits of priority, as QEMU's emulation has.

use tm_cpu_aarch64::platform::SysReg;

/// SGIs, PPIs, and 64 shared peripheral interrupts.
pub const NUM_IRQS: u32 = 96;
const PRIO_MASK: u8 = 0xf8;
/// The ID of no interrupt.
pub const SPURIOUS: u32 = 1023;

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
struct Irq {
    enabled: bool,
    /// the pending latch (an edge, or set by software)
    latched: bool,
    active: bool,
    /// the input line (level-sensitive interrupts are pending while it is high)
    level: bool,
    priority: u8,
    group1: bool,
    edge: bool,
    /// IROUTER: the target's affinity, or any processor (IRM)
    route: u64,
}

impl Irq {
    fn pending(&self) -> bool {
        self.latched || (!self.edge && self.level)
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct CpuIf {
    pmr: u8,
    bpr1: u8,
    bpr0: u8,
    grpen1: bool,
    grpen0: bool,
    eoimode: bool,
    /// interrupts acknowledged and not priority-dropped: (priority, ID)
    running: Vec<(u8, u32)>,
    /// GICR_WAKER.ProcessorSleep
    asleep: bool,
}

impl Default for CpuIf {
    fn default() -> CpuIf {
        CpuIf {
            pmr: 0,
            bpr1: 3,
            bpr0: 2,
            grpen1: false,
            grpen0: false,
            eoimode: false,
            running: Vec::new(),
            asleep: true,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct Gic {
    ctlr: u32,
    spis: Vec<Irq>,
    /// per processor: its SGIs and PPIs
    private: Vec<[Irq; 32]>,
    cpu: Vec<CpuIf>,
    /// per processor: its affinity (MPIDR_EL1's Aff3..Aff0 as Aff3:Aff2:Aff1:Aff0)
    aff: Vec<u64>,
}

/// The ICC_* registers.
mod icc {
    use tm_cpu_aarch64::platform::SysReg;
    const fn r(crn: u32, crm: u32, op2: u32) -> SysReg {
        SysReg::new(3, 0, crn, crm, op2)
    }
    pub const PMR: SysReg = r(4, 6, 0);
    pub const IAR0: SysReg = r(12, 8, 0);
    pub const EOIR0: SysReg = r(12, 8, 1);
    pub const HPPIR0: SysReg = r(12, 8, 2);
    pub const BPR0: SysReg = r(12, 8, 3);
    pub const DIR: SysReg = r(12, 11, 1);
    pub const RPR: SysReg = r(12, 11, 3);
    pub const SGI1R: SysReg = r(12, 11, 5);
    pub const ASGI1R: SysReg = r(12, 11, 6);
    pub const SGI0R: SysReg = r(12, 11, 7);
    pub const IAR1: SysReg = r(12, 12, 0);
    pub const EOIR1: SysReg = r(12, 12, 1);
    pub const HPPIR1: SysReg = r(12, 12, 2);
    pub const BPR1: SysReg = r(12, 12, 3);
    pub const CTLR: SysReg = r(12, 12, 4);
    pub const SRE: SysReg = r(12, 12, 5);
    pub const IGRPEN0: SysReg = r(12, 12, 6);
    pub const IGRPEN1: SysReg = r(12, 12, 7);
}

/// An affinity from MPIDR_EL1's fields to the Aff3:Aff2:Aff1:Aff0 form of IROUTER and GICR_TYPER.
fn aff_of(mpidr: u64) -> u64 {
    (mpidr & 0xff_ffff) | ((mpidr >> 32 & 0xff) << 24)
}

impl Gic {
    pub fn new(mpidrs: &[u64]) -> Gic {
        let mut private = vec![[Irq::default(); 32]; mpidrs.len()];
        for p in private.iter_mut() {
            for (k, irq) in p.iter_mut().enumerate() {
                // SGIs are edge-triggered, PPIs level-sensitive here (the timers)
                irq.edge = k < 16;
            }
        }
        Gic {
            ctlr: 0,
            spis: vec![Irq::default(); (NUM_IRQS - 32) as usize],
            private,
            cpu: vec![CpuIf::default(); mpidrs.len()],
            aff: mpidrs.iter().map(|m| aff_of(*m)).collect(),
        }
    }

    fn irq(&mut self, cpu: usize, id: u32) -> Option<&mut Irq> {
        if id < 32 {
            Some(&mut self.private[cpu][id as usize])
        } else if id < NUM_IRQS {
            Some(&mut self.spis[(id - 32) as usize])
        } else {
            None
        }
    }

    /// A line about interrupt `id` and processor `cpu`'s interface, for debugging.
    pub fn describe(&self, cpu: usize, id: u32) -> String {
        let irq = if id < 32 {
            self.private[cpu][id as usize]
        } else {
            self.spis[(id - 32) as usize]
        };
        let c = &self.cpu[cpu];
        format!(
            "irq {id}: {irq:?}; ctlr {:#x}; cpu {cpu}: pmr {:#x} bpr1 {} grpen1 {} running {:?}; highest {:?}",
            self.ctlr,
            c.pmr,
            c.bpr1,
            c.grpen1,
            c.running,
            self.highest(cpu, true)
        )
    }

    /// The input line of shared peripheral interrupt `n` (ID 32 + n).
    pub fn set_spi(&mut self, n: u32, level: bool) {
        if let Some(irq) = self.spis.get_mut(n as usize) {
            if irq.edge && level && !irq.level {
                irq.latched = true;
            }
            irq.level = level;
        }
    }

    /// The input line of processor `cpu`'s private peripheral interrupt `id` (16..31).
    pub fn set_ppi(&mut self, cpu: usize, id: u32, level: bool) {
        let irq = &mut self.private[cpu][id as usize];
        if irq.edge && level && !irq.level {
            irq.latched = true;
        }
        irq.level = level;
    }

    /// Whether a shared interrupt goes to processor `cpu` (to the processor of its route; "any" to the first).
    fn routed(&self, irq: &Irq, cpu: usize) -> bool {
        if irq.route >> 31 & 1 != 0 {
            cpu == 0
        } else {
            irq.route & 0xff_ffff_ffff == self.aff[cpu]
        }
    }

    /// The highest-priority pending interrupt of the group for `cpu`, enabled at the distributor: (ID, priority).
    fn highest(&self, cpu: usize, group1: bool) -> Option<(u32, u8)> {
        let grp_on = if group1 {
            self.ctlr & 2 != 0
        } else {
            self.ctlr & 1 != 0
        };
        if !grp_on {
            return None;
        }
        let mut best: Option<(u32, u8)> = None;
        let mut consider = |id: u32, irq: &Irq| {
            if irq.enabled
                && irq.pending()
                && !irq.active
                && irq.group1 == group1
                && best.is_none_or(|b| irq.priority < b.1)
            {
                best = Some((id, irq.priority));
            }
        };
        for (k, irq) in self.private[cpu].iter().enumerate() {
            consider(k as u32, irq);
        }
        for (k, irq) in self.spis.iter().enumerate() {
            if self.routed(irq, cpu) {
                consider(32 + k as u32, irq);
            }
        }
        best
    }

    fn running_priority(&self, cpu: usize) -> u8 {
        self.cpu[cpu]
            .running
            .iter()
            .map(|r| r.0)
            .min()
            .unwrap_or(0xff)
    }

    /// Whether `cpu`'s interrupt line of the group (IRQ: group 1, FIQ: group 0) is asserted.
    pub fn signal(&self, cpu: usize, group1: bool) -> bool {
        let c = &self.cpu[cpu];
        let on = if group1 { c.grpen1 } else { c.grpen0 };
        if !on {
            return false;
        }
        let Some((_, prio)) = self.highest(cpu, group1) else {
            return false;
        };
        let bpr = if group1 { c.bpr1 } else { c.bpr0 + 1 };
        let mask = 0xffu8.checked_shl(bpr as u32).unwrap_or(0);
        prio < c.pmr && (prio & mask) < (self.running_priority(cpu) & mask)
    }

    fn acknowledge(&mut self, cpu: usize, group1: bool) -> u32 {
        if !self.signal(cpu, group1) {
            return SPURIOUS;
        }
        let Some((id, prio)) = self.highest(cpu, group1) else {
            return SPURIOUS;
        };
        if let Some(irq) = self.irq(cpu, id) {
            irq.active = true;
            irq.latched = false;
        }
        self.cpu[cpu].running.push((prio, id));
        id
    }

    fn end_of_interrupt(&mut self, cpu: usize, id: u32) {
        let c = &mut self.cpu[cpu];
        if let Some(at) = c.running.iter().position(|r| r.1 == id) {
            c.running.remove(at);
        }
        if !c.eoimode {
            self.deactivate(cpu, id);
        }
    }

    fn deactivate(&mut self, cpu: usize, id: u32) {
        if let Some(irq) = self.irq(cpu, id) {
            irq.active = false;
        }
    }

    /// An SGI from `from` (ICC_SGI1R_EL1's form).
    fn sgi(&mut self, from: usize, v: u64) {
        let id = (v >> 24 & 0xf) as usize;
        let targets = v & 0xffff;
        let aff1 = v >> 16 & 0xff;
        let aff2 = v >> 32 & 0xff;
        let aff3 = v >> 48 & 0xff;
        let rs = v >> 44 & 0xf;
        let all_others = v >> 40 & 1 != 0;
        for cpu in 0..self.cpu.len() {
            let a = self.aff[cpu];
            let hit = if all_others {
                cpu != from
            } else {
                let aff0 = a & 0xff;
                (a >> 8 & 0xff) == aff1
                    && (a >> 16 & 0xff) == aff2
                    && (a >> 24 & 0xff) == aff3
                    && aff0 >> 4 == rs
                    && targets >> (aff0 & 0xf) & 1 != 0
            };
            if hit {
                self.private[cpu][id].latched = true;
            }
        }
    }

    pub fn sysreg_read(&mut self, cpu: usize, reg: SysReg) -> Option<u64> {
        let c = &self.cpu[cpu];
        Some(match reg {
            icc::PMR => c.pmr as u64,
            icc::BPR1 => c.bpr1 as u64,
            icc::BPR0 => c.bpr0 as u64,
            icc::IGRPEN1 => c.grpen1 as u64,
            icc::IGRPEN0 => c.grpen0 as u64,
            // PRIbits 4 (five bits), IDbits 0 (16-bit IDs), A3V; EOImode
            icc::CTLR => (4 << 8) | (1 << 15) | ((c.eoimode as u64) << 1),
            // SRE, DFB, DIB: the system register interface only
            icc::SRE => 0b111,
            icc::RPR => self.running_priority(cpu) as u64,
            icc::IAR1 => self.acknowledge(cpu, true) as u64,
            icc::IAR0 => self.acknowledge(cpu, false) as u64,
            icc::HPPIR1 => self.highest(cpu, true).map_or(SPURIOUS, |h| h.0) as u64,
            icc::HPPIR0 => self.highest(cpu, false).map_or(SPURIOUS, |h| h.0) as u64,
            // the active priority registers (ICC_AP0Rn, ICC_AP1Rn): kept by the running list
            r if r.crn() == 12 && ((r.crm() == 8 && r.op2() >= 4) || r.crm() == 9) => 0,
            _ => return None,
        })
    }

    pub fn sysreg_write(&mut self, cpu: usize, reg: SysReg, v: u64) -> Option<()> {
        let c = &mut self.cpu[cpu];
        match reg {
            icc::PMR => c.pmr = v as u8 & PRIO_MASK,
            icc::BPR1 => c.bpr1 = (v as u8 & 7).max(3),
            icc::BPR0 => c.bpr0 = (v as u8 & 7).max(2),
            icc::IGRPEN1 => c.grpen1 = v & 1 != 0,
            icc::IGRPEN0 => c.grpen0 = v & 1 != 0,
            icc::CTLR => c.eoimode = v >> 1 & 1 != 0,
            icc::SRE => {}
            icc::EOIR1 | icc::EOIR0 => self.end_of_interrupt(cpu, v as u32 & 0xffffff),
            icc::DIR => self.deactivate(cpu, v as u32 & 0xffffff),
            icc::SGI1R | icc::ASGI1R | icc::SGI0R => self.sgi(cpu, v),
            r if r.op0() == 3
                && r.op1() == 0
                && r.crn() == 12
                && (r.crm() == 8 || r.crm() == 9) => {}
            _ => return None,
        }
        Some(())
    }

    /// A bit-per-interrupt register: `bit` (IGROUPR, ISENABLER, ...) of 32 interrupts from `first`.
    fn bits_read(irqs: &[Irq], first: usize, f: impl Fn(&Irq) -> bool) -> u64 {
        let mut v = 0u64;
        for k in 0..32 {
            if let Some(irq) = irqs.get(first + k)
                && f(irq)
            {
                v |= 1 << k;
            }
        }
        v
    }

    fn bits_write(irqs: &mut [Irq], first: usize, v: u64, f: impl Fn(&mut Irq)) {
        for k in 0..32 {
            if v >> k & 1 != 0
                && let Some(irq) = irqs.get_mut(first + k)
            {
                f(irq);
            }
        }
    }

    /// The registers shared by the distributor (for SPIs) and the redistributor's SGI frame (for SGIs and PPIs):
    /// `irqs` with the first one's ID `base`.
    fn irq_regs_read(irqs: &[Irq], base: u32, off: u64, size: u32) -> Option<u64> {
        let idx =
            |stride_bits: u64, start: u64| ((off - start) * 8 / stride_bits) as i64 - base as i64;
        Some(match off {
            0x080..=0x0fc => Self::bits_read(irqs, idx(1, 0x080).max(0) as usize, |i| i.group1),
            0x100..=0x17c | 0x180..=0x1fc => {
                let s = if off < 0x180 { 0x100 } else { 0x180 };
                Self::bits_read(irqs, idx(1, s).max(0) as usize, |i| i.enabled)
            }
            0x200..=0x27c | 0x280..=0x2fc => {
                let s = if off < 0x280 { 0x200 } else { 0x280 };
                Self::bits_read(irqs, idx(1, s).max(0) as usize, |i| i.pending())
            }
            0x300..=0x37c | 0x380..=0x3fc => {
                let s = if off < 0x380 { 0x300 } else { 0x380 };
                Self::bits_read(irqs, idx(1, s).max(0) as usize, |i| i.active)
            }
            0x400..=0x7fb => {
                let first = (off - 0x400) as i64 - base as i64;
                let mut v = 0u64;
                for k in 0..size as i64 {
                    if let Some(irq) = usize::try_from(first + k).ok().and_then(|i| irqs.get(i)) {
                        v |= (irq.priority as u64) << (8 * k);
                    }
                }
                v
            }
            0xc00..=0xcfc => {
                let first = ((off - 0xc00) * 4) as i64 - base as i64;
                let mut v = 0u64;
                for k in 0..16 {
                    if let Some(irq) = usize::try_from(first + k).ok().and_then(|i| irqs.get(i))
                        && irq.edge
                    {
                        v |= 2 << (2 * k);
                    }
                }
                v
            }
            0xd00..=0xd7c => 0,
            _ => return None,
        })
    }

    fn irq_regs_write(
        irqs: &mut [Irq],
        base: u32,
        off: u64,
        size: u32,
        v: u64,
        sgi_cfg_fixed: bool,
    ) -> bool {
        let first = |start: u64| (((off - start) * 8) as i64 - base as i64).max(0) as usize;
        match off {
            0x080..=0x0fc => {
                let f = first(0x080);
                for k in 0..32 {
                    if let Some(irq) = irqs.get_mut(f + k) {
                        irq.group1 = v >> k & 1 != 0;
                    }
                }
            }
            0x100..=0x17c => Self::bits_write(irqs, first(0x100), v, |i| i.enabled = true),
            0x180..=0x1fc => Self::bits_write(irqs, first(0x180), v, |i| i.enabled = false),
            0x200..=0x27c => Self::bits_write(irqs, first(0x200), v, |i| i.latched = true),
            0x280..=0x2fc => Self::bits_write(irqs, first(0x280), v, |i| i.latched = false),
            0x300..=0x37c => Self::bits_write(irqs, first(0x300), v, |i| i.active = true),
            0x380..=0x3fc => Self::bits_write(irqs, first(0x380), v, |i| i.active = false),
            0x400..=0x7fb => {
                let f = (off - 0x400) as i64 - base as i64;
                for k in 0..size as i64 {
                    if let Some(irq) = usize::try_from(f + k).ok().and_then(|i| irqs.get_mut(i)) {
                        irq.priority = (v >> (8 * k)) as u8 & PRIO_MASK;
                    }
                }
            }
            0xc00..=0xcfc => {
                let f = ((off - 0xc00) * 4) as i64 - base as i64;
                for k in 0..16 {
                    if let Some(irq) = usize::try_from(f + k).ok().and_then(|i| irqs.get_mut(i)) {
                        let id = f + k + base as i64;
                        // (SGIs are always edge-triggered)
                        if !(sgi_cfg_fixed && id < 16) {
                            irq.edge = v >> (2 * k + 1) & 1 != 0;
                        }
                    }
                }
            }
            0xd00..=0xd7c | 0xe00..=0xeff => {}
            _ => return false,
        }
        true
    }

    /// The distributor's registers (64 KiB at its base).
    pub fn dist_read(&mut self, off: u64, size: u32) -> u64 {
        match off {
            // DS (one security state), ARE_NS, the group enables
            0x0000 => (self.ctlr | (1 << 6) | (1 << 4)) as u64,
            // ITLinesNumber, IDbits 9 (10 bits of ID)
            0x0004 => ((NUM_IRQS / 32 - 1) | (9 << 19)) as u64,
            0x0008 => 0x0300_043b,
            0x000c | 0x0010 => 0,
            0x6000..=0x7fd8 => {
                let id = (off - 0x6000) / 8;
                let irq = self
                    .spis
                    .get((id as usize).wrapping_sub(32))
                    .map_or(0, |i| i.route);
                if off % 8 == 4 && size == 4 {
                    irq >> 32
                } else {
                    irq
                }
            }
            // PIDR2: GICv3
            0xffe8 => 0x3b,
            0xffd0..=0xfffc => 0,
            // (the registers of IDs below 32 are the redistributors' with affinity routing)
            _ if (0x080..0x0d00).contains(&off) && Self::is_private_range(off) => 0,
            _ => Self::irq_regs_read(&self.spis, 32, off, size).unwrap_or(0),
        }
    }

    /// Whether a distributor register offset names only IDs below 32 (RAZ/WI with affinity routing).
    fn is_private_range(off: u64) -> bool {
        matches!(
            off,
            0x080 | 0x100 | 0x180 | 0x200 | 0x280 | 0x300 | 0x380 | 0x400..=0x41f | 0xc00 | 0xc04
        )
    }

    pub fn dist_write(&mut self, off: u64, size: u32, v: u64) {
        match off {
            0x0000 => self.ctlr = v as u32 & 0b11,
            0x6000..=0x7fd8 => {
                let id = ((off - 0x6000) / 8) as usize;
                if let Some(irq) = self.spis.get_mut(id.wrapping_sub(32)) {
                    if size == 8 || off.is_multiple_of(8) && size == 4 {
                        irq.route = if size == 8 {
                            v
                        } else {
                            (irq.route & !0xffff_ffff) | v
                        };
                    } else {
                        irq.route = (irq.route & 0xffff_ffff) | (v << 32);
                    }
                }
            }
            _ if Self::is_private_range(off) => {}
            _ => {
                Self::irq_regs_write(&mut self.spis, 32, off, size, v, false);
            }
        }
    }

    /// Processor `cpu`'s redistributor (128 KiB: the RD frame, then the SGI frame). `last`: the last one.
    pub fn redist_read(&mut self, cpu: usize, off: u64, size: u32, last: bool) -> u64 {
        if off >= 0x10000 {
            return Self::irq_regs_read(&self.private[cpu], 0, off - 0x10000, size).unwrap_or(0);
        }
        let typer = (self.aff[cpu] << 32) | ((cpu as u64) << 8) | ((last as u64) << 4);
        match off {
            0x0000 => 0,
            0x0004 => 0x0300_043b,
            0x0008 => {
                if size == 8 {
                    typer
                } else {
                    typer & 0xffff_ffff
                }
            }
            0x000c => typer >> 32,
            0x0014 => {
                let s = self.cpu[cpu].asleep as u64;
                (s << 1) | (s << 2)
            }
            0xffe8 => 0x3b,
            _ => 0,
        }
    }

    pub fn redist_write(&mut self, cpu: usize, off: u64, size: u32, v: u64) {
        if off >= 0x10000 {
            Self::irq_regs_write(&mut self.private[cpu], 0, off - 0x10000, size, v, true);
            return;
        }
        if off == 0x0014 {
            self.cpu[cpu].asleep = v >> 1 & 1 != 0;
        }
    }
}
