//! The interpreter of decoded blocks: code that is not translated (yet) runs here.
//!
//! Code that is not translated (yet) is decoded once into blocks: a straight line of instructions inside one
//! page, each a record of a fixed size. A block is found by the physical address of its first instruction and
//! trusted while its bytes are what they were. The frequent forms of instructions are run by the handlers here
//! (the flags as a lazy record, memory through the vCPU's table of remembered translations); every other
//! instruction, and whatever a handler cannot do directly (an access the table does not cover), is run by the
//! reference meaning. (The form of the interpreter of pithings/unkernel's kwemu: decoded ops, one dispatch, a
//! table of blocks.)

use crate::arch::{ArchState, rflags, seg};
use crate::flags::{FlagKind, mask, materialize};
use iced_x86::{Code, ConditionCode, FlowControl, Instruction, Mnemonic, OpKind, Register};

use super::rt::{TLB_SIZE, TlbEntry};
use crate::effect::{Access, Exception};
use crate::platform::Platform;
use crate::{LinearMem, WalkMem};
use tm_engine_api::PhysMem;

pub const NONE: u8 = 16;

#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum K {
    /// run by the reference meaning
    Ref,
    /// a system instruction: the stage stops in front of it
    Slow,
    Nop,
    MovRR,
    MovRI,
    Load,
    Store,
    StoreI,
    MovzxRR,
    MovzxRM,
    MovsxRR,
    MovsxRM,
    Lea,
    AluRR,
    AluRI,
    AluRM,
    AluMR,
    AluMI,
    IncDecR,
    ShiftRI,
    PushR,
    PushI,
    PopR,
    Jcc,
    Jmp,
    Call,
    Ret,
    JmpR,
    CallR,
    JmpM,
    CallM,
    CmovRR,
    SetccR,
    Leave,
    Cdqe,
}

/// One decoded instruction. A memory operand is `r1` (base) + `idx << sh` + `disp` (+ the base of `seg`: 1 fs,
/// 2 gs); `NONE` for a register that is not there. `off` is the instruction's offset from the block's first.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Op {
    pub kind: K,
    pub size: u8,
    pub r0: u8,
    pub r1: u8,
    pub idx: u8,
    pub sh: u8,
    pub seg: u8,
    pub len: u8,
    pub aux: u16,
    pub off: u16,
    pub _pad: u32,
    pub imm: u64,
    pub disp: u64,
}

const ADD: u16 = 0;
const OR: u16 = 1;
const AND: u16 = 2;
const SUB: u16 = 3;
const XOR: u16 = 4;
const CMP: u16 = 5;
const TEST: u16 = 6;

fn gpr(r: Register) -> Option<(u8, u8)> {
    if !r.is_gpr() || matches!(r, Register::AH | Register::CH | Register::DH | Register::BH) {
        return None;
    }
    Some((r.full_register().number() as u8, r.size() as u8))
}

fn is_imm(k: OpKind) -> bool {
    matches!(
        k,
        OpKind::Immediate8
            | OpKind::Immediate16
            | OpKind::Immediate32
            | OpKind::Immediate64
            | OpKind::Immediate8to16
            | OpKind::Immediate8to32
            | OpKind::Immediate8to64
            | OpKind::Immediate32to64
    )
}

fn mem(i: &Instruction, op: &mut Op) -> bool {
    let (b, x) = (i.memory_base(), i.memory_index());
    if b == Register::RIP {
        if x != Register::None {
            return false;
        }
    } else {
        if b != Register::None {
            if !b.is_gpr64() {
                return false;
            }
            op.r1 = b.number() as u8;
        }
        if x != Register::None {
            if !x.is_gpr64() {
                return false;
            }
            op.idx = x.number() as u8;
            op.sh = i.memory_index_scale().trailing_zeros() as u8;
        }
    }
    op.disp = i.memory_displacement64();
    op.seg = match i.memory_segment() {
        Register::FS => 1,
        Register::GS => 2,
        _ => 0,
    };
    true
}

fn cc(c: ConditionCode) -> Option<u16> {
    use ConditionCode as C;
    Some(match c {
        C::o => 0,
        C::no => 1,
        C::b => 2,
        C::ae => 3,
        C::e => 4,
        C::ne => 5,
        C::be => 6,
        C::a => 7,
        C::s => 8,
        C::ns => 9,
        C::p => 10,
        C::np => 11,
        C::l => 12,
        C::ge => 13,
        C::le => 14,
        C::g => 15,
        C::None => return None,
    })
}

fn msize(i: &Instruction) -> Option<u8> {
    let s = i.memory_size().size();
    matches!(s, 1 | 2 | 4 | 8).then_some(s as u8)
}

