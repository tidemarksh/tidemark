//! Guest memory by virtual address, as the instruction semantics use it.

use crate::arch::ArchState;
use crate::exc::{Fault, FaultKind};
use crate::platform::{CallOutcome, Platform};

/// Memory by virtual address: the implementation translates (`satp`, the level, SUM and MXR) and checks permissions.
/// Accesses need not be aligned (Zicclsm); one that crosses a page is translated page by page.
pub trait Memory {
    fn read(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Fault>;
    fn write(&mut self, st: &ArchState, va: u64, data: &[u8]) -> Result<(), Fault>;
    /// The 16-bit parcel of code at `va` (2-byte aligned).
    fn fetch16(&mut self, st: &ArchState, va: u64) -> Result<u16, Fault>;
    /// The instruction at `va`: its bits and its length (2 or 4). A 4-byte instruction may cross into another page,
    /// whose fault is reported at its first address.
    fn fetch(&mut self, st: &ArchState, va: u64) -> Result<(u32, u32), Fault> {
        let lo = self.fetch16(st, va)?;
        if crate::rvc::length(lo) == 2 {
            return Ok((lo as u32, 2));
        }
        let hi = self.fetch16(st, va.wrapping_add(2))?;
        Ok((lo as u32 | (hi as u32) << 16, 4))
    }
    /// The store of an SC or an AMOCAS: the `size` bytes at `va` (aligned) become `new` if they are `old`,
    /// atomically with respect to the other processors. What they were (the store was done if that is `old`). Faults
    /// as a store.
    fn cas(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<u64, Fault> {
        // (one processor: nobody can come between)
        let n = size as usize;
        let mut b = [0u8; 8];
        self.read(st, va, &mut b[..n]).map_err(as_store)?;
        let v = u64::from_le_bytes(b);
        if v == old {
            self.write(st, va, &new.to_le_bytes()[..n])?;
        }
        Ok(v)
    }
    /// AMOCAS.Q's store: the 16 bytes at `va` (aligned) become `new` if they are `old`, atomically with respect
    /// to the other processors' 16-byte compare-and-swaps. What they were. Faults as a store.
    fn cas16(&mut self, st: &ArchState, va: u64, old: u128, new: u128) -> Result<u128, Fault> {
        let mut b = [0u8; 16];
        self.read(st, va, &mut b).map_err(as_store)?;
        let v = u128::from_le_bytes(b);
        if v == old {
            self.write(st, va, &new.to_le_bytes())?;
        }
        Ok(v)
    }
    /// An AMO: the `size` bytes at `va` (aligned) become `f` of what they were, atomically with respect to the
    /// other processors. What they were. Faults as a store.
    fn amo(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        f: &mut dyn FnMut(u64) -> u64,
    ) -> Result<u64, Fault> {
        let n = size as usize;
        let mut b = [0u8; 8];
        self.read(st, va, &mut b[..n]).map_err(as_store)?;
        loop {
            let old = u64::from_le_bytes(b);
            let mask = if n == 8 { u64::MAX } else { (1 << (8 * n)) - 1 };
            let found = self.cas(st, va, size, old, f(old) & mask)?;
            if found == old {
                return Ok(old);
            }
            b = found.to_le_bytes();
        }
    }
    /// The machine, for the instructions that reach it directly (the CSRs it provides, SBI, interrupts).
    fn platform(&mut self) -> &mut dyn Platform;
    /// The physical memory behind the translation, when there is one.
    fn phys(&self) -> Option<&tm_memory::PhysMem> {
        None
    }
}

/// The fault of an access made for a store (an AMO's read): reported as the store's.
pub fn as_store(f: Fault) -> Fault {
    Fault { write: true, ..f }
}

/// A machine with nothing in it (tests): no device, no CSR of its own, no SBI, no interrupt.
#[derive(Default)]
pub struct NoPlatform;

impl Platform for NoPlatform {
    fn mmio_read(&mut self, _addr: u64, _size: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _addr: u64, _size: u32, _value: u64) {}
    fn csr_read(&mut self, _csr: u16) -> Option<u64> {
        None
    }
    fn csr_write(&mut self, _csr: u16, _value: u64) -> Option<()> {
        None
    }
    fn sbi(&mut self, a: &mut [u64; 8]) -> CallOutcome {
        // SBI_ERR_NOT_SUPPORTED
        a[0] = -2i64 as u64;
        CallOutcome::Done
    }
    fn interrupts(&mut self) -> u64 {
        0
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
                kind: FaultKind::Page,
                va,
                write,
                fetch,
            })
        }
    }
}

impl Memory for FlatMem {
    fn read(&mut self, _st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Fault> {
        let o = self.range(va, out.len(), false, false)?;
        out.copy_from_slice(&self.bytes[o..o + out.len()]);
        Ok(())
    }
    fn write(&mut self, _st: &ArchState, va: u64, data: &[u8]) -> Result<(), Fault> {
        let o = self.range(va, data.len(), true, false)?;
        self.bytes[o..o + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn fetch16(&mut self, _st: &ArchState, va: u64) -> Result<u16, Fault> {
        let o = self.range(va, 2, false, true)?;
        Ok(u16::from_le_bytes([self.bytes[o], self.bytes[o + 1]]))
    }
    fn platform(&mut self) -> &mut dyn Platform {
        &mut self.platform
    }
}
