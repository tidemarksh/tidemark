//! The generic timer: the counter's frequency, each processor's physical and virtual timers, and the system
//! registers the machine provides (the timers', the counter's).

use tm_isa_aarch64::platform::SysReg;

use super::*;

/// The generic timer's counter frequency (QEMU's).
pub const CNTFRQ: u64 = 62_500_000;

/// One processor's generic timer: the physical and virtual timers (CNTVOFF is zero: both count the same).
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Timer {
    pub v_ctl: u64,
    pub v_cval: u64,
    pub p_ctl: u64,
    pub p_cval: u64,
}

impl Timer {
    fn fires(ctl: u64, cval: u64, count: u64) -> bool {
        ctl & 1 != 0 && ctl & 2 == 0 && count >= cval
    }
}

impl Virt {
    /// The counter (CNTPCT, CNTVCT).
    pub fn count(&self) -> u64 {
        let ns = self.now().saturating_sub(self.boot_ns);
        (ns as u128 * CNTFRQ as u128 / 1_000_000_000) as u64
    }

    /// The timers' lines of processor `k` as they stand now.
    pub(crate) fn update_timer(&mut self, k: usize) {
        let c = self.count();
        let t = self.timers[k];
        self.gic
            .set_ppi(k, irq::TIMER_VIRT, Timer::fires(t.v_ctl, t.v_cval, c));
        self.gic
            .set_ppi(k, irq::TIMER_PHYS, Timer::fires(t.p_ctl, t.p_cval, c));
    }

    /// When processor `k`'s next timer fires (nanoseconds of the machine's clock), if one is armed and not due yet.
    pub fn next_timer_ns(&self, k: usize) -> Option<u64> {
        let t = self.timers[k];
        let c = self.count();
        let at = |ctl: u64, cval: u64| (ctl & 3 == 1 && cval > c).then_some(cval);
        let cval = [at(t.v_ctl, t.v_cval), at(t.p_ctl, t.p_cval)]
            .into_iter()
            .flatten()
            .min()?;
        let ns = (cval as u128 * 1_000_000_000 / CNTFRQ as u128).min(u64::MAX as u128) as u64;
        Some(self.boot_ns.saturating_add(ns))
    }

    /// A system register the machine provides, for processor `k`: the timer's and the GIC CPU interface's.
    pub fn sysreg_read(&mut self, k: usize, reg: SysReg) -> Option<u64> {
        if reg.op0() == 3 && reg.op1() == 3 && reg.crn() == 14 {
            let c = self.count();
            let t = &self.timers[k];
            let status = |ctl: u64, cval: u64| ctl & 3 | if c >= cval { 4 } else { 0 };
            return Some(match (reg.crm(), reg.op2()) {
                (0, 0) => CNTFRQ,
                (0, 1) | (0, 2) => c,
                (2, 0) => t.p_cval.wrapping_sub(c) as u32 as i32 as i64 as u64 & 0xffff_ffff,
                (2, 1) => status(t.p_ctl, t.p_cval),
                (2, 2) => t.p_cval,
                (3, 0) => t.v_cval.wrapping_sub(c) as u32 as u64,
                (3, 1) => status(t.v_ctl, t.v_cval),
                (3, 2) => t.v_cval,
                _ => return None,
            });
        }
        self.update_timer(k);
        self.update_devices();
        // (acknowledging an interrupt changes the lines)
        self.dirty = true;
        self.gic.sysreg_read(k, reg)
    }

    pub fn sysreg_write(&mut self, k: usize, reg: SysReg, v: u64) -> Option<()> {
        self.dirty = true;
        if reg.op0() == 3 && reg.op1() == 3 && reg.crn() == 14 {
            let c = self.count();
            let t = &mut self.timers[k];
            match (reg.crm(), reg.op2()) {
                (2, 0) => t.p_cval = c.wrapping_add(v as u32 as i32 as i64 as u64),
                (2, 1) => t.p_ctl = v & 3,
                (2, 2) => t.p_cval = v,
                (3, 0) => t.v_cval = c.wrapping_add(v as u32 as i32 as i64 as u64),
                (3, 1) => t.v_ctl = v & 3,
                (3, 2) => t.v_cval = v,
                _ => return None,
            }
            self.woken |= 1 << k;
            return Some(());
        }
        let r = self.gic.sysreg_write(k, reg, v);
        // (an SGI may be for others)
        self.woken = u64::MAX >> (64 - self.mpidr.len());
        r
    }
}