/// The record of `i`: `K::Ref` unless it is exactly one of the forms the handlers run.
pub fn decode_op(i: &Instruction, off: u16) -> Op {
    use Mnemonic as M;
    let mut op = Op {
        kind: K::Ref,
        size: 0,
        r0: NONE,
        r1: NONE,
        idx: NONE,
        sh: 0,
        seg: 0,
        len: i.len() as u8,
        aux: 0,
        off,
        _pad: 0,
        imm: 0,
        disp: 0,
    };
    if i.has_lock_prefix() || i.has_rep_prefix() || i.has_repe_prefix() || i.has_repne_prefix() {
        return op;
    }
    let n = i.op_count();
    let k0 = if n > 0 {
        i.op_kind(0)
    } else {
        OpKind::FarBranch16
    };
    let k1 = if n > 1 {
        i.op_kind(1)
    } else {
        OpKind::FarBranch16
    };
    let done = |op: &mut Op, k: K| op.kind = k;
    match i.mnemonic() {
        M::Nop | M::Endbr64 => done(&mut op, K::Nop),
        M::Mov if n == 2 => match (k0, k1) {
            (OpKind::Register, OpKind::Register) => {
                if let (Some((d, ds)), Some((s, ss))) =
                    (gpr(i.op0_register()), gpr(i.op1_register()))
                {
                    if ds == ss {
                        (op.r0, op.r1, op.size) = (d, s, ds);
                        done(&mut op, K::MovRR);
                    }
                }
            }
            (OpKind::Register, k) if is_imm(k) => {
                if let Some((d, ds)) = gpr(i.op0_register()) {
                    (op.r0, op.size, op.imm) = (d, ds, i.immediate(1) & mask(ds as u32));
                    done(&mut op, K::MovRI);
                }
            }
            (OpKind::Register, OpKind::Memory) => {
                if let (Some((d, ds)), Some(ms)) = (gpr(i.op0_register()), msize(i)) {
                    if ds == ms && mem(i, &mut op) {
                        (op.r0, op.size) = (d, ds);
                        done(&mut op, K::Load);
                    }
                }
            }
            (OpKind::Memory, OpKind::Register) => {
                if let (Some((s, ss)), Some(ms)) = (gpr(i.op1_register()), msize(i)) {
                    if ss == ms && mem(i, &mut op) {
                        (op.r0, op.size) = (s, ss);
                        done(&mut op, K::Store);
                    }
                }
            }
            (OpKind::Memory, k) if is_imm(k) => {
                if let Some(ms) = msize(i) {
                    if mem(i, &mut op) {
                        (op.size, op.imm) = (ms, i.immediate(1) & mask(ms as u32));
                        done(&mut op, K::StoreI);
                    }
                }
            }
            _ => {}
        },
        M::Movzx | M::Movsx | M::Movsxd if n == 2 && k0 == OpKind::Register => {
            let zx = i.mnemonic() == M::Movzx;
            if let Some((d, ds)) = gpr(i.op0_register()) {
                if k1 == OpKind::Register {
                    if let Some((s, ss)) = gpr(i.op1_register()) {
                        if ss < ds {
                            (op.r0, op.r1, op.size, op.aux) = (d, s, ds, ss as u16);
                            done(&mut op, if zx { K::MovzxRR } else { K::MovsxRR });
                        }
                    }
                } else if k1 == OpKind::Memory {
                    if let Some(ms) = msize(i) {
                        if ms < ds && mem(i, &mut op) {
                            (op.r0, op.size, op.aux) = (d, ds, ms as u16);
                            done(&mut op, if zx { K::MovzxRM } else { K::MovsxRM });
                        }
                    }
                }
            }
        }
        M::Lea if n == 2 && k0 == OpKind::Register && k1 == OpKind::Memory => {
            if let Some((d, ds)) = gpr(i.op0_register()) {
                if ds >= 4 && mem(i, &mut op) {
                    // (the address without the segment's base)
                    op.seg = 0;
                    (op.r0, op.size) = (d, ds);
                    done(&mut op, K::Lea);
                }
            }
        }
        M::Add | M::Or | M::And | M::Sub | M::Xor | M::Cmp | M::Test if n == 2 => {
            op.aux = match i.mnemonic() {
                M::Add => ADD,
                M::Or => OR,
                M::And => AND,
                M::Sub => SUB,
                M::Xor => XOR,
                M::Cmp => CMP,
                _ => TEST,
            };
            match (k0, k1) {
                (OpKind::Register, OpKind::Register) => {
                    if let (Some((d, ds)), Some((s, ss))) =
                        (gpr(i.op0_register()), gpr(i.op1_register()))
                    {
                        if ds == ss {
                            (op.r0, op.r1, op.size) = (d, s, ds);
                            done(&mut op, K::AluRR);
                        }
                    }
                }
                (OpKind::Register, k) if is_imm(k) => {
                    if let Some((d, ds)) = gpr(i.op0_register()) {
                        (op.r0, op.size, op.imm) = (d, ds, i.immediate(1) & mask(ds as u32));
                        done(&mut op, K::AluRI);
                    }
                }
                (OpKind::Register, OpKind::Memory) => {
                    if let (Some((d, ds)), Some(ms)) = (gpr(i.op0_register()), msize(i)) {
                        if ds == ms && mem(i, &mut op) {
                            (op.r0, op.size) = (d, ds);
                            done(&mut op, K::AluRM);
                        }
                    }
                }
                (OpKind::Memory, OpKind::Register) => {
                    if let (Some((s, ss)), Some(ms)) = (gpr(i.op1_register()), msize(i)) {
                        if ss == ms && mem(i, &mut op) {
                            (op.r0, op.size) = (s, ss);
                            done(&mut op, K::AluMR);
                        }
                    }
                }
                (OpKind::Memory, k) if is_imm(k) => {
                    if let Some(ms) = msize(i) {
                        if mem(i, &mut op) {
                            (op.size, op.imm) = (ms, i.immediate(1) & mask(ms as u32));
                            done(&mut op, K::AluMI);
                        }
                    }
                }
                _ => {}
            }
        }
        M::Inc | M::Dec if n == 1 && k0 == OpKind::Register => {
            if let Some((d, ds)) = gpr(i.op0_register()) {
                (op.r0, op.size, op.aux) = (d, ds, (i.mnemonic() == M::Dec) as u16);
                done(&mut op, K::IncDecR);
            }
        }
        M::Shl | M::Sal | M::Shr | M::Sar if n == 2 && k0 == OpKind::Register && is_imm(k1) => {
            if let Some((d, ds)) = gpr(i.op0_register()) {
                let count = i.immediate(1) & if ds == 8 { 63 } else { 31 };
                if count != 0 {
                    (op.r0, op.size, op.imm) = (d, ds, count);
                    op.aux = match i.mnemonic() {
                        M::Shr => 1,
                        M::Sar => 2,
                        _ => 0,
                    };
                    done(&mut op, K::ShiftRI);
                }
            }
        }
        M::Push if n == 1 && i.stack_pointer_increment() == -8 => {
            if k0 == OpKind::Register {
                if let Some((s, 8)) = gpr(i.op0_register()) {
                    op.r0 = s;
                    done(&mut op, K::PushR);
                }
            } else if is_imm(k0) {
                op.imm = i.immediate(0);
                done(&mut op, K::PushI);
            }
        }
        M::Pop if n == 1 && k0 == OpKind::Register => {
            if let Some((d, 8)) = gpr(i.op0_register()) {
                op.r0 = d;
                done(&mut op, K::PopR);
            }
        }
        M::Jmp | M::Call if n == 1 => {
            let call = i.mnemonic() == M::Call;
            match k0 {
                OpKind::NearBranch64 => {
                    op.disp = i.near_branch64();
                    done(&mut op, if call { K::Call } else { K::Jmp });
                }
                OpKind::Register => {
                    if let Some((s, 8)) = gpr(i.op0_register()) {
                        op.r1 = s;
                        done(&mut op, if call { K::CallR } else { K::JmpR });
                    }
                }
                OpKind::Memory => {
                    if msize(i) == Some(8) && mem(i, &mut op) {
                        done(&mut op, if call { K::CallM } else { K::JmpM });
                    }
                }
                _ => {}
            }
        }
        M::Ret if i.code() == Code::Retnq => done(&mut op, K::Ret),
        M::Leave if i.code() == Code::Leaveq => done(&mut op, K::Leave),
        M::Cdqe => done(&mut op, K::Cdqe),
        _ => {
            if i.is_jcc_short_or_near() && k0 == OpKind::NearBranch64 {
                if let Some(c) = cc(i.condition_code()) {
                    (op.aux, op.disp) = (c, i.near_branch64());
                    done(&mut op, K::Jcc);
                }
            } else if n == 2
                && k0 == OpKind::Register
                && k1 == OpKind::Register
                && matches!(
                    i.mnemonic(),
                    M::Cmova
                        | M::Cmovae
                        | M::Cmovb
                        | M::Cmovbe
                        | M::Cmove
                        | M::Cmovne
                        | M::Cmovg
                        | M::Cmovge
                        | M::Cmovl
                        | M::Cmovle
                        | M::Cmovo
                        | M::Cmovno
                        | M::Cmovp
                        | M::Cmovnp
                        | M::Cmovs
                        | M::Cmovns
                )
            {
                if let (Some((d, ds)), Some((s, ss)), Some(c)) = (
                    gpr(i.op0_register()),
                    gpr(i.op1_register()),
                    cc(i.condition_code()),
                ) {
                    if ds == ss {
                        (op.r0, op.r1, op.size, op.aux) = (d, s, ds, c);
                        done(&mut op, K::CmovRR);
                    }
                }
            } else if n == 1
                && k0 == OpKind::Register
                && matches!(
                    i.mnemonic(),
                    M::Seta
                        | M::Setae
                        | M::Setb
                        | M::Setbe
                        | M::Sete
                        | M::Setne
                        | M::Setg
                        | M::Setge
                        | M::Setl
                        | M::Setle
                        | M::Seto
                        | M::Setno
                        | M::Setp
                        | M::Setnp
                        | M::Sets
                        | M::Setns
                )
            {
                if let (Some((d, 1)), Some(c)) = (gpr(i.op0_register()), cc(i.condition_code())) {
                    (op.r0, op.size, op.aux) = (d, 1, c);
                    done(&mut op, K::SetccR);
                }
            }
        }
    }
    op
}

