//! A processor whose operating system is outside it ([`crate::Platform::user_only`]: the program product, whose
//! Linux kernel is wasm): its state in 64-bit user mode, and its stops ([`UserStop`]) as the exits the system takes.

use tm_engine_api::Exit;

use crate::arch::{ArchState, Segment, cr0, cr4, efer, rflags, seg};
use crate::step::UserStop;
use crate::sys::exc::{ATTR_CODE64_U, ATTR_DATA_U};

/// The selectors of 64-bit user code and data, and of 32-bit user code, as Linux's GDT has them (`__USER_CS`,
/// `__USER_DS`, `__USER32_CS`).
pub const USER_CS: u16 = 0x33;
pub const USER_DS: u16 = 0x2b;
pub const USER32_CS: u16 = 0x23;

/// 32-bit user code: present, DPL 3, execute/read, accessed; 4 KiB granularity, 32-bit (D).
const ATTR_CODE32_U: u16 = 0xc0fb;

/// An [`Exit::Exception`]'s code for a software interrupt (INT n, INT3, INTO: [`UserStop::SoftInt`]): this bit, and
/// the instruction's length in the low byte.
pub const SOFT_INT: u64 = 1 << 63;

/// A processor in 64-bit user mode with paging (its page tables at CR3 0, which the system sets), the FPU as after
/// FNINIT and SSE on, interrupts on: what a program starts on, before the system sets its registers. The control
/// registers are those Linux sets on x86-64 that the model allows (protection, paging, write protection, alignment
/// checks; PAE, global pages, FXSAVE and SSE's exceptions; system calls, long mode, no-execute).
pub fn user_mode_64() -> ArchState {
    let mut st = ArchState::default();
    let code = Segment {
        selector: USER_CS,
        attr: ATTR_CODE64_U,
        limit: 0xffff_ffff,
        base: 0,
    };
    let data = Segment {
        selector: USER_DS,
        attr: ATTR_DATA_U,
        limit: 0xffff_ffff,
        base: 0,
    };
    let null = Segment {
        selector: 0,
        attr: 0,
        limit: 0,
        base: 0,
    };
    st.seg = [null; 6];
    st.seg[seg::CS] = code;
    st.seg[seg::SS] = data;
    st.rip = 0;
    st.rflags = rflags::FIXED | rflags::IF;
    st.gpr = [0; 16];
    st.sys.cr0 = cr0::PE | cr0::MP | cr0::ET | cr0::NE | cr0::WP | cr0::AM | cr0::PG;
    st.sys.cr4 = cr4::PAE | cr4::PGE | cr4::OSFXSR | cr4::OSXMMEXCPT;
    st.sys.efer = efer::SCE | efer::LME | efer::LMA | efer::NXE;
    st
}

/// The exit a stop is to the system.
pub fn exit_of(stop: UserStop) -> Exit {
    match stop {
        UserStop::Syscall => Exit::Syscall,
        UserStop::Exception(e) => Exit::Exception {
            vector: e.vector as u32,
            code: e.error_code.unwrap_or(0) as u64,
            addr: e.cr2.unwrap_or(0),
        },
        UserStop::SoftInt { vector, len } => Exit::Exception {
            vector: vector as u32,
            code: SOFT_INT | len as u64,
            addr: 0,
        },
    }
}

