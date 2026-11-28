//! Exceptions and interrupts in long mode, and the privilege changes that go with them: IDT delivery, IRETQ,
//! SYSCALL/SYSRET, segment register loads, far returns (to 64-bit code and to compatibility mode). Outside long mode:
//! `legacy.rs`.

use crate::arch::gpr;
use crate::arch::rflags::{AC, IF, IOPL, NT, RF, TF, VM};
use crate::arch::{Activity, ArchState, Segment, seg};
use crate::effect::{Access, Exception};
use crate::linmem::LinearMem;
use crate::paging::canonical;

type Fault = Exception;
mod vec {
    pub use crate::effect::Exception as E;
    pub const DB: u8 = E::DB;
    pub const BP: u8 = E::BP;
    pub const OF: u8 = E::OF;
    pub const TS: u8 = E::TS;
    pub const NP: u8 = E::NP;
    pub const SS: u8 = E::SS;
    pub const GP: u8 = E::GP;
}

/// segment cache attributes (descriptor bytes 5 and 6) of the flat segments SYSCALL and SYSRET load
pub const ATTR_CODE64_K: u16 = 0xa09b;
pub const ATTR_DATA_K: u16 = 0xc093;
pub const ATTR_CODE64_U: u16 = 0xa0fb;
pub const ATTR_DATA_U: u16 = 0xc0f3;
/// 32-bit user code (compatibility mode), as SYSRET without REX.W loads it
pub const ATTR_CODE32_U: u16 = 0xc0fb;

fn ts(code: u32) -> Fault {
    Exception::new(vec::TS, Some(code))
}
fn np(code: u32) -> Fault {
    Exception::new(vec::NP, Some(code))
}
fn ss_fault(code: u32) -> Fault {
    Exception::new(vec::SS, Some(code))
}

/// Read the 8-byte descriptor of a (non-null) selector from the GDT or the LDT.
pub fn read_desc(cpu: &ArchState, mem: &mut dyn LinearMem, sel: u16) -> Result<u64, Fault> {
    let idx = (sel >> 3) as u64;
    let (base, limit) = if sel & 4 != 0 {
        (cpu.sys.ldtr.base, cpu.sys.ldtr.limit as u64)
    } else {
        (cpu.sys.gdtr.base, cpu.sys.gdtr.limit as u64)
    };
    if idx * 8 + 7 > limit {
        return Err(Fault::gp(sel as u32 & !3));
    }
    let mut b = [0u8; 8];
    mem.read(cpu, base + idx * 8, &mut b, true)?;
    Ok(u64::from_le_bytes(b))
}

/// The 16-byte system descriptor (LDT, TSS) of a selector in the GDT: (low, high).
fn read_sys_desc(cpu: &ArchState, mem: &mut dyn LinearMem, sel: u16) -> Result<(u64, u64), Fault> {
    let idx = (sel >> 3) as u64;
    if sel & 4 != 0 || idx * 8 + 15 > cpu.sys.gdtr.limit as u64 {
        return Err(Fault::gp(sel as u32 & !3));
    }
    let mut b = [0u8; 16];
    mem.read(cpu, cpu.sys.gdtr.base + idx * 8, &mut b, true)?;
    Ok((
        u64::from_le_bytes(b[..8].try_into().unwrap()),
        u64::from_le_bytes(b[8..].try_into().unwrap()),
    ))
}

#[inline]
pub fn desc_attr(d: u64) -> u16 {
    ((d >> 40) & 0xf0ff) as u16
}
#[inline]
pub fn desc_dpl(d: u64) -> u32 {
    ((d >> 45) & 3) as u32
}
#[inline]
fn desc_present(d: u64) -> bool {
    d & (1 << 47) != 0
}
#[inline]
fn desc_base(d: u64) -> u64 {
    ((d >> 16) & 0xff_ffff) | (((d >> 56) & 0xff) << 24)
}
#[inline]
fn desc_limit(d: u64) -> u32 {
    let l = ((d & 0xffff) | ((d >> 32) & 0xf_0000)) as u32;
    if d & (1 << 55) != 0 {
        (l << 12) | 0xfff
    } else {
        l
    }
}
/// code segment (S = 1, type bit 3)
#[inline]
fn is_code(d: u64) -> bool {
    d & (1 << 44) != 0 && d & (1 << 43) != 0
}
#[inline]
fn is_conforming(d: u64) -> bool {
    is_code(d) && d & (1 << 42) != 0
}
#[inline]
fn is_long(d: u64) -> bool {
    d & (1 << 53) != 0
}