/// The flags of the last flag-setting instruction a handler ran, not yet in RFLAGS.
#[derive(Clone, Copy, Default)]
pub struct Lazy {
    pub on: bool,
    pub kind: u32,
    pub size: u32,
    pub a: u64,
    pub b: u64,
    pub r: u64,
    pub x: u64,
}

impl Lazy {
    #[inline(always)]
    fn set(&mut self, kind: FlagKind, size: u8, a: u64, b: u64, r: u64, x: u64) {
        *self = Lazy {
            on: true,
            kind: kind as u32,
            size: size as u32,
            a,
            b,
            r,
            x,
        };
    }
    /// The arithmetic flags as they are now.
    #[inline(always)]
    pub fn arith(&self, st: &ArchState) -> u64 {
        if self.on {
            materialize(self.kind, self.size, self.a, self.b, self.r, self.x)
        } else {
            st.rflags & rflags::ARITH
        }
    }
    /// Into RFLAGS (before anything else reads them).
    #[inline]
    pub fn flush(&mut self, st: &mut ArchState) {
        if self.on {
            st.rflags = (st.rflags & !rflags::ARITH)
                | materialize(self.kind, self.size, self.a, self.b, self.r, self.x);
            self.on = false;
        }
    }
}

#[inline(always)]
fn cond_bits(f: u64, c: u16) -> bool {
    let (cf, zf, sf, of, pf) = (
        f & rflags::CF != 0,
        f & rflags::ZF != 0,
        f & rflags::SF != 0,
        f & rflags::OF != 0,
        f & rflags::PF != 0,
    );
    let v = match c >> 1 {
        0 => of,
        1 => cf,
        2 => zf,
        3 => cf || zf,
        4 => sf,
        5 => pf,
        6 => sf != of,
        _ => zf || sf != of,
    };
    v != (c & 1 != 0)
}

