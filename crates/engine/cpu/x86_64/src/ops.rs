//! The operation interface the instruction semantics are written against. The semantics call these operations;
//! a backend either performs them at once (the interpreter) or records them (the translator).

use crate::flags::FlagKind;

/// Integer binary operations on 64-bit values (the semantics mask to the operand size).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Bin {
    Add,
    Sub,
    And,
    Or,
    Xor,
    /// shifts take the count in b modulo 64 (as wasm does); the semantics mask or guard larger counts
    Shl,
    Shr,
    Sar,
    Mul,
    /// high 64 bits of the unsigned / signed 128-bit product
    MulHiU,
    MulHiS,
    Rotl,
    Rotr,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Un {
    Not,
    Neg,
    Bswap64,
    Bswap32,
    Popcnt64,
    Ctz64,
    Clz64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cmp {
    Eq,
    Ne,
    Ult,
    Ule,
    Slt,
    Sle,
}

/// x86 condition codes (the low 4 bits of Jcc/SETcc/CMOVcc)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Cond {
    O = 0,
    NO,
    B,
    AE,
    E,
    NE,
    BE,
    A,
    S,
    NS,
    P,
    NP,
    L,
    GE,
    LE,
    G,
}

/// 128-bit vector operations, chosen to map onto wasm SIMD where possible.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VOp {
    And,
    Or,
    Xor,
    AndNot, // AndNot = !a & b (x86 pandn order)
    Add8,
    Add16,
    Add32,
    Add64,
    Sub8,
    Sub16,
    Sub32,
    Sub64,
    Eq8,
    Eq16,
    Eq32,
    Gt8S,
    Gt16S,
    Gt32S,
    MinU8,
    MaxU8,
    SubSatU8,
    SubSatU16,
    AddSatU8,
    AddSatU16,
    MulLo16,
    MulLo32,
    /// pmuludq: unsigned 32x32->64 of lanes 0 and 2
    MulU32x2,
    AddF64,
    SubF64,
    MulF64,
    DivF64,
    AddF32,
    SubF32,
    MulF32,
    DivF32,
    /// interleave low / high halves (punpckl*, punpckh*): element size in bytes in the variant
    UnpackLo8,
    UnpackLo16,
    UnpackLo32,
    UnpackLo64,
    UnpackHi8,
    UnpackHi16,
    UnpackHi32,
    UnpackHi64,
    /// pack with saturation (packsswb, packuswb, packssdw)
    PackSs16To8,
    PackUs16To8,
    PackSs32To16,
    /// minps / maxps / minpd / maxpd with the x86 rule: a < b ? a : b (unordered or equal: b)
    MinF32,
    MaxF32,
    MinF64,
    MaxF64,
    /// sqrtps / sqrtpd of b
    SqrtF32,
    SqrtF64,
    /// rcpps / rsqrtps of b: the exact (correctly rounded) values where the processor gives 12-bit approximations;
    /// zero and denormal inputs count as zero (infinity), denormal results become zero
    RcpF32,
    RsqrtF32,
    /// cmpps / cmppd with the predicate imm8 & 7: all ones in the lanes where it holds
    CmpF32(u8),
    CmpF64(u8),
    /// pavgb / pavgw: (a + b + 1) >> 1, unsigned
    AvgU8,
    AvgU16,
    /// signed saturating add and subtract (paddsb, paddsw, psubsb, psubsw)
    AddSatS8,
    AddSatS16,
    SubSatS8,
    SubSatS16,
    /// pminsw / pmaxsw
    MinS16,
    MaxS16,
    /// pmulhw / pmulhuw: the high 16 bits of the 32-bit products
    MulHiS16,
    MulHiU16,
    /// pmaddwd: sums of adjacent signed 16x16 products in 32-bit lanes
    MAddWd,
    /// psadbw: per 64-bit half, the sum of the absolute byte differences (in the low 16 bits)
    SadBw,
    // SSE3
    /// addsubps / addsubpd: the even lanes a - b, the odd lanes a + b
    AddSubF32,
    AddSubF64,
    /// haddps / haddpd / hsubps / hsubpd: the sums (differences) of adjacent lanes of a, then of b
    HAddF32,
    HAddF64,
    HSubF32,
    HSubF64,
    // SSSE3
    /// pshufb: each byte of b chooses a byte of a (its low 4 bits), or zero (its top bit)
    Shufb,
    /// phaddw / phaddd / phaddsw / phsubw / phsubd / phsubsw: adjacent lanes of a, then of b (s: signed saturation)
    HAdd16,
    HAdd32,
    HAddSat16,
    HSub16,
    HSub32,
    HSubSat16,
    /// pmaddubsw: unsigned bytes of a times signed bytes of b, adjacent products added with signed saturation
    MAddUbSw,
    /// pmulhrsw: the signed 16x16 products, scaled by 2^-15 and rounded
    MulHrsW,
    /// psignb / psignw / psignd: a negated where b is negative, zero where b is zero
    Sign8,
    Sign16,
    Sign32,
    /// pabsb / pabsw / pabsd of b
    Abs8,
    Abs16,
    Abs32,
    /// palignr: the 32 bytes a:b (a high) shifted right by that many bytes, the low 16 kept
    Align(u8),
    // SSE4.1
    /// pmuldq: signed 32x32->64 of lanes 0 and 2
    MulS32x2,
    MinS8,
    MaxS8,
    MinU16,
    MaxU16,
    MinS32,
    MaxS32,
    MinU32,
    MaxU32,
    /// pcmpeqq
    Eq64,
    /// packusdw
    PackUs32To16,
    /// pblendw / blendps / blendpd: lane k from b where bit k of the immediate is set, else from a
    Blend16(u8),
    Blend32(u8),
    Blend64(u8),
    /// pmovsx* / pmovzx*: the low lanes of b of `from` bytes, widened to `to` bytes
    Extend {
        from: u8,
        to: u8,
        signed: bool,
    },
    /// roundps / roundpd of b: the immediate's mode (bit 2: MXCSR's, which the model keeps at round to nearest even)
    RoundF32(u8),
    RoundF64(u8),
    /// dpps / dppd: the products of the lanes in the immediate's high bits, summed, into the lanes of its low bits
    DotF32(u8),
    DotF64(u8),
    /// mpsadbw: eight sums of absolute differences of four bytes
    MpSadBw(u8),
    /// phminposuw of b: the smallest unsigned word in lane 0, its index in lane 1
    MinPosU16,
    /// insertps with a register operand: a lane of b into a lane of a, then lanes zeroed (the immediate's fields)
    InsertPs(u8),
    // SSE4.2
    /// pcmpgtq
    Gt64S,
    /// pcmpistri: lane 0 the index (ECX), lane 1 the arithmetic flags (CF ZF SF OF), of the immediate's comparison
    /// of the strings a and b, each ending at its first zero element
    PcmpIStrI(u8),
    /// pcmpistrm: the mask (XMM0) of the same comparison
    PcmpIStrM(u8),
}

