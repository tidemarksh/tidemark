//! Privileged and rare instructions of the full system: their meaning on an `ArchState`, with what they changed
//! reported as `SysEffect`s.

use super::exc::{self, Kind};
use super::msr;
use crate::arch::rflags::{ARITH as ARITH_FLAGS, CF, IF, IOPL, OF, RF, ZF};
use crate::arch::{Activity, ArchState, cr0, cr4, efer, seg};
use crate::effect::{Access, Exception, SysEffect};
use crate::exec::Exec;
use crate::linmem::LinearMem;
use crate::ops::Ops;
use crate::paging::{PHYS_BITS, PagingMode};
use crate::sem::{self, Loc, ea, get, loc, put};

type Fault = Exception;

/// Report a change of the processor mode: a change of the paging mode invalidates every translation.
fn mode_changed(old: PagingMode, st: &ArchState, fx: &mut Vec<SysEffect>) {
    let new = PagingMode::of(st);
    if (old.paging, old.wp, old.nxe, old.pge) != (new.paging, new.wp, new.nxe, new.pge) {
        fx.push(SysEffect::TlbFlushAll);
    }
    fx.push(SysEffect::ModeChanged);
}
use iced_x86::{Code, Instruction, Mnemonic as M, OpKind, Register};

pub enum SysFlow {
    /// continue with the next instruction
    Next,
    /// the instruction set RIP (control transfer, privilege change)
    Jump,
    /// raise this exception at the instruction
    Fault(Fault),
    /// INT n, INT3, INTO, INT1: deliver with the next RIP saved
    SoftInt(u8, Kind),
    /// HLT: RIP is at the next instruction, the vCPU waits for an interrupt
    Halt,
    /// a state the core does not model yet (32-bit code, ...)
    Stop(String),
}

fn seg_index(r: Register) -> Option<usize> {
    Some(match r {
        Register::ES => seg::ES,
        Register::CS => seg::CS,
        Register::SS => seg::SS,
        Register::DS => seg::DS,
        Register::FS => seg::FS,
        Register::GS => seg::GS,
        _ => return None,
    })
}

fn op_reg(i: &Instruction, n: u32) -> Option<Register> {
    if i.op_kind(n) == OpKind::Register {
        Some(i.op_register(n))
    } else {
        None
    }
}

/// The instructions the full system executes here instead of in the shared semantics.
/// is_sys, cached by instruction form (Code): the answer depends on the form only (MOV with a segment, control or
/// debug register, PUSH/POP of a segment register and far transfers are forms of their own)
pub fn is_sys_cached(i: &Instruction) -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static CACHE: [AtomicU8; 8192] = [const { AtomicU8::new(0) }; 8192];
    let k = i.code() as usize;
    if k >= CACHE.len() {
        return is_sys(i);
    }
    match CACHE[k].load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            let r = is_sys(i);
            CACHE[k].store(1 + r as u8, Ordering::Relaxed);
            r
        }
    }
}