pub fn seg_of(sel: u16, d: u64) -> Segment {
    Segment {
        selector: sel,
        attr: desc_attr(d),
        limit: desc_limit(d),
        base: desc_base(d),
    }
}

fn tss_read(cpu: &ArchState, mem: &mut dyn LinearMem, off: u64) -> Result<u64, Fault> {
    let tr = cpu.sys.tr;
    if off + 7 > tr.limit as u64 {
        return Err(ts(tr.selector as u32 & !3));
    }
    let mut b = [0u8; 8];
    mem.read(cpu, tr.base + off, &mut b, true)?;
    Ok(u64::from_le_bytes(b))
}

/// How an event enters the handler.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// an exception: the saved RIP is the instruction that faulted (or the next one, for traps)
    Exception,
    /// INT n, INT3, INTO: the gate's DPL is checked against the CPL
    Software,
    /// an external interrupt
    External,
}

/// Deliver vector `v` through the IDT. `ret` is the RIP to save; for #PF the caller has set CR2. On error nothing has
/// changed and the returned fault is what the delivery itself raised (the caller turns it into #DF).
pub fn deliver(
    cpu: &mut ArchState,
    mem: &mut dyn LinearMem,
    v: u8,
    code: Option<u32>,
    ret: u64,
    kind: Kind,
) -> Result<(), Fault> {
    let ext = if kind == Kind::Software { 0 } else { 1 };
    let gate_err = v as u32 * 8 + 2 + ext;
    let idt = cpu.sys.idtr;
    let off = v as u64 * 16;
    if off + 15 > idt.limit as u64 {
        return Err(Fault::gp(gate_err));
    }
    let mut g = [0u8; 16];
    mem.read(cpu, idt.base + off, &mut g, true)?;
    let attr = g[5];
    let ty = attr & 0xf;
    if ty != 0xe && ty != 0xf {
        return Err(Fault::gp(gate_err));
    }
    if kind == Kind::Software && (((attr >> 5) & 3) as u32) < (cpu.cpl() as u32) {
        return Err(Fault::gp(v as u32 * 8 + 2));
    }
    if attr & 0x80 == 0 {
        return Err(np(gate_err));
    }
    let sel = u16::from_le_bytes([g[2], g[3]]);
    let target = u16::from_le_bytes([g[0], g[1]]) as u64
        | (u16::from_le_bytes([g[6], g[7]]) as u64) << 16
        | (u32::from_le_bytes([g[8], g[9], g[10], g[11]]) as u64) << 32;
    let ist = (g[4] & 7) as u64;
    if sel & !3 == 0 {
        return Err(Fault::gp(ext));
    }
    let cd = read_desc(cpu, mem, sel)?;
    if !is_code(cd) || !is_long(cd) {
        return Err(Fault::gp(sel as u32 & !3 | ext));
    }
    if !desc_present(cd) {
        return Err(np(sel as u32 & !3 | ext));
    }
    let old_cpl = cpu.cpl() as u32;
    let new_cpl = if is_conforming(cd) {
        old_cpl
    } else {
        desc_dpl(cd)
    };
    if new_cpl > old_cpl {
        return Err(Fault::gp(sel as u32 & !3 | ext));
    }
    let rsp = if ist != 0 {
        tss_read(cpu, mem, 0x24 + (ist - 1) * 8)?
    } else if new_cpl < old_cpl {
        tss_read(cpu, mem, 4 + new_cpl as u64 * 8)?
    } else {
        cpu.gpr[4]
    };
    if !canonical(rsp) {
        return Err(ss_fault(ext));
    }
    let rsp = rsp & !0xf;
    let rflags = cpu.rflags;
    let saved_flags = if kind == Kind::Exception && v != vec::DB && v != vec::BP && v != vec::OF {
        rflags | RF
    } else {
        rflags & !RF
    };
    let words: [u64; 6] = [
        code.unwrap_or(0) as u64,
        ret,
        cpu.seg[seg::CS].selector as u64,
        saved_flags,
        cpu.gpr[4],
        cpu.seg[seg::SS].selector as u64,
    ];
    let frame = if code.is_some() {
        &words[..]
    } else {
        &words[1..]
    };
    let base = rsp - frame.len() as u64 * 8;
    let mut bytes = [0u8; 48];
    for (k, w) in frame.iter().enumerate() {
        bytes[k * 8..k * 8 + 8].copy_from_slice(&w.to_le_bytes());
    }
    // the frame is pushed from the top word down: a fault reports the first word that cannot be written. It is
    // written with the privilege of the handler (supervisor for every handler Linux has).
    for k in (0..frame.len()).rev() {
        mem.probe(cpu, base + 8 * k as u64, 8, Access::Write, new_cpl == 0)?;
    }
    mem.write(cpu, base, &bytes[..frame.len() * 8], new_cpl == 0)?;
    // commit
    if new_cpl != old_cpl {
        cpu.seg[seg::SS] = Segment {
            selector: new_cpl as u16,
            attr: 0,
            limit: 0,
            base: 0,
        };
    }
    cpu.seg[seg::CS] = seg_of((sel & !3) | new_cpl as u16, cd);
    cpu.set_cpl(new_cpl as u8);
    cpu.interrupt_shadow = false;
    cpu.activity = Activity::Running;
    cpu.gpr[4] = base;
    cpu.rip = target;
    let mut f = rflags & !(TF | NT | RF | VM);
    if ty == 0xe {
        f &= !IF;
    }
    cpu.set_rflags(f);
    Ok(())
}

