//! Guest memory by virtual address, as the instruction semantics use it.

use crate::arch::ArchState;
use crate::exc::Fault;
use crate::platform::{Call, CallOutcome, Platform, SysReg};

/// How an access is checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Priv {
    /// at the processor's exception level
    Current,
    /// as EL0 whatever the level (LDTR, STTR, and their kin)
    Unprivileged,
}

/// Memory by virtual address: the implementation translates (the MMU, when it is on) and checks permissions.
pub trait Memory {
    fn read(&mut self, st: &ArchState, va: u64, out: &mut [u8], p: Priv) -> Result<(), Fault>;
    fn write(&mut self, st: &ArchState, va: u64, data: &[u8], p: Priv) -> Result<(), Fault>;
    /// The instruction at `va` (4-byte aligned).
    fn fetch(&mut self, st: &ArchState, va: u64) -> Result<u32, Fault>;
    /// The store of a store exclusive or an atomic: the `size` bytes at `va` become `new` if they still are `old`,
    /// atomically with respect to the other processors. `Ok(false)`: they are not.
    fn compare_exchange(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u128,
        new: u128,
        p: Priv,
    ) -> Result<bool, Fault> {
        // (one processor: nobody can come between)
        let n = size as usize;
        let mut b = [0u8; 16];
        self.read(st, va, &mut b[..n], p)?;
        if u128::from_le_bytes(b) != old {
            return Ok(false);
        }
        self.write(st, va, &new.to_le_bytes()[..n], p)?;
        Ok(true)
    }
    /// The machine, for the instructions that reach it directly (system registers it provides, HVC and SMC,
    /// interrupts).
    fn platform(&mut self) -> &mut dyn Platform;
    /// The physical memory behind the translation, when there is one (AT walks it).
    fn phys(&self) -> Option<&tm_memory::PhysMem> {
        None
    }
}

/// A machine with nothing in it (tests): no device, no register of its own, no firmware call, no interrupt.
#[derive(Default)]
pub struct NoPlatform;

impl Platform for NoPlatform {
    fn mmio_read(&mut self, _addr: u64, _size: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _addr: u64, _size: u32, _value: u64) {}
    fn sysreg_read(&mut self, _reg: SysReg) -> Option<u64> {
        None
    }
    fn sysreg_write(&mut self, _reg: SysReg, _value: u64) -> Option<()> {
        None
    }
    fn call(&mut self, _kind: Call, _imm: u16, _x: &mut [u64; 31]) -> CallOutcome {
        CallOutcome::Undefined
    }
    fn irq_pending(&mut self) -> bool {
        false
    }
    fn fiq_pending(&mut self) -> bool {
        false
    }
}

/// Flat memory for tests: `base..base + bytes.len()` holds `bytes`; everything else faults.
pub struct FlatMem {
    pub base: u64,
    pub bytes: Vec<u8>,
    pub platform: NoPlatform,
}

impl FlatMem {
    fn range(&self, va: u64, len: usize, write: bool, fetch: bool) -> Result<usize, Fault> {
        let off = va.wrapping_sub(self.base);
        if off
            .checked_add(len as u64)
            .is_some_and(|end| end <= self.bytes.len() as u64)
        {
            Ok(off as usize)
        } else {
            Err(Fault {
                kind: crate::exc::FaultKind::Translation(0),
                va,
                write,
                fetch,
            })
        }
    }
}

impl Memory for FlatMem {
    fn read(&mut self, _st: &ArchState, va: u64, out: &mut [u8], _p: Priv) -> Result<(), Fault> {
        let o = self.range(va, out.len(), false, false)?;
        out.copy_from_slice(&self.bytes[o..o + out.len()]);
        Ok(())
    }
    fn write(&mut self, _st: &ArchState, va: u64, data: &[u8], _p: Priv) -> Result<(), Fault> {
        let o = self.range(va, data.len(), true, false)?;
        self.bytes[o..o + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn fetch(&mut self, _st: &ArchState, va: u64) -> Result<u32, Fault> {
        let o = self.range(va, 4, false, true)?;
        Ok(u32::from_le_bytes(self.bytes[o..o + 4].try_into().unwrap()))
    }
    fn platform(&mut self) -> &mut dyn Platform {
        &mut self.platform
    }
}
