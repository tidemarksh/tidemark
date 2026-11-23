//! The executing backend: [`Ops`] performed at once on an [`ArchState`] and the guest memory. This is the reference
//! meaning of the integer instructions.
//!
//! A memory access that fails is recorded in `fault`; from then on the instruction has no further effect (no
//! register is written, no store done), and the caller delivers the exception with the state before the
//! instruction (registers written before the fault are a concern of the semantics, which do every access an
//! instruction may fault on before they write a register).

use std::sync::atomic::{Ordering, fence};

use crate::arch::{ArchState, nzcv};
use crate::exc::{Exception, Fault, FaultKind, ec};
use crate::mem::{Memory, Priv};
use crate::ops::{Barrier, Bin, Cmp, Ops, Un, W};

pub struct Exec<'a, M: Memory + ?Sized> {
    pub st: &'a mut ArchState,
    pub mem: &'a mut M,
    /// the exception the instruction raised (a failed access, a misaligned stack pointer)
    pub exc: Option<Exception>,
}

impl<'a, M: Memory + ?Sized> Exec<'a, M> {
    pub fn new(st: &'a mut ArchState, mem: &'a mut M) -> Self {
        Exec { st, mem, exc: None }
    }

    fn fault(&mut self, f: Fault) {
        if self.exc.is_none() {
            self.exc = Some(Exception::from_fault(f, self.st.pstate.el));
        }
    }

    /// An alignment fault for an access that must be aligned, or for any misaligned access when SCTLR_EL1.A is set.
    fn misaligned(&mut self, addr: u64, size: u32, aligned: bool, write: bool) -> bool {
        let strict = aligned || self.st.sys.sctlr_el1 & (1 << 1) != 0;
        if strict && addr & (size as u64 - 1) != 0 {
            self.fault(Fault {
                kind: FaultKind::Alignment,
                va: addr,
                write,
                fetch: false,
            });
            return true;
        }
        false
    }
}

/// The condition code `cc` on the flags `f` (NZCV as bits 31..28).
pub fn cond_holds(cc: u32, f: u32) -> bool {
    let n = f & nzcv::N != 0;
    let z = f & nzcv::Z != 0;
    let c = f & nzcv::C != 0;
    let v = f & nzcv::V != 0;
    let r = match cc >> 1 {
        0 => z,
        1 => c,
        2 => n,
        3 => v,
        4 => c && !z,
        5 => n == v,
        6 => n == v && !z,
        _ => true,
    };
    // (AL and NV both mean always)
    if cc & 1 != 0 && cc != 0b1111 { !r } else { r }
}

pub fn bin_eval(op: Bin, w: W, a: u64, b: u64) -> u64 {
    let bits = w.bits();
    let m = w.mask();
    let (a, b) = (a & m, b & m);
    let r = match op {
        Bin::Add => a.wrapping_add(b),
        Bin::Sub => a.wrapping_sub(b),
        Bin::And => a & b,
        Bin::Orr => a | b,
        Bin::Eor => a ^ b,
        Bin::Lsl => a << (b % bits as u64),
        Bin::Lsr => a >> (b % bits as u64),
        Bin::Asr => {
            let s = (b % bits as u64) as u32;
            match w {
                W::W32 => ((a as u32 as i32) >> s) as u32 as u64,
                W::W64 => ((a as i64) >> s) as u64,
            }
        }
        Bin::Ror => {
            let s = (b % bits as u64) as u32;
            match w {
                W::W32 => (a as u32).rotate_right(s) as u64,
                W::W64 => a.rotate_right(s),
            }
        }
        Bin::Mul => a.wrapping_mul(b),
        Bin::UMulH => ((a as u128 * b as u128) >> 64) as u64,
        Bin::SMulH => ((a as i64 as i128 * b as i64 as i128) >> 64) as u64,
        Bin::UDiv => a.checked_div(b).unwrap_or(0),
        Bin::SDiv => {
            if b == 0 {
                0
            } else {
                match w {
                    W::W32 => (a as u32 as i32).wrapping_div(b as u32 as i32) as u32 as u64,
                    W::W64 => (a as i64).wrapping_div(b as i64) as u64,
                }
            }
        }
    };
    r & m
}

