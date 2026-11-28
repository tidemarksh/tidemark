//! Code that is not 64-bit: real mode, 16- and 32-bit protected mode, and compatibility mode (16- or 32-bit code under
//! long mode). The reference meaning, one instruction at a time: an engine translates 64-bit code only, and hands
//! everything else to [`crate::step::step`].
//!
//! Segmentation applies here: an address is the segment's base plus an offset of the address size, checked against the
//! segment's limit and type. Instructions whose meaning does not depend on the mode (arithmetic, moves, SSE, x87)
//! run in the shared semantics with the address computed here; the ones that do (the stack, control transfers,
//! segment loads, strings, interrupts, the descriptor tables) are written here.
//!
//! Not modelled, and stopped with [`Step::Unsupported`]: virtual-8086 mode, hardware task switches (task gates, a
//! CALL, JMP or IRET to a task), call gates, IRET in compatibility mode, and paging without long mode (32-bit and PAE
//! paging). They are what 32-bit operating systems use, which are not supported yet.

use iced_x86::{
    Code, Decoder, DecoderError, DecoderOptions, Instruction, InstructionInfoFactory, MemorySize,
    Mnemonic as M, OpAccess, OpKind, Register,
};

use crate::arch::rflags::{AC, AF, CF, DF, IF, IOPL, NT, OF, PF, RF, SF, TF, VM, ZF};
use crate::arch::{Activity, ArchState, Segment, efer, seg};
use crate::effect::{Access, Exception, SysEffect};
use crate::flags::{FlagKind, mask, materialize};
use crate::linmem::LinearMem;
use crate::step::Step;
use crate::sys::exc::{self, Kind};

type Fault = Exception;

#[cfg(test)]
#[path = "legacy_tests.rs"]
mod tests;

/// What an access to a segment is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Use {
    Read,
    Write,
    Execute,
}

fn seg_fault(s: usize) -> Fault {
    if s == seg::SS {
        Exception::new(Exception::SS, Some(0))
    } else {
        Exception::gp(0)
    }
}

/// The linear address of `len` bytes at `off` (an offset already wrapped to the address size) in segment `s`, after
/// the checks of the segment's limit and, outside real mode, its type.
pub fn lin(st: &ArchState, s: usize, off: u64, len: u64, how: Use) -> Result<u64, Fault> {
    let sg = &st.seg[s];
    let len = len.max(1);
    if st.real_mode() {
        if off + len - 1 > sg.limit as u64 {
            return Err(seg_fault(s));
        }
        return Ok(sg.base + off);
    }
    let attr = sg.attr;
    // a null selector in DS, ES, FS or GS leaves the register unusable (not present)
    if attr & 0x80 == 0 {
        return Err(seg_fault(s));
    }
    let code = attr & 0x18 == 0x18;
    let ty = attr & 0xf;
    match how {
        Use::Write if code || ty & 2 == 0 => return Err(seg_fault(s)),
        Use::Read if code && ty & 2 == 0 => return Err(seg_fault(s)),
        _ => {}
    }
    if !code && ty & 4 != 0 {
        // expand-down: the offsets above the limit, up to 64 KiB or 4 GiB by the B bit
        let upper: u64 = if attr & (1 << 14) != 0 {
            0xffff_ffff
        } else {
            0xffff
        };
        if off <= sg.limit as u64 || off + len - 1 > upper {
            return Err(seg_fault(s));
        }
    } else if off + len - 1 > sg.limit as u64 {
        return Err(seg_fault(s));
    }
    Ok(sg.base.wrapping_add(off) & 0xffff_ffff)
}

fn seg_of_reg(r: Register) -> usize {
    match r {
        Register::ES => seg::ES,
        Register::CS => seg::CS,
        Register::SS => seg::SS,
        Register::FS => seg::FS,
        Register::GS => seg::GS,
        _ => seg::DS,
    }
}

fn read_mem<L: LinearMem>(st: &ArchState, mem: &mut L, a: u64, size: u32) -> Result<u64, Fault> {
    let mut b = [0u8; 8];
    mem.read(st, a, &mut b[..size as usize], false)?;
    Ok(u64::from_le_bytes(b))
}

fn write_mem<L: LinearMem>(
    st: &ArchState,
    mem: &mut L,
    a: u64,
    size: u32,
    v: u64,
) -> Result<(), Fault> {
    mem.write(st, a, &v.to_le_bytes()[..size as usize], false)
}

/// The address size of a memory operand, in bits.
fn addr_bits(st: &ArchState, i: &Instruction) -> u32 {
    let (b, x) = (i.memory_base(), i.memory_index());
    if b.is_gpr16() || x.is_gpr16() {
        return 16;
    }
    if b.is_gpr32() || x.is_gpr32() || b == Register::EIP {
        return 32;
    }
    match i.memory_displ_size() {
        2 => 16,
        4 => 32,
        _ => st.code_bits(),
    }
}

/// The offset (address-size wrapped) of the memory operand.
fn offset(st: &ArchState, i: &Instruction) -> u64 {
    let bits = addr_bits(st, i);
    let m = mask(bits / 8);
    let reg = |r: Register| st.gpr[r.full_register().number()] & mask(r.size() as u32);
    let mut a = i.memory_displacement64();
    if i.memory_base() != Register::None {
        a = a.wrapping_add(reg(i.memory_base()));
    }
    if i.memory_index() != Register::None {
        a = a.wrapping_add(reg(i.memory_index()).wrapping_mul(i.memory_index_scale() as u64));
    }
    a & m
}

/// The linear address of the memory operand, for `len` bytes used as `how`.
fn operand_addr(st: &ArchState, i: &Instruction, len: u32, how: Use) -> Result<u64, Fault> {
    lin(
        st,
        seg_of_reg(i.memory_segment()),
        offset(st, i),
        len as u64,
        how,
    )
}

/// A register or memory operand (not an immediate).
fn read_op<L: LinearMem>(
    st: &ArchState,
    mem: &mut L,
    i: &Instruction,
    n: u32,
) -> Result<u64, Fault> {
    match i.op_kind(n) {
        OpKind::Register => {
            let r = i.op_register(n);
            if r.is_segment_register() {
                return Ok(st.seg[seg_of_reg(r)].selector as u64);
            }
            let v = st.gpr[r.full_register().number()];
            Ok(
                if matches!(r, Register::AH | Register::CH | Register::DH | Register::BH) {
                    (v >> 8) & 0xff
                } else {
                    v & mask(r.size() as u32)
                },
            )
        }
        OpKind::Memory => {
            let size = i.memory_size().size() as u32;
            let a = operand_addr(st, i, size, Use::Read)?;
            read_mem(st, mem, a, size)
        }
        _ => Ok(i.immediate(n)),
    }
}

fn set_reg(st: &mut ArchState, r: Register, v: u64) {
    let n = r.full_register().number();
    let size = r.size() as u32;
    let old = st.gpr[n];
    st.gpr[n] = match size {
        // (outside 64-bit mode, the upper half of a 64-bit register is not visible; a 32-bit write clears it, as in
        // 64-bit mode)
        4 => v & 0xffff_ffff,
        2 => (old & !0xffff) | (v & 0xffff),
        _ if matches!(r, Register::AH | Register::CH | Register::DH | Register::BH) => {
            (old & !0xff00) | ((v & 0xff) << 8)
        }
        _ => (old & !0xff) | (v & 0xff),
    };
}

/// The stack as one instruction uses it: the pointer moves in a copy, and is written back at the end.
struct Stack {
    sp: u64,
    mask: u64,
}