#[inline(always)]
fn cond(st: &ArchState, lz: &Lazy, c: u16) -> bool {
    if lz.on {
        let (a, b, r) = (lz.a, lz.b, lz.r);
        if lz.kind == FlagKind::Sub as u32 {
            let sh = 64 - 8 * lz.size;
            let (sa, sb) = ((a << sh) as i64, (b << sh) as i64);
            match c {
                2 => return a < b,
                3 => return a >= b,
                4 => return r == 0,
                5 => return r != 0,
                6 => return a <= b,
                7 => return a > b,
                12 => return sa < sb,
                13 => return sa >= sb,
                14 => return sa <= sb,
                15 => return sa > sb,
                _ => {}
            }
        } else if lz.kind == FlagKind::Logic as u32 {
            match c {
                4 => return r == 0,
                5 => return r != 0,
                _ => {}
            }
        }
        return cond_bits(materialize(lz.kind, lz.size, a, b, r, lz.x), c);
    }
    cond_bits(st.rflags, c)
}

#[inline(always)]
fn get(st: &ArchState, r: u8, size: u8) -> u64 {
    let v = st.gpr[(r & 15) as usize];
    match size {
        8 => v,
        4 => v as u32 as u64,
        2 => v & 0xffff,
        _ => v & 0xff,
    }
}

#[inline(always)]
fn put(st: &mut ArchState, r: u8, size: u8, v: u64) {
    let g = &mut st.gpr[(r & 15) as usize];
    match size {
        8 => *g = v,
        4 => *g = v as u32 as u64,
        2 => *g = (*g & !0xffff) | (v & 0xffff),
        _ => *g = (*g & !0xff) | (v & 0xff),
    }
}

#[inline(always)]
fn ea(st: &ArchState, op: &Op) -> u64 {
    let mut a = op.disp;
    if op.r1 < 16 {
        a = a.wrapping_add(st.gpr[op.r1 as usize]);
    }
    if op.idx < 16 {
        a = a.wrapping_add(st.gpr[op.idx as usize] << op.sh);
    }
    match op.seg {
        1 => a.wrapping_add(st.seg[seg::FS].base),
        2 => a.wrapping_add(st.seg[seg::GS].base),
        _ => a,
    }
}

/// `size` bytes of the guest's memory at `off` in the store (the entry said they may be read).
#[inline(always)]
fn ld(env: &Env, off: u64, size: u8) -> u64 {
    // SAFETY: see `Env::mem`
    unsafe { &*env.mem }.load_store(off, size as u32)
}

/// The low `size` bytes of `v` to the guest's memory at `off` in the store (the entry said they may be written).
#[inline(always)]
fn sv(env: &Env, off: u64, size: u8, v: u64) {
    // SAFETY: see `Env::mem`
    unsafe { &*env.mem }.put_store(off, size as u32, v)
}

#[inline(always)]
fn sext(v: u64, bits: u32) -> u64 {
    if bits >= 64 {
        v
    } else {
        (((v << (64 - bits)) as i64) >> (64 - bits)) as u64
    }
}

#[inline(always)]
fn alu(lz: &mut Lazy, aux: u16, size: u8, a: u64, b: u64) -> u64 {
    let (r, kind) = match aux {
        ADD => (a.wrapping_add(b), FlagKind::Add),
        OR => (a | b, FlagKind::Logic),
        AND | TEST => (a & b, FlagKind::Logic),
        SUB | CMP => (a.wrapping_sub(b), FlagKind::Sub),
        _ => (a ^ b, FlagKind::Logic),
    };
    let r = r & mask(size as u32);
    lz.set(kind, size, a, b, r, 0);
    r
}

/// How a run of a block's records ended. `k` is the record it ended at.
pub enum Out {
    /// the last record was run: RIP is behind the block
    End,
    /// record `k` transferred control (RIP is the target)
    Taken { k: usize, call: bool },
    /// record `k` is for the reference meaning (RIP is at it; nothing of it was done)
    Ref(usize),
    /// record `k` is a system instruction (RIP is at it)
    Slow(usize),
    /// record `k` wrote to the page the code is on (RIP is behind it): the block is looked at again
    Cut(usize),
    /// the limit was reached in front of record `k` (RIP is at it)
    Paused(usize),
}

