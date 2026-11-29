//! Guest memory by linear address, as the instruction semantics use it.

use crate::arch::ArchState;
use crate::effect::{Access, Exception};
use crate::paging::{self, PagingMode};
use crate::platform::Platform;
use tm_memory::PhysMem;

/// Memory at linear addresses, with paging and privilege applied. An engine implements this over whatever it
/// caches; [`WalkMem`] is the definition (every access walks the paging structures).
///
/// `supervisor`: an implicit supervisor access (descriptor tables, TSS, the stack of an interrupt delivered to
/// ring 0), made with supervisor rights whatever the current privilege level.
///
/// An access that faults has no effect: a write that crosses into a page it may not write changes nothing.
pub trait LinearMem {
    fn read(
        &mut self,
        st: &ArchState,
        va: u64,
        out: &mut [u8],
        supervisor: bool,
    ) -> Result<(), Exception>;
    fn write(
        &mut self,
        st: &ArchState,
        va: u64,
        data: &[u8],
        supervisor: bool,
    ) -> Result<(), Exception>;
    /// The read of a read-modify-write instruction: checked (and the pages marked) as a write, as hardware does.
    fn read_for_write(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Exception>;
    /// The store of a LOCK-prefixed read-modify-write instruction: the `size` bytes at `va` become `new` if they
    /// still are `old` (what the instruction read), atomically with respect to the other processors. `Ok(false)`:
    /// another processor changed them; the instruction is executed again.
    fn compare_exchange(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<bool, Exception> {
        // (one processor: nobody can come between)
        let mut b = [0u8; 8];
        self.read_for_write(st, va, &mut b[..size as usize])?;
        let _ = old;
        self.write(st, va, &new.to_le_bytes()[..size as usize], false)?;
        Ok(true)
    }
    /// The 16 bytes at `va` (16-byte aligned) become `new` if they still are `old`, atomically with respect to the other
    /// processors' 16-byte compare-and-swaps (CMPXCHG16B). `Ok(false)`: they are not `old`.
    fn compare_exchange_16(
        &mut self,
        st: &ArchState,
        va: u64,
        old: u128,
        new: u128,
    ) -> Result<bool, Exception> {
        // (one processor: nobody can come between)
        let mut b = [0u8; 16];
        self.read_for_write(st, va, &mut b)?;
        if u128::from_le_bytes(b) != old {
            return Ok(false);
        }
        self.write(st, va, &new.to_le_bytes(), false)?;
        Ok(true)
    }
    /// Check one access of `len` bytes without performing it.
    fn probe(
        &mut self,
        st: &ArchState,
        va: u64,
        len: u64,
        access: Access,
        supervisor: bool,
    ) -> Result<(), Exception>;
    /// Fetch up to 15 instruction bytes at `va`; fewer when the next page is not executable. A fault on the first
    /// byte is the error.
    fn fetch(&mut self, st: &ArchState, va: u64, out: &mut [u8; 15]) -> Result<usize, Exception>;
    /// The machine, for the instructions that reach it directly (port I/O, CPUID, MSRs, the TSC).
    fn platform(&mut self) -> &mut dyn Platform;
}

/// The definition of linear memory: nothing cached, every access walks.
pub struct WalkMem<'a> {
    pub mem: &'a PhysMem,
    pub platform: &'a mut dyn Platform,
}

impl<'a> WalkMem<'a> {
    /// The physical address of each page-bounded piece of `va..va + len`, in order.
    fn pieces(
        &mut self,
        st: &ArchState,
        va: u64,
        len: u64,
        access: Access,
        supervisor: bool,
    ) -> Result<[(u64, u64); 2], Exception> {
        debug_assert!(len <= 4096);
        let mode = PagingMode::of(st);
        let user = st.cpl() == 3 && !supervisor;
        let first = (4096 - (va & 0xfff)).min(len);
        let l = paging::walk(&mode, self.mem, va, access, user)?;
        let mut r = [(l.page | (va & 0xfff), first), (0, 0)];
        if first < len {
            let va2 = va.wrapping_add(first);
            let l2 = paging::walk(&mode, self.mem, va2, access, user)?;
            r[1] = (l2.page, len - first);
        }
        Ok(r)
    }

    fn read_phys(&mut self, pa: u64, out: &mut [u8]) {
        if self.mem.read(pa, out).is_ok() {
            return;
        }
        // device memory: in the largest naturally aligned units
        let mut k = 0;
        while k < out.len() {
            let a = pa + k as u64;
            let n = [8usize, 4, 2, 1]
                .into_iter()
                .find(|n| a % *n as u64 == 0 && k + n <= out.len())
                .unwrap();
            let v = self.platform.mmio_read(a, n as u32);
            out[k..k + n].copy_from_slice(&v.to_le_bytes()[..n]);
            k += n;
        }
    }

