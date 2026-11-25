//! Unit tests of the AArch64 semantics: what the comparison with QEMU (tests/qemu.rs, EL0 only) cannot reach.
#![allow(clippy::field_reassign_with_default)]

use tm_memory::PhysMem;

use crate::arch::{ArchState, daif};
use crate::exc::{FaultKind, ec};
use crate::mem::{FlatMem, Memory, NoPlatform};
use crate::mmu::{Access, WalkMem, translate};
use crate::platform::{Call, CallOutcome, Platform, SysReg};
use crate::sem::decode_bit_masks;
use crate::step::{Step, execute, step};

/// Run the instruction `i` at `pc` on `st` with flat memory around it.
fn run(st: &mut ArchState, i: u32) -> Step {
    let mut mem = FlatMem {
        base: 0,
        bytes: vec![0; 0x10000],
        platform: NoPlatform,
    };
    let mut fx = Vec::new();
    execute(st, &mut mem, i, &mut fx)
}

#[test]
fn logical_immediates() {
    // N=1, imms=0, immr=0: one bit
    assert_eq!(decode_bit_masks(1, 0, 0, true, 64).unwrap().0, 1);
    // 0x5555...: 2-bit elements of one bit
    assert_eq!(
        decode_bit_masks(0, 0b111100, 0, true, 64).unwrap().0,
        0x5555_5555_5555_5555
    );
    // 0x00ff00ff...: 16-bit elements of eight bits
    assert_eq!(
        decode_bit_masks(0, 0b100111, 0, true, 64).unwrap().0,
        0x00ff_00ff_00ff_00ff
    );
    // rotated: 0x8000000000000000 (one bit rotated right by 1)
    assert_eq!(decode_bit_masks(1, 0, 1, true, 64).unwrap().0, 1 << 63);
    // all ones is reserved
    assert!(decode_bit_masks(1, 0b111111, 0, true, 64).is_none());
    // a 64-bit element in a 32-bit operation is reserved
    assert!(decode_bit_masks(1, 0, 0, true, 32).is_none());
}

#[test]
fn svc_is_taken_to_el1_and_eret_comes_back() {
    let mut st = ArchState::default();
    st.pstate.el = 0;
    st.pstate.spsel = false;
    st.pstate.daif = 0;
    st.pstate.nzcv = 0x6000_0000;
    st.sys.vbar_el1 = 0x8000;
    st.pc = 0x1000;
    // SVC #0x42
    assert_eq!(run(&mut st, 0xd400_0841), Step::Done);
    assert_eq!(st.pstate.el, 1);
    assert!(st.pstate.spsel);
    assert_eq!(st.pstate.daif, daif::D | daif::A | daif::I | daif::F);
    assert_eq!(st.pc, 0x8000 + 0x400);
    assert_eq!(st.sys.elr_el1, 0x1004);
    assert_eq!(st.sys.esr_el1, (ec::SVC64 as u64) << 26 | 1 << 25 | 0x42);
    assert_eq!(st.sys.spsr_el1, 0x6000_0000);
    // ERET
    assert_eq!(run(&mut st, 0xd69f_03e0), Step::Done);
    assert_eq!(
        (st.pstate.el, st.pc, st.pstate.nzcv, st.pstate.daif),
        (0, 0x1004, 0x6000_0000, 0)
    );
}

#[test]
fn id_registers_by_level() {
    let mut st = ArchState::default();
    st.pc = 0x1000;
    // MRS X0, MIDR_EL1 at EL1
    assert_eq!(run(&mut st, 0xd538_0000), Step::Done);
    assert_eq!(st.x[0], crate::sys::MIDR);
    // MRS X1, ID_AA64MMFR0_EL1
    assert_eq!(run(&mut st, 0xd538_0701), Step::Done);
    assert_eq!(st.x[1], crate::sys::ID_AA64MMFR0);
    // an unallocated ID register reads as zero: MRS X2, S3_0_C0_C4_7
    st.x[2] = 99;
    assert_eq!(run(&mut st, 0xd538_04e2), Step::Done);
    assert_eq!(st.x[2], 0);
    // at EL0, MIDR_EL1 is undefined
    st.pstate.el = 0;
    st.pstate.spsel = false;
    st.sys.vbar_el1 = 0x4000;
    st.pc = 0x2000;
    assert_eq!(run(&mut st, 0xd538_0000), Step::Done);
    assert_eq!((st.pc, st.sys.esr_el1 >> 26), (0x4400, ec::UNKNOWN as u64));
}

/// Translation tables in flat physical memory: 48-bit addresses (T0SZ 16), a 4 KiB page and a 2 MiB block.
fn tables(pm: &PhysMem) {
    let (l0, l1, l2, l3) = (0x1000u64, 0x2000u64, 0x3000u64, 0x4000u64);
    let table = |a: u64| a | 3;
    pm.write_u64(l0, table(l1)).unwrap();
    pm.write_u64(l1, table(l2)).unwrap();
    // L2[2]: VA 0x400000 -> the L3 table; L2[3]: VA 0x600000 -> a 2 MiB block at PA 0x200000, EL1 only, read-only
    pm.write_u64(l2 + 2 * 8, table(l3)).unwrap();
    pm.write_u64(l2 + 3 * 8, 0x20_0000 | 1 << 10 | 1 << 7 | 1)
        .unwrap();
    // L3[0]: VA 0x400000 -> PA 0x8000, EL0 and EL1 read-write (AP 01), access flag set
    pm.write_u64(l3, 0x8000 | 1 << 10 | 1 << 6 | 3).unwrap();
    // L3[1]: VA 0x401000 -> PA 0x9000, access flag clear
    pm.write_u64(l3 + 8, 0x9000 | 1 << 6 | 3).unwrap();
}