/// IRETQ in 64-bit mode (operand size 64).
pub fn iretq(cpu: &mut ArchState, mem: &mut dyn LinearMem) -> Result<(), Fault> {
    let mut b = [0u8; 40];
    mem.read(cpu, cpu.gpr[4], &mut b, false)?;
    let q = |k: usize| u64::from_le_bytes(b[k * 8..k * 8 + 8].try_into().unwrap());
    let (rip, cs, fl, rsp, ss) = (q(0), q(1) as u16, q(2), q(3), q(4) as u16);
    let cpl = cpu.cpl() as u32;
    let rpl = (cs & 3) as u32;
    if cs & !3 == 0 || rpl < cpl {
        return Err(Fault::gp(cs as u32 & !3));
    }
    let cd = read_desc(cpu, mem, cs)?;
    if !is_code(cd) || (!is_conforming(cd) && desc_dpl(cd) != rpl) {
        return Err(Fault::gp(cs as u32 & !3));
    }
    if !desc_present(cd) {
        return Err(np(cs as u32 & !3));
    }
    // to 64-bit code, or to compatibility mode (16- or 32-bit code), whose offset is checked against the limit
    if is_long(cd) {
        if !canonical(rip) {
            return Err(Fault::gp(0));
        }
    } else if rip > desc_limit(cd) as u64 {
        return Err(Fault::gp(0));
    }
    let ssd = if ss & !3 == 0 {
        // a null SS is allowed for a return to 64-bit code at CPL 0..2
        if rpl == 3 || !is_long(cd) {
            return Err(Fault::gp(0));
        }
        None
    } else {
        let d = read_desc(cpu, mem, ss)?;
        let data_w = d & (1 << 44) != 0 && d & (1 << 43) == 0 && d & (1 << 41) != 0;
        if (ss & 3) as u32 != rpl || desc_dpl(d) != rpl || !data_w {
            return Err(Fault::gp(ss as u32 & !3));
        }
        if !desc_present(d) {
            return Err(ss_fault(ss as u32 & !3));
        }
        Some(d)
    };
    let old = cpu.rflags;
    let mut mask = 0x3f_7fd5u64 & !VM; // CF PF AF ZF SF TF IF DF OF IOPL NT RF AC ID (not VM, VIF, VIP)
    if cpl > 0 {
        mask &= !IOPL;
        if cpl > ((old & IOPL) >> 12) as u32 {
            mask &= !IF;
        }
    }
    let nf = (old & !mask) | (fl & mask) | 2;
    cpu.seg[seg::CS] = seg_of(cs, cd);
    cpu.seg[seg::SS] = match ssd {
        Some(d) => seg_of(ss, d),
        None => Segment {
            selector: ss,
            attr: 0,
            limit: 0,
            base: 0,
        },
    };
    cpu.set_cpl(rpl as u8);
    cpu.interrupt_shadow = false;
    cpu.gpr[4] = rsp;
    cpu.rip = rip;
    cpu.set_rflags(nf);
    Ok(())
}