pub fn un_eval(op: Un, w: W, a: u64) -> u64 {
    match (op, w) {
        (Un::Clz, W::W32) => (a as u32).leading_zeros() as u64,
        (Un::Clz, W::W64) => a.leading_zeros() as u64,
        // the leading bits equal to the sign bit, not counting the sign bit
        (Un::Cls, W::W32) => {
            let x = a as u32;
            ((x ^ (x << 1)) | 1).leading_zeros() as u64
        }
        (Un::Cls, W::W64) => ((a ^ (a << 1)) | 1).leading_zeros() as u64,
        (Un::Rbit, W::W32) => (a as u32).reverse_bits() as u64,
        (Un::Rbit, W::W64) => a.reverse_bits(),
        (Un::Rev16, _) => {
            let r = ((a & 0x00ff_00ff_00ff_00ff) << 8) | ((a >> 8) & 0x00ff_00ff_00ff_00ff);
            r & w.mask()
        }
        (Un::Rev32, _) => {
            let lo = (a as u32).swap_bytes() as u64;
            let hi = ((a >> 32) as u32).swap_bytes() as u64;
            ((hi << 32) | lo) & w.mask()
        }
        (Un::Rev, W::W32) => (a as u32).swap_bytes() as u64,
        (Un::Rev, W::W64) => a.swap_bytes(),
    }
}