/// Vector operations with an immediate.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum VImm {
    Shl16,
    Shl32,
    Shl64,
    Shr16,
    Shr32,
    Shr64,
    Sar16,
    Sar32,
    /// whole-register byte shifts (pslldq / psrldq)
    ShlBytes,
    ShrBytes,
    /// pshufd / pshuflw / pshufhw
    Shuf32,
    ShufLo16,
    ShufHi16,
}

/// Scalar floating point on bit patterns held in integer values.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FOp {
    AddF64,
    SubF64,
    MulF64,
    DivF64,
    MinF64,
    MaxF64,
    SqrtF64,
    AddF32,
    SubF32,
    MulF32,
    DivF32,
    MinF32,
    MaxF32,
    SqrtF32,
    /// conversions (round to nearest even unless named truncating)
    I64ToF64,
    I32ToF64,
    I64ToF32,
    I32ToF32,
    F32ToF64,
    F64ToF32,
    /// truncating conversions with x86 "integer indefinite" on overflow / NaN
    F64ToI64Trunc,
    F64ToI32Trunc,
    F32ToI64Trunc,
    F32ToI32Trunc,
    /// rounding conversions (cvtsd2si): current rounding mode (round to nearest even)
    F64ToI64Round,
    F64ToI32Round,
    /// comparison producing x86 flag bits (comisd/ucomisd): ZF PF CF
    CmpFlagsF64,
    CmpFlagsF32,
    /// cmpsd predicate in b's low 3 bits; a holds the left operand, the right operand is passed as the second value
    CmpPredF64,
    CmpPredF32,
    /// crc32 (CRC-32C) of the low `n` bytes of b into the checksum a
    Crc32(u8),
}