pub fn is_sys(i: &Instruction) -> bool {
    match i.mnemonic() {
        M::Syscall
        | M::Sysret
        | M::Sysretq
        | M::Sysenter
        | M::Sysexit
        | M::Sysexitq
        | M::Iret
        | M::Iretd
        | M::Iretq
        | M::Int
        | M::Int1
        | M::Int3
        | M::Into
        | M::Hlt
        | M::Cli
        | M::Sti
        | M::Popf
        | M::Popfq
        | M::In
        | M::Out
        | M::Insb
        | M::Insw
        | M::Insd
        | M::Outsb
        | M::Outsw
        | M::Outsd
        | M::Lgdt
        | M::Lidt
        | M::Lldt
        | M::Ltr
        | M::Sgdt
        | M::Sidt
        | M::Sldt
        | M::Str
        | M::Smsw
        | M::Lmsw
        | M::Clts
        | M::Invlpg
        | M::Invpcid
        | M::Wbinvd
        | M::Invd
        | M::Wbnoinvd
        | M::Rdmsr
        | M::Wrmsr
        | M::Rdpmc
        | M::Cpuid
        | M::Rdtsc
        | M::Rdtscp
        | M::Rdrand
        | M::Rdseed
        | M::Swapgs
        | M::Rdpid
        | M::Lsl
        | M::Lar
        | M::Verr
        | M::Verw
        | M::Retf
        | M::Ud0
        | M::Ud1
        | M::Ud2
        | M::Xgetbv
        | M::Xsetbv
        | M::Xsave
        | M::Xsave64
        | M::Xsavec
        | M::Xsavec64
        | M::Xsaveopt
        | M::Xsaveopt64
        | M::Xsaves
        | M::Xsaves64
        | M::Xrstor
        | M::Xrstor64
        | M::Xrstors
        | M::Xrstors64
        | M::Monitor
        | M::Mwait
        | M::Stac
        | M::Clac
        | M::Rdfsbase
        | M::Rdgsbase
        | M::Wrfsbase
        | M::Wrgsbase
        | M::Vmcall
        | M::Vmmcall
        | M::Cmpxchg16b
        | M::Lfs
        | M::Lgs
        | M::Lss => true,
        M::Mov => {
            let special = |r: Option<Register>| {
                r.map(|r| r.is_segment_register() || r.is_cr() || r.is_dr())
                    .unwrap_or(false)
            };
            special(op_reg(i, 0)) || special(op_reg(i, 1))
        }
        M::Push | M::Pop => op_reg(i, 0)
            .map(|r| r.is_segment_register())
            .unwrap_or(false),
        M::Jmp | M::Call => {
            i.is_jmp_far() || i.is_jmp_far_indirect() || i.is_call_far() || i.is_call_far_indirect()
        }
        _ => false,
    }
}

macro_rules! tryf {
    ($e:expr_2021) => {
        match $e {
            Ok(v) => v,
            Err(f) => return SysFlow::Fault(f),
        }
    };
}

/// operand access through the shared semantics; a fault there ends the instruction
fn take_fault<L: LinearMem>(it: &mut Exec<L>) -> Option<Fault> {
    it.fault.take()
}

fn set_zf<L: LinearMem>(it: &mut Exec<L>, z: bool) {
    let f = it.st.rflags;
    it.st.set_rflags(if z { f | ZF } else { f & !ZF });
}

