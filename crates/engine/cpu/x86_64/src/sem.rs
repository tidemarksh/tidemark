//! x86-64 instruction semantics, written once against `Ops`. Integer, control flow, string and system parts here;
//! SSE in `sem_sse.rs`.

use crate::flags::{FlagKind, mask};
use crate::ops::{Bin, Cmp, Cond, Flow, Helper, Ops, RepCond, Un};
use iced_x86::{Instruction, Mnemonic, OpKind, Register};

/// A resolved operand location.
#[derive(Clone, Copy)]
pub enum Loc<V> {
    /// gpr index, size in bytes, high byte (AH CH DH BH)
    Reg(usize, u32, bool),
    Mem(V, u32),
    Imm(u64, u32),
}

#[inline]
pub fn gpr_info(r: Register) -> (usize, u32, bool) {
    let high = matches!(r, Register::AH | Register::CH | Register::DH | Register::BH);
    (r.full_register().number(), r.size() as u32, high)
}

pub fn get_reg<O: Ops>(o: &mut O, idx: usize, size: u32, high: bool) -> O::V {
    let v = o.gpr(idx);
    if high {
        let s = o.c(8);
        let x = o.bin(Bin::Shr, v, s);
        let m = o.c(0xff);
        return o.bin(Bin::And, x, m);
    }
    if size >= 8 {
        return v;
    }
    let m = o.c(mask(size));
    o.bin(Bin::And, v, m)
}

pub fn put_reg<O: Ops>(o: &mut O, idx: usize, size: u32, high: bool, v: O::V) {
    match size {
        8 => o.set_gpr(idx, v),
        4 => {
            let m = o.c(0xffff_ffff);
            let x = o.bin(Bin::And, v, m);
            o.set_gpr(idx, x)
        }
        _ => {
            let (shift, m) = if high {
                (8u64, 0xff00u64)
            } else {
                (0, mask(size))
            };
            let old = o.gpr(idx);
            let keep = o.c(!m);
            let old = o.bin(Bin::And, old, keep);
            let v = if shift > 0 {
                let s = o.c(shift);
                o.bin(Bin::Shl, v, s)
            } else {
                v
            };
            let mm = o.c(m);
            let v = o.bin(Bin::And, v, mm);
            let n = o.bin(Bin::Or, old, v);
            o.set_gpr(idx, n)
        }
    }
}

/// Effective address of the memory operand (with the fs/gs base when the segment is fs or gs).
pub fn ea<O: Ops>(o: &mut O, i: &Instruction) -> O::V {
    if let Some(a) = o.legacy_ea() {
        return a;
    }
    let a = ea_noseg(o, i);
    match i.memory_segment() {
        Register::FS => {
            let b = o.fs_base();
            o.bin(Bin::Add, a, b)
        }
        Register::GS => {
            let b = o.gs_base();
            o.bin(Bin::Add, a, b)
        }
        _ => a,
    }
}

pub fn ea_noseg<O: Ops>(o: &mut O, i: &Instruction) -> O::V {
    let base = i.memory_base();
    if base == Register::RIP {
        return o.code_addr(i.memory_displacement64());
    }
    if base == Register::EIP {
        let a = o.code_addr(i.memory_displacement64());
        let m = o.c(0xffff_ffff);
        return o.bin(Bin::And, a, m);
    }
    let mut a = o.c(i.memory_displacement64());
    if base != Register::None {
        let b = o.gpr(base.full_register().number());
        a = o.bin(Bin::Add, a, b);
    }
    let index = i.memory_index();
    if index != Register::None {
        let x = o.gpr(index.full_register().number());
        let s = i.memory_index_scale();
        let x = if s > 1 {
            let sh = o.c(s.trailing_zeros() as u64);
            o.bin(Bin::Shl, x, sh)
        } else {
            x
        };
        a = o.bin(Bin::Add, a, x);
    }
    if base.is_gpr32() || index.is_gpr32() {
        let m = o.c(0xffff_ffff);
        a = o.bin(Bin::And, a, m);
    }
    a
}

/// Size in bytes of operand n (registers and memory; immediates take the given default).
pub fn op_size(i: &Instruction, n: u32) -> u32 {
    match i.op_kind(n) {
        OpKind::Register => i.op_register(n).size() as u32,
        OpKind::Memory => i.memory_size().size() as u32,
        _ => 0,
    }
}

pub fn loc<O: Ops>(o: &mut O, i: &Instruction, n: u32) -> Loc<O::V> {
    match i.op_kind(n) {
        OpKind::Register => {
            let (r, s, h) = gpr_info(i.op_register(n));
            Loc::Reg(r, s, h)
        }
        OpKind::Memory => {
            let a = ea(o, i);
            Loc::Mem(a, i.memory_size().size() as u32)
        }
        _ => Loc::Imm(i.immediate(n), 0),
    }
}

pub fn get<O: Ops>(o: &mut O, l: Loc<O::V>) -> O::V {
    match l {
        Loc::Reg(r, s, h) => get_reg(o, r, s, h),
        Loc::Mem(a, s) => o.load(a, s),
        Loc::Imm(v, _) => o.c(v),
    }
}

/// the destination of a read-modify-write instruction (a memory operand is read with write intent)
pub fn getw<O: Ops>(o: &mut O, l: Loc<O::V>) -> O::V {
    match l {
        Loc::Mem(a, s) => o.load_w(a, s),
        other => get(o, other),
    }
}

pub fn put<O: Ops>(o: &mut O, l: Loc<O::V>, v: O::V) {
    match l {
        Loc::Reg(r, s, h) => put_reg(o, r, s, h, v),
        Loc::Mem(a, s) => o.store(a, s, v),
        Loc::Imm(..) => {}
    }
}

fn masked<O: Ops>(o: &mut O, v: O::V, size: u32) -> O::V {
    if size >= 8 {
        return v;
    }
    let m = o.c(mask(size));
    o.bin(Bin::And, v, m)
}

fn push<O: Ops>(o: &mut O, v: O::V, size: u32) {
    let sp = o.gpr(4);
    let d = o.c(size as u64);
    let sp = o.bin(Bin::Sub, sp, d);
    o.store(sp, size, v);
    o.set_gpr(4, sp);
}

fn pop<O: Ops>(o: &mut O, size: u32) -> O::V {
    let sp = o.gpr(4);
    let v = o.load(sp, size);
    let d = o.c(size as u64);
    let sp = o.bin(Bin::Add, sp, d);
    o.set_gpr(4, sp);
    v
}