impl Stack {
    fn new(st: &ArchState) -> Stack {
        let mask = if st.stack_bits() == 32 {
            0xffff_ffff
        } else {
            0xffff
        };
        Stack {
            sp: st.gpr[4] & mask,
            mask,
        }
    }
    fn push<L: LinearMem>(
        &mut self,
        st: &ArchState,
        mem: &mut L,
        v: u64,
        size: u32,
    ) -> Result<(), Fault> {
        let sp = self.sp.wrapping_sub(size as u64) & self.mask;
        let a = lin(st, seg::SS, sp, size as u64, Use::Write)?;
        write_mem(st, mem, a, size, v)?;
        self.sp = sp;
        Ok(())
    }
    fn pop<L: LinearMem>(&mut self, st: &ArchState, mem: &mut L, size: u32) -> Result<u64, Fault> {
        let a = lin(st, seg::SS, self.sp, size as u64, Use::Read)?;
        let v = read_mem(st, mem, a, size)?;
        self.sp = self.sp.wrapping_add(size as u64) & self.mask;
        Ok(v)
    }
    fn commit(&self, st: &mut ArchState) {
        st.gpr[4] = (st.gpr[4] & !self.mask) | self.sp;
    }
}

/// How one instruction ended.
enum Done {
    /// RIP moves to the next instruction
    Next,
    /// RIP was set (a control transfer)
    Jump,
    /// a control transfer that changed CS or the privilege level
    FarJump,
    /// HLT
    Halt,
    /// the instruction stays the next one (a repeated string instruction that has iterations left)
    Again,
    /// the shared semantics run it, with this address for its memory operand
    Generic(Option<u64>),
    /// software interrupt or exception raised as a trap: deliver with the next instruction's address saved
    SoftInt(u8, Kind),
    Unsupported(String),
}

fn unsupported(what: &str) -> Result<Done, Fault> {
    Ok(Done::Unsupported(what.into()))
}

/// The bytes at CS:IP, decoded (16- or 32-bit code).
fn decode<L: LinearMem>(st: &ArchState, mem: &mut L) -> Result<Instruction, Fault> {
    let bits = st.code_bits();
    let ip = st.rip & mask(bits / 8);
    let start = lin(st, seg::CS, ip, 1, Use::Execute)?;
    loop {
        let mut buf = [0u8; 15];
        let n = mem.fetch(st, start, &mut buf)?;
        let mut d = Decoder::with_ip(bits, &buf[..n], ip, DecoderOptions::NONE);
        let i = d.decode();
        if i.is_invalid() {
            if d.last_error() == DecoderError::NoMoreBytes && n < 15 {
                mem.probe(st, start.wrapping_add(n as u64), 1, Access::Execute, false)?;
                continue;
            }
            return Err(Exception::ud());
        }
        // the whole instruction is inside the code segment
        lin(st, seg::CS, ip, i.len() as u64, Use::Execute)?;
        return Ok(i);
    }
}

/// Execute the instruction at CS:IP of code that is not 64-bit.
pub fn step<L: LinearMem>(st: &mut ArchState, mem: &mut L, fx: &mut Vec<SysEffect>) -> Step {
    if st.rflags & VM != 0 {
        return Step::Unsupported(format!("{:#x}: virtual-8086 mode", st.rip));
    }
    let i = match decode(st, mem) {
        Ok(i) => i,
        Err(e) => return crate::step::deliver_exception(st, mem, e, fx),
    };
    let ip_mask = mask(st.code_bits() / 8);
    let next = i.next_ip() & ip_mask;
    let shadow_before = st.interrupt_shadow;
    let if_before = st.rflags & IF;
    let done = match exec(st, mem, &i, next, fx) {
        Ok(d) => d,
        Err(e) => return crate::step::deliver_exception(st, mem, e, fx),
    };
    let result = match done {
        Done::Next => {
            st.rip = next;
            Step::Done
        }
        Done::Jump => Step::Done,
        Done::FarJump => {
            fx.push(SysEffect::ModeChanged);
            Step::Done
        }
        Done::Halt => {
            st.rip = next;
            st.activity = Activity::Halted;
            Step::Halted
        }
        Done::Again => Step::Done,
        Done::Generic(ea) => return crate::step::exec_with(st, mem, &i, fx, ea, ip_mask),
        Done::SoftInt(v, kind) => {
            if mem.platform().user_only() {
                let here = st.rip;
                st.rip = next;
                return Step::User(crate::step::UserStop::SoftInt {
                    vector: v,
                    len: next.wrapping_sub(here) as u8,
                });
            }
            return match deliver(st, mem, v, None, next, kind) {
                Ok(()) => {
                    fx.push(SysEffect::ModeChanged);
                    Step::Done
                }
                Err(e) => crate::step::deliver_exception(st, mem, e, fx),
            };
        }
        Done::Unsupported(what) => {
            return Step::Unsupported(format!("{:#x}: {}: {}", st.rip, i, what));
        }
    };
    if shadow_before && !(st.interrupt_shadow && matches!(i.mnemonic(), M::Mov | M::Pop)) {
        st.interrupt_shadow = false;
    }
    if shadow_before || st.interrupt_shadow || (st.rflags & IF) != if_before {
        fx.push(SysEffect::InterruptWindow);
    }
    result
}

fn cond(st: &ArchState, i: &Instruction) -> bool {
    use iced_x86::ConditionCode as C;
    let f = st.rflags;
    let has = |b: u64| f & b != 0;
    match i.condition_code() {
        C::o => has(OF),
        C::no => !has(OF),
        C::b => has(CF),
        C::ae => !has(CF),
        C::e => has(ZF),
        C::ne => !has(ZF),
        C::be => has(CF) || has(ZF),
        C::a => !has(CF) && !has(ZF),
        C::s => has(SF),
        C::ns => !has(SF),
        C::p => has(PF),
        C::np => !has(PF),
        C::l => has(SF) != has(OF),
        C::ge => has(SF) == has(OF),
        C::le => has(ZF) || has(SF) != has(OF),
        C::g => !has(ZF) && has(SF) == has(OF),
        C::None => true,
    }
}

/// The operand size of a near or far transfer, in bytes.
fn branch_size(i: &Instruction) -> u32 {
    match i.op_kind(0) {
        OpKind::NearBranch16 | OpKind::FarBranch16 => 2,
        OpKind::NearBranch32 | OpKind::FarBranch32 => 4,
        OpKind::Memory => match i.memory_size() {
            MemorySize::SegPtr16 | MemorySize::UInt16 | MemorySize::WordOffset => 2,
            _ => 4,
        },
        OpKind::Register => i.op_register(0).size() as u32,
        _ => st_code_bytes(i) as u32,
    }
}

fn st_code_bytes(i: &Instruction) -> u64 {
    // (RET has no operand: its size is in the instruction's code)
    match i.code() {
        Code::Retnw | Code::Retnw_imm16 | Code::Retfw | Code::Retfw_imm16 | Code::Iretw => 2,
        _ => 4,
    }
}

/// A near transfer to `target` (wrapped to the operand size): CS's limit is checked.
fn near_jump(st: &mut ArchState, target: u64, size: u32) -> Result<(), Fault> {
    let t = target & mask(size);
    if t > st.seg[seg::CS].limit as u64 && !st.long_mode_code() {
        return Err(Exception::gp(0));
    }
    st.rip = t;
    Ok(())
}

/// The counter of LOOP, JCXZ and the repeated string instructions: CX or ECX, by the address size.
fn counter_bits(i: &Instruction, st: &ArchState) -> u32 {
    let name = format!("{:?}", i.code());
    if name.ends_with("_ECX") || name.contains("ESI") || name.contains("EDI") {
        32
    } else if name.ends_with("_CX") {
        16
    } else {
        // string instructions: the address size is in the memory operands
        match i.op_kind(0) {
            OpKind::MemorySegSI | OpKind::MemoryESDI => 16,
            OpKind::MemorySegESI | OpKind::MemoryESEDI => 32,
            _ => match i.op_kind(1) {
                OpKind::MemorySegSI | OpKind::MemoryESDI => 16,
                OpKind::MemorySegESI | OpKind::MemoryESEDI => 32,
                _ => st.code_bits(),
            },
        }
    }
}