/// A program's registers, as the operating system outside the processor keeps them for each task: two blocks in its
/// memory, which a run reads and writes in place (the engine keeps no task's state between runs).
///
/// The first is x86's `struct pt_regs` (the order of ptrace's `user_regs_struct` up to SS), 21 u64: R15 R14 R13
/// R12 RBP RBX R11 R10 R9 R8 RAX RCX RDX RSI RDI, the system call's number (not read or written), RIP, CS, RFLAGS,
/// RSP, SS. CS says the mode: 32-bit code (compatibility mode) if it is [`USER32_CS`], 64-bit code otherwise; SS's
/// selector is kept. The second: the FS base, the GS base, the selectors of DS, ES, FS and GS (u16 each: what x86's
/// thread_struct keeps of them; a segment's base is the one given, the rest flat data; a null selector of FS or GS
/// keeps its base, as in 64-bit mode), then from byte 32 the FPU's and SSE's state as FXSAVE writes it (512 bytes),
/// which a run takes only when asked, and writes back only when asked ([`load_fpu`], [`store_fpu`]): the FPU stays in
/// the processor between runs of the same task, as Linux on x86 leaves it in the CPU's registers.
pub mod regs {
    pub const PT_REGS_BYTES: usize = 21 * 8;
    pub const FS_BASE: usize = 0;
    pub const GS_BASE: usize = 8;
    pub const SELECTORS: usize = 16;
    /// (what a run reads and writes of the second block every time)
    pub const SEGMENT_BYTES: usize = SELECTORS + 8;
    pub const FXSAVE: usize = 32;
    pub const EXT_BYTES: usize = FXSAVE + 512;
}

/// pt_regs's words 0..15, as general registers (in encoding order); RSP is word 19, RIP 16, RFLAGS 18.
const PT_GPR: [usize; 15] = [15, 14, 13, 12, 5, 3, 11, 10, 9, 8, 0, 1, 2, 6, 7];

/// The RFLAGS a program may have: what POPF can set in user mode with IOPL 0, and IF (a program runs with
/// interrupts on). The rest is the processor's.
const USER_FLAGS: u64 = rflags::ARITH | rflags::TF | rflags::DF | rflags::RF | rflags::AC | rflags::ID;

/// Take a program's registers from its blocks (`pt` and `ext`: [`regs`]; the FPU's too).
pub fn load(st: &mut ArchState, pt: &[u8; regs::PT_REGS_BYTES], ext: &[u8; regs::EXT_BYTES]) {
    load_regs(st, pt, ext[..regs::SEGMENT_BYTES].try_into().unwrap());
    load_fpu(st, ext[regs::FXSAVE..].try_into().unwrap());
}

/// Put a program's registers into its blocks, as [`load`] takes them (the FPU's too).
pub fn store(st: &ArchState, pt: &mut [u8; regs::PT_REGS_BYTES], ext: &mut [u8; regs::EXT_BYTES]) {
    store_regs(st, pt, (&mut ext[..regs::SEGMENT_BYTES]).try_into().unwrap());
    store_fpu(st, (&mut ext[regs::FXSAVE..]).try_into().unwrap());
}

/// The FPU's and SSE's state from an FXSAVE image.
pub fn load_fpu(st: &mut ArchState, image: &[u8; 512]) {
    crate::x87::fxrstor_image(&mut st.fpu, image);
}

/// The FPU's and SSE's state as FXSAVE writes it.
pub fn store_fpu(st: &ArchState, image: &mut [u8; 512]) {
    image.copy_from_slice(&crate::x87::fxsave_image(&st.fpu));
}

/// Take a program's registers but the FPU's: pt_regs, and the second block's segments (`seg`: its first
/// [`regs::SEGMENT_BYTES`]).
pub fn load_regs(st: &mut ArchState, pt: &[u8; regs::PT_REGS_BYTES], seg_bytes: &[u8; regs::SEGMENT_BYTES]) {
    let ext = seg_bytes;
    let w = |k: usize| u64::from_le_bytes(pt[8 * k..8 * k + 8].try_into().unwrap());
    for (k, &r) in PT_GPR.iter().enumerate() {
        st.gpr[r] = w(k);
    }
    st.gpr[crate::arch::gpr::RSP] = w(19);
    st.rip = w(16);
    st.rflags = (w(18) & USER_FLAGS) | rflags::FIXED | rflags::IF;
    let e = |at: usize| u64::from_le_bytes(ext[at..at + 8].try_into().unwrap());
    let selector = |k: usize| u16::from_le_bytes(ext[regs::SELECTORS + 2 * k..][..2].try_into().unwrap());
    let flat = |selector: u16, attr: u16| Segment {
        selector,
        attr,
        limit: 0xffff_ffff,
        base: 0,
    };
    let cs = w(17) as u16;
    st.seg[seg::CS] = if cs == USER32_CS {
        flat(USER32_CS, ATTR_CODE32_U)
    } else {
        flat(USER_CS, ATTR_CODE64_U)
    };
    st.seg[seg::SS] = flat(w(20) as u16, ATTR_DATA_U);
    for (k, s) in [seg::DS, seg::ES, seg::FS, seg::GS].into_iter().enumerate() {
        let sel = selector(k);
        st.seg[s] = if sel == 0 {
            Segment::default()
        } else {
            flat(sel, ATTR_DATA_U)
        };
    }
    st.seg[seg::FS].base = e(regs::FS_BASE);
    st.seg[seg::GS].base = e(regs::GS_BASE);
}