fn cond_of(cc: iced_x86::ConditionCode) -> Cond {
    use iced_x86::ConditionCode as C;
    match cc {
        C::o => Cond::O,
        C::no => Cond::NO,
        C::b => Cond::B,
        C::ae => Cond::AE,
        C::e => Cond::E,
        C::ne => Cond::NE,
        C::be => Cond::BE,
        C::a => Cond::A,
        C::s => Cond::S,
        C::ns => Cond::NS,
        C::p => Cond::P,
        C::np => Cond::NP,
        C::l => Cond::L,
        C::ge => Cond::GE,
        C::le => Cond::LE,
        C::g => Cond::G,
        C::None => Cond::E,
    }
}

fn zero<O: Ops>(o: &mut O) -> O::V {
    o.c(0)
}

/// Execute one instruction. Returns how control continues.
pub fn exec<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    let next = i.next_ip();
    match i.mnemonic() {
        // CPUID does not expose CET_SS and CR4.CET cannot be set. RDSSPD/Q is a NOP in this state:
        // in particular it must not zero-extend the r32 destination or read/write its r64 destination.
        M::Nop
        | M::Endbr64
        | M::Endbr32
        | M::Rdsspd
        | M::Rdsspq
        | M::Prefetchnta
        | M::Prefetcht0
        | M::Prefetcht1
        | M::Prefetcht2
        | M::Prefetchw
        | M::Pause
        | M::Lfence
        | M::Sfence
        | M::Reservednop => Flow::Next,
        // no caches to flush; the page-fault check of the hardware (CLFLUSH counts as a read) is not made, so that
        // no device register is read
        M::Clflush => Flow::Next,
        M::Mfence => {
            /* single-vCPU interpreter: no reordering to fence; the translator emits atomic.fence */
            Flow::Next
        }
        // FWAIT: unmasked x87 exceptions are not modelled, so there is nothing to wait for
        M::Wait => Flow::Next,

        M::Mov => {
            let s = op_size(i, 0).max(1);
            let src = loc(o, i, 1);
            let v = get(o, src);
            let v = masked(o, v, s);
            let d = loc(o, i, 0);
            put(o, d, v);
            Flow::Next
        }
        M::Movzx => {
            let src = loc(o, i, 1);
            let v = get(o, src);
            let d = loc(o, i, 0);
            put(o, d, v);
            Flow::Next
        }
        M::Movsx | M::Movsxd => {
            let ss = op_size(i, 1);
            let ds = op_size(i, 0);
            let src = loc(o, i, 1);
            let v = get(o, src);
            let v = o.sext(v, ss * 8);
            let v = masked(o, v, ds);
            let d = loc(o, i, 0);
            put(o, d, v);
            Flow::Next
        }
        M::Lea => {
            let ds = op_size(i, 0);
            let a = ea_noseg(o, i);
            let a = masked(o, a, ds);
            let d = loc(o, i, 0);
            put(o, d, a);
            Flow::Next
        }
        M::Push => {
            // 2 or 8 bytes (66 68 iw, 66 6A ib and push r/m16 push two)
            let s = (-i.stack_pointer_increment()) as u32;
            let src = loc(o, i, 0);
            let v = get(o, src);
            push(o, v, s);
            Flow::Next
        }
        M::Pop => {
            let s = if op_size(i, 0) == 2 { 2 } else { 8 };
            if i.op_kind(0) == OpKind::Memory {
                // the destination address uses rsp after the increment; store before rsp is written
                let sp = o.gpr(4);
                let v = o.load(sp, s);
                let a = ea(o, i);
                let a = if i.memory_base() == Register::RSP {
                    let k = o.c(s as u64);
                    o.bin(Bin::Add, a, k)
                } else {
                    a
                };
                o.store(a, s, v);
                let k = o.c(s as u64);
                let sp = o.bin(Bin::Add, sp, k);
                o.set_gpr(4, sp);
                return Flow::Next;
            }
            let v = pop(o, s);
            let d = loc(o, i, 0);
            put(o, d, v);
            Flow::Next
        }
        M::Pushfq | M::Pushf => {
            let f = o.rflags();
            let m = o.c(0x00fc_ffd5 | 0x2);
            let f = o.bin(Bin::And, f, m);
            push(o, f, if i.mnemonic() == M::Pushf { 2 } else { 8 });
            Flow::Next
        }
        M::Popfq | M::Popf => {
            let v = pop(o, if i.mnemonic() == M::Popf { 2 } else { 8 });
            o.set_rflags(v);
            Flow::Next
        }
        M::Lahf => {
            let f = o.flags();
            let m = o.c(0xd5);
            let f = o.bin(Bin::And, f, m);
            let two = o.c(2);
            let f = o.bin(Bin::Or, f, two);
            put_reg(o, 0, 1, true, f);
            Flow::Next
        }
        M::Sahf => {
            let ah = get_reg(o, 0, 1, true);
            let m = o.c(0xd5);
            let ah = o.bin(Bin::And, ah, m);
            let f = o.flags_merge();
            let k = o.c(!0xd5u64);
            let f = o.bin(Bin::And, f, k);
            let f = o.bin(Bin::Or, f, ah);
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Leave => {
            // 66 C9: rsp = rbp, then a 16-bit pop into BP (the rest of RBP is kept)
            let size = if i.code() == iced_x86::Code::Leavew {
                2
            } else {
                8
            };
            let bp = o.gpr(5);
            let v = o.load(bp, size);
            let k = o.c(size as u64);
            let sp = o.bin(Bin::Add, bp, k);
            o.set_gpr(4, sp);
            if size == 2 {
                put_reg(o, 5, 2, false, v)
            } else {
                o.set_gpr(5, v)
            }
            Flow::Next
        }
        M::Enter => {
            // push rbp; copy level - 1 frame pointers from the old frame; push the new frame pointer (level > 0);
            // rbp = the new frame; rsp -= size. All memory accesses come before the register writes.
            let size: u64 = if i.code() == iced_x86::Code::Enterw_imm16_imm8 {
                2
            } else {
                8
            };
            let alloc = i.immediate(0) & 0xffff;
            let level = i.immediate(1) & 31;
            let sp0 = o.gpr(4);
            let bp0 = o.gpr(5);
            let sz = o.c(size);
            let mut sp = o.bin(Bin::Sub, sp0, sz);
            o.store(sp, size as u32, bp0);
            let frame = sp;
            if level > 0 {
                for k in 1..level {
                    let off = o.c(size * k);
                    let a = o.bin(Bin::Sub, bp0, off);
                    let v = o.load(a, size as u32);
                    sp = o.bin(Bin::Sub, sp, sz);
                    o.store(sp, size as u32, v);
                }
                sp = o.bin(Bin::Sub, sp, sz);
                o.store(sp, size as u32, frame);
            }
            let al = o.c(alloc);
            let sp = o.bin(Bin::Sub, sp, al);
            if size == 2 {
                put_reg(o, 5, 2, false, frame)
            } else {
                o.set_gpr(5, frame)
            }
            o.set_gpr(4, sp);
            Flow::Next
        }
        M::Call => {
            let r = o.code_addr(next);
            if i.op_kind(0) == OpKind::NearBranch64 {
                push(o, r, 8);
                Flow::Call(i.near_branch64())
            } else {
                let src = loc(o, i, 0);
                let t = get(o, src);
                push(o, r, 8);
                Flow::CallInd(t)
            }
        }
        M::Ret => {
            let t = pop(o, 8);
            if i.op_count() == 1 {
                let sp = o.gpr(4);
                let d = o.c(i.immediate(0));
                let sp = o.bin(Bin::Add, sp, d);
                o.set_gpr(4, sp);
            }
            Flow::Ret(t)
        }
        M::Jmp => {
            if i.op_kind(0) == OpKind::NearBranch64 {
                Flow::Jump(i.near_branch64())
            } else {
                let src = loc(o, i, 0);
                let t = get(o, src);
                Flow::JumpInd(t)
            }
        }
        M::Ja
        | M::Jae
        | M::Jb
        | M::Jbe
        | M::Je
        | M::Jne
        | M::Jg
        | M::Jge
        | M::Jl
        | M::Jle
        | M::Jo
        | M::Jno
        | M::Jp
        | M::Jnp
        | M::Js
        | M::Jns => {
            let c = o.cond(cond_of(i.condition_code()));
            Flow::Branch(c, i.near_branch64())
        }
        M::Jrcxz | M::Jecxz => {
            let cx = o.gpr(1);
            let cx = if i.mnemonic() == M::Jecxz {
                masked(o, cx, 4)
            } else {
                cx
            };
            let z = zero(o);
            let c = o.cmp(Cmp::Eq, cx, z);
            Flow::Branch(c, i.near_branch64())
        }
        M::Loop | M::Loope | M::Loopne => {
            let cx = o.gpr(1);
            let one = o.c(1);
            let cx = o.bin(Bin::Sub, cx, one);
            o.set_gpr(1, cx);
            let z = zero(o);
            let mut c = o.cmp(Cmp::Ne, cx, z);
            if i.mnemonic() != M::Loop {
                let zf = o.cond(if i.mnemonic() == M::Loope {
                    Cond::E
                } else {
                    Cond::NE
                });
                let a = o.b2v(c);
                let b = o.b2v(zf);
                let ab = o.bin(Bin::And, a, b);
                let z = zero(o);
                c = o.cmp(Cmp::Ne, ab, z);
            }
            Flow::Branch(c, i.near_branch64())
        }

        M::Add | M::Sub | M::And | M::Or | M::Xor | M::Adc | M::Sbb | M::Cmp | M::Test => {
            let s = op_size(i, 0);
            let d = loc(o, i, 0);
            let a = if matches!(i.mnemonic(), M::Cmp | M::Test) {
                get(o, d)
            } else {
                getw(o, d)
            };
            let src = loc(o, i, 1);
            let b = get(o, src);
            let b = masked(o, b, s);
            let z = zero(o);
            let (r, kind, extra) = match i.mnemonic() {
                M::Add => (o.bin(Bin::Add, a, b), FlagKind::Add, z),
                M::Sub | M::Cmp => (o.bin(Bin::Sub, a, b), FlagKind::Sub, z),
                M::And | M::Test => (o.bin(Bin::And, a, b), FlagKind::Logic, z),
                M::Or => (o.bin(Bin::Or, a, b), FlagKind::Logic, z),
                M::Xor => (o.bin(Bin::Xor, a, b), FlagKind::Logic, z),
                M::Adc => {
                    let c = o.carry();
                    let t = o.bin(Bin::Add, a, b);
                    (o.bin(Bin::Add, t, c), FlagKind::Adc, c)
                }
                _ => {
                    let c = o.carry();
                    let t = o.bin(Bin::Sub, a, b);
                    (o.bin(Bin::Sub, t, c), FlagKind::Sbb, c)
                }
            };
            let r = masked(o, r, s);
            // the store (which can fault) before the flags: a fault leaves no register or flag written
            if !matches!(i.mnemonic(), M::Cmp | M::Test) {
                put(o, d, r);
            }
            o.set_flags(kind, s, a, b, r, extra);
            Flow::Next
        }
        M::Inc | M::Dec => {
            let s = op_size(i, 0);
            let d = loc(o, i, 0);
            let a = getw(o, d);
            let one = o.c(1);
            let r = if i.mnemonic() == M::Inc {
                o.bin(Bin::Add, a, one)
            } else {
                o.bin(Bin::Sub, a, one)
            };
            let r = masked(o, r, s);
            let cf = o.carry_merge();
            put(o, d, r);
            o.set_flags(
                if i.mnemonic() == M::Inc {
                    FlagKind::Inc
                } else {
                    FlagKind::Dec
                },
                s,
                a,
                one,
                r,
                cf,
            );
            Flow::Next
        }
        M::Not => {
            let s = op_size(i, 0);
            let d = loc(o, i, 0);
            let a = getw(o, d);
            let r = o.un(Un::Not, a);
            let r = masked(o, r, s);
            put(o, d, r);
            Flow::Next
        }
        M::Neg => {
            let s = op_size(i, 0);
            let d = loc(o, i, 0);
            let a = getw(o, d);
            let z = zero(o);
            let r = o.bin(Bin::Sub, z, a);
            let r = masked(o, r, s);
            put(o, d, r);
            o.set_flags(FlagKind::Sub, s, z, a, r, z);
            Flow::Next
        }
        M::Shl | M::Sal | M::Shr | M::Sar | M::Rol | M::Ror => shift(o, i),
        M::Shld | M::Shrd => shift_double(o, i),
        M::Rcl | M::Rcr => rotate_carry(o, i),
        M::Cmpxchg8b => {
            // EDX:EAX against m64: equal: m64 = ECX:EBX, ZF = 1; else EDX:EAX = m64 (zero-extended), ZF = 0. The
            // memory is written either way (with the old value when unequal), as the processor does.
            let a = ea(o, i);
            let old = o.load_w(a, 8);
            let m32 = o.c(0xffff_ffff);
            let s32 = o.c(32);
            let ax = o.gpr(0);
            let dx = o.gpr(2);
            let exp = {
                let l = o.bin(Bin::And, ax, m32);
                let h = o.bin(Bin::Shl, dx, s32);
                o.bin(Bin::Or, l, h)
            };
            let eq = o.cmp(Cmp::Eq, old, exp);
            let new = {
                let bx = o.gpr(3);
                let cx = o.gpr(1);
                let l = o.bin(Bin::And, bx, m32);
                let h = o.bin(Bin::Shl, cx, s32);
                o.bin(Bin::Or, l, h)
            };
            let w = o.select(eq, new, old);
            o.store(a, 8, w);
            let lo = o.bin(Bin::And, old, m32);
            let hi = o.bin(Bin::Shr, old, s32);
            let rax = o.select(eq, ax, lo);
            let rdx = o.select(eq, dx, hi);
            o.set_gpr(0, rax);
            o.set_gpr(2, rdx);
            let f = o.flags_merge();
            let keep = o.c(!crate::flags::ZF);
            let f = o.bin(Bin::And, f, keep);
            let zf = o.b2v(eq);
            let six = o.c(6);
            let zf = o.bin(Bin::Shl, zf, six);
            let f = o.bin(Bin::Or, f, zf);
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Cmpxchg16b => {
            // RDX:RAX against m128: equal: m128 = RCX:RBX, ZF = 1; else RDX:RAX = m128, ZF = 0 (the helper writes the
            // memory, atomically, either way)
            let a = ea(o, i);
            let (ax, dx, bx, cx) = (o.gpr(0), o.gpr(2), o.gpr(3), o.gpr(1));
            let eq = o.helper(Helper::Cmpxchg16, &[a, ax, dx, bx, cx]);
            let lo = o.helper_out(0);
            let hi = o.helper_out(1);
            let z = o.c(0);
            let eqb = o.cmp(Cmp::Ne, eq, z);
            let rax = o.select(eqb, ax, lo);
            let rdx = o.select(eqb, dx, hi);
            o.set_gpr(0, rax);
            o.set_gpr(2, rdx);
            let f = o.flags_merge();
            let keep = o.c(!crate::flags::ZF);
            let f = o.bin(Bin::And, f, keep);
            let six = o.c(6);
            let zf = o.bin(Bin::Shl, eq, six);
            let f = o.bin(Bin::Or, f, zf);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Imul => imul(o, i),
        M::Mul => {
            let s = op_size(i, 0);
            let src = loc(o, i, 0);
            let b = get(o, src);
            mul_wide(o, s, b, false);
            Flow::Next
        }
        M::Div | M::Idiv => divide(o, i),
        M::Cbw | M::Cwde | M::Cdqe => {
            let (from, to) = match i.mnemonic() {
                M::Cbw => (1, 2),
                M::Cwde => (2, 4),
                _ => (4, 8),
            };
            let a = get_reg(o, 0, from, false);
            let v = o.sext(a, from * 8);
            let v = masked(o, v, to);
            put_reg(o, 0, to, false, v);
            Flow::Next
        }
        M::Cwd | M::Cdq | M::Cqo => {
            let s = match i.mnemonic() {
                M::Cwd => 2,
                M::Cdq => 4,
                _ => 8,
            };
            let a = get_reg(o, 0, s, false);
            let a = o.sext(a, s * 8);
            let sh = o.c(63);
            let v = o.bin(Bin::Sar, a, sh);
            let v = masked(o, v, s);
            put_reg(o, 2, s, false, v);
            Flow::Next
        }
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
        | M::Setns => {
            let c = o.cond(cond_of(i.condition_code()));
            let v = o.b2v(c);
            let d = loc(o, i, 0);
            put(o, d, v);
            Flow::Next
        }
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
        | M::Cmovns => {
            let s = op_size(i, 0);
            let c = o.cond(cond_of(i.condition_code()));
            let src = loc(o, i, 1);
            let b = get(o, src);
            let d = loc(o, i, 0);
            let a = get(o, d);
            let v = o.select(c, b, a);
            let v = masked(o, v, s);
            put(o, d, v); // a 32-bit cmov zero-extends even when the condition is false
            Flow::Next
        }
        M::Xchg => {
            let a_l = loc(o, i, 0);
            let b_l = loc(o, i, 1);
            let a = getw(o, a_l);
            let b = getw(o, b_l);
            if matches!(b_l, Loc::Mem(..)) {
                put(o, b_l, a);
                put(o, a_l, b);
            } else {
                put(o, a_l, b);
                put(o, b_l, a);
            }
            Flow::Next
        }
        M::Xadd => {
            let s = op_size(i, 0);
            let d = loc(o, i, 0);
            let src = loc(o, i, 1);
            let a = getw(o, d);
            let b = get(o, src);
            let r = o.bin(Bin::Add, a, b);
            let r = masked(o, r, s);
            let z = zero(o);
            if matches!(d, Loc::Mem(..)) {
                put(o, d, r);
                put(o, src, a);
            } else {
                put(o, src, a);
                put(o, d, r);
            }
            o.set_flags(FlagKind::Add, s, a, b, r, z);
            Flow::Next
        }
        M::Cmpxchg => {
            let s = op_size(i, 0);
            let d = loc(o, i, 0);
            let src = loc(o, i, 1);
            let cur = getw(o, d);
            let acc = get_reg(o, 0, s, false);
            let r = o.bin(Bin::Sub, acc, cur);
            let r = masked(o, r, s);
            let z = zero(o);
            let eq = o.cmp(Cmp::Eq, acc, cur);
            let new = get(o, src);
            // a memory destination is always written (with the old value when unequal), as hardware does; a register
            // destination only when equal (a 32-bit one keeps its upper half otherwise)
            if matches!(d, Loc::Mem(..)) {
                let w = o.select(eq, new, cur);
                put(o, d, w);
            } else {
                o.if_then(eq, &mut |o| put(o, d, new));
            }
            o.set_flags(FlagKind::Sub, s, acc, cur, r, z);
            let ne = o.not_b(eq);
            o.if_then(ne, &mut |o| put_reg(o, 0, s, false, cur));
            Flow::Next
        }
        M::Bswap => {
            let s = op_size(i, 0);
            let d = loc(o, i, 0);
            let a = get(o, d);
            let r = o.un(if s == 8 { Un::Bswap64 } else { Un::Bswap32 }, a);
            put(o, d, r);
            Flow::Next
        }
        M::Bt | M::Bts | M::Btr | M::Btc => bit_test(o, i),
        M::Bsf | M::Bsr | M::Tzcnt | M::Lzcnt | M::Popcnt => bit_scan(o, i),
        M::Cld => {
            o.set_df(false);
            Flow::Next
        }
        M::Std => {
            o.set_df(true);
            Flow::Next
        }
        M::Clc | M::Stc | M::Cmc => {
            // CF cleared, set or flipped; the other arithmetic flags kept
            let f = o.flags_merge();
            let one = o.c(1);
            let f = match i.mnemonic() {
                M::Clc => {
                    let m = o.c(!1u64);
                    o.bin(Bin::And, f, m)
                }
                M::Stc => o.bin(Bin::Or, f, one),
                _ => o.bin(Bin::Xor, f, one),
            };
            let z = o.c(0);
            o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            Flow::Next
        }
        M::Movsb
        | M::Movsw
        | M::Movsd
        | M::Movsq
        | M::Stosb
        | M::Stosw
        | M::Stosd
        | M::Stosq
        | M::Lodsb
        | M::Lodsw
        | M::Lodsd
        | M::Lodsq
        | M::Cmpsb
        | M::Cmpsw
        | M::Cmpsd
        | M::Cmpsq
        | M::Scasb
        | M::Scasw
        | M::Scasd
        | M::Scasq
            if !(i.mnemonic() == M::Movsd
                && i.op_count() == 2
                && i.op_kind(0) != OpKind::MemoryESRDI)
                && !(i.mnemonic() == M::Cmpsd && i.op_count() == 3) =>
        {
            string_op(o, i)
        }
        M::Syscall => Flow::Syscall,
        M::Cpuid => {
            let a = o.gpr(0);
            let c = o.gpr(1);
            o.helper(Helper::Cpuid, &[a, c]);
            for (k, r) in [0usize, 3, 1, 2].into_iter().enumerate() {
                let v = o.helper_out(k);
                put_reg(o, r, 4, false, v);
            }
            Flow::Next
        }
        M::Rdtsc => {
            let t = o.helper(Helper::Rdtsc, &[]);
            let lo = masked(o, t, 4);
            let sh = o.c(32);
            let hi = o.bin(Bin::Shr, t, sh);
            o.set_gpr(0, lo);
            o.set_gpr(2, hi);
            Flow::Next
        }
        M::Ud2 => Flow::Exception(6, 0),
        M::Hlt => Flow::Halt,
        M::Int3 => Flow::Exception(3, 0),
        _ => crate::sem_sse::exec_sse(o, i),
    }
}

fn shift<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    let s = op_size(i, 0);
    let bits = s * 8;
    let d = loc(o, i, 0);
    let a = getw(o, d);
    let cnt_mask = if s == 8 { 63 } else { 31 };
    let count_known = match i.op_kind(1) {
        OpKind::Register => None,
        _ => Some(i.immediate(1) & cnt_mask),
    };
    let cnt = match count_known {
        Some(c) => o.c(c),
        None => {
            let c = o.gpr(1);
            let m = o.c(cnt_mask);
            o.bin(Bin::And, c, m)
        }
    };
    let m = i.mnemonic();
    // result, then (after the store) the flags
    let result = |o: &mut O, a: O::V, cnt: O::V| -> O::V {
        match m {
            M::Shl | M::Sal => {
                let r = o.bin(Bin::Shl, a, cnt);
                masked(o, r, s)
            }
            M::Shr => o.bin(Bin::Shr, a, cnt),
            M::Sar => {
                let sa = o.sext(a, bits);
                let r = o.bin(Bin::Sar, sa, cnt);
                masked(o, r, s)
            }
            M::Rol | M::Ror => {
                // rotate within the operand size: count modulo the size
                let bm = o.c(bits as u64 - 1);
                let c = o.bin(Bin::And, cnt, bm);
                let bitsv = o.c(bits as u64);
                let inv = o.bin(Bin::Sub, bitsv, c);
                let inv = o.bin(Bin::And, inv, bm);
                let (l, r) = if m == M::Rol {
                    (o.bin(Bin::Shl, a, c), o.bin(Bin::Shr, a, inv))
                } else {
                    (o.bin(Bin::Shr, a, c), o.bin(Bin::Shl, a, inv))
                };
                let r = o.bin(Bin::Or, l, r);
                masked(o, r, s)
            }
            _ => unreachable!(),
        }
    };
    let flags = |o: &mut O, a: O::V, cnt: O::V, r: O::V| {
        match m {
            M::Shl | M::Sal => {
                let z = o.c(0);
                o.set_flags(FlagKind::Shl, s, a, cnt, r, z)
            }
            M::Shr => {
                let z = o.c(0);
                o.set_flags(FlagKind::Shr, s, a, cnt, r, z)
            }
            M::Sar => {
                let z = o.c(0);
                o.set_flags(FlagKind::Sar, s, a, cnt, r, z)
            }
            _ => {
                // rotates: CF = bit rotated into the end, OF (count 1) defined; other flags unchanged
                let f = o.flags_merge();
                let keep = o.c(!(crate::flags::CF | crate::flags::OF));
                let f = o.bin(Bin::And, f, keep);
                let one = o.c(1);
                let cfv = if m == M::Rol {
                    o.bin(Bin::And, r, one)
                } else {
                    let sh = o.c(bits as u64 - 1);
                    let t = o.bin(Bin::Shr, r, sh);
                    o.bin(Bin::And, t, one)
                };
                let msb = {
                    let sh = o.c(bits as u64 - 1);
                    let t = o.bin(Bin::Shr, r, sh);
                    o.bin(Bin::And, t, one)
                };
                let of = if m == M::Rol {
                    o.bin(Bin::Xor, msb, cfv)
                } else {
                    let sh = o.c(bits as u64 - 2);
                    let t = o.bin(Bin::Shr, r, sh);
                    let t = o.bin(Bin::And, t, one);
                    o.bin(Bin::Xor, msb, t)
                };
                let elev = o.c(11);
                let of = o.bin(Bin::Shl, of, elev);
                let f = o.bin(Bin::Or, f, cfv);
                let f = o.bin(Bin::Or, f, of);
                let z = o.c(0);
                o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
            }
        }
    };
    // a 32-bit register destination is written (zero-extended) even when the count is 0
    let zext32 = s == 4 && matches!(d, Loc::Reg(..));
    match count_known {
        Some(0) => {
            if zext32 {
                put(o, d, a);
            }
        }
        Some(_) => {
            let r = result(o, a, cnt);
            put(o, d, r);
            flags(o, a, cnt, r);
        }
        None => {
            let z = o.c(0);
            let nz = o.cmp(Cmp::Ne, cnt, z);
            o.if_then(nz, &mut |o| {
                let r = result(o, a, cnt);
                put(o, d, r);
                flags(o, a, cnt, r);
            });
            if zext32 {
                let is0 = o.cmp(Cmp::Eq, cnt, z);
                o.if_then(is0, &mut |o| put(o, d, a));
            }
        }
    }
    Flow::Next
}

/// RCL / RCR: rotation through CF over size*8 + 1 bits. RCR by n is RCL by size*8 + 1 - n. With m in 1..=bits:
/// r = (a << m) | (CF << (m - 1)) | (a >> (bits + 1 - m)), CF' = bit bits - m of a; the shifts are split so that
/// every amount is below 64.
fn rotate_carry<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    let s = op_size(i, 0);
    let bits = s * 8;
    let d = loc(o, i, 0);
    let a = getw(o, d);
    let cnt_mask = if s == 8 { 63 } else { 31 };
    let raw = match i.op_kind(1) {
        OpKind::Register => {
            let c = o.gpr(1);
            let m = o.c(cnt_mask);
            o.bin(Bin::And, c, m)
        }
        _ => o.c(i.immediate(1) & cnt_mask),
    };
    // byte and word operands: the count modulo 9 / 17 (n < 32: n / 9 = (n * 57) >> 9, n / 17 = (n * 61) >> 10)
    let n = match s {
        1 | 2 => {
            let (k, sh, q) = if s == 1 { (57, 9, 9) } else { (61, 10, 17) };
            let kv = o.c(k);
            let t = o.bin(Bin::Mul, raw, kv);
            let shv = o.c(sh);
            let t = o.bin(Bin::Shr, t, shv);
            let qv = o.c(q);
            let t = o.bin(Bin::Mul, t, qv);
            o.bin(Bin::Sub, raw, t)
        }
        _ => raw,
    };
    let rcr = i.mnemonic() == Mnemonic::Rcr;
    let z = o.c(0);
    // a 32-bit register destination is written (zero-extended) even when the count is 0
    if s == 4 && matches!(d, Loc::Reg(..)) {
        let is0 = o.cmp(Cmp::Eq, n, z);
        o.if_then(is0, &mut |o| put(o, d, a));
    }
    let nz = o.cmp(Cmp::Ne, n, z);
    o.if_then(nz, &mut |o| {
        let one = o.c(1);
        let m = if rcr {
            let b1 = o.c(bits as u64 + 1);
            o.bin(Bin::Sub, b1, n)
        } else {
            n
        };
        let cf = o.carry();
        let m1 = o.bin(Bin::Sub, m, one);
        let x1 = o.bin(Bin::Shl, a, m1);
        let x1 = o.bin(Bin::Shl, x1, one);
        let x2 = o.bin(Bin::Shl, cf, m1);
        let bv = o.c(bits as u64);
        let inv = o.bin(Bin::Sub, bv, m);
        let a1 = o.bin(Bin::Shr, a, one);
        let x3 = o.bin(Bin::Shr, a1, inv);
        let r = o.bin(Bin::Or, x1, x2);
        let r = o.bin(Bin::Or, r, x3);
        let r = masked(o, r, s);
        let cfo = o.bin(Bin::Shr, a, inv);
        let cfo = o.bin(Bin::And, cfo, one);
        put(o, d, r);
        // OF (defined for a count of 1): RCL: MSB(r) xor CF'; RCR: the two top bits of r
        let top = o.c(bits as u64 - 1);
        let msb = o.bin(Bin::Shr, r, top);
        let msb = o.bin(Bin::And, msb, one);
        let of = if rcr {
            let t2 = o.c(bits as u64 - 2);
            let t = o.bin(Bin::Shr, r, t2);
            let t = o.bin(Bin::And, t, one);
            o.bin(Bin::Xor, msb, t)
        } else {
            o.bin(Bin::Xor, msb, cfo)
        };
        let f = o.flags_merge();
        let keep = o.c(!(crate::flags::CF | crate::flags::OF));
        let f = o.bin(Bin::And, f, keep);
        let elev = o.c(11);
        let of = o.bin(Bin::Shl, of, elev);
        let f = o.bin(Bin::Or, f, cfo);
        let f = o.bin(Bin::Or, f, of);
        let z = o.c(0);
        o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
    });
    Flow::Next
}