#[test]
fn the_walk() {
    let pm = PhysMem::flat(0x40_0000);
    tables(&pm);
    let mut st = ArchState::default();
    st.sys.sctlr_el1 |= 1;
    st.sys.tcr_el1 = 16 | (2 << 32);
    st.sys.ttbr0_el1 = 0x1000;
    let rd = |el0| Access {
        write: false,
        fetch: false,
        el0,
    };
    let wr = |el0| Access {
        write: true,
        fetch: false,
        el0,
    };
    assert_eq!(translate(&st, &pm, 0x40_0123, rd(true)).unwrap().pa, 0x8123);
    assert_eq!(translate(&st, &pm, 0x40_0123, wr(true)).unwrap().pa, 0x8123);
    assert_eq!(
        translate(&st, &pm, 0x40_1000, rd(false)).unwrap_err().kind,
        FaultKind::AccessFlag(3)
    );
    // the block: EL1 reads, EL1 writes fault (read-only), EL0 reads fault
    assert_eq!(
        translate(&st, &pm, 0x61_2345, rd(false)).unwrap().pa,
        0x21_2345
    );
    assert_eq!(
        translate(&st, &pm, 0x61_2345, wr(false)).unwrap_err().kind,
        FaultKind::Permission(2)
    );
    assert_eq!(
        translate(&st, &pm, 0x61_2345, rd(true)).unwrap_err().kind,
        FaultKind::Permission(2)
    );
    // nothing mapped: a translation fault at level 2
    assert_eq!(
        translate(&st, &pm, 0x80_0000, rd(false)).unwrap_err().kind,
        FaultKind::Translation(2)
    );
    // EL1 does not execute what EL0 may write
    let x1 = Access {
        write: false,
        fetch: true,
        el0: false,
    };
    assert_eq!(
        translate(&st, &pm, 0x40_0000, x1).unwrap_err().kind,
        FaultKind::Permission(3)
    );
    // top-byte-ignore for data with TBI0
    st.sys.tcr_el1 |= 1 << 37;
    let mut np = NoPlatform;
    let mut wm = WalkMem {
        mem: &pm,
        platform: &mut np,
    };
    pm.write_u64(0x8010, 0x1122_3344_5566_7788).unwrap();
    let mut b = [0u8; 8];
    wm.read(
        &st,
        0xab00_0000_0040_0010,
        &mut b,
        crate::mem::Priv::Current,
    )
    .unwrap();
    assert_eq!(u64::from_le_bytes(b), 0x1122_3344_5566_7788);
    // AT S1E0R: PAR_EL1 holds the page's physical address
    let par = crate::mmu::par(&st, &pm, 0x40_0abc, false, true);
    assert_eq!(par & 0x0000_ffff_ffff_f001, 0x8000);
}

#[test]
fn exclusive_pair_succeeds_after_its_load() {
    let mut st = ArchState::default();
    let mut mem = FlatMem {
        base: 0,
        bytes: vec![0; 0x10000],
        platform: NoPlatform,
    };
    let mut fx = Vec::new();
    st.x[0] = 0x100;
    st.x[3] = 7;
    // LDXR X1, [X0]; STXR W2, X3, [X0]
    st.pc = 0x1000;
    execute(&mut st, &mut mem, 0xc85f_7c01, &mut fx);
    execute(&mut st, &mut mem, 0xc802_7c03, &mut fx);
    assert_eq!(st.x[2], 0);
    let mut b = [0u8; 8];
    mem.read(&st, 0x100, &mut b, crate::mem::Priv::Current)
        .unwrap();
    assert_eq!(u64::from_le_bytes(b), 7);
    // a second store exclusive fails: the monitor was cleared
    execute(&mut st, &mut mem, 0xc802_7c03, &mut fx);
    assert_eq!(st.x[2], 1);
}

/// A machine whose interrupt line is up.
struct IrqUp;

impl Platform for IrqUp {
    fn mmio_read(&mut self, _addr: u64, _size: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _addr: u64, _size: u32, _value: u64) {}
    fn sysreg_read(&mut self, _reg: SysReg) -> Option<u64> {
        None
    }
    fn sysreg_write(&mut self, _reg: SysReg, _value: u64) -> Option<()> {
        None
    }
    fn call(&mut self, _kind: Call, _imm: u16, _x: &mut [u64; 31]) -> CallOutcome {
        CallOutcome::Undefined
    }
    fn irq_pending(&mut self) -> bool {
        true
    }
    fn fiq_pending(&mut self) -> bool {
        false
    }
}

#[test]
fn a_pending_irq_wakes_wfi_and_is_taken_when_unmasked() {
    let pm = PhysMem::flat(0x10000);
    let mut plat = IrqUp;
    let mut mem = WalkMem {
        mem: &pm,
        platform: &mut plat,
    };
    let mut st = ArchState::default();
    st.sys.vbar_el1 = 0x4000;
    st.pc = 0x1000;
    st.activity = crate::arch::Activity::WaitForInterrupt;
    // NOP at 0x1000
    pm.write_u32(0x1000, 0xd503_201f).unwrap();
    let mut fx = Vec::new();
    // masked: the processor wakes and runs the next instruction
    assert_eq!(step(&mut st, &mut mem, &mut fx), Step::Done);
    assert_eq!(st.pc, 0x1004);
    // unmasked: the interrupt is taken (EL1 with SP_EL1: the current-level vector at 0x200 + 0x80)
    st.pstate.daif = 0;
    st.pc = 0x1000;
    assert_eq!(step(&mut st, &mut mem, &mut fx), Step::Done);
    assert_eq!((st.pc, st.sys.elr_el1), (0x4280, 0x1000));
}