/// Operations too large to inline everywhere; both backends reach the same implementation.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Helper {
    /// args: hi, lo, divisor, size -> quotient (remainder via DivRem*)
    DivU,
    DivRemU,
    DivS,
    DivRemS,
    Cpuid,
    Rdtsc,
    /// cmpxchg16b: args the address, RAX, RDX, RBX, RCX -> 1 if the 16 bytes were RDX:RAX (they are RCX:RBX now),
    /// 0 if not; outputs 0 and 1 the 16 bytes as they were. Atomic between processors; #GP(0) if not 16-byte aligned.
    Cmpxchg16,
    /// pcmpestri / pcmpestrm: args a lo, a hi, b lo, b hi, RAX, RDX, the immediate, the operand size (4 or 8) ->
    /// the index (ECX); outputs 0 and 1 the mask (XMM0), 2 the arithmetic flags
    PcmpEStr,
}

/// Control flow out of one instruction.
pub enum Flow<V, B> {
    Next,
    /// direct jump to a known address
    Jump(u64),
    /// indirect jump
    JumpInd(V),
    /// conditional branch: taken target, else fall through
    Branch(B, u64),
    /// call: target, return address already pushed
    Call(u64),
    CallInd(V),
    /// return to the popped address
    Ret(V),
    Syscall,
    Halt,
    /// the instruction is not implemented (or not allowed); the run loop reports it
    Unsupported,
    /// raise a guest exception (vector, error code)
    Exception(u8, u32),
}

pub trait Ops {
    type V: Copy;
    type B: Copy;
    type X: Copy;

    /// the guest address `a` of code or of data addressed relative to the code (RIP-relative operands, return
    /// addresses): a constant, or (translated code that runs wherever its code is mapped) relative to that place
    fn code_addr(&mut self, a: u64) -> Self::V {
        self.c(a)
    }

    fn c(&mut self, v: u64) -> Self::V;
    fn gpr(&mut self, r: usize) -> Self::V;
    fn set_gpr(&mut self, r: usize, v: Self::V);
    fn bin(&mut self, op: Bin, a: Self::V, b: Self::V) -> Self::V;
    fn un(&mut self, op: Un, a: Self::V) -> Self::V;
    /// sign-extend from `bits`
    fn sext(&mut self, a: Self::V, bits: u32) -> Self::V;
    fn cmp(&mut self, op: Cmp, a: Self::V, b: Self::V) -> Self::B;
    fn not_b(&mut self, c: Self::B) -> Self::B;
    fn select(&mut self, c: Self::B, a: Self::V, b: Self::V) -> Self::V;
    fn b2v(&mut self, c: Self::B) -> Self::V;

    /// memory: size in bytes (1, 2, 4, 8); loads zero-extend
    fn load(&mut self, addr: Self::V, size: u32) -> Self::V;
    /// load of a read-modify-write instruction: translated (and checked) for writing, as hardware does
    fn load_w(&mut self, addr: Self::V, size: u32) -> Self::V;
    fn store(&mut self, addr: Self::V, size: u32, v: Self::V);
    fn load128(&mut self, addr: Self::V) -> Self::X;
    fn store128(&mut self, addr: Self::V, v: Self::X);
    /// segment bases for fs/gs-relative addressing
    /// The linear address of the memory operand, when the backend has computed it already: code that is not 64-bit
    /// (segment base, address size, limit and type checks; `legacy.rs`). The translator only handles 64-bit code and
    /// keeps the default.
    fn legacy_ea(&mut self) -> Option<Self::V> {
        None
    }
    fn fs_base(&mut self) -> Self::V;
    fn gs_base(&mut self) -> Self::V;