fn exec<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    i: &Instruction,
    next: u64,
    fx: &mut Vec<SysEffect>,
) -> Result<Done, Fault> {
    let cpl = st.cpl() as u32;
    let iopl = ((st.rflags & IOPL) >> 12) as u32;
    let real = st.real_mode();
    let protected = !real;
    let compat = st.sys.efer & efer::LMA != 0;
    match i.mnemonic() {
        // the stack
        M::Push => {
            let size = (-i.stack_pointer_increment()) as u32;
            let v = read_op(st, mem, i, 0)?;
            let mut s = Stack::new(st);
            s.push(st, mem, v, size)?;
            s.commit(st);
            Ok(Done::Next)
        }
        M::Pop => {
            let size = i.stack_pointer_increment() as u32;
            let mut s = Stack::new(st);
            let v = s.pop(st, mem, size)?;
            match i.op_kind(0) {
                OpKind::Register if i.op_register(0).is_segment_register() => {
                    let r = seg_of_reg(i.op_register(0));
                    if r == seg::CS {
                        return Err(Exception::ud());
                    }
                    load_seg(st, mem, r, v as u16)?;
                    s.commit(st);
                    if r == seg::SS {
                        st.interrupt_shadow = true;
                    }
                    fx.push(SysEffect::ModeChanged);
                }
                OpKind::Register => {
                    s.commit(st);
                    set_reg(st, i.op_register(0), v);
                }
                _ => {
                    // the destination's address is computed with the stack pointer already incremented
                    let saved = st.gpr[4];
                    s.commit(st);
                    let a = operand_addr(st, i, size, Use::Write);
                    let a = match a {
                        Ok(a) => a,
                        Err(e) => {
                            st.gpr[4] = saved;
                            return Err(e);
                        }
                    };
                    if let Err(e) = write_mem(st, mem, a, size, v) {
                        st.gpr[4] = saved;
                        return Err(e);
                    }
                }
            }
            Ok(Done::Next)
        }
        M::Pusha | M::Pushad => {
            let size = if i.mnemonic() == M::Pusha { 2 } else { 4 };
            let sp0 = st.gpr[4];
            let mut s = Stack::new(st);
            for r in 0..8 {
                let v = if r == 4 { sp0 } else { st.gpr[r] };
                s.push(st, mem, v & mask(size), size)?;
            }
            s.commit(st);
            Ok(Done::Next)
        }
        M::Popa | M::Popad => {
            let size = if i.mnemonic() == M::Popa { 2 } else { 4 };
            let mut s = Stack::new(st);
            let mut v = [0u64; 8];
            for r in (0..8).rev() {
                v[r] = s.pop(st, mem, size)?;
            }
            for r in [0usize, 1, 2, 3, 5, 6, 7] {
                st.gpr[r] = if size == 4 {
                    v[r] & 0xffff_ffff
                } else {
                    (st.gpr[r] & !0xffff) | (v[r] & 0xffff)
                };
            }
            s.commit(st);
            Ok(Done::Next)
        }
        M::Pushf | M::Pushfd => {
            if protected && st.rflags & VM != 0 && iopl < 3 {
                return Err(Exception::gp(0));
            }
            let size = if i.mnemonic() == M::Pushf { 2 } else { 4 };
            // (VM and RF read as 0 in the pushed image)
            let v = st.rflags & !(VM | RF) & mask(size);
            let mut s = Stack::new(st);
            s.push(st, mem, v, size)?;
            s.commit(st);
            Ok(Done::Next)
        }
        M::Popf | M::Popfd => {
            let size = if i.mnemonic() == M::Popf { 2 } else { 4 };
            let mut s = Stack::new(st);
            let v = s.pop(st, mem, size)?;
            let mut m = CF | PF | AF | ZF | SF | TF | DF | OF | NT | AC | (1 << 21);
            if real || cpl == 0 {
                m |= IF | IOPL;
            } else if cpl <= iopl {
                m |= IF;
            }
            m &= mask(size);
            s.commit(st);
            st.set_rflags((st.rflags & !m) | (v & m));
            Ok(Done::Next)
        }
        M::Enter => {
            let size: u32 = if i.code() == Code::Enterw_imm16_imm8 {
                2
            } else {
                4
            };
            let alloc = i.immediate(0) & 0xffff;
            let level = i.immediate(1) & 31;
            let mut s = Stack::new(st);
            let bp_mask = if s.mask == 0xffff {
                0xffff
            } else {
                0xffff_ffff
            };
            let bp0 = st.gpr[5];
            s.push(st, mem, bp0 & mask(size), size)?;
            let frame = s.sp;
            for k in 1..level {
                let a = lin(
                    st,
                    seg::SS,
                    (bp0.wrapping_sub(size as u64 * k)) & bp_mask,
                    size as u64,
                    Use::Read,
                )?;
                let v = read_mem(st, mem, a, size)?;
                s.push(st, mem, v, size)?;
            }
            if level > 0 {
                s.push(st, mem, frame, size)?;
            }
            s.sp = s.sp.wrapping_sub(alloc) & s.mask;
            // the stack's new end must be inside the segment
            lin(st, seg::SS, s.sp, 1, Use::Write)?;
            s.commit(st);
            st.gpr[5] = if size == 2 {
                (st.gpr[5] & !0xffff) | (frame & 0xffff)
            } else {
                frame & 0xffff_ffff
            };
            Ok(Done::Next)
        }
        M::Leave => {
            let size: u32 = if i.code() == Code::Leavew { 2 } else { 4 };
            let mut s = Stack::new(st);
            s.sp = st.gpr[5] & s.mask;
            let v = s.pop(st, mem, size)?;
            s.commit(st);
            st.gpr[5] = if size == 2 {
                (st.gpr[5] & !0xffff) | v
            } else {
                v & 0xffff_ffff
            };
            Ok(Done::Next)
        }

        // near and far transfers
        M::Jmp if i.is_jmp_far() || i.is_jmp_far_indirect() => {
            let (sel, off) = far_target(st, mem, i)?;
            far_transfer(st, mem, sel, off, None)?;
            Ok(Done::FarJump)
        }
        M::Call if i.is_call_far() || i.is_call_far_indirect() => {
            let size = branch_size(i);
            let (sel, off) = far_target(st, mem, i)?;
            far_transfer(st, mem, sel, off, Some((size, next)))?;
            Ok(Done::FarJump)
        }
        M::Jmp => {
            let size = branch_size(i);
            let t = match i.op_kind(0) {
                OpKind::NearBranch16 | OpKind::NearBranch32 => i.near_branch_target(),
                _ => read_op(st, mem, i, 0)?,
            };
            near_jump(st, t, size)?;
            Ok(Done::Jump)
        }
        M::Call => {
            let size = branch_size(i);
            let t = match i.op_kind(0) {
                OpKind::NearBranch16 | OpKind::NearBranch32 => i.near_branch_target(),
                _ => read_op(st, mem, i, 0)?,
            };
            let mut s = Stack::new(st);
            s.push(st, mem, next, size)?;
            near_jump(st, t, size)?;
            s.commit(st);
            Ok(Done::Jump)
        }
        M::Ret => {
            let size = st_code_bytes(i) as u32;
            let mut s = Stack::new(st);
            let t = s.pop(st, mem, size)?;
            if i.op_count() == 1 {
                s.sp = s.sp.wrapping_add(i.immediate(0)) & s.mask;
            }
            near_jump(st, t, size)?;
            s.commit(st);
            Ok(Done::Jump)
        }
        M::Retf => {
            let size = st_code_bytes(i) as u32;
            let imm = if i.op_count() == 1 { i.immediate(0) } else { 0 };
            far_return(st, mem, size, imm)?;
            Ok(Done::FarJump)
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
            if cond(st, i) {
                near_jump(st, i.near_branch_target(), branch_size(i))?;
                Ok(Done::Jump)
            } else {
                Ok(Done::Next)
            }
        }
        M::Jcxz | M::Jecxz => {
            let bits = if i.mnemonic() == M::Jcxz { 16 } else { 32 };
            if st.gpr[1] & mask(bits / 8) == 0 {
                near_jump(st, i.near_branch_target(), branch_size(i))?;
                Ok(Done::Jump)
            } else {
                Ok(Done::Next)
            }
        }
        M::Loop | M::Loope | M::Loopne => {
            let m = mask(counter_bits(i, st) / 8);
            let cx = st.gpr[1].wrapping_sub(1) & m;
            let zf = st.rflags & ZF != 0;
            let go = cx != 0
                && match i.mnemonic() {
                    M::Loope => zf,
                    M::Loopne => !zf,
                    _ => true,
                };
            if go {
                near_jump(st, i.near_branch_target(), branch_size(i))?;
            }
            st.gpr[1] = (st.gpr[1] & !m) | cx;
            Ok(if go { Done::Jump } else { Done::Next })
        }

        // interrupts
        M::Int => Ok(Done::SoftInt(i.immediate8(), Kind::Software)),
        M::Int3 => Ok(Done::SoftInt(3, Kind::Software)),
        M::Int1 => Ok(Done::SoftInt(1, Kind::Exception)),
        M::Into => {
            if st.rflags & OF != 0 {
                Ok(Done::SoftInt(4, Kind::Software))
            } else {
                Ok(Done::Next)
            }
        }
        M::Iret | M::Iretd => {
            if compat {
                return unsupported("IRET in compatibility mode");
            }
            let size = if i.mnemonic() == M::Iret { 2 } else { 4 };
            iret(st, mem, size)?;
            Ok(Done::FarJump)
        }

        // segment registers
        M::Mov if i.op_kind(0) == OpKind::Register && i.op_register(0).is_segment_register() => {
            let r = seg_of_reg(i.op_register(0));
            if r == seg::CS {
                return Err(Exception::ud());
            }
            let v = read_op(st, mem, i, 1)?;
            load_seg(st, mem, r, v as u16)?;
            if r == seg::SS {
                st.interrupt_shadow = true;
            }
            fx.push(SysEffect::ModeChanged);
            Ok(Done::Next)
        }
        M::Mov if i.op_kind(1) == OpKind::Register && i.op_register(1).is_segment_register() => {
            let v = st.seg[seg_of_reg(i.op_register(1))].selector as u64;
            match i.op_kind(0) {
                OpKind::Register => set_reg(st, i.op_register(0), v),
                _ => {
                    let a = operand_addr(st, i, 2, Use::Write)?;
                    write_mem(st, mem, a, 2, v)?;
                }
            }
            Ok(Done::Next)
        }
        M::Lds | M::Les | M::Lss | M::Lfs | M::Lgs => {
            let size = i.op_register(0).size() as u32;
            let a = operand_addr(st, i, size + 2, Use::Read)?;
            let off = read_mem(st, mem, a, size)?;
            let sel = read_mem(
                st,
                mem,
                lin(
                    st,
                    seg_of_reg(i.memory_segment()),
                    (offset(st, i) + size as u64) & mask(addr_bits(st, i) / 8),
                    2,
                    Use::Read,
                )?,
                2,
            )?;
            let r = match i.mnemonic() {
                M::Lds => seg::DS,
                M::Les => seg::ES,
                M::Lss => seg::SS,
                M::Lfs => seg::FS,
                _ => seg::GS,
            };
            load_seg(st, mem, r, sel as u16)?;
            set_reg(st, i.op_register(0), off);
            fx.push(SysEffect::ModeChanged);
            Ok(Done::Next)
        }

        // strings
        M::Movsb
        | M::Movsw
        | M::Movsd
        | M::Stosb
        | M::Stosw
        | M::Stosd
        | M::Lodsb
        | M::Lodsw
        | M::Lodsd
        | M::Cmpsb
        | M::Cmpsw
        | M::Cmpsd
        | M::Scasb
        | M::Scasw
        | M::Scasd
        | M::Insb
        | M::Insw
        | M::Insd
        | M::Outsb
        | M::Outsw
        | M::Outsd
            if !(matches!(i.mnemonic(), M::Movsd | M::Cmpsd)
                && i.op_count() >= 2
                && !matches!(
                    i.op_kind(0),
                    OpKind::MemoryESDI
                        | OpKind::MemoryESEDI
                        | OpKind::MemorySegSI
                        | OpKind::MemorySegESI
                )) =>
        {
            string(st, mem, i)
        }
        M::Xlatb => {
            let bits = counter_bits(i, st);
            let off = (st.gpr[3].wrapping_add(st.gpr[0] & 0xff)) & mask(bits / 8);
            let a = lin(st, seg_of_reg(i.memory_segment()), off, 1, Use::Read)?;
            let v = read_mem(st, mem, a, 1)?;
            st.gpr[0] = (st.gpr[0] & !0xff) | v;
            Ok(Done::Next)
        }
        M::Lea => {
            let size = i.op_register(0).size() as u32;
            set_reg(st, i.op_register(0), offset(st, i) & mask(size));
            Ok(Done::Next)
        }

        // decimal arithmetic and the other instructions 64-bit mode does not have
        M::Daa | M::Das | M::Aaa | M::Aas | M::Aam | M::Aad => decimal(st, i),
        M::Salc => {
            let v = if st.rflags & CF != 0 { 0xff } else { 0 };
            st.gpr[0] = (st.gpr[0] & !0xff) | v;
            Ok(Done::Next)
        }
        M::Bound => {
            let size = i.op_register(0).size() as u32;
            let a = operand_addr(st, i, size * 2, Use::Read)?;
            let lo = read_mem(st, mem, a, size)?;
            let off2 = (offset(st, i) + size as u64) & mask(addr_bits(st, i) / 8);
            let hi = read_mem(
                st,
                mem,
                lin(
                    st,
                    seg_of_reg(i.memory_segment()),
                    off2,
                    size as u64,
                    Use::Read,
                )?,
                size,
            )?;
            let sx = |v: u64| ((v << (64 - size * 8)) as i64) >> (64 - size * 8);
            let idx = sx(st.gpr[i.op_register(0).full_register().number()]);
            if idx < sx(lo) || idx > sx(hi) {
                return Err(Exception::new(Exception::BR, None));
            }
            Ok(Done::Next)
        }
        M::Arpl => {
            if real {
                return Err(Exception::ud());
            }
            let d = read_op(st, mem, i, 0)?;
            let s = read_op(st, mem, i, 1)?;
            if d & 3 < s & 3 {
                let v = (d & !3) | (s & 3);
                match i.op_kind(0) {
                    OpKind::Register => set_reg(st, i.op_register(0), v),
                    _ => {
                        let a = operand_addr(st, i, 2, Use::Write)?;
                        write_mem(st, mem, a, 2, v)?;
                    }
                }
                st.rflags |= ZF;
            } else {
                st.rflags &= !ZF;
            }
            Ok(Done::Next)
        }

        // the descriptor tables
        M::Lgdt | M::Lidt => {
            if cpl != 0 {
                return Err(Exception::gp(0));
            }
            let a = operand_addr(st, i, 6, Use::Read)?;
            let limit = read_mem(st, mem, a, 2)? as u16;
            let off2 = (offset(st, i) + 2) & mask(addr_bits(st, i) / 8);
            let base = read_mem(
                st,
                mem,
                lin(st, seg_of_reg(i.memory_segment()), off2, 4, Use::Read)?,
                4,
            )?;
            // a 16-bit operand size loads 24 bits of the base
            let base = if i.code() == Code::Lgdt_m1632_16 || i.code() == Code::Lidt_m1632_16 {
                base & 0xff_ffff
            } else {
                base
            };
            let t = crate::arch::DescriptorTable { limit, base };
            if i.mnemonic() == M::Lgdt {
                st.sys.gdtr = t;
            } else {
                st.sys.idtr = t;
            }
            Ok(Done::Next)
        }
        M::Sgdt | M::Sidt => {
            let t = if i.mnemonic() == M::Sgdt {
                st.sys.gdtr
            } else {
                st.sys.idtr
            };
            let a = operand_addr(st, i, 6, Use::Write)?;
            let off2 = (offset(st, i) + 2) & mask(addr_bits(st, i) / 8);
            let b = lin(st, seg_of_reg(i.memory_segment()), off2, 4, Use::Write)?;
            write_mem(st, mem, a, 2, t.limit as u64)?;
            write_mem(st, mem, b, 4, t.base & 0xffff_ffff)?;
            Ok(Done::Next)
        }
        M::Ltr | M::Lldt if !compat => {
            if real {
                return Err(Exception::ud());
            }
            if cpl != 0 {
                return Err(Exception::gp(0));
            }
            let sel = read_op(st, mem, i, 0)? as u16;
            if i.mnemonic() == M::Ltr {
                ltr(st, mem, sel)?
            } else {
                lldt(st, mem, sel)?
            }
            fx.push(SysEffect::ModeChanged);
            Ok(Done::Next)
        }

        // system calls
        M::Sysenter => {
            if real || st.sys.sysenter_cs & 0xfffc == 0 {
                return Err(Exception::gp(0));
            }
            sysenter(st);
            fx.push(SysEffect::ModeChanged);
            Ok(Done::FarJump)
        }
        M::Syscall | M::Sysret | M::Sysexit => {
            // (the CPU is an Intel one: SYSCALL and SYSRET exist in 64-bit mode only)
            if i.mnemonic() == M::Sysexit && protected && !compat {
                return unsupported("SYSEXIT to 32-bit code without long mode");
            }
            Err(Exception::ud())
        }
        M::Hlt => {
            if cpl != 0 {
                return Err(Exception::gp(0));
            }
            Ok(Done::Halt)
        }

        // everything else: the shared semantics, with the memory operand's address computed here
        _ => generic_addr(st, i).map(Done::Generic),
    }
}