pub fn exec<L: LinearMem>(it: &mut Exec<L>, i: &Instruction) -> SysFlow {
    let cpl = it.st.cpl() as u32;
    let next = i.next_ip();
    let iopl = ((it.st.rflags & IOPL) >> 12) as u32;
    macro_rules! priv0 {
        () => {
            if cpl != 0 {
                return SysFlow::Fault(Fault::gp(0));
            }
        };
    }
    macro_rules! ops {
        () => {
            if let Some(f) = take_fault(it) {
                return SysFlow::Fault(f);
            }
        };
    }
    match i.mnemonic() {
        M::Syscall => {
            tryf!(exc::syscall(it.st, it.mem, next));
            SysFlow::Jump
        }
        M::Sysretq => {
            tryf!(exc::sysretq(it.st, it.mem));
            SysFlow::Jump
        }
        M::Sysret => {
            tryf!(exc::sysret32(it.st));
            SysFlow::Jump
        }
        M::Iretq => {
            tryf!(exc::iretq(it.st, it.mem));
            SysFlow::Jump
        }
        M::Iret | M::Iretd => SysFlow::Stop("IRET with a 16- or 32-bit operand size".into()),
        M::Int => SysFlow::SoftInt(i.immediate8(), Kind::Software),
        M::Int3 => SysFlow::SoftInt(3, Kind::Software),
        M::Into => {
            if it.st.arith_flags() & OF != 0 {
                SysFlow::SoftInt(4, Kind::Software)
            } else {
                SysFlow::Next
            }
        }
        M::Int1 => SysFlow::SoftInt(1, Kind::Exception),
        M::Hlt => {
            priv0!();
            it.st.activity = Activity::Halted;
            SysFlow::Halt
        }
        M::Cli => {
            if cpl > iopl {
                return SysFlow::Fault(Fault::gp(0));
            }
            it.st.rflags &= !IF;
            SysFlow::Next
        }
        M::Sti => {
            if cpl > iopl {
                return SysFlow::Fault(Fault::gp(0));
            }
            if it.st.rflags & IF == 0 {
                it.st.rflags |= IF;
                it.st.interrupt_shadow = true;
            }
            SysFlow::Next
        }
        M::Popf | M::Popfq => {
            let size = if i.mnemonic() == M::Popf { 2 } else { 8 };
            let sp = it.st.gpr[4];
            let v = it.load(sp, size);
            ops!();
            let old = it.st.rflags;
            let mut mask = 0x24_4dd5u64; // CF PF AF ZF SF TF DF OF NT AC ID
            if cpl == 0 {
                mask |= IF | IOPL;
            } else if cpl <= iopl {
                mask |= IF;
            }
            if size == 2 {
                mask &= 0xffff;
            }
            let n = ((old & !mask) | (v & mask)) & !RF;
            it.st.gpr[4] = sp.wrapping_add(size as u64);
            it.st.set_rflags(n | 2);
            SysFlow::Next
        }
        M::In | M::Out | M::Insb | M::Insw | M::Insd | M::Outsb | M::Outsw | M::Outsd => io(it, i),
        M::Lgdt | M::Lidt => {
            priv0!();
            let a = ea(it, i);
            let mut b = [0u8; 10];
            tryf!(it.mem.read(it.st, a, &mut b, false));
            let t = crate::arch::DescriptorTable {
                limit: u16::from_le_bytes([b[0], b[1]]),
                base: u64::from_le_bytes(b[2..10].try_into().unwrap()),
            };
            if !msr::canonical(t.base) {
                return SysFlow::Fault(Fault::gp(0));
            }
            if i.mnemonic() == M::Lgdt {
                it.st.sys.gdtr = t;
            } else {
                it.st.sys.idtr = t;
            }
            SysFlow::Next
        }
        M::Sgdt | M::Sidt => {
            let t = if i.mnemonic() == M::Sgdt {
                it.st.sys.gdtr
            } else {
                it.st.sys.idtr
            };
            let a = ea(it, i);
            let mut b = [0u8; 10];
            b[..2].copy_from_slice(&(t.limit as u16).to_le_bytes());
            b[2..].copy_from_slice(&t.base.to_le_bytes());
            tryf!(it.mem.write(it.st, a, &b, false));
            SysFlow::Next
        }
        M::Lldt | M::Ltr => {
            priv0!();
            let l = loc(it, i, 0);
            let sel = get(it, l) as u16;
            ops!();
            if i.mnemonic() == M::Ltr {
                tryf!(exc::ltr(it.st, it.mem, sel));
            } else {
                tryf!(exc::lldt(it.st, it.mem, sel));
            }
            SysFlow::Next
        }
        M::Sldt | M::Str | M::Smsw => {
            let v = match i.mnemonic() {
                M::Sldt => it.st.sys.ldtr.selector as u64,
                M::Str => it.st.sys.tr.selector as u64,
                _ => it.st.sys.cr0,
            };
            let l = loc(it, i, 0);
            let v = match l {
                Loc::Mem(..) => v & 0xffff,
                Loc::Reg(_, s, _) => v & crate::flags::mask(s),
                _ => v,
            };
            put(it, l, v);
            ops!();
            SysFlow::Next
        }
        M::Lmsw => {
            priv0!();
            let l = loc(it, i, 0);
            let v = get(it, l);
            ops!();
            let c = it.st.sys.cr0;
            // PE can be set but not cleared
            it.st.sys.cr0 = (c & !0xe) | (v & 0xf) | (c & cr0::PE);
            SysFlow::Next
        }
        M::Clts => {
            priv0!();
            it.st.sys.cr0 &= !cr0::TS;
            SysFlow::Next
        }
        M::Invlpg => {
            priv0!();
            let a = ea(it, i);
            it.effects.push(SysEffect::TlbFlushPage(a));
            SysFlow::Next
        }
        M::Wbinvd | M::Invd | M::Wbnoinvd => {
            priv0!();
            SysFlow::Next
        }
        M::Rdmsr => {
            priv0!();
            let n = it.st.gpr[1] as u32;
            match msr::read(it.st, it.mem.platform(), n) {
                Ok(v) => {
                    it.st.gpr[0] = v & 0xffff_ffff;
                    it.st.gpr[2] = v >> 32;
                    SysFlow::Next
                }
                Err(()) => SysFlow::Fault(Fault::gp(0)),
            }
        }
        M::Wrmsr => {
            priv0!();
            let n = it.st.gpr[1] as u32;
            let v = (it.st.gpr[2] << 32) | (it.st.gpr[0] & 0xffff_ffff);
            match wrmsr(it.st, it.mem.platform(), &mut it.effects, n, v) {
                Ok(()) => SysFlow::Next,
                Err(f) => SysFlow::Fault(f),
            }
        }
        M::Rdpmc => SysFlow::Fault(Fault::gp(0)),
        M::Cpuid => {
            let (a, c) = (it.st.gpr[0] as u32, it.st.gpr[1] as u32);
            let r = it.mem.platform().cpuid(a, c);
            for (k, reg) in [0usize, 3, 1, 2].into_iter().enumerate() {
                it.st.gpr[reg] = r[k] as u64;
            }
            SysFlow::Next
        }
        M::Rdtsc | M::Rdtscp => {
            if it.st.sys.cr4 & cr4::TSD != 0 && cpl > 0 {
                return SysFlow::Fault(Fault::gp(0));
            }
            let t = msr::tsc(it.st, it.mem.platform());
            it.st.gpr[0] = t & 0xffff_ffff;
            it.st.gpr[2] = t >> 32;
            if i.mnemonic() == M::Rdtscp {
                it.st.gpr[1] = it.st.sys.tsc_aux & 0xffff_ffff;
            }
            SysFlow::Next
        }
        M::Rdrand | M::Rdseed => {
            let v = it.mem.platform().random();
            let r = i.op_register(0);
            let (idx, s, _) = sem::gpr_info(r);
            sem::put_reg(it, idx, s, false, v & crate::flags::mask(s));
            let f = it.st.rflags;
            it.st.set_rflags((f & !ARITH_FLAGS) | CF);
            SysFlow::Next
        }
        M::Swapgs => {
            priv0!();
            let s = &mut it.st.sys;
            std::mem::swap(&mut it.st.seg[seg::GS].base, &mut s.kernel_gs_base);
            it.effects.push(SysEffect::ModeChanged);
            SysFlow::Next
        }
        M::Lsl | M::Lar => {
            let src = loc(it, i, 1);
            let sel = get(it, src) as u16;
            ops!();
            match tryf!(exc::lsl_lar(it.st, it.mem, sel, i.mnemonic() == M::Lar)) {
                Some(v) => {
                    let d = loc(it, i, 0);
                    let s = sem::op_size(i, 0);
                    put(it, d, v & crate::flags::mask(s));
                    set_zf(it, true);
                }
                None => set_zf(it, false),
            }
            SysFlow::Next
        }
        M::Verr | M::Verw => {
            let l = loc(it, i, 0);
            let sel = get(it, l) as u16;
            ops!();
            let ok = match exc::read_desc(it.st, it.mem, sel) {
                Ok(d) if sel & !3 != 0 => {
                    let s_bit = d & (1 << 44) != 0;
                    let code = d & (1 << 43) != 0;
                    let rw = d & (1 << 41) != 0;
                    let conforming = code && d & (1 << 42) != 0;
                    let visible = conforming || exc::desc_dpl(d) >= cpl.max((sel & 3) as u32);
                    s_bit
                        && visible
                        && if i.mnemonic() == M::Verr {
                            !code || rw
                        } else {
                            !code && rw
                        }
                }
                _ => false,
            };
            set_zf(it, ok);
            SysFlow::Next
        }
        M::Retf => {
            let size = match i.code() {
                Code::Retfq | Code::Retfq_imm16 => 8,
                Code::Retfd | Code::Retfd_imm16 => 4,
                _ => return SysFlow::Stop("16-bit far return".into()),
            };
            let imm = if i.op_count() > 0 { i.immediate(0) } else { 0 };
            tryf!(exc::far_ret(it.st, it.mem, size, imm));
            SysFlow::Jump
        }
        M::Jmp | M::Call if i.is_jmp_far_indirect() || i.is_call_far_indirect() => {
            if i.mnemonic() == M::Call {
                return SysFlow::Stop("far call".into());
            }
            let a = ea(it, i);
            let osz = i.memory_size().size() as u64; // m16:16, m16:32 or m16:64
            let off_size = osz - 2;
            let mut b = [0u8; 10];
            tryf!(it.mem.read(it.st, a, &mut b[..osz as usize], false));
            let mut o = [0u8; 8];
            o[..off_size as usize].copy_from_slice(&b[..off_size as usize]);
            let off = u64::from_le_bytes(o);
            let sel = u16::from_le_bytes([b[off_size as usize], b[off_size as usize + 1]]);
            tryf!(exc::far_jmp(it.st, it.mem, sel, off));
            SysFlow::Jump
        }
        M::Jmp | M::Call => SysFlow::Fault(Fault::ud()), // direct far transfers do not exist in 64-bit mode
        M::Mov => mov_special(it, i),
        M::Push => {
            let r = op_reg(i, 0).unwrap();
            let sel = it.st.seg[seg_index(r).unwrap()].selector as u64;
            let size = if i.code() == Code::Pushw_FS || i.code() == Code::Pushw_GS {
                2
            } else {
                8
            };
            let sp = it.st.gpr[4].wrapping_sub(size as u64);
            it.store(sp, size, sel);
            ops!();
            it.st.gpr[4] = sp;
            SysFlow::Next
        }
        M::Pop => {
            let r = op_reg(i, 0).unwrap();
            let size = if i.code() == Code::Popw_FS || i.code() == Code::Popw_GS {
                2
            } else {
                8
            };
            let sp = it.st.gpr[4];
            let v = it.load(sp, size);
            ops!();
            tryf!(exc::load_seg(
                it.st,
                it.mem,
                seg_index(r).unwrap(),
                v as u16
            ));
            it.st.gpr[4] = sp.wrapping_add(size as u64);
            SysFlow::Next
        }
        M::Lfs | M::Lgs | M::Lss => SysFlow::Stop(format!("{} is not implemented", i)),
        // not offered by the CPU model (design/kernel-ja.md 2), or not valid in 64-bit mode
        _ => SysFlow::Fault(Fault::ud()),
    }
}

