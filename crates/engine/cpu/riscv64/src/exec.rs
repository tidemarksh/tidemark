//! The executing backend: [`Ops`] performed at once on an [`ArchState`] and the guest memory. This is the reference
//! meaning of the integer instructions.
//!
//! A failed memory access is recorded in `exc`; from then on the instruction has no further effect (no register is
//! written, no store done), and the caller delivers the exception with the state before the instruction (every
//! instruction does its one access before it writes a register).

use std::sync::atomic::{Ordering, fence};

use crate::arch::{ArchState, Reservation, level};
use crate::exc::{Exception, Fault, FaultKind};
use crate::mem::{Memory, as_store};
use crate::ops::{Amo, Bin, Cmp, Fence, Ops, Un, W};

pub struct Exec<'a, M: Memory + ?Sized> {
    pub st: &'a mut ArchState,
    pub mem: &'a mut M,
    /// the exception the instruction raised (a failed access, an instruction the state does not allow)
    pub exc: Option<Exception>,
    /// the instruction's bits as fetched (for an illegal instruction's `stval`)
    pub bits: u32,
}

impl<'a, M: Memory + ?Sized> Exec<'a, M> {
    pub fn new(st: &'a mut ArchState, mem: &'a mut M, bits: u32) -> Self {
        Exec {
            st,
            mem,
            exc: None,
            bits,
        }
    }

    fn fault(&mut self, f: Fault) {
        if self.exc.is_none() {
            self.exc = Some(Exception::from_fault(f));
        }
    }

    fn illegal(&mut self) {
        if self.exc.is_none() {
            self.exc = Some(Exception::illegal(self.bits));
        }
    }

    /// An atomic access must be naturally aligned (misaligned atomics are not done: Zama16b is not offered).
    fn misaligned(&mut self, addr: u64, size: u32, write: bool) -> bool {
        if addr & (size as u64 - 1) != 0 {
            self.fault(Fault {
                kind: FaultKind::Misaligned,
                va: addr,
                write,
                fetch: false,
            });
            return true;
        }
        false
    }
}

/// Sign-extend the low `bits` bits.
pub fn sext(v: u64, bits: u32) -> u64 {
    if bits >= 64 {
        return v;
    }
    (((v << (64 - bits)) as i64) >> (64 - bits)) as u64
}

fn clmul(a: u64, b: u64) -> u128 {
    let mut r = 0u128;
    for k in 0..64 {
        if b >> k & 1 != 0 {
            r ^= (a as u128) << k;
        }
    }
    r
}

pub fn bin_eval(op: Bin, w: W, a: u64, b: u64) -> u64 {
    match w {
        W::W64 => match op {
            Bin::Add => a.wrapping_add(b),
            Bin::Sub => a.wrapping_sub(b),
            Bin::Sll => a << (b & 63),
            Bin::Srl => a >> (b & 63),
            Bin::Sra => ((a as i64) >> (b & 63)) as u64,
            Bin::Rol => a.rotate_left((b & 63) as u32),
            Bin::Ror => a.rotate_right((b & 63) as u32),
            Bin::And => a & b,
            Bin::Or => a | b,
            Bin::Xor => a ^ b,
            Bin::Mul => a.wrapping_mul(b),
            Bin::MulH => ((a as i64 as i128 * b as i64 as i128) >> 64) as u64,
            Bin::MulHSU => ((a as i64 as i128).wrapping_mul(b as i128) >> 64) as u64,
            Bin::MulHU => ((a as u128 * b as u128) >> 64) as u64,
            Bin::Div => {
                if b == 0 {
                    u64::MAX
                } else {
                    (a as i64).wrapping_div(b as i64) as u64
                }
            }
            Bin::DivU => a.checked_div(b).unwrap_or(u64::MAX),
            Bin::Rem => {
                if b == 0 {
                    a
                } else {
                    (a as i64).wrapping_rem(b as i64) as u64
                }
            }
            Bin::RemU => {
                if b == 0 {
                    a
                } else {
                    a % b
                }
            }
            Bin::ClMul => clmul(a, b) as u64,
            Bin::ClMulH => (clmul(a, b) >> 64) as u64,
            Bin::ClMulR => (clmul(a, b) >> 63) as u64,
        },
        W::W32 => {
            let (x, y) = (a as u32, b as u32);
            let r: u32 = match op {
                Bin::Add => x.wrapping_add(y),
                Bin::Sub => x.wrapping_sub(y),
                Bin::Sll => x << (y & 31),
                Bin::Srl => x >> (y & 31),
                Bin::Sra => ((x as i32) >> (y & 31)) as u32,
                Bin::Rol => x.rotate_left(y & 31),
                Bin::Ror => x.rotate_right(y & 31),
                Bin::Mul => x.wrapping_mul(y),
                Bin::Div => {
                    if y == 0 {
                        u32::MAX
                    } else {
                        (x as i32).wrapping_div(y as i32) as u32
                    }
                }
                Bin::DivU => x.checked_div(y).unwrap_or(u32::MAX),
                Bin::Rem => {
                    if y == 0 {
                        x
                    } else {
                        (x as i32).wrapping_rem(y as i32) as u32
                    }
                }
                Bin::RemU => {
                    if y == 0 {
                        x
                    } else {
                        x % y
                    }
                }
                Bin::And => x & y,
                Bin::Or => x | y,
                Bin::Xor => x ^ y,
                // (no 32-bit forms)
                Bin::MulH | Bin::MulHSU | Bin::MulHU | Bin::ClMul | Bin::ClMulH | Bin::ClMulR => {
                    return bin_eval(op, W::W64, a, b);
                }
            };
            r as i32 as i64 as u64
        }
    }
}