/// SYSCALL in 64-bit mode; `next` is the RIP of the next instruction.
/// What SYSCALL keeps of the program before it enters the system: RCX the next instruction's address (`next`), R11
/// RFLAGS without RF.
pub fn syscall_saves(rflags: u64, next: u64) -> (u64, u64) {
    (next, rflags & !RF)
}

pub fn syscall(cpu: &mut ArchState, next: u64) -> Result<(), Fault> {
    if cpu.sys.efer & crate::arch::efer::SCE == 0 {
        return Err(Fault::ud());
    }
    let fl = cpu.rflags;
    (cpu.gpr[gpr::RCX], cpu.gpr[gpr::R11]) = syscall_saves(fl, next);
    let cs = ((cpu.sys.star >> 32) & 0xfffc) as u16;
    cpu.seg[seg::CS] = Segment {
        selector: cs,
        attr: ATTR_CODE64_K,
        limit: 0xffff_ffff,
        base: 0,
    };
    cpu.seg[seg::SS] = Segment {
        selector: cs + 8,
        attr: ATTR_DATA_K,
        limit: 0xffff_ffff,
        base: 0,
    };
    cpu.set_cpl(0 as u8);
    let mask = cpu.sys.sfmask;
    cpu.rip = cpu.sys.lstar;
    cpu.set_rflags((fl & !mask & !RF) | 2);
    Ok(())
}

/// SYSRET with REX.W (return to 64-bit user code).
pub fn sysretq(cpu: &mut ArchState) -> Result<(), Fault> {
    if cpu.sys.efer & crate::arch::efer::SCE == 0 {
        return Err(Fault::ud());
    }
    if (cpu.cpl() as u32) != 0 {
        return Err(Fault::gp(0));
    }
    let rcx = cpu.gpr[1];
    if !canonical(rcx) {
        return Err(Fault::gp(0));
    }
    let base = ((cpu.sys.star >> 48) & 0xffff) as u16;
    cpu.seg[seg::CS] = Segment {
        selector: (base + 16) | 3,
        attr: ATTR_CODE64_U,
        limit: 0xffff_ffff,
        base: 0,
    };
    cpu.seg[seg::SS] = Segment {
        selector: (base + 8) | 3,
        attr: ATTR_DATA_U,
        limit: 0xffff_ffff,
        base: 0,
    };
    cpu.set_cpl(3 as u8);
    let fl = (cpu.gpr[11] & 0x3c_7fd7) | 2;
    cpu.rip = rcx;
    cpu.set_rflags(fl);
    Ok(())
}

/// SYSRET without REX.W: return to 32-bit user code (compatibility mode). RIP is ECX.
pub fn sysret32(cpu: &mut ArchState) -> Result<(), Fault> {
    if cpu.sys.efer & crate::arch::efer::SCE == 0 {
        return Err(Fault::ud());
    }
    if (cpu.cpl() as u32) != 0 {
        return Err(Fault::gp(0));
    }
    let base = ((cpu.sys.star >> 48) & 0xffff) as u16;
    cpu.seg[seg::CS] = Segment {
        selector: base | 3,
        attr: ATTR_CODE32_U,
        limit: 0xffff_ffff,
        base: 0,
    };
    cpu.seg[seg::SS] = Segment {
        selector: (base + 8) | 3,
        attr: ATTR_DATA_U,
        limit: 0xffff_ffff,
        base: 0,
    };
    cpu.set_cpl(3);
    let fl = (cpu.gpr[11] & 0x3c_7fd7) | 2;
    cpu.rip = cpu.gpr[1] & 0xffff_ffff;
    cpu.set_rflags(fl);
    Ok(())
}