/// `a + b + carry_in` of width `w` and the NZCV it sets.
pub fn add_with_flags(w: W, a: u64, b: u64, carry_in: u64) -> (u64, u32) {
    let m = w.mask();
    let (a, b) = (a & m, b & m);
    let wide = a as u128 + b as u128 + (carry_in & 1) as u128;
    let r = (wide as u64) & m;
    let sign = 1u64 << (w.bits() - 1);
    let mut f = 0;
    if r & sign != 0 {
        f |= nzcv::N;
    }
    if r == 0 {
        f |= nzcv::Z;
    }
    if wide >> w.bits() != 0 {
        f |= nzcv::C;
    }
    // signed overflow: the operands have the same sign and the result another
    if (a ^ r) & (b ^ r) & sign != 0 {
        f |= nzcv::V;
    }
    (r, f)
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
    fn sp(&mut self) -> u64 {
        self.st.sp()
    }
    fn set_sp(&mut self, v: u64) {
        if self.exc.is_none() {
            self.st.set_sp(v);
        }
    }
    fn sp_base(&mut self) -> u64 {
        let sp = self.st.sp();
        // SCTLR_EL1.SA (EL1) and SA0 (EL0)
        let check = if self.st.pstate.el == 0 {
            1 << 4
        } else {
            1 << 3
        };
        if self.st.sys.sctlr_el1 & check != 0 && sp & 15 != 0 && self.exc.is_none() {
            self.exc = Some(Exception {
                ec: ec::SP_ALIGN,
                iss: 0,
                far: None,
            });
        }
        sp
    }

    fn bin(&mut self, op: Bin, w: W, a: u64, b: u64) -> u64 {
        bin_eval(op, w, a, b)
    }
    fn un(&mut self, op: Un, w: W, a: u64) -> u64 {
        un_eval(op, w, a)
    }
    fn sext(&mut self, a: u64, bits: u32) -> u64 {
        let s = 64 - bits;
        (((a << s) as i64) >> s) as u64
    }
    fn cmp(&mut self, op: Cmp, a: u64, b: u64) -> bool {
        match op {
            Cmp::Eq => a == b,
            Cmp::Ne => a != b,
        }
    }
    fn select(&mut self, c: bool, a: u64, b: u64) -> u64 {
        if c { a } else { b }
    }

    fn cond(&mut self, cc: u32) -> bool {
        cond_holds(cc, self.st.pstate.nzcv)
    }
    fn nzcv(&mut self) -> u64 {
        self.st.pstate.nzcv as u64
    }
    fn set_nzcv(&mut self, v: u64) {
        if self.exc.is_none() {
            self.st.pstate.nzcv = v as u32 & 0xf000_0000;
        }
    }
    fn carry(&mut self) -> u64 {
        (self.st.pstate.nzcv >> 29) as u64 & 1
    }
    fn add_flags(&mut self, w: W, a: u64, b: u64, carry_in: u64) -> u64 {
        let (r, f) = add_with_flags(w, a, b, carry_in);
        if self.exc.is_none() {
            self.st.pstate.nzcv = f;
        }
        r
    }
    fn logic_flags(&mut self, w: W, r: u64) {
        let r = r & w.mask();
        let mut f = 0;
        if r >> (w.bits() - 1) & 1 != 0 {
            f |= nzcv::N;
        }
        if r == 0 {
            f |= nzcv::Z;
        }
        if self.exc.is_none() {
            self.st.pstate.nzcv = f;
        }
    }

    fn load(&mut self, addr: u64, size: u32, p: Priv, aligned: bool) -> u64 {
        if self.exc.is_some() || self.misaligned(addr, size, aligned, false) {
            return 0;
        }
        let mut b = [0u8; 8];
        match self.mem.read(self.st, addr, &mut b[..size as usize], p) {
            Ok(()) => u64::from_le_bytes(b),
            Err(f) => {
                self.fault(f);
                0
            }
        }
    }
    fn store(&mut self, addr: u64, size: u32, v: u64, p: Priv, aligned: bool) {
        if self.exc.is_some() || self.misaligned(addr, size, aligned, true) {
            return;
        }
        if let Err(f) = self
            .mem
            .write(self.st, addr, &v.to_le_bytes()[..size as usize], p)
        {
            self.fault(f);
        }
    }
    fn load_exclusive(&mut self, addr: u64, size: u32, pair: bool) -> (u64, u64) {
        if self.exc.is_some() || self.misaligned(addr, size, true, false) {
            return (0, 0);
        }
        let mut b = [0u8; 16];
        if let Err(f) = self
            .mem
            .read(self.st, addr, &mut b[..size as usize], Priv::Current)
        {
            self.fault(f);
            return (0, 0);
        }
        let value = u128::from_le_bytes(b);
        self.st.exclusive = Some(crate::arch::Exclusive { addr, size, value });
        if pair {
            let half = size * 8 / 2;
            let m = (1u128 << half) - 1;
            ((value & m) as u64, ((value >> half) & m) as u64)
        } else {
            (value as u64, 0)
        }
    }
    fn store_exclusive(&mut self, addr: u64, size: u32, pair: bool, lo: u64, hi: u64) -> u64 {
        if self.exc.is_some() || self.misaligned(addr, size, true, true) {
            return 1;
        }
        let new = if pair {
            let half = size * 8 / 2;
            let m = (1u128 << half) - 1;
            (lo as u128 & m) | ((hi as u128 & m) << half)
        } else {
            lo as u128
        };
        let monitor = self.st.exclusive.take();
        let Some(mon) = monitor.filter(|m| m.addr == addr && m.size == size) else {
            return 1;
        };
        match self
            .mem
            .compare_exchange(self.st, addr, size, mon.value, new, Priv::Current)
        {
            Ok(true) => 0,
            Ok(false) => 1,
            Err(f) => {
                self.fault(f);
                1
            }
        }
    }
    fn clear_exclusive(&mut self) {
        self.st.exclusive = None;
    }
    fn barrier(&mut self, _b: Barrier) {
        fence(Ordering::SeqCst);
    }
}
