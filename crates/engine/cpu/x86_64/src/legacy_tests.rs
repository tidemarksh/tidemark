//! Small programs in real mode, protected mode and compatibility mode, run by the reference (`step`), each up to HLT.

use super::*;
use crate::linmem::WalkMem;
use crate::platform::Platform;
use iced_x86::code_asm::*;
use tm_memory::PhysMem;

#[derive(Default)]
struct Ports {
    out: Vec<(u16, u32)>,
}

impl Platform for Ports {
    fn mmio_read(&mut self, _: u64, _: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _: u64, _: u32, _: u64) {}
    fn io_in(&mut self, port: u16, _: u32) -> u32 {
        port as u32 ^ 0xa5
    }
    fn io_out(&mut self, port: u16, _: u32, value: u32) {
        self.out.push((port, value));
    }
    fn tsc(&mut self) -> u64 {
        0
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
    fn cpuid(&mut self, _: u32, _: u32) -> [u32; 4] {
        [0; 4]
    }
    fn random(&mut self) -> u64 {
        4
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        None
    }
    fn acknowledge_interrupt(&mut self, _: u8) {}
}

struct Machine {
    mem: PhysMem,
    ports: Ports,
    st: ArchState,
}

impl Machine {
    fn new() -> Machine {
        Machine {
            mem: PhysMem::flat(4 << 20),
            ports: Ports::default(),
            st: ArchState::default(),
        }
    }
    fn put(&self, at: u64, bytes: &[u8]) {
        self.mem.write(at, bytes).unwrap();
    }
    fn put_code(
        &self,
        bits: u32,
        at: u64,
        build: impl FnOnce(&mut CodeAssembler) -> Result<(), IcedError>,
    ) {
        let mut a = CodeAssembler::new(bits).unwrap();
        build(&mut a).unwrap();
        // (labels resolve against the address the code is placed at: IP for real mode code is placed by the caller)
        let bytes = a
            .assemble(at & if bits == 16 { 0xffff } else { u64::MAX })
            .unwrap();
        self.put(at, &bytes);
    }
    /// Run until HLT; the steps taken.
    fn run(&mut self, limit: usize) -> usize {
        for n in 0..limit {
            let mut fx = Vec::new();
            let mut w = WalkMem {
                mem: &self.mem,
                platform: &mut self.ports,
            };
            match crate::step::step(&mut self.st, &mut w, &mut fx) {
                Step::Done => {}
                Step::Halted => return n + 1,
                other => panic!(
                    "at {:#x} ({:x?}): {:?}",
                    self.st.rip,
                    self.st.seg[seg::CS],
                    other
                ),
            }
        }
        panic!("no HLT in {limit} steps, at {:#x}", self.st.rip);
    }
    fn u16_at(&self, a: u64) -> u16 {
        let mut b = [0u8; 2];
        self.mem.read(a, &mut b).unwrap();
        u16::from_le_bytes(b)
    }
}

/// Real mode from a segment: CS = `code`, IP = `ip`.
fn real(m: &mut Machine, code: u16, ip: u64) {
    m.st.seg[seg::CS].selector = code;
    m.st.seg[seg::CS].base = (code as u64) << 4;
    m.st.rip = ip;
}

#[test]
fn real_mode_segments_stack_calls_strings_and_interrupts() {
    let mut m = Machine::new();
    // IVT entry 0x21 -> 0x0800:0x0000
    m.put(0x21 * 4, &[0x00, 0x00, 0x00, 0x08]);
    m.put_code(16, 0x8000, |a| {
        // handler: AX += 1, IRET
        a.inc(ax)?;
        a.iret()
    });
    m.put_code(16, 0x1_0000, |a| {
        let mut sub = a.create_label();
        a.mov(ax, 0x2000u32)?;
        a.mov(ss, ax)?;
        a.mov(sp, 0x100u32)?;
        a.mov(ax, 0x3000u32)?;
        a.mov(ds, ax)?;
        a.mov(es, ax)?;
        a.mov(word_ptr(0x10), 0xbeefu32)?;
        a.push(0x1234u32)?;
        a.pop(bx)?;
        a.call(sub)?;
        // string: copy 4 bytes from DS:0x10 to ES:0x20
        a.mov(si, 0x10u32)?;
        a.mov(di, 0x20u32)?;
        a.mov(cx, 4u32)?;
        a.cld()?;
        a.rep().movsb()?;
        a.mov(ax, 41u32)?;
        a.int(0x21)?;
        a.hlt()?;
        a.set_label(&mut sub)?;
        a.mov(dx, 7u32)?;
        a.ret()
    });
    real(&mut m, 0x1000, 0);
    m.run(100);
    let st = &m.st;
    assert_eq!(st.gpr[3] & 0xffff, 0x1234, "push imm / pop");
    assert_eq!(st.gpr[2] & 0xffff, 7, "near call and return");
    assert_eq!(
        m.u16_at(0x3_0020),
        0xbeef,
        "rep movsb copied through DS and ES"
    );
    assert_eq!(st.gpr[1] & 0xffff, 0);
    assert_eq!(st.gpr[0] & 0xffff, 42, "INT through the IVT and IRET");
    assert_eq!(st.gpr[4] & 0xffff, 0x100, "the stack is balanced");
    assert_eq!(st.seg[seg::SS].base, 0x2_0000);
}

#[test]
fn real_mode_limit_and_decimal_and_loop() {
    let mut m = Machine::new();
    m.put_code(16, 0x1_0000, |a| {
        let mut top = a.create_label();
        a.mov(al, 0x19u32)?;
        a.add(al, 0x28u32)?;
        a.daa()?;
        a.mov(bl, al)?;
        a.xor(dx, dx)?;
        a.mov(cx, 5u32)?;
        a.set_label(&mut top)?;
        a.add(dx, 3u32)?;
        a.loop_(top)?;
        a.pusha()?;
        a.xor(si, si)?;
        a.popa()?;
        a.hlt()
    });
    real(&mut m, 0x1000, 0);
    m.st.gpr[6] = 0x55;
    m.run(100);
    assert_eq!(m.st.gpr[3] & 0xff, 0x47, "DAA: 19 + 28 = 47");
    assert_eq!(m.st.gpr[2] & 0xffff, 15, "LOOP five times");
    assert_eq!(m.st.gpr[6] & 0xffff, 0x55, "POPA restored SI");

    // an access past the 64 KiB limit faults (#GP, vector 13, through the IVT)
    let mut m = Machine::new();
    m.put(13 * 4, &[0x00, 0x00, 0x00, 0x09]);
    m.put_code(16, 0x9000, |a| {
        a.mov(cx, 0x66u32)?;
        a.hlt()
    });
    m.put_code(16, 0x1_0000, |a| {
        a.mov(eax, 0x1_0000u32)?;
        a.mov(bx, word_ptr(eax))?;
        a.hlt()
    });
    real(&mut m, 0x1000, 0);
    m.run(20);
    assert_eq!(m.st.gpr[1] & 0xffff, 0x66, "#GP went to its handler");
}

/// The way OVMF and an application processor's start-up go: real mode, a GDT, protected mode with flat 32-bit
/// segments, page tables, long mode, 64-bit code.
#[test]
fn real_to_protected_to_long_mode() {
    let mut m = Machine::new();
    // GDT at 0x500: null, 32-bit code (0x08), data (0x10), 64-bit code (0x18)
    let gdt: [u64; 4] = [
        0,
        0x00cf_9a00_0000_ffff,
        0x00cf_9200_0000_ffff,
        0x00af_9a00_0000_ffff,
    ];
    for (k, d) in gdt.iter().enumerate() {
        m.put(0x500 + 8 * k as u64, &d.to_le_bytes());
    }
    // GDTR image at 0x600
    m.put(0x600, &[0x1f, 0x00, 0x00, 0x05, 0x00, 0x00]);
    // identity map of the first 1 GiB with 2 MiB pages: PML4 0x10000, PDPT 0x11000, PD 0x12000
    m.mem.write_u64(0x1_0000, 0x1_1000 | 3).unwrap();
    m.mem.write_u64(0x1_1000, 0x1_2000 | 3).unwrap();
    for k in 0..512u64 {
        m.mem.write_u64(0x1_2000 + 8 * k, (k << 21) | 0x83).unwrap();
    }
    m.put_code(16, 0x7000, |a| {
        a.xor(ax, ax)?;
        a.mov(ds, ax)?;
        a.lgdt(word_ptr(0x600))?;
        a.mov(eax, cr0)?;
        a.or(eax, 1u32)?;
        a.mov(cr0, eax)?;
        a.db(&[0x66, 0xea])?; // jmp dword 0x08:0x8000
        a.dd(&[0x8000])?;
        a.dw(&[0x08])
    });
    m.put_code(32, 0x8000, |a| {
        a.mov(ax, 0x10u32)?;
        a.mov(ds, ax)?;
        a.mov(es, ax)?;
        a.mov(ss, ax)?;
        a.mov(esp, 0x9_0000u32)?;
        a.push(0x5a5au32)?;
        a.pop(ebx)?;
        a.mov(eax, cr4)?;
        a.or(eax, 1u32 << 5)?;
        a.mov(cr4, eax)?;
        a.mov(eax, 0x1_0000u32)?;
        a.mov(cr3, eax)?;
        a.mov(ecx, 0xc000_0080u32)?;
        a.rdmsr()?;
        a.or(eax, 1u32 << 8)?;
        a.wrmsr()?;
        a.mov(eax, cr0)?;
        a.or(eax, 0x8000_0000u32)?;
        a.mov(cr0, eax)?;
        a.db(&[0xea])?; // jmp 0x18:0x9000
        a.dd(&[0x9000])?;
        a.dw(&[0x18])
    });
    m.put_code(64, 0x9000, |a| {
        a.mov(rax, 0x1122_3344_5566_7788u64)?;
        a.hlt()
    });
    real(&mut m, 0, 0x7000);
    m.run(100);
    let st = &m.st;
    assert!(st.long_mode_code(), "64-bit code at the end");
    assert_eq!(st.gpr[0], 0x1122_3344_5566_7788);
    assert_eq!(st.gpr[3], 0x5a5a, "32-bit stack");
    assert_eq!(st.sys.efer & efer::LMA, efer::LMA);
    assert_eq!(st.seg[seg::SS].base, 0);
}

#[test]
fn protected_mode_interrupt_gate_and_iret() {
    let mut m = Machine::new();
    let gdt: [u64; 3] = [0, 0x00cf_9a00_0000_ffff, 0x00cf_9200_0000_ffff];
    for (k, d) in gdt.iter().enumerate() {
        m.put(0x500 + 8 * k as u64, &d.to_le_bytes());
    }
    // IDT at 0x1000, entry 0x30: 32-bit interrupt gate to 0x08:0x6000
    let gate = 0x6000u64 & 0xffff | (0x08 << 16) | (0x8eu64 << 40) | ((0x6000u64 >> 16) << 48);
    m.put(0x1000 + 0x30 * 8, &gate.to_le_bytes());
    m.put_code(32, 0x6000, |a| {
        a.mov(edx, 0x77u32)?;
        a.iretd()
    });
    m.put_code(32, 0x7000, |a| {
        a.sti()?;
        a.int(0x30)?;
        a.mov(ecx, 1u32)?;
        a.hlt()
    });
    let st = &mut m.st;
    st.sys.cr0 |= 1;
    st.sys.gdtr = crate::arch::DescriptorTable {
        base: 0x500,
        limit: 0x17,
    };
    st.sys.idtr = crate::arch::DescriptorTable {
        base: 0x1000,
        limit: 0x7ff,
    };
    st.seg[seg::CS] = exc::seg_of(0x08, gdt[1]);
    for s in [seg::DS, seg::ES, seg::SS, seg::FS, seg::GS] {
        st.seg[s] = exc::seg_of(0x10, gdt[2]);
    }
    st.gpr[4] = 0x8_0000;
    st.rip = 0x7000;
    m.run(20);
    assert_eq!(m.st.gpr[2], 0x77, "the handler ran");
    assert_eq!(m.st.gpr[1], 1, "and returned");
    assert_ne!(m.st.rflags & IF, 0, "IRET restored IF");
    assert_eq!(m.st.gpr[4], 0x8_0000);
}

#[test]
fn port_strings_in_protected_mode() {
    let mut m = Machine::new();
    let gdt: [u64; 3] = [0, 0x00cf_9a00_0000_ffff, 0x00cf_9200_0000_ffff];
    for (k, d) in gdt.iter().enumerate() {
        m.put(0x500 + 8 * k as u64, &d.to_le_bytes());
    }
    m.put(0x2000, &[1, 2, 3]);
    m.put_code(32, 0x7000, |a| {
        a.mov(esi, 0x2000u32)?;
        a.mov(ecx, 3u32)?;
        a.mov(dx, 0x3f8u32)?;
        a.rep().outsb()?;
        a.hlt()
    });
    let st = &mut m.st;
    st.sys.cr0 |= 1;
    st.sys.gdtr = crate::arch::DescriptorTable {
        base: 0x500,
        limit: 0x17,
    };
    st.seg[seg::CS] = exc::seg_of(0x08, gdt[1]);
    for s in [seg::DS, seg::ES, seg::SS] {
        st.seg[s] = exc::seg_of(0x10, gdt[2]);
    }
    st.rip = 0x7000;
    m.run(10);
    assert_eq!(m.ports.out, vec![(0x3f8, 1), (0x3f8, 2), (0x3f8, 3)]);
}

/// A 64-bit kernel returns to a 32-bit program (SYSRET), which calls it back with INT 0x80 (IRETQ returns to the
/// program), and stops with INT 0x81 (the kernel halts).
#[test]
fn compatibility_mode_with_a_64_bit_kernel() {
    let mut m = Machine::new();
    let gdt: [u64; 6] = [
        0,
        0x00af_9a00_0000_ffff, // 0x08 kernel code, 64-bit
        0x00cf_9200_0000_ffff, // 0x10 kernel data
        0x00cf_fa00_0000_ffff, // 0x18 user code, 32-bit
        0x00cf_f200_0000_ffff, // 0x20 user data
        0x00af_fa00_0000_ffff, // 0x28 user code, 64-bit
    ];
    for (k, d) in gdt.iter().enumerate() {
        m.put(0x500 + 8 * k as u64, &d.to_le_bytes());
    }
    // identity map of 1 GiB, user-accessible
    m.mem.write_u64(0x1_0000, 0x1_1000 | 7).unwrap();
    m.mem.write_u64(0x1_1000, 0x1_2000 | 7).unwrap();
    for k in 0..512u64 {
        m.mem.write_u64(0x1_2000 + 8 * k, (k << 21) | 0x87).unwrap();
    }
    // 64-bit IDT at 0x2000: vectors 0x80 and 0x81, DPL 3 interrupt gates
    let gate = |target: u64| -> [u8; 16] {
        let lo =
            (target & 0xffff) | (0x08 << 16) | (0xeeu64 << 40) | (((target >> 16) & 0xffff) << 48);
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&lo.to_le_bytes());
        b[8..12].copy_from_slice(&((target >> 32) as u32).to_le_bytes());
        b
    };
    m.put(0x2000 + 0x80 * 16, &gate(0x6000));
    m.put(0x2000 + 0x81 * 16, &gate(0x6100));
    // TSS at 0x3000: RSP0
    m.put(0x3000 + 4, &0x9_0000u64.to_le_bytes());
    m.put_code(64, 0x6000, |a| {
        a.add(eax, 1u32)?;
        a.iretq()
    });
    m.put_code(64, 0x6100, |a| a.hlt());
    m.put_code(64, 0x5000, |a| {
        // to the program: RCX = its entry, R11 = its flags
        a.mov(ecx, 0x7000u32)?;
        a.mov(r11d, 0x202u32)?;
        a.sysret()
    });
    m.put_code(32, 0x7000, |a| {
        a.mov(esp, 0x8_0000u32)?;
        a.mov(eax, 5u32)?;
        a.int(0x80)?;
        a.mov(ebx, eax)?;
        a.push(0x1111u32)?;
        a.pop(edx)?;
        a.int(0x81)
    });
    let st = &mut m.st;
    st.sys.cr0 = 0x8000_0011;
    st.sys.cr4 = 1 << 5;
    st.sys.cr3 = 0x1_0000;
    st.sys.efer = efer::LME | efer::LMA | efer::SCE;
    st.sys.star = (0x18u64 << 48) | (0x08u64 << 32);
    st.sys.gdtr = crate::arch::DescriptorTable {
        base: 0x500,
        limit: 0x2f,
    };
    st.sys.idtr = crate::arch::DescriptorTable {
        base: 0x2000,
        limit: 0xfff,
    };
    st.sys.tr = Segment {
        selector: 0x30,
        attr: 0x8b,
        limit: 0x67,
        base: 0x3000,
    };
    st.seg[seg::CS] = exc::seg_of(0x08, gdt[1]);
    st.seg[seg::SS] = exc::seg_of(0x10, gdt[2]);
    st.rip = 0x5000;
    m.run(50);
    let st = &m.st;
    assert_eq!(
        st.gpr[3], 6,
        "INT 0x80 from 32-bit code reached the 64-bit kernel, IRETQ came back"
    );
    assert_eq!(st.gpr[2], 0x1111, "the 32-bit stack works");
    assert!(st.long_mode_code() && st.cpl() == 0, "halted in the kernel");
}

/// INIT keeps the MSRs and the FPU state and waits; a startup IPI starts the processor in real mode at vector x 4 KiB.
#[test]
fn init_and_startup_state() {
    let mut st = ArchState::default();
    st.sys.lstar = 0x1234;
    st.sys.efer = efer::LME | efer::LMA;
    st.gpr[0] = 7;
    let mut s = st.after_init();
    assert_eq!((s.sys.lstar, s.sys.efer, s.gpr[0]), (0x1234, 0, 0));
    assert_eq!(s.activity, Activity::WaitForSipi);
    s.start_at(0x9f);
    assert_eq!(
        (s.seg[seg::CS].selector, s.seg[seg::CS].base, s.rip),
        (0x9f00, 0x9_f000, 0)
    );
    assert_eq!(s.activity, Activity::Running);
    assert!(s.real_mode() && s.code_bits() == 16);
}