pub fn un_eval(op: Un, w: W, a: u64) -> u64 {
    match (op, w) {
        (Un::Clz, W::W64) => a.leading_zeros() as u64,
        (Un::Clz, W::W32) => (a as u32).leading_zeros() as u64,
        (Un::Ctz, W::W64) => a.trailing_zeros() as u64,
        (Un::Ctz, W::W32) => (a as u32).trailing_zeros() as u64,
        (Un::Cpop, W::W64) => a.count_ones() as u64,
        (Un::Cpop, W::W32) => (a as u32).count_ones() as u64,
        (Un::OrcB, _) => {
            let mut r = 0;
            for k in 0..8 {
                if (a >> (8 * k)) & 0xff != 0 {
                    r |= 0xff << (8 * k);
                }
            }
            r
        }
        (Un::Rev8, _) => a.swap_bytes(),
    }
}

pub fn cmp_eval(op: Cmp, a: u64, b: u64) -> bool {
    match op {
        Cmp::Eq => a == b,
        Cmp::Ne => a != b,
        Cmp::Lt => (a as i64) < (b as i64),
        Cmp::Ge => (a as i64) >= (b as i64),
        Cmp::LtU => a < b,
        Cmp::GeU => a >= b,
    }
}

/// An AMO's new value from the old one (both of `size` bytes, the old one zero-extended) and the operand.
pub fn amo_eval(op: Amo, size: u32, old: u64, v: u64) -> u64 {
    let bits = 8 * size;
    let (so, sv) = (sext(old, bits) as i64, sext(v, bits) as i64);
    let mask = if size == 8 { u64::MAX } else { (1 << bits) - 1 };
    let (uo, uv) = (old & mask, v & mask);
    match op {
        Amo::Swap => v,
        Amo::Add => old.wrapping_add(v),
        Amo::Xor => old ^ v,
        Amo::And => old & v,
        Amo::Or => old | v,
        Amo::Min => so.min(sv) as u64,
        Amo::Max => so.max(sv) as u64,
        Amo::MinU => uo.min(uv),
        Amo::MaxU => uo.max(uv),
    }
}

/// The bits of `senvcfg`: CBIE (bits 5..4), CBCFE (bit 6), CBZE (bit 7).
mod envcfg {
    pub const CBIE: u64 = 3 << 4;
    pub const CBCFE: u64 = 1 << 6;
    pub const CBZE: u64 = 1 << 7;
}

