//! A processor whose operating system is outside it ([`crate::Platform::user_only`]): it runs user mode only, with
//! the control registers the system gives once ([`control`]), on a program's registers where the system keeps them
//! ([`reg`], [`load`], [`store`]), and it stops ([`UserStop`]) where it would enter the system, as the exits the
//! system takes ([`exit_of`]).

use tm_engine_api::Exit;

use crate::arch::{ArchState, Segment, rflags, seg};
use crate::step::UserStop;
use crate::sys::exc::{ATTR_CODE64_U, ATTR_DATA_U};

/// 32-bit user code: present, DPL 3, execute/read, accessed; 4 KiB granularity, 32-bit (D). (What SYSRET loads CS
/// with for compatibility mode.)
const ATTR_CODE32_U: u16 = 0xc0fb;

/// An [`Exit::Exception`]'s code for a software interrupt (INT n, INT3, INTO: [`UserStop::SoftInt`]): this bit, and
/// the instruction's length in the low byte.
pub const SOFT_INT: u64 = 1 << 63;

/// The control registers the system gives a processor once, when it is made (u64 each, in this order): CR0, CR4,
/// EFER, STAR, and the GDT's base and limit (GDTR). User code's segments are those STAR names for SYSRET: 64-bit
/// code its selector + 16, compatibility-mode code the selector itself, the stack its selector + 8 (RPL 3).
pub mod control {
    pub const CR0: usize = 0;
    pub const CR4: usize = 1;
    pub const EFER: usize = 2;
    pub const STAR: usize = 3;
    pub const GDTR_BASE: usize = 4;
    pub const GDTR_LIMIT: usize = 5;
    pub const COUNT: usize = 6;
}

/// A program's registers, in the order the system gives their places in (once, when the processor is made: where
/// each is in the two blocks of its memory a run is given). RAX..R15 are 0..16 (in encoding order), then the ones
/// named here; [`SIZES`] says each one's bytes (a selector is the two bytes at its place: the system may keep it in a
/// wider word, little-endian). From [`reg::FPU`] on, the FPU's: a run takes them only when asked, and gives them back
/// only when asked (they stay in the processor between runs of the same task).
pub mod reg {
    pub const RIP: usize = 16;
    pub const RFLAGS: usize = 17;
    pub const CS: usize = 18;
    pub const SS: usize = 19;
    pub const DS: usize = 20;
    pub const ES: usize = 21;
    pub const FS: usize = 22;
    pub const GS: usize = 23;
    pub const FS_BASE: usize = 24;
    pub const GS_BASE: usize = 25;
    /// the FPU's and SSE's state as FXSAVE writes it in 64-bit mode
    pub const FXSAVE: usize = 26;
    pub const COUNT: usize = 27;
    pub const FPU: usize = FXSAVE;
}

/// The bytes of each register's place ([`reg`]).
pub const SIZES: [u32; reg::COUNT] = [
    8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, 8, // RAX..R15
    8, 8, // RIP, RFLAGS
    2, 2, 2, 2, 2, 2, // CS, SS, DS, ES, FS, GS
    8, 8,   // FS's and GS's bases
    512, // FXSAVE's image
];

/// The STAR selector SYSRET's segments are made from (its bits 48..64), RPL 0.
fn sysret_base(st: &ArchState) -> u16 {
    ((st.sys.star >> 48) as u16) & !3
}

fn flat(selector: u16, attr: u16) -> Segment {
    Segment {
        selector,
        attr,
        limit: 0xffff_ffff,
        base: 0,
    }
}