/// The address of the memory operand of an instruction run by the shared semantics, checked for how the instruction
/// uses it.
fn generic_addr(st: &ArchState, i: &Instruction) -> Result<Option<u64>, Fault> {
    let Some(n) = (0..i.op_count()).find(|&n| i.op_kind(n) == OpKind::Memory) else {
        return Ok(None);
    };
    let info = InstructionInfoFactory::new().info(i).clone();
    let access = match n {
        0 => info.op0_access(),
        1 => info.op1_access(),
        2 => info.op2_access(),
        3 => info.op3_access(),
        _ => info.op4_access(),
    };
    let how = match access {
        OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite => {
            Use::Write
        }
        _ => Use::Read,
    };
    let size = i.memory_size().size() as u32;
    // (LEA, NOP r/m and the prefetches do not access memory: their operand is only an address)
    if matches!(access, OpAccess::NoMemAccess | OpAccess::None) {
        return Ok(Some(
            lin(
                st,
                seg_of_reg(i.memory_segment()),
                offset(st, i),
                1,
                Use::Read,
            )
            .unwrap_or(0),
        ));
    }
    operand_addr(st, i, size.max(1), how).map(Some)
}

/// The selector and offset of a far JMP or CALL.
fn far_target<L: LinearMem>(
    st: &ArchState,
    mem: &mut L,
    i: &Instruction,
) -> Result<(u16, u64), Fault> {
    match i.op_kind(0) {
        OpKind::FarBranch16 => Ok((i.far_branch_selector(), i.far_branch16() as u64)),
        OpKind::FarBranch32 => Ok((i.far_branch_selector(), i.far_branch32() as u64)),
        _ => {
            let size = if i.memory_size() == MemorySize::SegPtr16 {
                2
            } else {
                4
            };
            let a = operand_addr(st, i, size + 2, Use::Read)?;
            let off = read_mem(st, mem, a, size)?;
            let off2 = (offset(st, i) + size as u64) & mask(addr_bits(st, i) / 8);
            let sel = read_mem(
                st,
                mem,
                lin(st, seg_of_reg(i.memory_segment()), off2, 2, Use::Read)?,
                2,
            )?;
            Ok((sel as u16, off))
        }
    }
}