fn shift_double<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    let s = op_size(i, 0);
    let bits = s * 8;
    let d = loc(o, i, 0);
    let a = getw(o, d);
    let src = loc(o, i, 1);
    let b = get(o, src);
    let cnt_mask = if s == 8 { 63 } else { 31 };
    let cnt = if i.op_kind(2) == OpKind::Register {
        let c = o.gpr(1);
        let m = o.c(cnt_mask);
        o.bin(Bin::And, c, m)
    } else {
        o.c(i.immediate(2) & cnt_mask)
    };
    let left = i.mnemonic() == Mnemonic::Shld;
    let z = o.c(0);
    if s == 4 && matches!(d, Loc::Reg(..)) {
        let is0 = o.cmp(Cmp::Eq, cnt, z);
        o.if_then(is0, &mut |o| put(o, d, a));
    }
    let nz = o.cmp(Cmp::Ne, cnt, z);
    o.if_then(nz, &mut |o| {
        let bitsv = o.c(bits as u64);
        let inv = o.bin(Bin::Sub, bitsv, cnt);
        let r = if left {
            let x = o.bin(Bin::Shl, a, cnt);
            let y = o.bin(Bin::Shr, b, inv);
            o.bin(Bin::Or, x, y)
        } else {
            let x = o.bin(Bin::Shr, a, cnt);
            let y = o.bin(Bin::Shl, b, inv);
            o.bin(Bin::Or, x, y)
        };
        let r = masked(o, r, s);
        let z = o.c(0);
        put(o, d, r);
        o.set_flags(
            if left { FlagKind::Shl } else { FlagKind::Shr },
            s,
            a,
            cnt,
            r,
            z,
        );
    });
    Flow::Next
}