/// EFER.LMA follows EFER.LME and CR0.PG
fn update_lma_cpu(cpu: &mut ArchState) {
    let s = &mut cpu.sys;
    if s.efer & efer::LME != 0 && s.cr0 & cr0::PG != 0 {
        s.efer |= efer::LMA;
    } else {
        s.efer &= !efer::LMA;
    }
}

/// MOV to CR0, CR2, CR3 or CR4 at CPL 0 (also called by translated code). Err(None): a state the model does not
/// have (paging without long mode).
pub fn write_cr(
    cpu: &mut ArchState,
    fx: &mut Vec<SysEffect>,
    n: u32,
    v: u64,
) -> Result<(), Option<Fault>> {
    let old_mode = PagingMode::of(cpu);
    let in_64bit_code = cpu.long_mode_code();
    let s = &mut cpu.sys;
    match n {
        0 => {
            if v >> 32 != 0
                || (v & cr0::PG != 0 && v & cr0::PE == 0)
                || (v & cr0::NW != 0 && v & cr0::CD == 0)
            {
                return Err(Some(Fault::gp(0)));
            }
            let lma = s.efer & efer::LMA != 0;
            // leaving long mode: only from compatibility mode
            if lma && v & cr0::PG == 0 && in_64bit_code {
                return Err(Some(Fault::gp(0)));
            }
            // paging without long mode (32-bit and PAE paging) is not modelled (32-bit operating systems)
            if v & cr0::PG != 0 && s.cr0 & cr0::PG == 0 && s.efer & efer::LME == 0 {
                return Err(None);
            }
            if s.cr0 & cr0::PG == 0
                && v & cr0::PG != 0
                && s.efer & efer::LME != 0
                && s.cr4 & cr4::PAE == 0
            {
                return Err(Some(Fault::gp(0)));
            }
            s.cr0 = v | cr0::ET;
            update_lma_cpu(cpu);
            mode_changed(old_mode, cpu, fx);
        }
        2 => s.cr2 = v,
        3 => {
            if v & (0xfff0_0000_0000_0000 | (0x000f_ffff_ffff_ffff & !((1u64 << PHYS_BITS) - 1)))
                != 0
            {
                return Err(Some(Fault::gp(0)));
            }
            s.cr3 = v;
            // a write of the same value flushes too (Linux flushes the TLB that way)
            fx.push(SysEffect::TlbFlushNonGlobal);
        }
        _ => {
            if v & !cr4::ALLOWED != 0 {
                return Err(Some(Fault::gp(0)));
            }
            if s.efer & efer::LMA != 0 && v & cr4::PAE == 0 {
                return Err(Some(Fault::gp(0)));
            }
            let old = s.cr4;
            s.cr4 = v;
            if (old ^ v) & (cr4::PGE | cr4::PAE | cr4::PSE) != 0 {
                fx.push(SysEffect::TlbFlushAll);
            }
            mode_changed(old_mode, cpu, fx);
        }
    }
    Ok(())
}