/// A far JMP (`call` None) or CALL (`call`: the operand size and the return offset) to `sel:off` at the same
/// privilege level.
fn far_transfer<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    sel: u16,
    off: u64,
    call: Option<(u32, u64)>,
) -> Result<(), Fault> {
    let old_cs = st.seg[seg::CS].selector as u64;
    if st.real_mode() {
        let mut s = Stack::new(st);
        if let Some((size, ret)) = call {
            s.push(st, mem, old_cs, size)?;
            s.push(st, mem, ret, size)?;
        }
        let size = call.map_or(if st.code_bits() == 32 { 4 } else { 2 }, |c| c.0);
        let cs = &mut st.seg[seg::CS];
        if off & mask(size) > cs.limit as u64 {
            return Err(Exception::gp(0));
        }
        cs.selector = sel;
        cs.base = (sel as u64) << 4;
        s.commit(st);
        st.rip = off & mask(size);
        return Ok(());
    }
    if sel & !3 == 0 {
        return Err(Exception::gp(0));
    }
    let d = exc::read_desc(st, mem, sel)?;
    if d & (1 << 44) == 0 {
        // a system descriptor: call gate, task gate or TSS
        return Err(Exception {
            vector: Exception::UNMODELLED,
            error_code: None,
            cr2: Some(off),
        });
    }
    if d & (1 << 43) == 0 {
        return Err(Exception::gp(sel as u32 & !3));
    }
    let cpl = st.cpl() as u32;
    let dpl = exc::desc_dpl(d);
    let conforming = d & (1 << 42) != 0;
    if (conforming && dpl > cpl) || (!conforming && (dpl != cpl || (sel & 3) as u32 > cpl)) {
        return Err(Exception::gp(sel as u32 & !3));
    }
    if d & (1 << 47) == 0 {
        return Err(Exception::new(Exception::NP, Some(sel as u32 & !3)));
    }
    let new = exc::seg_of((sel & !3) | cpl as u16, d);
    let long = st.sys.efer & efer::LMA != 0 && new.attr & (1 << 13) != 0;
    let size = call.map_or(4, |c| c.0);
    let target = if long { off } else { off & mask(size) };
    if !long && target > new.limit as u64 {
        return Err(Exception::gp(0));
    }
    let mut s = Stack::new(st);
    if let Some((size, ret)) = call {
        s.push(st, mem, old_cs, size)?;
        s.push(st, mem, ret, size)?;
    }
    s.commit(st);
    st.seg[seg::CS] = new;
    st.rip = target;
    Ok(())
}

/// RETF with operand size `size`, releasing `imm` more bytes of stack.
fn far_return<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    size: u32,
    imm: u64,
) -> Result<(), Fault> {
    let mut s = Stack::new(st);
    let ip = s.pop(st, mem, size)?;
    let sel = s.pop(st, mem, size)? as u16;
    s.sp = s.sp.wrapping_add(imm) & s.mask;
    if st.real_mode() {
        let cs = &mut st.seg[seg::CS];
        if ip > cs.limit as u64 {
            return Err(Exception::gp(0));
        }
        cs.selector = sel;
        cs.base = (sel as u64) << 4;
        s.commit(st);
        st.rip = ip;
        return Ok(());
    }
    let cpl = st.cpl() as u32;
    let rpl = (sel & 3) as u32;
    if sel & !3 == 0 || rpl < cpl {
        return Err(Exception::gp(sel as u32 & !3));
    }
    let d = exc::read_desc(st, mem, sel)?;
    let code = d & (1 << 44) != 0 && d & (1 << 43) != 0;
    let conforming = d & (1 << 42) != 0;
    if !code || (conforming && exc::desc_dpl(d) > rpl) || (!conforming && exc::desc_dpl(d) != rpl) {
        return Err(Exception::gp(sel as u32 & !3));
    }
    if d & (1 << 47) == 0 {
        return Err(Exception::new(Exception::NP, Some(sel as u32 & !3)));
    }
    let new_cs = exc::seg_of(sel, d);
    if ip > new_cs.limit as u64 {
        return Err(Exception::gp(0));
    }
    if rpl == cpl {
        s.commit(st);
        st.seg[seg::CS] = new_cs;
        st.rip = ip;
        return Ok(());
    }
    // to an outer privilege level: the caller's stack follows
    let sp = s.pop(st, mem, size)?;
    let ss_sel = s.pop(st, mem, size)? as u16;
    let ss = outer_ss(st, mem, ss_sel, rpl)?;
    st.seg[seg::CS] = new_cs;
    st.seg[seg::SS] = ss;
    st.gpr[4] = if ss.attr & (1 << 14) != 0 {
        sp.wrapping_add(imm) & 0xffff_ffff
    } else {
        (st.gpr[4] & !0xffff) | (sp.wrapping_add(imm) & 0xffff)
    };
    st.rip = ip;
    drop_inner_segments(st, rpl);
    Ok(())
}