fn mul_wide<O: Ops>(o: &mut O, s: u32, b: O::V, signed: bool) {
    let a = get_reg(o, 0, s, false);
    if s == 8 {
        let lo = o.bin(Bin::Mul, a, b);
        let hi = o.bin(if signed { Bin::MulHiS } else { Bin::MulHiU }, a, b);
        let of = if signed {
            let sh = o.c(63);
            let ext = o.bin(Bin::Sar, lo, sh);
            o.cmp(Cmp::Ne, hi, ext)
        } else {
            let z = o.c(0);
            o.cmp(Cmp::Ne, hi, z)
        };
        let ofv = o.b2v(of);
        let z = o.c(0);
        o.set_flags(FlagKind::Mul, 8, a, b, lo, ofv);
        let _ = z;
        o.set_gpr(0, lo);
        o.set_gpr(2, hi);
        return;
    }
    let (a, b) = if signed {
        (o.sext(a, s * 8), o.sext(b, s * 8))
    } else {
        (a, b)
    };
    let p = o.bin(Bin::Mul, a, b);
    let lo = masked(o, p, s);
    let sh = o.c(s as u64 * 8);
    let hi = o.bin(if signed { Bin::Sar } else { Bin::Shr }, p, sh);
    let hi = masked(o, hi, s);
    let of = if signed {
        let lx = o.sext(lo, s * 8);
        o.cmp(Cmp::Ne, lx, p)
    } else {
        let z = o.c(0);
        o.cmp(Cmp::Ne, hi, z)
    };
    let ofv = o.b2v(of);
    o.set_flags(FlagKind::Mul, s, a, b, lo, ofv);
    if s == 1 {
        // AX = AL * src
        let sh8 = o.c(8);
        let h = o.bin(Bin::Shl, hi, sh8);
        let ax = o.bin(Bin::Or, h, lo);
        put_reg(o, 0, 2, false, ax);
    } else {
        put_reg(o, 0, s, false, lo);
        put_reg(o, 2, s, false, hi);
    }
}