/// WRMSR at CPL 0 (also called by translated code)
pub fn wrmsr(
    cpu: &mut ArchState,
    bus: &mut dyn crate::platform::Platform,
    fx: &mut Vec<SysEffect>,
    n: u32,
    v: u64,
) -> Result<(), Fault> {
    let old_mode = PagingMode::of(cpu);
    match msr::write(cpu, bus, n, v) {
        Ok(msr::WrmsrEffect::Efer) => {
            update_lma_cpu(cpu);
            mode_changed(old_mode, cpu, fx);
            Ok(())
        }
        Ok(_) => {
            // the FS and GS bases are among these MSRs
            if matches!(n, msr::FS_BASE | msr::GS_BASE | msr::KERNEL_GS_BASE) {
                fx.push(SysEffect::ModeChanged);
            }
            Ok(())
        }
        Err(()) => Err(Fault::gp(0)),
    }
}

fn mov_special<L: LinearMem>(it: &mut Exec<L>, i: &Instruction) -> SysFlow {
    let cpl = it.st.cpl() as u32;
    let r0 = op_reg(i, 0);
    let r1 = op_reg(i, 1);
    // control registers
    if let Some(cr) = r1.filter(|r| r.is_cr()) {
        if cpl != 0 {
            return SysFlow::Fault(Fault::gp(0));
        }
        let v = match cr {
            Register::CR0 => it.st.sys.cr0,
            Register::CR2 => it.st.sys.cr2,
            Register::CR3 => it.st.sys.cr3,
            Register::CR4 => it.st.sys.cr4,
            Register::CR8 => it.mem.platform().cr8_read(),
            _ => return SysFlow::Fault(Fault::ud()),
        };
        it.st.gpr[r0.unwrap().full_register().number()] = v;
        return SysFlow::Next;
    }
    if let Some(cr) = r0.filter(|r| r.is_cr()) {
        if cpl != 0 {
            return SysFlow::Fault(Fault::gp(0));
        }
        let v = it.st.gpr[r1.unwrap().full_register().number()];
        match cr {
            Register::CR0 | Register::CR2 | Register::CR3 | Register::CR4 => {
                let n = match cr {
                    Register::CR0 => 0,
                    Register::CR2 => 2,
                    Register::CR3 => 3,
                    _ => 4,
                };
                match write_cr(it.st, &mut it.effects, n, v) {
                    Ok(()) => {}
                    Err(Some(f)) => return SysFlow::Fault(f),
                    Err(None) => {
                        return SysFlow::Stop(
                            "paging without long mode (32-bit or PAE paging)".into(),
                        );
                    }
                }
            }
            Register::CR8 => it.mem.platform().cr8_write(v & 0xf),
            _ => return SysFlow::Fault(Fault::ud()),
        }
        return SysFlow::Next;
    }
    // debug registers: kept, without effect (no breakpoints)
    if let Some(dr) = r0.filter(|r| r.is_dr()).or(r1.filter(|r| r.is_dr())) {
        if cpl != 0 {
            return SysFlow::Fault(Fault::gp(0));
        }
        let mut n = dr as usize - Register::DR0 as usize;
        if n == 4 || n == 5 {
            if it.st.sys.cr4 & cr4::DE != 0 {
                return SysFlow::Fault(Fault::ud());
            }
            n += 2;
        }
        if n > 7 {
            return SysFlow::Fault(Fault::ud());
        }
        if r0.map(|r| r.is_dr()).unwrap_or(false) {
            it.st.sys.dr[n] = it.st.gpr[r1.unwrap().full_register().number()];
        } else {
            it.st.gpr[r0.unwrap().full_register().number()] = it.st.sys.dr[n];
        }
        return SysFlow::Next;
    }
    // segment registers
    if let Some(sr) = r0.filter(|r| r.is_segment_register()) {
        let src = loc(it, i, 1);
        let sel = get(it, src) as u16;
        if let Some(f) = take_fault(it) {
            return SysFlow::Fault(f);
        }
        tryf!(exc::load_seg(it.st, it.mem, seg_index(sr).unwrap(), sel));
        return SysFlow::Next;
    }
    if let Some(sr) = r1.filter(|r| r.is_segment_register()) {
        let sel = it.st.seg[seg_index(sr).unwrap()].selector as u64;
        let d = loc(it, i, 0);
        let v = match d {
            Loc::Reg(_, s, _) => sel & crate::flags::mask(s),
            _ => sel,
        };
        put(it, d, v);
        if let Some(f) = take_fault(it) {
            return SysFlow::Fault(f);
        }
        return SysFlow::Next;
    }
    SysFlow::Fault(Fault::ud())
}

