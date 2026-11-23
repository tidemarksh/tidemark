//! The operation interface the integer instructions' meaning is written against (`sem`). A backend performs the
//! operations at once ([`crate::exec::Exec`], the reference meaning) or records them (a translating engine), as
//! with x86 (`tm_isa_x86_64::ops`).
//!
//! Values are 64 bits. A 32-bit operation ([`W::W32`]) reads the low 32 bits of its operands and gives a result
//! zero-extended to 64 bits, as an instruction that writes a W register does.

/// The width of an operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum W {
    W32,
    W64,
}

impl W {
    pub fn bits(self) -> u32 {
        match self {
            W::W32 => 32,
            W::W64 => 64,
        }
    }
    pub fn mask(self) -> u64 {
        match self {
            W::W32 => 0xffff_ffff,
            W::W64 => u64::MAX,
        }
    }
    pub fn of(sf: u32) -> W {
        if sf != 0 { W::W64 } else { W::W32 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bin {
    Add,
    Sub,
    And,
    Orr,
    Eor,
    /// shifts and rotates: the amount is taken modulo the width
    Lsl,
    Lsr,
    Asr,
    Ror,
    Mul,
    /// the high 64 bits of the 128-bit product (64 bits only)
    UMulH,
    SMulH,
    /// division as the architecture defines it: by zero gives 0; the most negative number by -1 gives itself
    UDiv,
    SDiv,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Un {
    Clz,
    Cls,
    Rbit,
    /// the bytes of each halfword reversed
    Rev16,
    /// the bytes of each word reversed
    Rev32,
    /// all the bytes reversed (of the width)
    Rev,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
}

/// Memory barriers (DMB, DSB, ISB and the ordering of acquire and release accesses).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Barrier {
    /// DMB, DSB, and the ordering an acquire or release access asks for
    Full,
    /// ISB: the processor sees its own changes to code and system registers from here on
    Instructions,
}

/// What the meaning of one instruction leaves for its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow<V, B> {
    /// on to the next instruction
    Next,
    /// a direct branch
    Branch(u64),
    /// a conditional direct branch: taken when the condition holds, else the next instruction
    CondBranch(B, u64),
    /// BL: a call to a direct target; the return address is in X30
    Call(u64),
    /// BLR: a call to a computed target; the return address is in X30
    CallInd(V),
    /// BR: a jump to a computed target
    Jump(V),
    /// RET
    Ret(V),
    /// not an instruction whose meaning is written here (system instructions, floating point and SIMD): the
    /// caller runs it (`step`)
    Other,
    /// an instruction the architecture leaves undefined (or that this processor does not have)
    Undefined,
}

pub trait Ops {
    type V: Copy;
    type B: Copy;

    fn c(&mut self, v: u64) -> Self::V;
    /// the address `a` of code or of data addressed relative to the code (ADR, ADRP, literal loads, return
    /// addresses): a constant, or (translated code that runs wherever its code is) relative to that place
    fn code_addr(&mut self, a: u64) -> Self::V {
        self.c(a)
    }

    /// X0..X30 (`r` < 31)
    fn x(&mut self, r: u32) -> Self::V;
    fn set_x(&mut self, r: u32, v: Self::V);
    /// the stack pointer in use
    fn sp(&mut self) -> Self::V;
    fn set_sp(&mut self, v: Self::V);
    /// the stack pointer as the base of a memory access: checked for 16-byte alignment when SCTLR_EL1 asks
    fn sp_base(&mut self) -> Self::V;

    fn bin(&mut self, op: Bin, w: W, a: Self::V, b: Self::V) -> Self::V;
    fn un(&mut self, op: Un, w: W, a: Self::V) -> Self::V;
    /// sign-extend from bit `bits - 1` to 64 bits
    fn sext(&mut self, a: Self::V, bits: u32) -> Self::V;
    fn cmp(&mut self, op: Cmp, a: Self::V, b: Self::V) -> Self::B;
    fn select(&mut self, c: Self::B, a: Self::V, b: Self::V) -> Self::V;

    /// the condition code `cc` (0..15) on the flags
    fn cond(&mut self, cc: u32) -> Self::B;
    /// NZCV as bits 31..28
    fn nzcv(&mut self) -> Self::V;
    fn set_nzcv(&mut self, v: Self::V);
    /// C as 0 or 1
    fn carry(&mut self) -> Self::V;
    /// `a + b + carry_in` of width `w`, with the flags it sets (ADDS, SUBS as `a + !b + 1`, ADCS, SBCS)
    fn add_flags(&mut self, w: W, a: Self::V, b: Self::V, carry_in: Self::V) -> Self::V;
    /// N and Z from `r`, C and V clear (ANDS, BICS)
    fn logic_flags(&mut self, w: W, r: Self::V);

    /// a load of `size` bytes (1, 2, 4, 8), zero-extended; `aligned`: the access must be aligned (acquire,
    /// exclusive)
    fn load(&mut self, addr: Self::V, size: u32, p: crate::mem::Priv, aligned: bool) -> Self::V;
    fn store(&mut self, addr: Self::V, size: u32, v: Self::V, p: crate::mem::Priv, aligned: bool);
    /// a load exclusive of `size` bytes (or of two `size / 2`-byte registers for a pair: `hi` gets the second):
    /// sets the exclusive monitor
    fn load_exclusive(&mut self, addr: Self::V, size: u32, pair: bool) -> (Self::V, Self::V);
    /// a store exclusive: 0 if it was done, 1 if not
    fn store_exclusive(
        &mut self,
        addr: Self::V,
        size: u32,
        pair: bool,
        lo: Self::V,
        hi: Self::V,
    ) -> Self::V;
    /// CLREX
    fn clear_exclusive(&mut self);
    fn barrier(&mut self, b: Barrier);
}