pub struct Env {
    /// the table of remembered translations of the privilege level (in the engine's memory)
    pub tlb: *const TlbEntry,
    /// the guest's memory: the entries' places are in it; the vCPU's, which outlives the
    /// run of a block
    pub mem: *const tm_engine_api::PhysMem,
    /// where the store starts in the guest's memory (an entry's place minus this is an offset in the store)
    pub store_at: u64,
    /// where the page of the block's code is in the store
    pub code: u64,
}

/// Run the records of a block from record `k`, at most `limit` of them.
#[inline(never)]
pub fn run_ops(
    st: &mut ArchState,
    lz: &mut Lazy,
    ops: &[Op],
    mut k: usize,
    limit: usize,
    rip0: u64,
    env: &Env,
) -> Out {
    let end = ops.len().min(k.saturating_add(limit));
    while k < end {
        let op = &ops[k];
        macro_rules! at {
            ($n:expr, $field:ident) => {{
                let va: u64 = $n.0;
                let e = unsafe { &*env.tlb.add((va >> 12) as usize & (TLB_SIZE - 1)) };
                if e.$field != va.wrapping_add($n.1 as u64 - 1) & !0xfff {
                    st.rip = rip0.wrapping_add(op.off as u64);
                    return Out::Ref(k);
                }
                va.wrapping_add(e.delta).wrapping_sub(env.store_at)
            }};
        }
        macro_rules! rd {
            ($va:expr, $n:expr) => {
                at!(($va, $n), read)
            };
        }
        macro_rules! wr {
            ($va:expr, $n:expr) => {
                at!(($va, $n), write)
            };
        }
        // (a store to the page the code is on: the rest of the block may have changed)
        macro_rules! stored {
            ($p:expr) => {
                if ($p).wrapping_sub(env.code) < 4096 {
                    st.rip = rip0.wrapping_add(op.off as u64 + op.len as u64);
                    return Out::Cut(k);
                }
            };
        }
        let next = rip0.wrapping_add(op.off as u64 + op.len as u64);
        match op.kind {
            K::Nop => {}
            K::MovRR => {
                let v = get(st, op.r1, op.size);
                put(st, op.r0, op.size, v);
            }
            K::MovRI => put(st, op.r0, op.size, op.imm),
            K::Load => {
                let p = rd!(ea(st, op), op.size);
                let v = ld(env, p, op.size);
                put(st, op.r0, op.size, v);
            }
            K::Store => {
                let p = wr!(ea(st, op), op.size);
                sv(env, p, op.size, st.gpr[(op.r0 & 15) as usize]);
                stored!(p);
            }
            K::StoreI => {
                let p = wr!(ea(st, op), op.size);
                sv(env, p, op.size, op.imm);
                stored!(p);
            }
            K::MovzxRR => {
                let v = get(st, op.r1, op.aux as u8);
                put(st, op.r0, op.size, v);
            }
            K::MovzxRM => {
                let p = rd!(ea(st, op), op.aux);
                let v = ld(env, p, op.aux as u8);
                put(st, op.r0, op.size, v);
            }
            K::MovsxRR => {
                let v = sext(get(st, op.r1, op.aux as u8), op.aux as u32 * 8);
                put(st, op.r0, op.size, v);
            }
            K::MovsxRM => {
                let p = rd!(ea(st, op), op.aux);
                let v = sext(ld(env, p, op.aux as u8), op.aux as u32 * 8);
                put(st, op.r0, op.size, v);
            }
            K::Lea => {
                let a = ea(st, op);
                put(st, op.r0, op.size, a);
            }
            K::AluRR => {
                let (a, b) = (get(st, op.r0, op.size), get(st, op.r1, op.size));
                let r = alu(lz, op.aux, op.size, a, b);
                if op.aux < CMP {
                    put(st, op.r0, op.size, r);
                }
            }
            K::AluRI => {
                let a = get(st, op.r0, op.size);
                let r = alu(lz, op.aux, op.size, a, op.imm);
                if op.aux < CMP {
                    put(st, op.r0, op.size, r);
                }
            }
            K::AluRM => {
                let p = rd!(ea(st, op), op.size);
                let b = ld(env, p, op.size);
                let a = get(st, op.r0, op.size);
                let r = alu(lz, op.aux, op.size, a, b);
                if op.aux < CMP {
                    put(st, op.r0, op.size, r);
                }
            }
            K::AluMR | K::AluMI => {
                let va = ea(st, op);
                let p = if op.aux >= CMP {
                    rd!(va, op.size)
                } else {
                    wr!(va, op.size)
                };
                let a = ld(env, p, op.size);
                let b = if op.kind == K::AluMR {
                    get(st, op.r0, op.size)
                } else {
                    op.imm
                };
                let r = alu(lz, op.aux, op.size, a, b);
                if op.aux < CMP {
                    sv(env, p, op.size, r);
                    stored!(p);
                }
            }
            K::IncDecR => {
                let a = get(st, op.r0, op.size);
                let r = (if op.aux == 0 {
                    a.wrapping_add(1)
                } else {
                    a.wrapping_sub(1)
                }) & mask(op.size as u32);
                let cf = lz.arith(st) & rflags::CF;
                put(st, op.r0, op.size, r);
                lz.set(
                    if op.aux == 0 {
                        FlagKind::Inc
                    } else {
                        FlagKind::Dec
                    },
                    op.size,
                    a,
                    1,
                    r,
                    cf,
                );
            }
            K::ShiftRI => {
                let a = get(st, op.r0, op.size);
                let c = op.imm;
                let m = mask(op.size as u32);
                let (r, kind) = match op.aux {
                    0 => ((a << c) & m, FlagKind::Shl),
                    1 => (a >> c, FlagKind::Shr),
                    _ => (
                        (((sext(a, op.size as u32 * 8) as i64) >> c) as u64) & m,
                        FlagKind::Sar,
                    ),
                };
                put(st, op.r0, op.size, r);
                lz.set(kind, op.size, a, c, r, 0);
            }
            K::PushR | K::PushI => {
                let v = if op.kind == K::PushR {
                    st.gpr[(op.r0 & 15) as usize]
                } else {
                    op.imm
                };
                let sp = st.gpr[4].wrapping_sub(8);
                let p = wr!(sp, 8);
                sv(env, p, 8, v);
                st.gpr[4] = sp;
                stored!(p);
            }
            K::PopR => {
                let sp = st.gpr[4];
                let p = rd!(sp, 8);
                let v = ld(env, p, 8);
                st.gpr[4] = sp.wrapping_add(8);
                st.gpr[(op.r0 & 15) as usize] = v;
            }
            K::Jcc => {
                if cond(st, lz, op.aux) {
                    st.rip = op.disp;
                    return Out::Taken { k, call: false };
                }
            }
            K::Jmp => {
                st.rip = op.disp;
                return Out::Taken { k, call: false };
            }
            K::Call | K::CallR | K::CallM => {
                let t = match op.kind {
                    K::Call => op.disp,
                    K::CallR => st.gpr[(op.r1 & 15) as usize],
                    _ => {
                        let p = rd!(ea(st, op), 8);
                        ld(env, p, 8)
                    }
                };
                let sp = st.gpr[4].wrapping_sub(8);
                let p = wr!(sp, 8);
                sv(env, p, 8, next);
                st.gpr[4] = sp;
                st.rip = t;
                return Out::Taken { k, call: true };
            }
            K::Ret => {
                let sp = st.gpr[4];
                let p = rd!(sp, 8);
                let t = ld(env, p, 8);
                st.gpr[4] = sp.wrapping_add(8);
                st.rip = t;
                return Out::Taken { k, call: false };
            }
            K::JmpR => {
                st.rip = st.gpr[(op.r1 & 15) as usize];
                return Out::Taken { k, call: false };
            }
            K::JmpM => {
                let p = rd!(ea(st, op), 8);
                st.rip = ld(env, p, 8);
                return Out::Taken { k, call: false };
            }
            K::CmovRR => {
                let c = cond(st, lz, op.aux);
                let (b, a) = (get(st, op.r1, op.size), get(st, op.r0, op.size));
                put(st, op.r0, op.size, if c { b } else { a });
            }
            K::SetccR => {
                let c = cond(st, lz, op.aux) as u64;
                put(st, op.r0, 1, c);
            }
            K::Leave => {
                let bp = st.gpr[5];
                let p = rd!(bp, 8);
                let v = ld(env, p, 8);
                st.gpr[4] = bp.wrapping_add(8);
                st.gpr[5] = v;
            }
            K::Cdqe => st.gpr[0] = st.gpr[0] as u32 as i32 as i64 as u64,
            K::Ref => {
                st.rip = rip0.wrapping_add(op.off as u64);
                return Out::Ref(k);
            }
            K::Slow => {
                st.rip = rip0.wrapping_add(op.off as u64);
                return Out::Slow(k);
            }
        }
        k += 1;
    }
    if k == ops.len() {
        let last = &ops[k - 1];
        st.rip = rip0.wrapping_add(last.off as u64 + last.len as u64);
        Out::End
    } else {
        st.rip = rip0.wrapping_add(ops[k].off as u64);
        Out::Paused(k)
    }
}