fn imul<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    let s = op_size(i, 0);
    if i.op_count() == 1 {
        let src = loc(o, i, 0);
        let b = get(o, src);
        mul_wide(o, s, b, true);
        return Flow::Next;
    }
    let (a, b) = if i.op_count() == 2 {
        let d = loc(o, i, 0);
        let a = get(o, d);
        let src = loc(o, i, 1);
        (a, get(o, src))
    } else {
        let src = loc(o, i, 1);
        let a = get(o, src);
        (a, o.c(i.immediate(2)))
    };
    let sa = o.sext(a, s * 8);
    let sb = o.sext(b, s * 8);
    let p = o.bin(Bin::Mul, sa, sb);
    let r = masked(o, p, s);
    let of = if s == 8 {
        let hi = o.bin(Bin::MulHiS, sa, sb);
        let sh = o.c(63);
        let ext = o.bin(Bin::Sar, p, sh);
        o.cmp(Cmp::Ne, hi, ext)
    } else {
        let rx = o.sext(r, s * 8);
        o.cmp(Cmp::Ne, rx, p)
    };
    let ofv = o.b2v(of);
    o.set_flags(FlagKind::Mul, s, a, b, r, ofv);
    let d = loc(o, i, 0);
    put(o, d, r);
    Flow::Next
}