    fn write_phys(&mut self, pa: u64, data: &[u8]) {
        if self.mem.write(pa, data).is_ok() {
            return;
        }
        let mut k = 0;
        while k < data.len() {
            let a = pa + k as u64;
            let n = [8usize, 4, 2, 1]
                .into_iter()
                .find(|n| a % *n as u64 == 0 && k + n <= data.len())
                .unwrap();
            let mut b = [0u8; 8];
            b[..n].copy_from_slice(&data[k..k + n]);
            self.platform.mmio_write(a, n as u32, u64::from_le_bytes(b));
            k += n;
        }
    }

    fn read_as(
        &mut self,
        st: &ArchState,
        va: u64,
        out: &mut [u8],
        access: Access,
        supervisor: bool,
    ) -> Result<(), Exception> {
        let ps = self.pieces(st, va, out.len() as u64, access, supervisor)?;
        let n0 = ps[0].1 as usize;
        self.read_phys(ps[0].0, &mut out[..n0]);
        if ps[1].1 != 0 {
            self.read_phys(ps[1].0, &mut out[n0..]);
        }
        Ok(())
    }
}

impl<'a> LinearMem for WalkMem<'a> {
    fn read(
        &mut self,
        st: &ArchState,
        va: u64,
        out: &mut [u8],
        supervisor: bool,
    ) -> Result<(), Exception> {
        self.read_as(st, va, out, Access::Read, supervisor)
    }
    fn write(
        &mut self,
        st: &ArchState,
        va: u64,
        data: &[u8],
        supervisor: bool,
    ) -> Result<(), Exception> {
        let ps = self.pieces(st, va, data.len() as u64, Access::Write, supervisor)?;
        let n0 = ps[0].1 as usize;
        self.write_phys(ps[0].0, &data[..n0]);
        if ps[1].1 != 0 {
            self.write_phys(ps[1].0, &data[n0..]);
        }
        Ok(())
    }
    fn read_for_write(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Exception> {
        self.read_as(st, va, out, Access::Write, false)
    }
    fn compare_exchange(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<bool, Exception> {
        let ps = self.pieces(st, va, size as u64, Access::Write, false)?;
        if ps[1].1 == 0 {
            if let Ok(done) = self.mem.compare_exchange(ps[0].0, size, old, new) {
                return Ok(done);
            }
        }
        // across two pages, or a device: no atomicity to be had
        let n0 = ps[0].1 as usize;
        let data = new.to_le_bytes();
        self.write_phys(ps[0].0, &data[..n0]);
        if ps[1].1 != 0 {
            self.write_phys(ps[1].0, &data[n0..size as usize]);
        }
        Ok(true)
    }
    fn compare_exchange_16(
        &mut self,
        st: &ArchState,
        va: u64,
        old: u128,
        new: u128,
    ) -> Result<bool, Exception> {
        // (aligned: one page)
        let ps = self.pieces(st, va, 16, Access::Write, false)?;
        if let Ok(done) = self.mem.compare_exchange_16(ps[0].0, old, new) {
            return Ok(done);
        }
        // a device: no atomicity to be had
        let mut b = [0u8; 16];
        self.read_phys(ps[0].0, &mut b);
        if u128::from_le_bytes(b) != old {
            return Ok(false);
        }
        self.write_phys(ps[0].0, &new.to_le_bytes());
        Ok(true)
    }
    fn probe(
        &mut self,
        st: &ArchState,
        va: u64,
        len: u64,
        access: Access,
        supervisor: bool,
    ) -> Result<(), Exception> {
        self.pieces(st, va, len, access, supervisor).map(|_| ())
    }
    fn fetch(&mut self, st: &ArchState, va: u64, out: &mut [u8; 15]) -> Result<usize, Exception> {
        let mode = PagingMode::of(st);
        let user = st.cpl() == 3;
        let first = ((4096 - (va & 0xfff)) as usize).min(15);
        let l = paging::walk(&mode, self.mem, va, Access::Execute, user)?;
        self.read_phys(l.page | (va & 0xfff), &mut out[..first]);
        if first < 15 {
            match paging::walk(
                &mode,
                self.mem,
                va.wrapping_add(first as u64),
                Access::Execute,
                user,
            ) {
                Ok(l2) => self.read_phys(l2.page, &mut out[first..]),
                Err(_) => return Ok(first),
            }
        }
        Ok(15)
    }
    fn platform(&mut self) -> &mut dyn Platform {
        self.platform
    }
}