/// Where a page of code is.
#[derive(Clone, Copy)]
pub struct Page {
    /// linear address of the page (`u64::MAX`: not known)
    pub va: u64,
    pub cpl: u8,
    pub pa: u64,
    /// where the page is in the store
    pub store: u64,
}

#[derive(Clone, Copy)]
pub struct Block {
    /// physical address of the first instruction (`u64::MAX`: none), and the linear address it was decoded at
    pub pa: u64,
    pub rip: u64,
    pub cpl: u8,
    /// the records, and the bytes they were decoded from
    pub first: u32,
    pub raw: u32,
    pub n: u16,
    pub bytes: u16,
    /// the count of changes to the entries of translated units at which the dispatcher last saw that the block's
    /// address is not one of them
    pub checked: u32,
    /// arrivals from inside the stage
    pub arrivals: u32,
}

pub const BLOCKS: usize = 1 << 17;
/// (2026-11-23: was 2^20, 76 MB a vCPU with the decoded instructions kept beside the records, the largest thing on
/// the VM's heap: 680 MB of its 1.4 GiB with 8 vCPUs. The table of blocks, 2^17 direct-mapped, is what blocks are
/// lost to: of 1.4 to 1.8 M blocks decoded by a vCPU in the Rust workload, 0.6 to 0.7 M took another's place, and
/// the whole cache was emptied 20 to 25 times.)
pub const MAX_OPS: usize = 1 << 18;
pub const PAGES: usize = 64;
/// the most instructions in a block
pub const MOST: usize = 32;