/// A processor in 64-bit user mode with the system's control registers (`c`: [`control`]), its page tables at CR3 0
/// (which the system sets), the FPU as after FNINIT, interrupts on: what a program starts on, before the system gives
/// its registers.
pub fn user_mode(c: &[u64; control::COUNT]) -> ArchState {
    let mut st = ArchState::default();
    st.sys.cr0 = c[control::CR0];
    st.sys.cr4 = c[control::CR4];
    st.sys.efer = c[control::EFER];
    st.sys.star = c[control::STAR];
    st.sys.gdtr.base = c[control::GDTR_BASE];
    st.sys.gdtr.limit = c[control::GDTR_LIMIT] as u16;
    let base = sysret_base(&st);
    st.seg = [Segment::default(); 6];
    st.seg[seg::CS] = flat((base + 16) | 3, ATTR_CODE64_U);
    st.seg[seg::SS] = flat((base + 8) | 3, ATTR_DATA_U);
    st.rip = 0;
    st.rflags = rflags::FIXED | rflags::IF;
    st.gpr = [0; 16];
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

/// The RFLAGS a program may have: what POPF can set in user mode with IOPL 0, and IF (a program runs with
/// interrupts on). The rest is the processor's.
const USER_FLAGS: u64 =
    rflags::ARITH | rflags::TF | rflags::DF | rflags::RF | rflags::AC | rflags::ID;

/// Take a program's registers but the FPU's (`get`: register [`reg`]'s value). CS says the mode, as SYSRET makes
/// it: compatibility mode if it is STAR's selector for it, 64-bit code otherwise. The data segments are flat; FS's
/// and GS's bases are the ones given (a null selector keeps its base, as in 64-bit mode).
pub fn load(st: &mut ArchState, get: impl Fn(usize) -> u64) {
    for (r, g) in st.gpr.iter_mut().enumerate() {
        *g = get(r);
    }
    st.rip = get(reg::RIP);
    st.rflags = (get(reg::RFLAGS) & USER_FLAGS) | rflags::FIXED | rflags::IF;
    let base = sysret_base(st);
    st.seg[seg::CS] = if get(reg::CS) as u16 == base | 3 {
        flat(base | 3, ATTR_CODE32_U)
    } else {
        flat((base + 16) | 3, ATTR_CODE64_U)
    };
    st.seg[seg::SS] = flat(get(reg::SS) as u16, ATTR_DATA_U);
    for (r, s) in [
        (reg::DS, seg::DS),
        (reg::ES, seg::ES),
        (reg::FS, seg::FS),
        (reg::GS, seg::GS),
    ] {
        let selector = get(r) as u16;
        st.seg[s] = if selector == 0 {
            Segment::default()
        } else {
            flat(selector, ATTR_DATA_U)
        };
    }
    st.seg[seg::FS].base = get(reg::FS_BASE);
    st.seg[seg::GS].base = get(reg::GS_BASE);
}

/// Give a program's registers but the FPU's, as [`load`] takes them (`put`: register [`reg`] and its value).
pub fn store(st: &ArchState, mut put: impl FnMut(usize, u64)) {
    for (r, &g) in st.gpr.iter().enumerate() {
        put(r, g);
    }
    put(reg::RIP, st.rip);
    put(reg::RFLAGS, st.rflags);
    for (r, s) in [
        (reg::CS, seg::CS),
        (reg::SS, seg::SS),
        (reg::DS, seg::DS),
        (reg::ES, seg::ES),
        (reg::FS, seg::FS),
        (reg::GS, seg::GS),
    ] {
        put(r, st.seg[s].selector as u64);
    }
    put(reg::FS_BASE, st.seg[seg::FS].base);
    put(reg::GS_BASE, st.seg[seg::GS].base);
}

/// Take the FPU's registers (from [`reg::FPU`] on, their bytes in order): the FXSAVE image, as FXRSTOR takes it.
pub fn load_fpu(st: &mut ArchState, bytes: &[u8]) {
    crate::x87::fxrstor_image(&mut st.fpu, bytes[..512].try_into().unwrap());
}

/// Give the FPU's registers, as [`load_fpu`] takes them: the image FXSAVE writes.
pub fn store_fpu(st: &ArchState, bytes: &mut [u8]) {
    bytes[..512].copy_from_slice(&crate::x87::fxsave_image(&st.fpu));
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

    /// Control registers an operating system gives (paging, long mode, SSE; STAR's user selectors from 0x23, its
    /// GDT nowhere).
    const CONTROLS: [u64; control::COUNT] =
        [0x8005_0033, 0x6a0, 0xd01, 0x23 << 48 | 0x10 << 32, 0, 0];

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
            crate::model::cpuid(crate::model::Level::default(), leaf, sub)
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
    fn user_program(
        build: impl FnOnce(&mut CodeAssembler) -> Result<(), IcedError>,
    ) -> (PhysMem, ArchState) {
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
        mem.write(0x10_0000, &a.assemble(0x40_0000).unwrap())
            .unwrap();
        let mut st = user_mode(&CONTROLS);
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
        let Step::User(stop) = stop else {
            unreachable!()
        };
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
        assert_eq!(
            run(&mem, &mut st),
            Step::User(UserStop::SoftInt { vector: 3, len: 1 })
        );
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

    /// A program's registers kept as a map from [`reg`] to the value: what [`load`] and [`store`] go through.
    fn through(st: &ArchState) -> std::collections::HashMap<usize, u64> {
        let mut m = std::collections::HashMap::new();
        store(st, |r, v| {
            m.insert(r, v);
        });
        m
    }

    #[test]
    fn a_32_bit_program_runs_in_compatibility_mode_with_its_segments() {
        let mut st = user_mode(&CONTROLS);
        let mut m = through(&st);
        // CS: STAR's selector for compatibility mode; GS: a TLS selector (GDT entry 12, RPL 3) and its base
        m.insert(reg::CS, 0x23);
        m.insert(reg::GS, 0x63);
        m.insert(reg::GS_BASE, 0x0804_c000);
        load(&mut st, |r| m[&r]);
        assert_eq!(
            (st.seg[seg::CS].selector, st.seg[seg::CS].attr),
            (0x23, ATTR_CODE32_U)
        );
        assert_eq!(
            (st.seg[seg::GS].selector, st.seg[seg::GS].base),
            (0x63, 0x0804_c000)
        );
        assert_eq!(through(&st), m);
    }

    #[test]
    fn registers_go_through_their_places_unchanged() {
        let mut st = user_mode(&CONTROLS);
        for r in 0..16 {
            st.gpr[r] = 0x1111 * (r as u64 + 1);
        }
        st.rip = 0x40_1234;
        st.rflags = rflags::FIXED | rflags::IF | rflags::DF | 1;
        st.seg[seg::FS].base = 0x7fff_0000;
        st.fpu.xmm[3] = [5, 6];
        st.fpu.mxcsr = 0x1f80 | 1;
        let m = through(&st);
        // (CS and SS from STAR: 64-bit user code)
        assert_eq!((m[&reg::CS], m[&reg::SS]), (0x33, 0x2b));
        let mut fpu = [0u8; 512];
        store_fpu(&st, &mut fpu);
        let mut back = user_mode(&CONTROLS);
        load(&mut back, |r| m[&r]);
        load_fpu(&mut back, &fpu);
        assert_eq!(back, st);
    }

    #[test]
    fn user_mode_is_cpl_3_in_long_mode() {
        let st = user_mode(&CONTROLS);
        assert_eq!(st.cpl(), 3);
        assert!(st.long_mode_code());
        assert_eq!(st.seg[seg::SS].selector, 0x2b);
    }
}