fn divide<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    let s = op_size(i, 0);
    let signed = i.mnemonic() == Mnemonic::Idiv;
    let src = loc(o, i, 0);
    let dv = get(o, src);
    let (hi, lo) = if s == 1 {
        let ax = get_reg(o, 0, 2, false);
        let sh = o.c(8);
        let h = o.bin(Bin::Shr, ax, sh);
        let l = masked(o, ax, 1);
        (h, l)
    } else {
        (get_reg(o, 2, s, false), get_reg(o, 0, s, false))
    };
    let sz = o.c(s as u64);
    let (qh, rh) = if signed {
        (Helper::DivS, Helper::DivRemS)
    } else {
        (Helper::DivU, Helper::DivRemU)
    };
    // the helper raises #DE (division by zero or quotient overflow) itself
    let q = o.helper(qh, &[hi, lo, dv, sz]);
    let r = o.helper(rh, &[hi, lo, dv, sz]);
    if s == 1 {
        let sh = o.c(8);
        let r8 = o.bin(Bin::Shl, r, sh);
        let ax = o.bin(Bin::Or, r8, q);
        put_reg(o, 0, 2, false, ax);
    } else {
        put_reg(o, 0, s, false, q);
        put_reg(o, 2, s, false, r);
    }
    Flow::Next
}

