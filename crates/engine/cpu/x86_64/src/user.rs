//! A processor whose operating system is outside it ([`crate::Platform::user_only`]: the program product, whose
//! Linux kernel is wasm): its state in 64-bit user mode, and its stops ([`UserStop`]) as the exits the system takes.

use tm_engine_api::Exit;

use crate::arch::{ArchState, Segment, cr0, cr4, efer, rflags, seg};
use crate::step::UserStop;
use crate::sys::exc::{ATTR_CODE64_U, ATTR_DATA_U};

/// The selectors of 64-bit user code and data, as Linux's GDT has them (`__USER_CS`, `__USER_DS`).
pub const USER_CS: u16 = 0x33;
pub const USER_DS: u16 = 0x2b;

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

/// Where [`user_mode_64`]'s fields are in the processor's state bytes (`tm_engine_api::shared::state_bytes`): RAX
/// (the other general registers follow it in encoding order, 8 bytes each), RIP, RFLAGS, FS's base, GS's base, CR3.
/// Found by changing each field and seeing which bytes change.
pub fn state_offsets() -> [u32; 6] {
    let base = tm_engine_api::shared::state_bytes(&user_mode_64());
    let at = |f: &dyn Fn(&mut ArchState)| {
        let mut st = user_mode_64();
        f(&mut st);
        let b = tm_engine_api::shared::state_bytes(&st);
        base.iter()
            .zip(&b)
            .position(|(x, y)| x != y)
            .expect("a field is in the bytes") as u32
    };
    const M: u64 = 0xa5a5_a5a5_a5a5_a5a5;
    [
        at(&|s| s.gpr[0] = M),
        at(&|s| s.rip = M),
        at(&|s| s.rflags = M),
        at(&|s| s.seg[seg::FS].base = M),
        at(&|s| s.seg[seg::GS].base = M),
        at(&|s| s.sys.cr3 = M),
    ]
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
    fn the_registers_are_where_the_state_says() {
        // (fixed-width fields in order: gpr[16], rip, rflags, then the segments of 16 bytes each)
        let [at_rax, at_rip, at_rflags, at_fs, at_gs, _] = state_offsets();
        assert_eq!((at_rax, at_rip, at_rflags), (0, 128, 136));
        assert_eq!(at_fs, 144 + seg::FS as u32 * 16 + 8);
        assert_eq!(at_gs, 144 + seg::GS as u32 * 16 + 8);
    }

    #[test]
    fn a_state_fits_the_kernels_room_for_it() {
        // (the kernel keeps one for each task: arch/wasm-abi/x86_64's WASM_ISA_STATE_BYTES)
        let n = tm_engine_api::shared::state_bytes(&user_mode_64()).len();
        println!("state bytes: {n}");
        assert!(n <= 1024, "{n}");
    }

    #[test]
    fn user_mode_is_cpl_3_in_long_mode() {
        let st = user_mode_64();
        assert_eq!(st.cpl(), 3);
        assert_eq!(st.code_bits(), 64);
    }
}