/// When CPL > IOPL, the I/O permission bitmap of the TSS decides: every bit of the ports must be 0 and inside the
/// TSS limit.
fn io_allowed<L: LinearMem>(it: &mut Exec<L>, port: u16, size: u32) -> Result<bool, Fault> {
    io_allowed_by_tss(it.st, it.mem, port, size)
}

/// The I/O permission bitmap of the TSS lets the program use `size` ports from `port` (CPL above IOPL).
pub(crate) fn io_allowed_by_tss<L: LinearMem>(
    st: &ArchState,
    mem: &mut L,
    port: u16,
    size: u32,
) -> Result<bool, Fault> {
    let tr = st.sys.tr;
    if tr.limit < 0x67 {
        return Ok(false);
    }
    let mut b = [0u8; 2];
    mem.read(st, tr.base + 0x66, &mut b, true)?;
    let base = u16::from_le_bytes(b) as u64;
    let off = base + port as u64 / 8;
    if off + 1 > tr.limit as u64 {
        return Ok(false);
    }
    mem.read(st, tr.base + off, &mut b, true)?;
    let bits = u16::from_le_bytes(b) >> (port % 8);
    Ok(bits & ((1u16 << size) - 1) == 0)
}

/// IN, OUT and the string forms.
fn io<L: LinearMem>(it: &mut Exec<L>, i: &Instruction) -> SysFlow {
    let cpl = it.st.cpl() as u32;
    let iopl = ((it.st.rflags & IOPL) >> 12) as u32;
    let m = i.mnemonic();
    let size: u32 = match m {
        M::Insb | M::Outsb => 1,
        M::Insw | M::Outsw => 2,
        M::Insd | M::Outsd => 4,
        M::In => i.op_register(0).size() as u32,
        _ => i.op_register(1).size() as u32,
    };
    let port_of = |it: &mut Exec<L>, n: u32| -> u16 {
        if i.op_kind(n) == OpKind::Register {
            it.st.gpr[2] as u16
        } else {
            i.immediate(n) as u16
        }
    };
    if cpl > iopl {
        let p = match m {
            M::In => port_of(it, 1),
            M::Out => port_of(it, 0),
            _ => it.st.gpr[2] as u16,
        };
        match io_allowed(it, p, size) {
            Ok(true) => {}
            Ok(false) => return SysFlow::Fault(Fault::gp(0)),
            Err(f) => return SysFlow::Fault(f),
        }
    }
    match m {
        M::In => {
            let p = port_of(it, 1);
            let v = it.mem.platform().io_in(p, size) as u64;
            sem::put_reg(it, 0, size, false, v);
            SysFlow::Next
        }
        M::Out => {
            let p = port_of(it, 0);
            let v = it.st.gpr[0] & crate::flags::mask(size);
            it.mem.platform().io_out(p, size, v as u32);
            SysFlow::Next
        }
        _ => {
            let rep = i.has_rep_prefix() || i.has_repne_prefix();
            let down = it.st.rflags & crate::arch::rflags::DF != 0;
            let step = if down {
                (size as u64).wrapping_neg()
            } else {
                size as u64
            };
            let port = it.st.gpr[2] as u16;
            let ins = matches!(m, M::Insb | M::Insw | M::Insd);
            loop {
                if rep && it.st.gpr[1] == 0 {
                    break;
                }
                if ins {
                    let di = it.st.gpr[7];
                    // check the destination before reading the port (a port read has side effects)
                    if let Err(f) = it.mem.probe(it.st, di, size as u64, Access::Write, false) {
                        return SysFlow::Fault(f);
                    }
                    let v = it.mem.platform().io_in(port, size) as u64;
                    it.store(di, size, v);
                    if let Some(f) = take_fault(it) {
                        return SysFlow::Fault(f);
                    }
                    it.st.gpr[7] = di.wrapping_add(step);
                } else {
                    let si = it.st.gpr[6];
                    let a = match i.segment_prefix() {
                        Register::FS => si.wrapping_add(it.st.seg[seg::FS].base),
                        Register::GS => si.wrapping_add(it.st.seg[seg::GS].base),
                        _ => si,
                    };
                    let v = it.load(a, size);
                    if let Some(f) = take_fault(it) {
                        return SysFlow::Fault(f);
                    }
                    it.mem.platform().io_out(port, size, v as u32);
                    it.st.gpr[6] = si.wrapping_add(step);
                }
                if !rep {
                    break;
                }
                it.st.gpr[1] -= 1;
            }
            SysFlow::Next
        }
    }
}