fn bit_test<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    let s = op_size(i, 0);
    let bits = (s * 8) as u64;
    let off_reg = i.op_kind(1) == OpKind::Register;
    let off = {
        let l = loc(o, i, 1);
        get(o, l)
    };
    let d = if i.op_kind(0) == OpKind::Memory && off_reg {
        // memory bit string: the register offset may address beyond the operand (signed)
        let a = ea(o, i);
        let so = o.sext(off, s * 8);
        let sh = o.c(match s {
            2 => 4,
            4 => 5,
            _ => 6,
        });
        let w = o.bin(Bin::Sar, so, sh);
        let sz = o.c(s as u64);
        let wb = o.bin(Bin::Mul, w, sz);
        let a = o.bin(Bin::Add, a, wb);
        Loc::Mem(a, s)
    } else {
        loc(o, i, 0)
    };
    let bm = o.c(bits - 1);
    let bitn = o.bin(Bin::And, off, bm);
    let v = if i.mnemonic() == M::Bt {
        get(o, d)
    } else {
        getw(o, d)
    };
    let t = o.bin(Bin::Shr, v, bitn);
    let one = o.c(1);
    let cf = o.bin(Bin::And, t, one);
    let bit = o.bin(Bin::Shl, one, bitn);
    let nv = match i.mnemonic() {
        M::Bts => Some(o.bin(Bin::Or, v, bit)),
        M::Btr => {
            let nb = o.un(Un::Not, bit);
            Some(o.bin(Bin::And, v, nb))
        }
        M::Btc => Some(o.bin(Bin::Xor, v, bit)),
        _ => None,
    };
    if let Some(nv) = nv {
        let nv = masked(o, nv, s);
        put(o, d, nv);
    }
    // CF = bit; ZF unchanged; OF SF AF PF undefined (kept as they were)
    let f = o.flags_merge();
    let k = o.c(!1u64);
    let f = o.bin(Bin::And, f, k);
    let f = o.bin(Bin::Or, f, cf);
    let z = o.c(0);
    o.set_flags(FlagKind::Explicit, 8, z, z, f, z);
    Flow::Next
}