impl<M: Memory + ?Sized> Ops for Exec<'_, M> {
    type V = u64;
    type B = bool;

    fn c(&mut self, v: u64) -> u64 {
        v
    }
    fn x(&mut self, r: u32) -> u64 {
        self.st.x[r as usize]
    }
    fn set_x(&mut self, r: u32, v: u64) {
        if self.exc.is_none() {
            self.st.x[r as usize] = v;
        }
    }
    fn bin(&mut self, op: Bin, w: W, a: u64, b: u64) -> u64 {
        bin_eval(op, w, a, b)
    }
    fn un(&mut self, op: Un, w: W, a: u64) -> u64 {
        un_eval(op, w, a)
    }
    fn sext(&mut self, a: u64, bits: u32) -> u64 {
        sext(a, bits)
    }
    fn cmp(&mut self, op: Cmp, a: u64, b: u64) -> bool {
        cmp_eval(op, a, b)
    }
    fn select(&mut self, c: bool, a: u64, b: u64) -> u64 {
        if c { a } else { b }
    }
    fn load(&mut self, addr: u64, size: u32, signed: bool) -> u64 {
        if self.exc.is_some() {
            return 0;
        }
        let mut b = [0u8; 8];
        if let Err(f) = self.mem.read(self.st, addr, &mut b[..size as usize]) {
            self.fault(f);
            return 0;
        }
        let v = u64::from_le_bytes(b);
        if signed { sext(v, 8 * size) } else { v }
    }
    fn store(&mut self, addr: u64, size: u32, v: u64) {
        if self.exc.is_some() {
            return;
        }
        if let Err(f) = self
            .mem
            .write(self.st, addr, &v.to_le_bytes()[..size as usize])
        {
            self.fault(f);
        }
    }
    fn load_reserved(&mut self, addr: u64, size: u32) -> u64 {
        if self.exc.is_some() || self.misaligned(addr, size, false) {
            return 0;
        }
        let mut b = [0u8; 8];
        if let Err(f) = self.mem.read(self.st, addr, &mut b[..size as usize]) {
            self.fault(f);
            return 0;
        }
        let v = u64::from_le_bytes(b);
        self.st.reservation = Some(Reservation {
            addr,
            size,
            value: v,
        });
        sext(v, 8 * size)
    }
    fn store_conditional(&mut self, addr: u64, size: u32, v: u64) -> u64 {
        if self.exc.is_some() {
            return 1;
        }
        // (an SC whose address is not the reservation's fails without an access, as QEMU's)
        let r = self.st.reservation.take();
        let Some(r) = r.filter(|r| r.addr == addr && r.size == size) else {
            return 1;
        };
        if self.misaligned(addr, size, true) {
            return 1;
        }
        let mask = if size == 8 {
            u64::MAX
        } else {
            (1 << (8 * size)) - 1
        };
        match self.mem.cas(self.st, addr, size, r.value, v & mask) {
            Ok(found) => (found != r.value) as u64,
            Err(f) => {
                self.fault(f);
                1
            }
        }
    }
    fn amo(&mut self, op: Amo, addr: u64, size: u32, v: u64) -> u64 {
        if self.exc.is_some() || self.misaligned(addr, size, true) {
            return 0;
        }
        match self
            .mem
            .amo(self.st, addr, size, &mut |old| amo_eval(op, size, old, v))
        {
            Ok(old) => sext(old, 8 * size),
            Err(f) => {
                self.fault(as_store(f));
                0
            }
        }
    }
    fn cas(&mut self, addr: u64, size: u32, expected: u64, new: u64) -> u64 {
        if self.exc.is_some() || self.misaligned(addr, size, true) {
            return 0;
        }
        let mask = if size == 8 {
            u64::MAX
        } else {
            (1 << (8 * size)) - 1
        };
        match self
            .mem
            .cas(self.st, addr, size, expected & mask, new & mask)
        {
            Ok(old) => sext(old, 8 * size),
            Err(f) => {
                self.fault(as_store(f));
                0
            }
        }
    }
    fn zero_block(&mut self, addr: u64) {
        if self.exc.is_some() {
            return;
        }
        if self.st.level == level::U && self.st.csr.senvcfg & envcfg::CBZE == 0 {
            self.illegal();
            return;
        }
        if let Err(f) = self.mem.write(self.st, addr & !63, &[0u8; 64]) {
            self.fault(f);
        }
    }
    fn manage_block(&mut self, addr: u64) {
        if self.exc.is_some() {
            return;
        }
        let op = (self.bits >> 20) & 3;
        if self.st.level == level::U {
            let allowed = match op {
                // CBO.INVAL: CBIE 00 illegal, 01 a flush, 11 an invalidation
                0 => self.st.csr.senvcfg & envcfg::CBIE != 0,
                _ => self.st.csr.senvcfg & envcfg::CBCFE != 0,
            };
            if !allowed {
                self.illegal();
                return;
            }
        }
        // (nothing is cached; the block must be reachable, and a fault is the store's)
        let mut b = [0u8; 1];
        if let Err(f) = self.mem.read(self.st, addr & !63, &mut b) {
            self.fault(as_store(f));
        }
    }
    fn fence(&mut self, _f: Fence) {
        fence(Ordering::SeqCst);
    }
}