/// MOV / POP to a data segment register (ES SS DS FS GS).
pub fn load_seg(
    cpu: &mut ArchState,
    mem: &mut dyn LinearMem,
    r: usize,
    sel: u16,
) -> Result<(), Fault> {
    if r == seg::CS {
        return Err(Fault::ud());
    }
    let cpl = cpu.cpl() as u32;
    if sel & !3 == 0 {
        if r == seg::SS && (cpl == 3 || (sel & 3) as u32 != cpl) {
            return Err(Fault::gp(0));
        }
        cpu.seg[r] = Segment {
            selector: sel,
            attr: 0,
            limit: 0,
            base: 0,
        };
        // a null selector clears the base (Intel)
        if r == seg::FS {
            cpu.seg[seg::FS].base = 0;
        }
        if r == seg::GS {
            cpu.seg[seg::GS].base = 0;
        }
        if r == seg::SS {
            cpu.interrupt_shadow = true;
        }
        return Ok(());
    }
    let d = read_desc(cpu, mem, sel)?;
    let rpl = (sel & 3) as u32;
    let dpl = desc_dpl(d);
    let s_bit = d & (1 << 44) != 0;
    let code = d & (1 << 43) != 0;
    let rw = d & (1 << 41) != 0;
    if r == seg::SS {
        if !s_bit || code || !rw || rpl != cpl || dpl != cpl {
            return Err(Fault::gp(sel as u32 & !3));
        }
        if !desc_present(d) {
            return Err(ss_fault(sel as u32 & !3));
        }
    } else {
        if !s_bit || (code && !rw) {
            return Err(Fault::gp(sel as u32 & !3));
        }
        if !(code && is_conforming(d)) && dpl < rpl.max(cpl) {
            return Err(Fault::gp(sel as u32 & !3));
        }
        if !desc_present(d) {
            return Err(np(sel as u32 & !3));
        }
    }
    let sg = seg_of(sel, d);
    cpu.seg[r] = sg;
    if r == seg::FS {
        cpu.seg[seg::FS].base = sg.base;
    }
    if r == seg::GS {
        cpu.seg[seg::GS].base = sg.base;
    }
    if r == seg::SS {
        cpu.interrupt_shadow = true;
    }
    Ok(())
}

/// Far return (RETF/LRET) with operand size `size` (8 or 4) to the same privilege level; `imm` bytes are released.
pub fn far_ret(
    cpu: &mut ArchState,
    mem: &mut dyn LinearMem,
    size: u32,
    imm: u64,
) -> Result<(), Fault> {
    let mut b = [0u8; 16];
    let n = (size * 2) as usize;
    mem.read(cpu, cpu.gpr[4], &mut b[..n], false)?;
    let (rip, cs) = if size == 8 {
        (
            u64::from_le_bytes(b[..8].try_into().unwrap()),
            u64::from_le_bytes(b[8..16].try_into().unwrap()) as u16,
        )
    } else {
        (
            u32::from_le_bytes(b[..4].try_into().unwrap()) as u64,
            u32::from_le_bytes(b[4..8].try_into().unwrap()) as u16,
        )
    };
    let rpl = (cs & 3) as u32;
    if cs & !3 == 0 || rpl != (cpu.cpl() as u32) {
        return Err(Fault::gp(cs as u32 & !3));
    }
    let cd = read_desc(cpu, mem, cs)?;
    if !is_code(cd) {
        return Err(Fault::gp(cs as u32 & !3));
    }
    if !desc_present(cd) {
        return Err(np(cs as u32 & !3));
    }
    // to 64-bit code, or to compatibility mode (16- or 32-bit code), whose offset is checked against the limit
    if is_long(cd) {
        if !canonical(rip) {
            return Err(Fault::gp(0));
        }
    } else if rip > desc_limit(cd) as u64 {
        return Err(Fault::gp(0));
    }
    cpu.seg[seg::CS] = seg_of(cs, cd);
    cpu.gpr[4] = cpu.gpr[4].wrapping_add(n as u64 + imm);
    cpu.rip = rip;
    Ok(())
}