fn bit_scan<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    let s = op_size(i, 0);
    let bits = (s * 8) as u64;
    let src = loc(o, i, 1);
    let v = get(o, src);
    let v = masked(o, v, s);
    let z = o.c(0);
    let is0 = o.cmp(Cmp::Eq, v, z);
    let is0v = o.b2v(is0);
    let d = loc(o, i, 0);
    let six = o.c(6);
    let zf = o.bin(Bin::Shl, is0v, six);
    match i.mnemonic() {
        M::Bsf | M::Bsr => {
            // destination unchanged when the source is zero (as hardware does); ZF = (src == 0); other flags undefined
            let r = if i.mnemonic() == M::Bsf {
                o.un(Un::Ctz64, v)
            } else {
                let c = o.un(Un::Clz64, v);
                let k = o.c(63);
                o.bin(Bin::Sub, k, c)
            };
            let nz = o.not_b(is0);
            o.if_then(nz, &mut |o| put(o, d, r));
            o.set_flags(FlagKind::Explicit, s, z, z, zf, z);
        }
        M::Tzcnt | M::Lzcnt => {
            let r = if i.mnemonic() == M::Tzcnt {
                let c = o.un(Un::Ctz64, v);
                let b = o.c(bits);
                o.select(is0, b, c)
            } else {
                let c = o.un(Un::Clz64, v);
                let adj = o.c(64 - bits);
                o.bin(Bin::Sub, c, adj)
            };
            let b = o.c(bits);
            let full = o.cmp(Cmp::Eq, r, b);
            let cf = o.b2v(full);
            let rz = o.cmp(Cmp::Eq, r, z);
            let rzv = o.b2v(rz);
            let zf2 = o.bin(Bin::Shl, rzv, six);
            let f = o.bin(Bin::Or, cf, zf2);
            o.set_flags(FlagKind::Explicit, s, z, z, f, z);
            put(o, d, r);
        }
        _ => {
            let r = o.un(Un::Popcnt64, v);
            o.set_flags(FlagKind::Explicit, s, z, z, zf, z);
            put(o, d, r);
        }
    }
    Flow::Next
}

fn string_op<O: Ops>(o: &mut O, i: &Instruction) -> Flow<O::V, O::B> {
    use Mnemonic as M;
    let m = i.mnemonic();
    let s: u32 = match m {
        M::Movsb | M::Stosb | M::Lodsb | M::Cmpsb | M::Scasb => 1,
        M::Movsw | M::Stosw | M::Lodsw | M::Cmpsw | M::Scasw => 2,
        M::Movsd | M::Stosd | M::Lodsd | M::Cmpsd | M::Scasd => 4,
        _ => 8,
    };
    let rep = i.has_rep_prefix() || i.has_repne_prefix();
    let rc = if !rep {
        None
    } else if matches!(
        m,
        M::Cmpsb | M::Cmpsw | M::Cmpsd | M::Cmpsq | M::Scasb | M::Scasw | M::Scasd | M::Scasq
    ) {
        Some(if i.has_repne_prefix() {
            RepCond::WhileNotEqual
        } else {
            RepCond::WhileEqual
        })
    } else {
        Some(RepCond::Count)
    };
    let body = |o: &mut O| {
        let df = o.df();
        let z = o.c(0);
        let down = o.cmp(Cmp::Ne, df, z);
        let pos = o.c(s as u64);
        let neg = o.c((s as u64).wrapping_neg());
        let step = o.select(down, neg, pos);
        let seg_src = match i.segment_prefix() {
            Register::FS => Some(o.fs_base()),
            Register::GS => Some(o.gs_base()),
            _ => None,
        };
        let src_addr = |o: &mut O| {
            let si = o.gpr(6);
            match seg_src {
                Some(b) => o.bin(Bin::Add, si, b),
                None => si,
            }
        };
        match m {
            M::Movsb | M::Movsw | M::Movsd | M::Movsq => {
                let a = src_addr(o);
                let v = o.load(a, s);
                let di = o.gpr(7);
                o.store(di, s, v);
                let si = o.gpr(6);
                let si = o.bin(Bin::Add, si, step);
                o.set_gpr(6, si);
                let di = o.bin(Bin::Add, di, step);
                o.set_gpr(7, di);
            }
            M::Stosb | M::Stosw | M::Stosd | M::Stosq => {
                let v = get_reg(o, 0, s, false);
                let di = o.gpr(7);
                o.store(di, s, v);
                let di = o.bin(Bin::Add, di, step);
                o.set_gpr(7, di);
            }
            M::Lodsb | M::Lodsw | M::Lodsd | M::Lodsq => {
                let a = src_addr(o);
                let v = o.load(a, s);
                put_reg(o, 0, s, false, v);
                let si = o.gpr(6);
                let si = o.bin(Bin::Add, si, step);
                o.set_gpr(6, si);
            }
            M::Cmpsb | M::Cmpsw | M::Cmpsd | M::Cmpsq => {
                let a = src_addr(o);
                let x = o.load(a, s);
                let di = o.gpr(7);
                let y = o.load(di, s);
                let r = o.bin(Bin::Sub, x, y);
                let r = masked(o, r, s);
                let z = o.c(0);
                o.set_flags(FlagKind::Sub, s, x, y, r, z);
                let si = o.gpr(6);
                let si = o.bin(Bin::Add, si, step);
                o.set_gpr(6, si);
                let di = o.bin(Bin::Add, di, step);
                o.set_gpr(7, di);
            }
            _ => {
                let x = get_reg(o, 0, s, false);
                let di = o.gpr(7);
                let y = o.load(di, s);
                let r = o.bin(Bin::Sub, x, y);
                let r = masked(o, r, s);
                let z = o.c(0);
                o.set_flags(FlagKind::Sub, s, x, y, r, z);
                let di = o.bin(Bin::Add, di, step);
                o.set_gpr(7, di);
            }
        }
    };
    match rc {
        None => {
            let b = body;
            b(o);
        }
        Some(c) => {
            let mut b = body;
            let kind = match m {
                M::Movsb | M::Movsw | M::Movsd | M::Movsq => 0,
                M::Stosb | M::Stosw | M::Stosd | M::Stosq => 1,
                _ => 9,
            };
            let plain = i.segment_prefix() == iced_x86::Register::None
                && i.memory_size() != iced_x86::MemorySize::Unknown
                || i.segment_prefix() == iced_x86::Register::None;
            if !(c == RepCond::Count && kind < 2 && plain && o.rep_bulk(kind, s, &mut b)) {
                o.rep_loop(c, &mut b);
            }
        }
    }
    Flow::Next
}