/// The stack segment for a return to privilege level `rpl`.
fn outer_ss<L: LinearMem>(
    st: &ArchState,
    mem: &mut L,
    sel: u16,
    rpl: u32,
) -> Result<Segment, Fault> {
    if sel & !3 == 0 || (sel & 3) as u32 != rpl {
        return Err(Exception::gp(sel as u32 & !3));
    }
    let d = exc::read_desc(st, mem, sel)?;
    let writable_data = d & (1 << 44) != 0 && d & (1 << 43) == 0 && d & (1 << 41) != 0;
    if !writable_data || exc::desc_dpl(d) != rpl {
        return Err(Exception::gp(sel as u32 & !3));
    }
    if d & (1 << 47) == 0 {
        return Err(Exception::new(Exception::SS, Some(sel as u32 & !3)));
    }
    Ok(exc::seg_of(sel, d))
}

/// After a return to an outer privilege level, the data segments the new level may not use become unusable.
fn drop_inner_segments(st: &mut ArchState, cpl: u32) {
    for s in [seg::ES, seg::DS, seg::FS, seg::GS] {
        let sg = &mut st.seg[s];
        let code_conforming = sg.attr & 0x1c == 0x1c;
        let dpl = ((sg.attr >> 5) & 3) as u32;
        if sg.attr & 0x80 != 0 && !code_conforming && dpl < cpl {
            *sg = Segment {
                selector: 0,
                attr: 0,
                limit: 0,
                base: 0,
            };
        }
    }
}

/// Load segment register `s` (not CS) with `sel`.
pub fn load_seg<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    s: usize,
    sel: u16,
) -> Result<(), Fault> {
    if st.real_mode() {
        // the base follows the selector; the limit and the attributes stay as they were cached
        let sg = &mut st.seg[s];
        sg.selector = sel;
        sg.base = (sel as u64) << 4;
        return Ok(());
    }
    let cpl = st.cpl() as u32;
    let rpl = (sel & 3) as u32;
    if sel & !3 == 0 {
        if s == seg::SS {
            return Err(Exception::gp(0));
        }
        st.seg[s] = Segment {
            selector: sel,
            attr: 0,
            limit: 0,
            base: 0,
        };
        return Ok(());
    }
    let d = exc::read_desc(st, mem, sel)?;
    let dpl = exc::desc_dpl(d);
    let user = d & (1 << 44) != 0;
    let code = d & (1 << 43) != 0;
    let err = || Exception::gp(sel as u32 & !3);
    if s == seg::SS {
        let writable = user && !code && d & (1 << 41) != 0;
        if !writable || rpl != cpl || dpl != cpl {
            return Err(err());
        }
        if d & (1 << 47) == 0 {
            return Err(Exception::new(Exception::SS, Some(sel as u32 & !3)));
        }
    } else {
        let readable = user && (!code || d & (1 << 41) != 0);
        let conforming = code && d & (1 << 42) != 0;
        if !readable || (!conforming && (dpl < cpl || dpl < rpl)) {
            return Err(err());
        }
        if d & (1 << 47) == 0 {
            return Err(Exception::new(Exception::NP, Some(sel as u32 & !3)));
        }
    }
    // the descriptor is marked accessed
    if d & (1 << 40) == 0 {
        set_accessed(st, mem, sel)?;
    }
    st.seg[s] = exc::seg_of(sel, d | (1 << 40));
    Ok(())
}

fn set_accessed<L: LinearMem>(st: &ArchState, mem: &mut L, sel: u16) -> Result<(), Fault> {
    let base = if sel & 4 != 0 {
        st.sys.ldtr.base
    } else {
        st.sys.gdtr.base
    };
    let a = base + (sel as u64 & !7) + 5;
    let mut b = [0u8; 1];
    mem.read(st, a, &mut b, true)?;
    mem.write(st, a, &[b[0] | 1], true)
}

/// LTR outside long mode: an available 16- or 32-bit TSS in the GDT, marked busy.
fn ltr<L: LinearMem>(st: &mut ArchState, mem: &mut L, sel: u16) -> Result<(), Fault> {
    if sel & !3 == 0 || sel & 4 != 0 {
        return Err(Exception::gp(sel as u32 & !3));
    }
    let d = exc::read_desc(st, mem, sel)?;
    let ty = (d >> 40) & 0x1f;
    if ty != 0x09 && ty != 0x01 {
        return Err(Exception::gp(sel as u32 & !3));
    }
    if d & (1 << 47) == 0 {
        return Err(Exception::new(Exception::NP, Some(sel as u32 & !3)));
    }
    let a = st.sys.gdtr.base + (sel as u64 & !7) + 5;
    mem.write(st, a, &[((d >> 40) as u8) | 2], true)?;
    st.sys.tr = exc::seg_of(sel, d | (2 << 40));
    Ok(())
}

/// LLDT outside long mode: an LDT descriptor in the GDT, or a null selector.
fn lldt<L: LinearMem>(st: &mut ArchState, mem: &mut L, sel: u16) -> Result<(), Fault> {
    if sel & !3 == 0 {
        st.sys.ldtr = Segment {
            selector: 0,
            attr: 0,
            limit: 0,
            base: 0,
        };
        return Ok(());
    }
    if sel & 4 != 0 {
        return Err(Exception::gp(sel as u32 & !3));
    }
    let d = exc::read_desc(st, mem, sel)?;
    if (d >> 40) & 0x1f != 0x02 {
        return Err(Exception::gp(sel as u32 & !3));
    }
    if d & (1 << 47) == 0 {
        return Err(Exception::new(Exception::NP, Some(sel as u32 & !3)));
    }
    st.sys.ldtr = exc::seg_of(sel, d);
    Ok(())
}

/// SYSENTER: to the kernel's flat segments, in 64-bit mode when long mode is active.
fn sysenter(st: &mut ArchState) {
    let cs = (st.sys.sysenter_cs & 0xfffc) as u16;
    let long = st.sys.efer & efer::LMA != 0;
    st.rflags &= !(VM | IF | RF);
    st.seg[seg::CS] = Segment {
        selector: cs,
        attr: if long { exc::ATTR_CODE64_K } else { 0xc09b },
        limit: 0xffff_ffff,
        base: 0,
    };
    st.seg[seg::SS] = Segment {
        selector: cs + 8,
        attr: exc::ATTR_DATA_K,
        limit: 0xffff_ffff,
        base: 0,
    };
    if long {
        st.rip = st.sys.sysenter_eip;
        st.gpr[4] = st.sys.sysenter_esp;
    } else {
        st.rip = st.sys.sysenter_eip & 0xffff_ffff;
        st.gpr[4] = st.sys.sysenter_esp & 0xffff_ffff;
    }
}

