//! The operation interface the integer instructions' meaning is written against (`sem`). A backend performs the
//! operations at once ([`crate::exec::Exec`], the reference meaning) or records them (the probe, the translating
//! engine's emitter), as with x86 and AArch64 (`tm_cpu_aarch64::ops`).
//!
//! Values are 64 bits. A 32-bit operation ([`W::W32`], RV64's `*W` instructions) reads the low 32 bits of its
//! operands and gives its 32-bit result sign-extended to 64 bits.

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
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bin {
    Add,
    Sub,
    /// shifts and rotates: the amount is taken modulo the width
    Sll,
    Srl,
    Sra,
    Rol,
    Ror,
    And,
    Or,
    Xor,
    Mul,
    /// the high 64 bits of the 128-bit product: signed by signed, signed by unsigned, unsigned by unsigned (64
    /// bits only)
    MulH,
    MulHSU,
    MulHU,
    /// division as the architecture defines it: by zero, the quotient is all ones and the remainder the dividend;
    /// the most negative number by -1 gives itself and a remainder of 0
    Div,
    DivU,
    Rem,
    RemU,
    /// carry-less multiplication (Zbc): the low half, the high half, the reversed product's
    ClMul,
    ClMulH,
    ClMulR,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Un {
    /// leading and trailing zeros, set bits (of the width)
    Clz,
    Ctz,
    Cpop,
    /// each byte all ones if it is not zero (64 bits only)
    OrcB,
    /// the bytes reversed (64 bits only)
    Rev8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Eq,
    Ne,
    Lt,
    Ge,
    LtU,
    GeU,
}

/// The atomic memory operations (A's AMOs, Zabha's byte and halfword forms).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Amo {
    Swap,
    Add,
    Xor,
    And,
    Or,
    Min,
    Max,
    MinU,
    MaxU,
}

/// Memory ordering instructions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fence {
    /// FENCE (any predecessor and successor sets), and the ordering an `.aq` or `.rl` atomic asks for
    Full,
}

/// What the meaning of one instruction leaves for its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flow<V, B> {
    /// on to the next instruction
    Next,
    /// a direct jump (JAL with a link register other than ra and t0)
    Branch(u64),
    /// a conditional direct branch: taken when the condition holds, else the next instruction
    CondBranch(B, u64),
    /// JAL with ra or t0 as the link register: a call to a direct target
    Call(u64),
    /// JALR with ra or t0 as the link register: a call to a computed target
    CallInd(V),
    /// any other JALR: a jump to a computed target
    Jump(V),
    /// JALR x0, 0(ra) (or t0): a return
    Ret(V),
    /// not an instruction whose meaning is written here (system, floating point, vector): the caller runs it
    /// (`step`)
    Other,
    /// an instruction the architecture leaves undefined (or that this processor does not have)
    Undefined,
}

pub trait Ops {
    type V: Copy;
    type B: Copy;

    fn c(&mut self, v: u64) -> Self::V;
    /// the address `a` of code or of data addressed relative to the code (AUIPC, return addresses): a constant, or
    /// (translated code that runs wherever its code is) relative to that place
    fn code_addr(&mut self, a: u64) -> Self::V {
        self.c(a)
    }

    /// x1..x31 (`r` in 1..32: the meaning never reads or writes x0 through these)
    fn x(&mut self, r: u32) -> Self::V;
    fn set_x(&mut self, r: u32, v: Self::V);

    fn bin(&mut self, op: Bin, w: W, a: Self::V, b: Self::V) -> Self::V;
    fn un(&mut self, op: Un, w: W, a: Self::V) -> Self::V;
    /// sign-extend from bit `bits - 1` to 64 bits
    fn sext(&mut self, a: Self::V, bits: u32) -> Self::V;
    fn cmp(&mut self, op: Cmp, a: Self::V, b: Self::V) -> Self::B;
    fn select(&mut self, c: Self::B, a: Self::V, b: Self::V) -> Self::V;

    /// a load of `size` bytes (1, 2, 4, 8), sign- or zero-extended; misaligned accesses are done (Zicclsm)
    fn load(&mut self, addr: Self::V, size: u32, signed: bool) -> Self::V;
    fn store(&mut self, addr: Self::V, size: u32, v: Self::V);
    /// LR of `size` bytes (4, 8; sign-extended): sets the reservation
    fn load_reserved(&mut self, addr: Self::V, size: u32) -> Self::V;
    /// SC: 0 if it was done, 1 if not
    fn store_conditional(&mut self, addr: Self::V, size: u32, v: Self::V) -> Self::V;
    /// an AMO of `size` bytes (1, 2, 4, 8): the old value, sign-extended
    fn amo(&mut self, op: Amo, addr: Self::V, size: u32, v: Self::V) -> Self::V;
    /// AMOCAS (Zacas) of `size` bytes (1, 2, 4, 8): the old value, sign-extended (the store is done only if it
    /// equals `expected`)
    fn cas(&mut self, addr: Self::V, size: u32, expected: Self::V, new: Self::V) -> Self::V;
    /// CBO.ZERO: the 64-byte cache block at `addr` (aligned down) is zeroed
    fn zero_block(&mut self, addr: Self::V);
    /// CBO.CLEAN, CBO.FLUSH, CBO.INVAL: nothing is cached, but the block must be writable (they fault as a store)
    fn manage_block(&mut self, addr: Self::V);
    fn fence(&mut self, f: Fence);
}