pub struct Interp {
    /// the most decoded instructions kept before the cache is emptied (`MAX_OPS`, or less with many processors:
    /// the room is taken at once, 72 bytes an instruction, for every processor)
    pub max_ops: usize,
    pub table: Vec<Block>,
    pub ops: Vec<Op>,
    pub insns: Vec<Instruction>,
    pub raw: Vec<u8>,
    pub lazy: Lazy,
    pub pages: [Page; PAGES],
    // counts
    pub built: u64,
    /// of those: the slot held another block; the bytes had changed
    pub built_over: u64,
    pub built_changed: u64,
    pub resets: u64,
    pub by_handler: u64,
    pub by_reference: u64,
    pub missed: u64,
    pub chained: u64,
    pub reported: u64,
    pub left_unchecked: u64,
    pub ref_hist: std::collections::HashMap<Mnemonic, u64>,
    pub checked_ops: u64,
    pub mismatches: Vec<String>,
    pub mismatch_count: u64,
}

const NO_BLOCK: Block = Block {
    pa: u64::MAX,
    rip: 0,
    cpl: 0,
    first: 0,
    raw: 0,
    n: 0,
    bytes: 0,
    checked: 0,
    arrivals: 0,
};
const NO_PAGE: Page = Page {
    va: u64::MAX,
    cpl: 0,
    pa: 0,
    store: 0,
};

impl Interp {
    pub fn new(max_ops: usize) -> Interp {
        let max_ops = max_ops.clamp(4 * MOST, MAX_OPS);
        Interp {
            max_ops,
            table: vec![NO_BLOCK; BLOCKS],
            ops: Vec::with_capacity(max_ops),
            insns: Vec::with_capacity(max_ops),
            raw: Vec::new(),
            lazy: Lazy::default(),
            pages: [NO_PAGE; PAGES],
            built: 0,
            built_over: 0,
            built_changed: 0,
            resets: 0,
            by_handler: 0,
            by_reference: 0,
            missed: 0,
            chained: 0,
            reported: 0,
            left_unchecked: 0,
            ref_hist: Default::default(),
            checked_ops: 0,
            mismatches: Vec::new(),
            mismatch_count: 0,
        }
    }
    #[inline(always)]
    pub fn slot(pa: u64, rip: u64) -> usize {
        // (the same code is mapped at different addresses in different processes: each gets its own block)
        let h = pa ^ rip.rotate_left(21);
        ((h ^ (h >> 17)) as usize) & (BLOCKS - 1)
    }
    /// Where code pages are may have changed.
    pub fn forget_pages(&mut self) {
        for p in &mut self.pages {
            p.va = u64::MAX;
        }
    }
    /// Decode the block at `rip` (physical `pa`, its bytes at `at` in the store of `mem`) into `slot`. False: there is
    /// no instruction to decode there.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        &mut self,
        slot: usize,
        pa: u64,
        rip: u64,
        cpl: u8,
        mem: &tm_engine_api::PhysMem,
        at: u64,
        is_sys: fn(&Instruction) -> bool,
    ) -> bool {
        if self.ops.len() + MOST > self.max_ops {
            self.table.fill(NO_BLOCK);
            self.ops.clear();
            self.insns.clear();
            self.raw.clear();
            self.resets += 1;
        }
        let old = self.table[slot];
        if old.pa != u64::MAX {
            if old.pa == pa && old.rip == rip && old.cpl == cpl {
                self.built_changed += 1;
            } else {
                self.built_over += 1;
            }
        }
        let o = (rip & 0xfff) as usize;
        let (first, raw0) = (self.ops.len(), self.raw.len());
        let mut off = 0usize;
        let mut n = 0usize;
        while n < MOST && o + off <= 4096 - 16 {
            // (15 bytes inside the page: `at` is the byte at offset `o` of a page of RAM)
            let mut bytes = [0u8; 15];
            mem.read_store(at + off as u64, &mut bytes);
            let bytes = &bytes[..];
            let mut d = iced_x86::Decoder::with_ip(
                64,
                bytes,
                rip.wrapping_add(off as u64),
                iced_x86::DecoderOptions::NONE,
            );
            let i = d.decode();
            if i.is_invalid() {
                break;
            }
            let mut op = decode_op(&i, off as u16);
            let slow = is_sys(&i);
            if slow {
                op.kind = K::Slow;
            }
            self.ops.push(op);
            self.insns.push(i);
            self.raw.extend_from_slice(&bytes[..i.len()]);
            off += i.len();
            n += 1;
            if slow
                || !matches!(
                    i.flow_control(),
                    FlowControl::Next | FlowControl::ConditionalBranch
                )
            {
                break;
            }
        }
        if n == 0 {
            return false;
        }
        self.built += 1;
        self.table[slot] = Block {
            pa,
            rip,
            cpl,
            first: first as u32,
            raw: raw0 as u32,
            n: n as u16,
            bytes: off as u16,
            checked: 0,
            arrivals: 0,
        };
        true
    }
}