/// The repeated and plain string instructions, with their address size and segments.
fn string<L: LinearMem>(st: &mut ArchState, mem: &mut L, i: &Instruction) -> Result<Done, Fault> {
    let m = i.mnemonic();
    let size: u32 = match m {
        M::Movsb | M::Stosb | M::Lodsb | M::Cmpsb | M::Scasb | M::Insb | M::Outsb => 1,
        M::Movsw | M::Stosw | M::Lodsw | M::Cmpsw | M::Scasw | M::Insw | M::Outsw => 2,
        _ => 4,
    };
    let bits = counter_bits(i, st);
    let am = mask(bits / 8);
    let src_seg = seg_of_reg(i.memory_segment());
    let rep = i.has_rep_prefix() || i.has_repne_prefix();
    let cmp = matches!(
        m,
        M::Cmpsb | M::Cmpsw | M::Cmpsd | M::Scasb | M::Scasw | M::Scasd
    );
    let io = matches!(
        m,
        M::Insb | M::Insw | M::Insd | M::Outsb | M::Outsw | M::Outsd
    );
    if io {
        let cpl = st.cpl() as u32;
        let iopl = ((st.rflags & IOPL) >> 12) as u32;
        if !st.real_mode() && cpl > iopl {
            let port = st.gpr[2] as u16;
            if !crate::sys::insn::io_allowed_by_tss(st, mem, port, size)? {
                return Err(Exception::gp(0));
            }
        }
    }
    let step = if st.rflags & DF != 0 {
        (size as u64).wrapping_neg()
    } else {
        size as u64
    };
    let mut n = 0u64;
    loop {
        if rep && st.gpr[1] & am == 0 {
            return Ok(Done::Next);
        }
        if rep && n == crate::exec::REP_SLICE {
            // (the instruction is executed again, from where it is, after a look at interrupts)
            return Ok(Done::Again);
        }
        let si = st.gpr[6] & am;
        let di = st.gpr[7] & am;
        let mut zf = false;
        match m {
            M::Movsb | M::Movsw | M::Movsd => {
                let v = read_mem(st, mem, lin(st, src_seg, si, size as u64, Use::Read)?, size)?;
                write_mem(
                    st,
                    mem,
                    lin(st, seg::ES, di, size as u64, Use::Write)?,
                    size,
                    v,
                )?;
            }
            M::Stosb | M::Stosw | M::Stosd => {
                write_mem(
                    st,
                    mem,
                    lin(st, seg::ES, di, size as u64, Use::Write)?,
                    size,
                    st.gpr[0] & mask(size),
                )?;
            }
            M::Lodsb | M::Lodsw | M::Lodsd => {
                let v = read_mem(st, mem, lin(st, src_seg, si, size as u64, Use::Read)?, size)?;
                set_reg(st, accumulator(size), v);
            }
            M::Cmpsb | M::Cmpsw | M::Cmpsd | M::Scasb | M::Scasw | M::Scasd => {
                let x = if matches!(m, M::Cmpsb | M::Cmpsw | M::Cmpsd) {
                    read_mem(st, mem, lin(st, src_seg, si, size as u64, Use::Read)?, size)?
                } else {
                    st.gpr[0] & mask(size)
                };
                let y = read_mem(st, mem, lin(st, seg::ES, di, size as u64, Use::Read)?, size)?;
                let r = x.wrapping_sub(y) & mask(size);
                let f = materialize(FlagKind::Sub as u32, size, x, y, r, 0);
                st.rflags = (st.rflags & !crate::flags::ARITH_FLAGS) | f;
                zf = r == 0;
            }
            M::Insb | M::Insw | M::Insd => {
                let a = lin(st, seg::ES, di, size as u64, Use::Write)?;
                // the destination is checked before the port is read (a read of a port has effects)
                mem.probe(st, a, size as u64, Access::Write, false)?;
                let v = mem.platform().io_in(st.gpr[2] as u16, size) as u64;
                write_mem(st, mem, a, size, v)?;
            }
            _ => {
                let v = read_mem(st, mem, lin(st, src_seg, si, size as u64, Use::Read)?, size)?;
                mem.platform().io_out(st.gpr[2] as u16, size, v as u32);
            }
        }
        let uses_si = matches!(
            m,
            M::Movsb
                | M::Movsw
                | M::Movsd
                | M::Lodsb
                | M::Lodsw
                | M::Lodsd
                | M::Cmpsb
                | M::Cmpsw
                | M::Cmpsd
                | M::Outsb
                | M::Outsw
                | M::Outsd
        );
        let uses_di = !matches!(
            m,
            M::Lodsb | M::Lodsw | M::Lodsd | M::Outsb | M::Outsw | M::Outsd
        );
        if uses_si {
            st.gpr[6] = (st.gpr[6] & !am) | (si.wrapping_add(step) & am);
        }
        if uses_di {
            st.gpr[7] = (st.gpr[7] & !am) | (di.wrapping_add(step) & am);
        }
        if !rep {
            return Ok(Done::Next);
        }
        st.gpr[1] = (st.gpr[1] & !am) | (st.gpr[1].wrapping_sub(1) & am);
        n += 1;
        if cmp && ((i.has_repe_prefix() && !zf) || (i.has_repne_prefix() && zf)) {
            return Ok(Done::Next);
        }
    }
}

fn accumulator(size: u32) -> Register {
    match size {
        1 => Register::AL,
        2 => Register::AX,
        _ => Register::EAX,
    }
}

/// DAA, DAS, AAA, AAS, AAM, AAD.
fn decimal(st: &mut ArchState, i: &Instruction) -> Result<Done, Fault> {
    let al = st.gpr[0] & 0xff;
    let ah = (st.gpr[0] >> 8) & 0xff;
    let f = st.rflags;
    let (cf, af) = (f & CF != 0, f & AF != 0);
    let set_al_ah = |st: &mut ArchState, al: u64, ah: u64| {
        st.gpr[0] = (st.gpr[0] & !0xffff) | (al & 0xff) | ((ah & 0xff) << 8)
    };
    let szp = |r: u64| -> u64 {
        let r = r & 0xff;
        (if r == 0 { ZF } else { 0 })
            | (if r & 0x80 != 0 { SF } else { 0 })
            | (if r.count_ones().is_multiple_of(2) {
                PF
            } else {
                0
            })
    };
    let arith = CF | PF | AF | ZF | SF | OF;
    match i.mnemonic() {
        M::Daa | M::Das => {
            let up = i.mnemonic() == M::Daa;
            let mut r = al;
            let (mut ncf, mut naf) = (false, false);
            if al & 0xf > 9 || af {
                r = if up { r + 6 } else { r.wrapping_sub(6) } & 0xff;
                ncf = cf || if up { al + 6 > 0xff } else { al < 6 };
                naf = true;
            }
            if al > 0x99 || cf {
                r = if up { r + 0x60 } else { r.wrapping_sub(0x60) } & 0xff;
                ncf = true;
            }
            st.gpr[0] = (st.gpr[0] & !0xff) | r;
            st.rflags = (f & !arith) | szp(r) | if ncf { CF } else { 0 } | if naf { AF } else { 0 };
        }
        M::Aaa | M::Aas => {
            let up = i.mnemonic() == M::Aaa;
            if al & 0xf > 9 || af {
                let (nal, nah) = if up {
                    (al + 6, ah + 1)
                } else {
                    (al.wrapping_sub(6), ah.wrapping_sub(1))
                };
                set_al_ah(st, nal & 0xf, nah);
                st.rflags = (f & !arith) | AF | CF;
            } else {
                set_al_ah(st, al & 0xf, ah);
                st.rflags = f & !arith;
            }
            st.rflags |= szp(st.gpr[0]) & (ZF | PF);
        }
        M::Aam => {
            let base = i.immediate8() as u64;
            if base == 0 {
                return Err(Exception::new(Exception::DE, None));
            }
            let (q, r) = (al / base, al % base);
            set_al_ah(st, r, q);
            st.rflags = (f & !arith) | szp(r);
        }
        _ => {
            let base = i.immediate8() as u64;
            let r = (al + ah * base) & 0xff;
            set_al_ah(st, r, 0);
            st.rflags = (f & !arith) | szp(r);
        }
    }
    Ok(Done::Next)
}