    /// flags
    fn set_flags(
        &mut self,
        k: FlagKind,
        size: u32,
        a: Self::V,
        b: Self::V,
        r: Self::V,
        extra: Self::V,
    );
    fn cond(&mut self, cc: Cond) -> Self::B;
    /// CF as 0/1
    fn carry(&mut self) -> Self::V;
    /// materialized arithmetic flags (CF PF AF ZF SF OF bits)
    fn flags(&mut self) -> Self::V;
    fn df(&mut self) -> Self::V;
    fn set_df(&mut self, v: bool);
    fn rflags(&mut self) -> Self::V;
    /// the arithmetic flags, read only to carry the ones the instruction leaves alone into its own flags output
    /// (rotates, bit tests, CLC/STC/CMC, SAHF, CMPXCHG8B): a translator may skip the read when that output is never read
    fn flags_merge(&mut self) -> Self::V {
        self.flags()
    }
    /// CF, read only to carry it into the instruction's own flags output (INC, DEC)
    fn carry_merge(&mut self) -> Self::V {
        self.carry()
    }
    fn set_rflags(&mut self, v: Self::V);

    /// vectors
    fn xmm(&mut self, r: usize) -> Self::X;
    fn set_xmm(&mut self, r: usize, v: Self::X);
    fn x_from(&mut self, lo: Self::V, hi: Self::V) -> Self::X;
    fn x_lo(&mut self, x: Self::X) -> Self::V;
    fn x_hi(&mut self, x: Self::X) -> Self::V;
    fn vop(&mut self, op: VOp, a: Self::X, b: Self::X) -> Self::X;
    fn vimm(&mut self, op: VImm, a: Self::X, imm: u8) -> Self::X;
    /// pmovmskb
    fn vmask8(&mut self, a: Self::X) -> Self::V;
    /// shufps / shufpd with immediate: element size 4 or 8
    fn vshuf(&mut self, a: Self::X, b: Self::X, imm: u8, esize: u32) -> Self::X;
    fn fop(&mut self, op: FOp, a: Self::V, b: Self::V) -> Self::V;

    /// MMX register r: the low 64 bits of x87 physical register r
    fn mm(&mut self, r: usize) -> Self::V;
    /// write MMX register r; the sign and exponent of the x87 register become all ones, as on the processor
    fn set_mm(&mut self, r: usize, v: Self::V);
    /// the x87 state an MMX instruction leaves: TOP = 0 and every register valid; after EMMS every register empty
    fn mmx_state(&mut self, emms: bool);

    /// x87 and FPU/SSE state instructions run as one shared routine (`x87::run`) on the backend's `x87::Fpu`: returns EFLAGS bits for
    /// fcomi-type instructions and the status word for fnstsw, otherwise 0
    fn x87(&mut self, i: &iced_x86::Instruction, addr: Option<Self::V>) -> Self::V;
    fn helper(&mut self, h: Helper, args: &[Self::V]) -> Self::V;
    /// extra results of helpers (e.g. cpuid writes four registers): read back by index
    fn helper_out(&mut self, i: usize) -> Self::V;

    /// structured conditional for the rare in-instruction branches (shift by a zero count, cmpxchg, rep loops)
    fn if_then(&mut self, c: Self::B, then: &mut dyn FnMut(&mut Self));
    /// `rep` string loop: run body while rcx != 0 (and the repe/repne condition), decrementing rcx
    fn rep_loop(&mut self, cond: RepCond, body: &mut dyn FnMut(&mut Self));
    /// REP MOVS (kind 0) / REP STOS (kind 1) of `size`-byte elements done page by page in bulk; `body` is one element
    /// (for what the bulk form leaves: page-crossing elements, MMIO, code pages, overlap, DF=1). false: not done here
    fn rep_bulk(&mut self, _kind: u32, _size: u32, _body: &mut dyn FnMut(&mut Self)) -> bool {
        false
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RepCond {
    /// rep: loop while rcx != 0
    Count,
    /// repe: also stop when ZF = 0
    WhileEqual,
    /// repne: also stop when ZF = 1
    WhileNotEqual,
}