impl Default for Interp {
    fn default() -> Self {
        Self::new(MAX_OPS)
    }
}

/// Where the page of the instruction pointer is.
pub struct CodePage {
    /// linear address of the page (`u64::MAX`: not known)
    pub va: u64,
    pub cpl: u8,
    pub pa: u64,
    /// where the page is in the store
    pub store: u64,
}

/// Linear memory through the table of remembered translations; what the table does not cover is done by the
/// definition (`WalkMem`) and noted in `fills`. The table is in the engine's memory; the guest's bytes it leads to
/// are in the guest's memory, reached through the store (`PhysMem`).
pub struct TableMem<'a> {
    /// what offsets in the engine's memory are relative to (the tables are there)
    pub base: *mut u8,
    /// offsets of the supervisor's and the user's table
    pub tlb: [u64; 2],
    pub walk: WalkMem<'a>,
    pub fills: &'a mut Vec<(u64, u64, bool)>,
}

impl<'a> TableMem<'a> {
    #[inline(always)]
    fn entry(&self, st: &ArchState, va: u64) -> &TlbEntry {
        let k = (va >> 12) as usize & (TLB_SIZE - 1);
        // SAFETY: the tables are in the linear memory, `TLB_SIZE` entries each
        unsafe {
            &*(self
                .base
                .wrapping_add(self.tlb[(st.cpl() == 3) as usize] as usize)
                as *const TlbEntry)
                .wrapping_add(k)
        }
    }
    /// Where `va` is in the store, for its entry (the entry has the page's place in the guest's memory).
    #[inline(always)]
    fn at(&self, va: u64, e: &TlbEntry) -> u64 {
        va.wrapping_add(e.delta)
            .wrapping_sub(self.walk.mem.store_at())
    }
}

impl<'a> LinearMem for TableMem<'a> {
    #[inline]
    fn read(
        &mut self,
        st: &ArchState,
        va: u64,
        out: &mut [u8],
        supervisor: bool,
    ) -> Result<(), Exception> {
        let n = out.len();
        if !supervisor && n != 0 {
            let e = self.entry(st, va);
            if e.read == va.wrapping_add(n as u64 - 1) & !0xfff {
                // (the entry says the page is in the store at this place and may be read)
                let at = self.at(va, e);
                self.walk.mem.read_store(at, out);
                return Ok(());
            }
        }
        self.walk.read(st, va, out, supervisor)?;
        if !supervisor {
            self.fills.push((va, n as u64, false));
        }
        Ok(())
    }
    #[inline]
    fn write(
        &mut self,
        st: &ArchState,
        va: u64,
        data: &[u8],
        supervisor: bool,
    ) -> Result<(), Exception> {
        let n = data.len();
        if !supervisor && n != 0 {
            let e = self.entry(st, va);
            if e.write == va.wrapping_add(n as u64 - 1) & !0xfff {
                // (the entry says the page may be written directly: it holds no translated code)
                let at = self.at(va, e);
                self.walk.mem.write_store(at, data);
                return Ok(());
            }
        }
        self.walk.write(st, va, data, supervisor)?;
        if !supervisor {
            self.fills.push((va, n as u64, true));
        }
        Ok(())
    }
    #[inline]
    fn read_for_write(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Exception> {
        let n = out.len();
        if n != 0 {
            let e = self.entry(st, va);
            if e.write == va.wrapping_add(n as u64 - 1) & !0xfff {
                // (as in `read`)
                let at = self.at(va, e);
                self.walk.mem.read_store(at, out);
                return Ok(());
            }
        }
        self.walk.read_for_write(st, va, out)?;
        self.fills.push((va, n as u64, true));
        Ok(())
    }
    fn compare_exchange(
        &mut self,
        st: &ArchState,
        va: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<bool, Exception> {
        // (2026-11-23) Through the entry the load of the instruction used (`read_for_write`), as a processor uses
        // one translation for both: the load took the table's, this took the paging structures', and when the two
        // differed the instruction was executed again without end.
        let e = self.entry(st, va);
        if size != 0 && e.write == va.wrapping_add(size as u64 - 1) & !0xfff {
            let at = self.at(va, e);
            if self.walk.mem.store_aligned(at, size as u64) {
                // (the entry says the page is in the store at this place and may be written directly)
                return Ok(self.walk.mem.compare_exchange_store(at, size, old, new));
            }
        }
        self.walk.compare_exchange(st, va, size, old, new)
    }
    fn probe(
        &mut self,
        st: &ArchState,
        va: u64,
        len: u64,
        access: Access,
        supervisor: bool,
    ) -> Result<(), Exception> {
        self.walk.probe(st, va, len, access, supervisor)
    }
    fn fetch(&mut self, st: &ArchState, va: u64, out: &mut [u8; 15]) -> Result<usize, Exception> {
        self.walk.fetch(st, va, out)
    }
    fn platform(&mut self) -> &mut dyn Platform {
        self.walk.platform
    }
}

/// (kept for the type's users)
pub type Mem = PhysMem;