/// IRET outside long mode (real mode, or protected mode to the same or an outer privilege level).
fn iret<L: LinearMem>(st: &mut ArchState, mem: &mut L, size: u32) -> Result<(), Fault> {
    if st.real_mode() {
        let mut s = Stack::new(st);
        let ip = s.pop(st, mem, size)?;
        let cs = s.pop(st, mem, size)? as u16;
        let fl = s.pop(st, mem, size)?;
        if ip > st.seg[seg::CS].limit as u64 {
            return Err(Exception::gp(0));
        }
        s.commit(st);
        let c = &mut st.seg[seg::CS];
        c.selector = cs;
        c.base = (cs as u64) << 4;
        st.rip = ip;
        let m = if size == 2 { 0xffff } else { 0x0025_7fd5 & !VM };
        st.set_rflags((st.rflags & !m) | (fl & m));
        return Ok(());
    }
    if st.rflags & NT != 0 {
        return Err(Exception {
            vector: Exception::UNMODELLED,
            error_code: None,
            cr2: Some(st.rip),
        });
    }
    let mut s = Stack::new(st);
    let ip = s.pop(st, mem, size)?;
    let sel = s.pop(st, mem, size)? as u16;
    let fl = s.pop(st, mem, size)?;
    let cpl = st.cpl() as u32;
    if size == 4 && fl & VM != 0 && cpl == 0 {
        return Err(Exception {
            vector: Exception::UNMODELLED,
            error_code: None,
            cr2: Some(ip),
        });
    }
    let rpl = (sel & 3) as u32;
    if sel & !3 == 0 || rpl < cpl {
        return Err(Exception::gp(sel as u32 & !3));
    }
    let d = exc::read_desc(st, mem, sel)?;
    let code = d & (1 << 44) != 0 && d & (1 << 43) != 0;
    let conforming = d & (1 << 42) != 0;
    if !code || (conforming && exc::desc_dpl(d) > rpl) || (!conforming && exc::desc_dpl(d) != rpl) {
        return Err(Exception::gp(sel as u32 & !3));
    }
    if d & (1 << 47) == 0 {
        return Err(Exception::new(Exception::NP, Some(sel as u32 & !3)));
    }
    let new_cs = exc::seg_of(sel, d);
    if ip > new_cs.limit as u64 {
        return Err(Exception::gp(0));
    }
    let iopl = ((st.rflags & IOPL) >> 12) as u32;
    let mut m =
        CF | PF | AF | ZF | SF | TF | DF | OF | NT | RF | AC | (1 << 21) | (1 << 19) | (1 << 20);
    if cpl == 0 {
        m |= IOPL | IF;
    } else if cpl <= iopl {
        m |= IF;
    }
    m &= mask(size);
    let flags = (st.rflags & !m) | (fl & m);
    if rpl == cpl {
        s.commit(st);
        st.seg[seg::CS] = new_cs;
        st.rip = ip;
        st.set_rflags(flags);
        return Ok(());
    }
    let sp = s.pop(st, mem, size)?;
    let ss_sel = s.pop(st, mem, size)? as u16;
    let ss = outer_ss(st, mem, ss_sel, rpl)?;
    st.seg[seg::CS] = new_cs;
    st.seg[seg::SS] = ss;
    st.gpr[4] = if ss.attr & (1 << 14) != 0 {
        sp & 0xffff_ffff
    } else {
        (st.gpr[4] & !0xffff) | (sp & 0xffff)
    };
    st.rip = ip;
    st.set_rflags(flags);
    drop_inner_segments(st, rpl);
    Ok(())
}

/// Deliver vector `v` outside long mode: through the interrupt vector table in real mode, through the IDT's 16- and
/// 32-bit gates in protected mode. On error nothing has changed.
pub fn deliver<L: LinearMem>(
    st: &mut ArchState,
    mem: &mut L,
    v: u8,
    code: Option<u32>,
    ret: u64,
    kind: Kind,
) -> Result<(), Fault> {
    if st.sys.efer & efer::LMA != 0 {
        return exc::deliver(st, mem, v, code, ret, kind);
    }
    let idt = st.sys.idtr;
    let ret = ret & mask(st.code_bits() / 8);
    if st.real_mode() {
        let off = v as u64 * 4;
        if off + 3 > idt.limit as u64 {
            return Err(Exception::gp(v as u32 * 8 + 2));
        }
        let entry = read_mem(st, mem, idt.base + off, 4)?;
        let mut s = Stack::new(st);
        s.push(st, mem, st.rflags & 0xffff, 2)?;
        s.push(st, mem, st.seg[seg::CS].selector as u64, 2)?;
        s.push(st, mem, ret & 0xffff, 2)?;
        s.commit(st);
        let sel = (entry >> 16) as u16;
        let cs = &mut st.seg[seg::CS];
        cs.selector = sel;
        cs.base = (sel as u64) << 4;
        st.rip = entry & 0xffff;
        st.rflags &= !(IF | TF | AC | RF);
        st.interrupt_shadow = false;
        st.activity = Activity::Running;
        return Ok(());
    }
    let ext = if kind == Kind::Software { 0 } else { 1 };
    let gate_err = v as u32 * 8 + 2 + ext;
    let off = v as u64 * 8;
    if off + 7 > idt.limit as u64 {
        return Err(Exception::gp(gate_err));
    }
    let mut g = [0u8; 8];
    mem.read(st, idt.base + off, &mut g, true)?;
    let attr = g[5];
    let ty = attr & 0x1f;
    let size: u32 = match ty {
        0x06 | 0x07 => 2,
        0x0e | 0x0f => 4,
        0x05 => {
            return Err(Exception {
                vector: Exception::UNMODELLED,
                error_code: None,
                cr2: Some(ret),
            });
        }
        _ => return Err(Exception::gp(gate_err)),
    };
    if kind == Kind::Software && (((attr >> 5) & 3) as u32) < st.cpl() as u32 {
        return Err(Exception::gp(v as u32 * 8 + 2));
    }
    if attr & 0x80 == 0 {
        return Err(Exception::new(Exception::NP, Some(gate_err)));
    }
    let sel = u16::from_le_bytes([g[2], g[3]]);
    let target = u16::from_le_bytes([g[0], g[1]]) as u64
        | if size == 4 {
            (u16::from_le_bytes([g[6], g[7]]) as u64) << 16
        } else {
            0
        };
    if sel & !3 == 0 {
        return Err(Exception::gp(ext));
    }
    let d = exc::read_desc(st, mem, sel)?;
    if d & (1 << 44) == 0 || d & (1 << 43) == 0 {
        return Err(Exception::gp(sel as u32 & !3 | ext));
    }
    if d & (1 << 47) == 0 {
        return Err(Exception::new(Exception::NP, Some(sel as u32 & !3 | ext)));
    }
    let old_cpl = st.cpl() as u32;
    let new_cpl = if d & (1 << 42) != 0 {
        old_cpl
    } else {
        exc::desc_dpl(d)
    };
    if new_cpl > old_cpl {
        return Err(Exception::gp(sel as u32 & !3 | ext));
    }
    let new_cs = exc::seg_of((sel & !3) | new_cpl as u16, d);
    if target > new_cs.limit as u64 {
        return Err(Exception::gp(ext));
    }
    let saved_flags = st.rflags;
    let old_cs = st.seg[seg::CS].selector as u64;
    let mut frame: Vec<u64> = Vec::with_capacity(6);
    let mut next = st.clone();
    if new_cpl < old_cpl {
        // the stack of the inner level, from the TSS
        let tr = st.sys.tr;
        let tss32 = tr.attr & 0x8 != 0;
        let (sp_off, ss_off, w) = if tss32 {
            (4 + 8 * new_cpl as u64, 8 + 8 * new_cpl as u64, 4)
        } else {
            (2 + 4 * new_cpl as u64, 4 + 4 * new_cpl as u64, 2)
        };
        if ss_off + 1 > tr.limit as u64 {
            return Err(Exception::new(
                Exception::TS,
                Some(tr.selector as u32 & !3 | ext),
            ));
        }
        let new_sp = read_mem(st, mem, tr.base + sp_off, w)?;
        let new_ss = read_mem(st, mem, tr.base + ss_off, 2)? as u16;
        next.set_cpl(new_cpl as u8);
        let ss = outer_ss(&next, mem, new_ss, new_cpl)
            .map_err(|_| Exception::new(Exception::TS, Some(new_ss as u32 & !3 | ext)))?;
        next.seg[seg::SS] = ss;
        next.gpr[4] = new_sp;
        frame.push(st.seg[seg::SS].selector as u64);
        frame.push(st.gpr[4] & mask(st.stack_bits() / 8));
    }
    frame.push(saved_flags);
    frame.push(old_cs);
    frame.push(ret);
    if let Some(c) = code {
        frame.push(c as u64);
    }
    let mut s = Stack::new(&next);
    for w in frame {
        s.push(&next, mem, w & mask(size), size)?;
    }
    s.commit(&mut next);
    next.seg[seg::CS] = new_cs;
    next.rip = target;
    let mut f = saved_flags & !(TF | NT | RF | VM);
    if ty & 1 == 0 {
        f &= !IF;
    }
    next.set_rflags(f);
    next.interrupt_shadow = false;
    next.activity = Activity::Running;
    *st = next;
    Ok(())
}