/// Put a program's registers but the FPU's into its blocks, as [`load_regs`] takes them (the words a run does not
/// write keep theirs).
pub fn store_regs(st: &ArchState, pt: &mut [u8; regs::PT_REGS_BYTES], seg_bytes: &mut [u8; regs::SEGMENT_BYTES]) {
    let ext = seg_bytes;
    let mut put = |k: usize, v: u64| pt[8 * k..8 * k + 8].copy_from_slice(&v.to_le_bytes());
    for (k, &r) in PT_GPR.iter().enumerate() {
        put(k, st.gpr[r]);
    }
    put(19, st.gpr[crate::arch::gpr::RSP]);
    put(16, st.rip);
    put(17, st.seg[seg::CS].selector as u64);
    put(18, st.rflags);
    put(20, st.seg[seg::SS].selector as u64);
    for (k, s) in [seg::DS, seg::ES, seg::FS, seg::GS].into_iter().enumerate() {
        ext[regs::SELECTORS + 2 * k..][..2].copy_from_slice(&st.seg[s].selector.to_le_bytes());
    }
    ext[regs::FS_BASE..regs::FS_BASE + 8].copy_from_slice(&st.seg[seg::FS].base.to_le_bytes());
    ext[regs::GS_BASE..regs::GS_BASE + 8].copy_from_slice(&st.seg[seg::GS].base.to_le_bytes());
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::effect::Exception;
    use crate::linmem::WalkMem;
    use crate::platform::Platform;
    use crate::step::{Step, step};
    use iced_x86::code_asm::*;
    use tm_memory::PhysMem;

    /// A machine whose system is outside the processor: it answers nothing, and says `user_only`.
    struct Outside;

    impl Platform for Outside {
        fn mmio_read(&mut self, _: u64, _: u32) -> u64 {
            unreachable!("user mode reached a device")
        }
        fn mmio_write(&mut self, _: u64, _: u32, _: u64) {
            unreachable!("user mode reached a device")
        }
        fn io_in(&mut self, _: u16, _: u32) -> u32 {
            unreachable!("user mode reached a port")
        }
        fn io_out(&mut self, _: u16, _: u32, _: u32) {
            unreachable!("user mode reached a port")
        }
        fn tsc(&mut self) -> u64 {
            7
        }
        fn msr_read(&mut self, _: u32) -> Option<u64> {
            None
        }
        fn msr_write(&mut self, _: u32, _: u64) -> Option<()> {
            None
        }
        fn cr8_read(&mut self) -> u64 {
            0
        }
        fn cr8_write(&mut self, _: u64) {}
        fn cpuid(&mut self, leaf: u32, sub: u32) -> [u32; 4] {
            crate::model::cpuid(leaf, sub)
        }
        fn random(&mut self) -> u64 {
            4
        }
        fn pending_interrupt(&mut self) -> Option<u8> {
            None
        }
        fn acknowledge_interrupt(&mut self, _: u8) {}
        fn user_only(&self) -> bool {
            true
        }
    }

    /// Code at 0x40_0000 (a user page, executable, read-only) and a stack page below 0x80_0000 (user, writable,
    /// not executable), in x86-64's four-level tables at 0x1000; nothing else is mapped.
    fn user_program(build: impl FnOnce(&mut CodeAssembler) -> Result<(), IcedError>) -> (PhysMem, ArchState) {
        const P: u64 = 1;
        const W: u64 = 2;
        const U: u64 = 4;
        const NX: u64 = 1 << 63;
        let mem = PhysMem::flat(4 << 20);
        let put = |at: u64, v: u64| mem.write(at, &v.to_le_bytes()).unwrap();
        // PML4[0] -> PDPT 0x2000 -> PD 0x3000; PD[2] (0x40_0000) -> PT 0x4000, PD[3] (0x60_0000) -> PT 0x5000
        put(0x1000, 0x2000 | P | W | U);
        put(0x2000, 0x3000 | P | W | U);
        put(0x3000 + 2 * 8, 0x4000 | P | W | U);
        put(0x3000 + 3 * 8, 0x5000 | P | W | U);
        put(0x4000, 0x10_0000 | P | U);
        put(0x5000 + 511 * 8, 0x11_0000 | P | W | U | NX);
        let mut a = CodeAssembler::new(64).unwrap();
        build(&mut a).unwrap();
        mem.write(0x10_0000, &a.assemble(0x40_0000).unwrap()).unwrap();
        let mut st = user_mode_64();
        st.sys.cr3 = 0x1000;
        st.rip = 0x40_0000;
        st.gpr[crate::arch::gpr::RSP] = 0x80_0000;
        (mem, st)
    }

    /// Steps until one is not `Done`.
    fn run(mem: &PhysMem, st: &mut ArchState) -> Step {
        for _ in 0..100 {
            let mut fx = Vec::new();
            let mut w = WalkMem {
                mem,
                platform: &mut Outside,
            };
            match step(st, &mut w, &mut fx) {
                Step::Done => {}
                other => return other,
            }
        }
        panic!("no stop in 100 steps, at {:#x}", st.rip);
    }

    #[test]
    fn a_system_call_stops_with_the_instructions_effects() {
        let (mem, mut st) = user_program(|a| {
            a.mov(eax, 60u32)?;
            a.push(rax)?;
            a.syscall()?;
            a.nop()
        });
        assert_eq!(run(&mem, &mut st), Step::User(UserStop::Syscall));
        // after mov (5 bytes), push (1) and syscall (2): RIP is the next instruction, and so is RCX; R11 is RFLAGS
        assert_eq!(st.rip, 0x40_0008);
        assert_eq!(st.gpr[crate::arch::gpr::RCX], 0x40_0008);
        assert_eq!(st.gpr[11], rflags::FIXED | rflags::IF);
        assert_eq!(st.gpr[0], 60);
        assert_eq!(st.cpl(), 3);
        let mut b = [0u8; 8];
        mem.read(0x11_0ff8, &mut b).unwrap();
        assert_eq!(u64::from_le_bytes(b), 60, "the push reached the user stack");
        assert_eq!(exit_of(UserStop::Syscall), Exit::Syscall);
    }

    #[test]
    fn a_page_fault_stops_at_the_access_with_its_address_and_code() {
        let (mem, mut st) = user_program(|a| {
            a.mov(rax, 0x123_4567u64)?;
            a.mov(qword_ptr(rax), rcx)?;
            a.nop()
        });
        let stop = run(&mem, &mut st);
        // (not present, a write, from user mode)
        assert_eq!(
            stop,
            Step::User(UserStop::Exception(Exception::pf(0x123_4567, 0b110)))
        );
        assert_eq!(st.rip, 0x40_000a, "at the faulting instruction");
        assert_eq!(st.sys.cr2, 0x123_4567);
        let Step::User(stop) = stop else { unreachable!() };
        assert_eq!(
            exit_of(stop),
            Exit::Exception {
                vector: 14,
                code: 0b110,
                addr: 0x123_4567
            }
        );
    }

    #[test]
    fn a_write_to_read_only_code_is_a_protection_fault() {
        let (mem, mut st) = user_program(|a| {
            a.mov(rax, 0x40_0000u64)?;
            a.mov(byte_ptr(rax), 0x90u32)
        });
        // (present, a write, from user mode)
        assert_eq!(
            run(&mem, &mut st),
            Step::User(UserStop::Exception(Exception::pf(0x40_0000, 0b111)))
        );
    }

    #[test]
    fn int3_stops_after_itself_and_hlt_is_a_general_protection_fault() {
        let (mem, mut st) = user_program(|a| {
            a.int3()?;
            a.hlt()
        });
        assert_eq!(run(&mem, &mut st), Step::User(UserStop::SoftInt { vector: 3, len: 1 }));
        assert_eq!(st.rip, 0x40_0001);
        assert_eq!(
            exit_of(UserStop::SoftInt { vector: 3, len: 1 }),
            Exit::Exception {
                vector: 3,
                code: SOFT_INT | 1,
                addr: 0
            }
        );
        // HLT at CPL 3: #GP(0), at the instruction
        assert_eq!(
            run(&mem, &mut st),
            Step::User(UserStop::Exception(Exception::gp(0)))
        );
        assert_eq!(st.rip, 0x40_0001);
    }

    #[test]
    fn a_32_bit_program_runs_in_compatibility_mode_with_its_segments() {
        let mut st = user_mode_64();
        let (mut pt, mut ext) = ([0u8; regs::PT_REGS_BYTES], [0u8; regs::EXT_BYTES]);
        store(&st, &mut pt, &mut ext);
        pt[136..144].copy_from_slice(&(USER32_CS as u64).to_le_bytes());
        // GS: the TLS's selector (GDT entry 12, RPL 3) and its base
        ext[regs::SELECTORS + 6..][..2].copy_from_slice(&0x63u16.to_le_bytes());
        ext[regs::GS_BASE..][..8].copy_from_slice(&0x0804_c000u64.to_le_bytes());
        load(&mut st, &pt, &ext);
        assert_eq!(st.seg[seg::CS].attr, ATTR_CODE32_U);
        assert_eq!((st.seg[seg::GS].selector, st.seg[seg::GS].base), (0x63, 0x0804_c000));
        let (mut pt2, mut ext2) = ([0u8; regs::PT_REGS_BYTES], [0u8; regs::EXT_BYTES]);
        store(&st, &mut pt2, &mut ext2);
        assert_eq!((pt2, ext2), (pt, ext));
    }

    #[test]
    fn registers_go_through_their_blocks_unchanged() {
        let mut st = user_mode_64();
        for r in 0..16 {
            st.gpr[r] = 0x1111 * (r as u64 + 1);
        }
        st.rip = 0x40_1234;
        st.rflags = rflags::FIXED | rflags::IF | rflags::DF | 1;
        st.seg[seg::FS].base = 0x7fff_0000;
        st.fpu.xmm[3] = [5, 6];
        st.fpu.mxcsr = 0x1f80 | 1;
        let (mut pt, mut ext) = ([0u8; regs::PT_REGS_BYTES], [0u8; regs::EXT_BYTES]);
        store(&st, &mut pt, &mut ext);
        // (CS and SS as the processor has them: 64-bit user code)
        assert_eq!(u64::from_le_bytes(pt[136..144].try_into().unwrap()), USER_CS as u64);
        // RAX is pt_regs's word 10, RSP 19, RIP 16 (x86's order)
        assert_eq!(u64::from_le_bytes(pt[80..88].try_into().unwrap()), 0x1111);
        assert_eq!(u64::from_le_bytes(pt[152..160].try_into().unwrap()), 0x1111 * 5);
        assert_eq!(u64::from_le_bytes(pt[128..136].try_into().unwrap()), 0x40_1234);
        let mut back = user_mode_64();
        load(&mut back, &pt, &ext);
        assert_eq!(back, st);
    }

    #[test]
    fn user_mode_is_cpl_3_in_long_mode() {
        let st = user_mode_64();
        assert_eq!(st.cpl(), 3);
        assert_eq!(st.code_bits(), 64);
    }
}