/// Far jump to `sel:off` at the same privilege level.
pub fn far_jmp(
    cpu: &mut ArchState,
    mem: &mut dyn LinearMem,
    sel: u16,
    off: u64,
) -> Result<(), Fault> {
    if sel & !3 == 0 {
        return Err(Fault::gp(0));
    }
    let cd = read_desc(cpu, mem, sel)?;
    if !is_code(cd) {
        return Err(Fault::gp(sel as u32 & !3));
    }
    let dpl = desc_dpl(cd);
    if (is_conforming(cd) && dpl > (cpu.cpl() as u32))
        || (!is_conforming(cd) && dpl != (cpu.cpl() as u32))
    {
        return Err(Fault::gp(sel as u32 & !3));
    }
    if !desc_present(cd) {
        return Err(np(sel as u32 & !3));
    }
    if !is_long(cd) && off > desc_limit(cd) as u64 {
        return Err(Fault::gp(0));
    }
    cpu.seg[seg::CS] = seg_of((sel & !3) | (cpu.cpl() as u32) as u16, cd);
    cpu.rip = off;
    Ok(())
}

/// LTR: load the task register from a 64-bit TSS descriptor and mark it busy.
pub fn ltr(cpu: &mut ArchState, mem: &mut dyn LinearMem, sel: u16) -> Result<(), Fault> {
    if sel & !3 == 0 || sel & 4 != 0 {
        return Err(Fault::gp(sel as u32 & !3));
    }
    let (lo, hi) = read_sys_desc(cpu, mem, sel)?;
    let ty = (lo >> 40) & 0xf;
    if lo & (1 << 44) != 0 || ty != 9 {
        return Err(Fault::gp(sel as u32 & !3));
    }
    if !desc_present(lo) {
        return Err(np(sel as u32 & !3));
    }
    let busy = lo | (2 << 40);
    let a = cpu.sys.gdtr.base + (sel >> 3) as u64 * 8;
    mem.write(cpu, a, &busy.to_le_bytes(), true)?;
    cpu.sys.tr = Segment {
        selector: sel,
        attr: desc_attr(busy),
        limit: desc_limit(lo),
        base: desc_base(lo) | ((hi & 0xffff_ffff) << 32),
    };
    Ok(())
}

/// LLDT: load the LDT register (a null selector disables the LDT).
pub fn lldt(cpu: &mut ArchState, mem: &mut dyn LinearMem, sel: u16) -> Result<(), Fault> {
    if sel & !3 == 0 {
        cpu.sys.ldtr = Segment {
            selector: sel,
            attr: 0,
            limit: 0,
            base: 0,
        };
        return Ok(());
    }
    if sel & 4 != 0 {
        return Err(Fault::gp(sel as u32 & !3));
    }
    let (lo, hi) = read_sys_desc(cpu, mem, sel)?;
    if lo & (1 << 44) != 0 || (lo >> 40) & 0xf != 2 {
        return Err(Fault::gp(sel as u32 & !3));
    }
    if !desc_present(lo) {
        return Err(np(sel as u32 & !3));
    }
    cpu.sys.ldtr = Segment {
        selector: sel,
        attr: desc_attr(lo),
        limit: desc_limit(lo),
        base: desc_base(lo) | ((hi & 0xffff_ffff) << 32),
    };
    Ok(())
}

/// LSL / LAR: the limit or the access rights of a selector visible at the current privilege level, if any.
pub fn lsl_lar(
    cpu: &mut ArchState,
    mem: &mut dyn LinearMem,
    sel: u16,
    lar: bool,
) -> Result<Option<u64>, Fault> {
    if sel & !3 == 0 {
        return Ok(None);
    }
    let d = match read_desc(cpu, mem, sel) {
        Ok(d) => d,
        Err(f) if f.vector == vec::GP => return Ok(None),
        Err(f) => return Err(f),
    };
    let s_bit = d & (1 << 44) != 0;
    let ty = (d >> 40) & 0xf;
    if !s_bit {
        // system descriptors LSL/LAR accept in 64-bit mode: LDT (2), available and busy TSS (9, 11); LAR also call gates (12)
        let ok = matches!(ty, 2 | 9 | 11) || (lar && ty == 12);
        if !ok {
            return Ok(None);
        }
    }
    let conforming = s_bit && ty & 0b1100 == 0b1100;
    if !conforming && desc_dpl(d) < (cpu.cpl() as u32).max((sel & 3) as u32) {
        return Ok(None);
    }
    let v = if lar {
        (d >> 32) & 0x00f0_ff00
    } else {
        desc_limit(d) as u64
    };
    Ok(Some(v))
}

/// AC is clear in the saved image of IRET's stack on every path; the constant only names the bit for readers.
#[allow(dead_code)]
const _AC: u64 = AC;
