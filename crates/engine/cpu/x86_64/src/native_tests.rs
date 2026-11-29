//! The instructions of x86-64-v2 (SSE3, SSSE3, SSE4.1, SSE4.2) against the processor the tests run on: each form,
//! on many random and special inputs, run natively and by the reference, and every register, flag and the memory
//! operand compared. (The host must have SSE4.2; translated code reaches the same evaluators, which tests/simd.rs
//! compares where it inlines them.)

use crate::arch::{ArchState, cr0, cr4, efer};
use crate::effect::{Access, Exception};
use crate::linmem::LinearMem;
use crate::ops::Flow;
use crate::platform::Platform;
use iced_x86::code_asm::*;

/// What a run reads and writes: the native code loads it all before the instruction and stores it all after.
#[repr(C, align(16))]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct State {
    xmm: [[u64; 2]; 8],
    /// RAX RCX RDX RBX RSI RDI
    gpr: [u64; 6],
    rflags: u64,
    mm: [u64; 8],
    /// (the memory operand on 16 bytes: MOVNTDQA's is aligned)
    pad: u64,
    mem: [u8; 64],
}

const GPR: usize = 128;
const RFLAGS: usize = 176;
const MM: usize = 184;
const MEM: usize = 256;
/// RAX RCX RDX RBX RSI RDI as the processor numbers them
const GPR_NUM: [usize; 6] = [0, 1, 2, 3, 6, 7];
/// CF PF AF ZF SF OF
const ARITH: u64 = 0x8d5;
/// where the state is in the reference's memory (RBP points at it)
const AT: u64 = 0x1000;

type Form = Box<dyn Fn(&mut CodeAssembler, u32) -> Result<(), IcedError>>;

/// The native code for one instruction: load the state, the instruction, store the state.
fn native_code(base: u64, form: &Form, imm: u32) -> Vec<u8> {
    let mut a = CodeAssembler::new(64).unwrap();
    a.push(rbx).unwrap();
    a.push(rbp).unwrap();
    a.push(r12).unwrap();
    a.mov(rbp, rdi).unwrap();
    a.push(qword_ptr(rbp + RFLAGS)).unwrap();
    a.popfq().unwrap();
    let xs = [xmm0, xmm1, xmm2, xmm3, xmm4, xmm5, xmm6, xmm7];
    let ms = [mm0, mm1, mm2, mm3, mm4, mm5, mm6, mm7];
    for (k, x) in xs.iter().enumerate() {
        a.movdqu(*x, xmmword_ptr(rbp + 16 * k)).unwrap();
    }
    for (k, m) in ms.iter().enumerate() {
        a.movq(*m, qword_ptr(rbp + MM + 8 * k)).unwrap();
    }
    let regs = [rax, rcx, rdx, rbx, rsi, rdi];
    // (RDI last: it held the state's address)
    for (k, g) in regs.iter().enumerate() {
        a.mov(*g, qword_ptr(rbp + GPR + 8 * k)).unwrap();
    }
    form(&mut a, imm).unwrap();
    a.pushfq().unwrap();
    a.pop(r12).unwrap();
    a.mov(qword_ptr(rbp + RFLAGS), r12).unwrap();
    for (k, x) in xs.iter().enumerate() {
        a.movdqu(xmmword_ptr(rbp + 16 * k), *x).unwrap();
    }
    for (k, m) in ms.iter().enumerate() {
        a.movq(qword_ptr(rbp + MM + 8 * k), *m).unwrap();
    }
    a.emms().unwrap();
    for (k, g) in regs.iter().enumerate() {
        a.mov(qword_ptr(rbp + GPR + 8 * k), *g).unwrap();
    }
    a.pop(r12).unwrap();
    a.pop(rbp).unwrap();
    a.pop(rbx).unwrap();
    a.ret().unwrap();
    a.assemble(base).unwrap()
}

/// The instruction alone, decoded.
fn instruction(form: &Form, imm: u32) -> iced_x86::Instruction {
    let mut a = CodeAssembler::new(64).unwrap();
    form(&mut a, imm).unwrap();
    let bytes = a.assemble(0x40_0000).unwrap();
    iced_x86::Decoder::with_ip(64, &bytes, 0x40_0000, iced_x86::DecoderOptions::NONE).decode()
}

/// A page of executable memory.
struct Page(*mut u8);

impl Page {
    fn new() -> Page {
        // SAFETY: an anonymous private mapping of one page
        let p = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                4096,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(p, libc::MAP_FAILED, "an executable page");
        Page(p as *mut u8)
    }
    fn run(&self, code: &[u8], st: &mut State) {
        assert!(code.len() <= 4096);
        // SAFETY: the page is ours, and holds the code assembled for its address, which returns
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), self.0, code.len());
            let f: extern "sysv64" fn(*mut State) = std::mem::transmute(self.0);
            f(st);
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`
        unsafe { libc::munmap(self.0 as *mut libc::c_void, 4096) };
    }
}

/// Linear memory that is the bytes of a buffer at their addresses (no paging).
struct Flat {
    bytes: Vec<u8>,
    platform: NoPlatform,
}

impl LinearMem for Flat {
    fn read(&mut self, _: &ArchState, va: u64, out: &mut [u8], _: bool) -> Result<(), Exception> {
        out.copy_from_slice(&self.bytes[va as usize..va as usize + out.len()]);
        Ok(())
    }
    fn write(&mut self, _: &ArchState, va: u64, data: &[u8], _: bool) -> Result<(), Exception> {
        self.bytes[va as usize..va as usize + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn read_for_write(&mut self, st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Exception> {
        self.read(st, va, out, false)
    }
    fn probe(
        &mut self,
        _: &ArchState,
        _: u64,
        _: u64,
        _: Access,
        _: bool,
    ) -> Result<(), Exception> {
        Ok(())
    }
    fn fetch(&mut self, _: &ArchState, _: u64, _: &mut [u8; 15]) -> Result<usize, Exception> {
        unreachable!("the instruction is given decoded")
    }
    fn platform(&mut self) -> &mut dyn Platform {
        &mut self.platform
    }
}

struct NoPlatform;

impl Platform for NoPlatform {
    fn mmio_read(&mut self, _: u64, _: u32) -> u64 {
        0
    }
    fn mmio_write(&mut self, _: u64, _: u32, _: u64) {}
    fn io_in(&mut self, _: u16, _: u32) -> u32 {
        0
    }
    fn io_out(&mut self, _: u16, _: u32, _: u32) {}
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
        0
    }
    fn pending_interrupt(&mut self) -> Option<u8> {
        None
    }
    fn acknowledge_interrupt(&mut self, _: u8) {}
}

/// The same instruction by the reference, on a copy of the state.
fn reference(i: &iced_x86::Instruction, s: &State) -> State {
    let mut st = ArchState::default();
    st.sys.cr0 = cr0::PE | cr0::MP | cr0::ET | cr0::NE | cr0::PG;
    st.sys.cr4 = cr4::PAE | cr4::OSFXSR | cr4::OSXMMEXCPT;
    st.sys.efer = efer::LME | efer::LMA;
    st.rflags = 0x202 | (s.rflags & ARITH);
    st.fpu.xmm[..8].copy_from_slice(&s.xmm);
    for (k, &g) in GPR_NUM.iter().enumerate() {
        st.gpr[g] = s.gpr[k];
    }
    st.gpr[5] = AT;
    for k in 0..8 {
        st.fpu.st[k] = [s.mm[k], 0xffff];
    }
    let mut mem = Flat {
        bytes: vec![0; 0x2000],
        platform: NoPlatform,
    };
    mem.bytes[(AT as usize + MEM)..(AT as usize + MEM + 64)].copy_from_slice(&s.mem);
    let mut ex = crate::exec::Exec::new(&mut st, &mut mem);
    let flow = crate::sem::exec(&mut ex, i);
    assert!(
        matches!(flow, Flow::Next) && ex.fault.is_none(),
        "{i}: the reference stopped ({:?})",
        ex.fault
    );
    let mut out = *s;
    out.xmm.copy_from_slice(&st.fpu.xmm[..8]);
    for (k, &g) in GPR_NUM.iter().enumerate() {
        out.gpr[k] = st.gpr[g];
    }
    out.rflags = st.rflags & ARITH;
    for k in 0..8 {
        out.mm[k] = st.fpu.st[k][0];
    }
    out.mem
        .copy_from_slice(&mem.bytes[(AT as usize + MEM)..(AT as usize + MEM + 64)]);
    out
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    /// 16 bytes of one of several kinds: random, floats of 32 or 64 bits (special values among them), strings
    /// (bytes and words with zeros), small numbers, all zeros or all ones.
    fn vector(&mut self) -> [u64; 2] {
        const F32: [u32; 18] = [
            0,
            0x8000_0000,
            0x3f80_0000,
            0xbf80_0000,
            0x3fc0_0000,
            0xc020_0000,
            0x4020_0000,
            0x3f00_0000,
            0xbf00_0000,
            0x7f80_0000,
            0xff80_0000,
            0x7fc0_0000,
            0x7fa0_0000,
            0xffc1_2345,
            1,
            0x007f_ffff,
            0x7f7f_ffff,
            0x4b00_0001,
        ];
        const F64: [u64; 16] = [
            0,
            0x8000_0000_0000_0000,
            0x3ff0_0000_0000_0000,
            0xbff0_0000_0000_0000,
            0x3ff8_0000_0000_0000,
            0xc004_0000_0000_0000,
            0x3fe0_0000_0000_0000,
            0xbfe0_0000_0000_0000,
            0x7ff0_0000_0000_0000,
            0xfff0_0000_0000_0000,
            0x7ff8_0000_0000_0000,
            0x7ff4_0000_0000_0000,
            0xfff8_0000_0001_2345,
            1,
            0x7fef_ffff_ffff_ffff,
            0x4330_0000_0000_0001,
        ];
        match self.below(7) {
            0 => [self.next(), self.next()],
            1 => {
                let mut v = [0u64; 2];
                for k in 0..4 {
                    let f = if self.below(4) == 0 {
                        self.next() as u32
                    } else {
                        F32[self.below(F32.len() as u64) as usize]
                    };
                    v[k / 2] |= (f as u64) << (32 * (k % 2));
                }
                v
            }
            2 => [0, 1].map(|_| {
                if self.below(4) == 0 {
                    self.next()
                } else {
                    F64[self.below(F64.len() as u64) as usize]
                }
            }),
            3 => {
                // bytes of a string: letters, a few of the same, and zeros
                let mut b = [0u8; 16];
                for x in b.iter_mut() {
                    *x = match self.below(8) {
                        0 => 0,
                        1..3 => b"aab"[self.below(3) as usize],
                        _ => b'a' + self.below(26) as u8,
                    };
                }
                [
                    u64::from_le_bytes(b[..8].try_into().unwrap()),
                    u64::from_le_bytes(b[8..].try_into().unwrap()),
                ]
            }
            4 => {
                // words of a string, or small numbers in each lane
                let mut v = [0u64; 2];
                for k in 0..8 {
                    let w = (self.below(9) as i64 - 4) as u16 as u64;
                    v[k / 4] |= w << (16 * (k % 4));
                }
                v
            }
            5 => [0, 0],
            _ => [u64::MAX, u64::MAX],
        }
    }
    fn state(&mut self) -> State {
        let mut s = State {
            xmm: [[0; 2]; 8],
            gpr: [0; 6],
            rflags: self.next() & ARITH,
            mm: [0; 8],
            pad: 0,
            mem: [0; 64],
        };
        for x in s.xmm.iter_mut() {
            *x = self.vector();
        }
        for g in s.gpr.iter_mut() {
            // (small, negative and large: the lengths of pcmpestri)
            *g = match self.below(3) {
                0 => self.below(20),
                1 => (self.below(20) as i64 - 20) as u64,
                _ => self.next(),
            };
        }
        for m in s.mm.iter_mut() {
            *m = self.vector()[0];
        }
        for k in 0..4 {
            let v = self.vector();
            s.mem[16 * k..16 * k + 8].copy_from_slice(&v[0].to_le_bytes());
            s.mem[16 * k + 8..16 * k + 16].copy_from_slice(&v[1].to_le_bytes());
        }
        s
    }
}

/// The forms tested: a name, the assembly (given an immediate), and whether the immediate varies.
fn forms() -> Vec<(&'static str, bool, Form)> {
    let mut v: Vec<(&'static str, bool, Form)> = Vec::new();
    macro_rules! rr {
        ($name:literal, $m:ident) => {
            v.push(($name, false, Box::new(|a, _| a.$m(xmm1, xmm2))));
            v.push((
                $name,
                false,
                Box::new(|a, _| a.$m(xmm3, xmmword_ptr(rbp + MEM))),
            ));
        };
    }
    macro_rules! rri {
        ($name:literal, $m:ident) => {
            v.push(($name, true, Box::new(|a, i| a.$m(xmm1, xmm2, i))));
            v.push((
                $name,
                true,
                Box::new(|a, i| a.$m(xmm3, xmmword_ptr(rbp + MEM), i)),
            ));
        };
    }
    macro_rules! mm {
        ($name:literal, $m:ident) => {
            v.push(($name, false, Box::new(|a, _| a.$m(mm1, mm2))));
            v.push((
                $name,
                false,
                Box::new(|a, _| a.$m(mm3, qword_ptr(rbp + MEM))),
            ));
        };
    }
    // SSE3
    rr!("addsubps", addsubps);
    rr!("addsubpd", addsubpd);
    rr!("haddps", haddps);
    rr!("haddpd", haddpd);
    rr!("hsubps", hsubps);
    rr!("hsubpd", hsubpd);
    rr!("movsldup", movsldup);
    rr!("movshdup", movshdup);
    v.push(("movddup", false, Box::new(|a, _| a.movddup(xmm1, xmm2))));
    v.push((
        "movddup",
        false,
        Box::new(|a, _| a.movddup(xmm1, qword_ptr(rbp + MEM))),
    ));
    v.push((
        "lddqu",
        false,
        Box::new(|a, _| a.lddqu(xmm1, xmmword_ptr(rbp + MEM))),
    ));
    // SSSE3
    rr!("pshufb", pshufb);
    rr!("phaddw", phaddw);
    rr!("phaddd", phaddd);
    rr!("phaddsw", phaddsw);
    rr!("phsubw", phsubw);
    rr!("phsubd", phsubd);
    rr!("phsubsw", phsubsw);
    rr!("pmaddubsw", pmaddubsw);
    rr!("pmulhrsw", pmulhrsw);
    rr!("psignb", psignb);
    rr!("psignw", psignw);
    rr!("psignd", psignd);
    rr!("pabsb", pabsb);
    rr!("pabsw", pabsw);
    rr!("pabsd", pabsd);
    rri!("palignr", palignr);
    mm!("pshufb mm", pshufb);
    mm!("phaddw mm", phaddw);
    mm!("phaddd mm", phaddd);
    mm!("phaddsw mm", phaddsw);
    mm!("phsubw mm", phsubw);
    mm!("phsubd mm", phsubd);
    mm!("phsubsw mm", phsubsw);
    mm!("pmaddubsw mm", pmaddubsw);
    mm!("pmulhrsw mm", pmulhrsw);
    mm!("psignb mm", psignb);
    mm!("psignw mm", psignw);
    mm!("psignd mm", psignd);
    mm!("pabsb mm", pabsb);
    mm!("pabsw mm", pabsw);
    mm!("pabsd mm", pabsd);
    v.push(("palignr mm", true, Box::new(|a, i| a.palignr(mm1, mm2, i))));
    v.push((
        "palignr mm",
        true,
        Box::new(|a, i| a.palignr(mm3, qword_ptr(rbp + MEM), i)),
    ));
    // SSE4.1
    rr!("pmulld", pmulld);
    rr!("pmuldq", pmuldq);
    rr!("pminsb", pminsb);
    rr!("pmaxsb", pmaxsb);
    rr!("pminuw", pminuw);
    rr!("pmaxuw", pmaxuw);
    rr!("pminsd", pminsd);
    rr!("pmaxsd", pmaxsd);
    rr!("pminud", pminud);
    rr!("pmaxud", pmaxud);
    rr!("pcmpeqq", pcmpeqq);
    rr!("packusdw", packusdw);
    rri!("pblendw", pblendw);
    rri!("blendps", blendps);
    rri!("blendpd", blendpd);
    rr!("pblendvb", pblendvb);
    rr!("blendvps", blendvps);
    rr!("blendvpd", blendvpd);
    rr!("ptest", ptest);
    rr!("phminposuw", phminposuw);
    rri!("roundps", roundps);
    rri!("roundpd", roundpd);
    rri!("dpps", dpps);
    rri!("dppd", dppd);
    rri!("mpsadbw", mpsadbw);
    v.push(("roundss", true, Box::new(|a, i| a.roundss(xmm1, xmm2, i))));
    v.push((
        "roundss",
        true,
        Box::new(|a, i| a.roundss(xmm1, dword_ptr(rbp + MEM), i)),
    ));
    v.push(("roundsd", true, Box::new(|a, i| a.roundsd(xmm1, xmm2, i))));
    v.push((
        "roundsd",
        true,
        Box::new(|a, i| a.roundsd(xmm1, qword_ptr(rbp + MEM), i)),
    ));
    v.push(("insertps", true, Box::new(|a, i| a.insertps(xmm1, xmm2, i))));
    v.push((
        "insertps",
        true,
        Box::new(|a, i| a.insertps(xmm1, dword_ptr(rbp + MEM), i)),
    ));
    v.push(("pextrb", true, Box::new(|a, i| a.pextrb(eax, xmm1, i))));
    v.push((
        "pextrb",
        true,
        Box::new(|a, i| a.pextrb(byte_ptr(rbp + MEM), xmm1, i)),
    ));
    v.push(("pextrd", true, Box::new(|a, i| a.pextrd(eax, xmm1, i))));
    v.push((
        "pextrd",
        true,
        Box::new(|a, i| a.pextrd(dword_ptr(rbp + MEM), xmm1, i)),
    ));
    v.push(("pextrq", true, Box::new(|a, i| a.pextrq(rax, xmm1, i))));
    v.push((
        "pextrq",
        true,
        Box::new(|a, i| a.pextrq(qword_ptr(rbp + MEM), xmm1, i)),
    ));
    v.push((
        "pextrw",
        true,
        Box::new(|a, i| a.pextrw(word_ptr(rbp + MEM), xmm1, i)),
    ));
    v.push((
        "extractps",
        true,
        Box::new(|a, i| a.extractps(eax, xmm1, i)),
    ));
    v.push((
        "extractps",
        true,
        Box::new(|a, i| a.extractps(dword_ptr(rbp + MEM), xmm1, i)),
    ));
    v.push(("pinsrb", true, Box::new(|a, i| a.pinsrb(xmm1, eax, i))));
    v.push((
        "pinsrb",
        true,
        Box::new(|a, i| a.pinsrb(xmm1, byte_ptr(rbp + MEM), i)),
    ));
    v.push(("pinsrd", true, Box::new(|a, i| a.pinsrd(xmm1, eax, i))));
    v.push((
        "pinsrd",
        true,
        Box::new(|a, i| a.pinsrd(xmm1, dword_ptr(rbp + MEM), i)),
    ));
    v.push(("pinsrq", true, Box::new(|a, i| a.pinsrq(xmm1, rax, i))));
    v.push((
        "pinsrq",
        true,
        Box::new(|a, i| a.pinsrq(xmm1, qword_ptr(rbp + MEM), i)),
    ));
    macro_rules! ext {
        ($name:literal, $m:ident, $ptr:ident) => {
            v.push(($name, false, Box::new(|a, _| a.$m(xmm1, xmm2))));
            v.push(($name, false, Box::new(|a, _| a.$m(xmm1, $ptr(rbp + MEM)))));
        };
    }
    ext!("pmovsxbw", pmovsxbw, qword_ptr);
    ext!("pmovsxbd", pmovsxbd, dword_ptr);
    ext!("pmovsxbq", pmovsxbq, word_ptr);
    ext!("pmovsxwd", pmovsxwd, qword_ptr);
    ext!("pmovsxwq", pmovsxwq, dword_ptr);
    ext!("pmovsxdq", pmovsxdq, qword_ptr);
    ext!("pmovzxbw", pmovzxbw, qword_ptr);
    ext!("pmovzxbd", pmovzxbd, dword_ptr);
    ext!("pmovzxbq", pmovzxbq, word_ptr);
    ext!("pmovzxwd", pmovzxwd, qword_ptr);
    ext!("pmovzxwq", pmovzxwq, dword_ptr);
    ext!("pmovzxdq", pmovzxdq, qword_ptr);
    v.push((
        "movntdqa",
        false,
        Box::new(|a, _| a.movntdqa(xmm1, xmmword_ptr(rbp + MEM))),
    ));
    // SSE4.2
    rr!("pcmpgtq", pcmpgtq);
    rri!("pcmpistri", pcmpistri);
    rri!("pcmpistrm", pcmpistrm);
    rri!("pcmpestri", pcmpestri);
    rri!("pcmpestrm", pcmpestrm);
    rri!("pcmpestri64", pcmpestri64);
    rri!("pcmpestrm64", pcmpestrm64);
    v.push(("crc32 r32 r8", false, Box::new(|a, _| a.crc32(ebx, cl))));
    v.push(("crc32 r32 r16", false, Box::new(|a, _| a.crc32(ebx, cx))));
    v.push(("crc32 r32 r32", false, Box::new(|a, _| a.crc32(ebx, ecx))));
    v.push(("crc32 r64 r8", false, Box::new(|a, _| a.crc32(rbx, cl))));
    v.push(("crc32 r64 r64", false, Box::new(|a, _| a.crc32(rbx, rcx))));
    v.push((
        "crc32 r32 m8",
        false,
        Box::new(|a, _| a.crc32(ebx, byte_ptr(rbp + MEM))),
    ));
    v.push((
        "crc32 r32 m16",
        false,
        Box::new(|a, _| a.crc32(ebx, word_ptr(rbp + MEM))),
    ));
    v.push((
        "crc32 r32 m32",
        false,
        Box::new(|a, _| a.crc32(ebx, dword_ptr(rbp + MEM))),
    ));
    v.push((
        "crc32 r64 m64",
        false,
        Box::new(|a, _| a.crc32(rbx, qword_ptr(rbp + MEM))),
    ));
    v.push(("popcnt", false, Box::new(|a, _| a.popcnt(rbx, rcx))));
    // (x86-64-v2's CMPXCHG16B; its memory is RDX:RAX or not, half the time)
    v.push((
        "cmpxchg16b",
        false,
        Box::new(|a, _| a.cmpxchg16b(xmmword_ptr(rbp + MEM))),
    ));
    v.push((
        "lock cmpxchg16b",
        false,
        Box::new(|a, _| a.lock().cmpxchg16b(xmmword_ptr(rbp + MEM))),
    ));
    v.push((
        "cmpxchg8b",
        false,
        Box::new(|a, _| a.cmpxchg8b(qword_ptr(rbp + MEM))),
    ));
    v
}

#[test]
fn v2_instructions_agree_with_the_processor() {
    if !std::arch::is_x86_feature_detected!("sse4.2")
        || !std::arch::is_x86_feature_detected!("popcnt")
    {
        eprintln!("the host has no SSE4.2: not run");
        return;
    }
    let page = Page::new();
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut failures = Vec::new();
    for (name, with_imm, form) in forms() {
        let mut code = None;
        for _ in 0..3000 {
            let imm = if with_imm { rng.below(256) as u32 } else { 0 };
            if with_imm || code.is_none() {
                code = Some(native_code(page.0 as u64, &form, imm));
            }
            let i = instruction(&form, imm);
            let mut input = rng.state();
            if name.contains("cmpxchg") && rng.below(2) == 0 {
                // the memory holds RDX:RAX (EDX:EAX)
                let (lo, hi) = (input.gpr[0], input.gpr[2]);
                if name == "cmpxchg8b" {
                    input.mem[..8]
                        .copy_from_slice(&((hi << 32) | (lo & 0xffff_ffff)).to_le_bytes());
                } else {
                    input.mem[..8].copy_from_slice(&lo.to_le_bytes());
                    input.mem[8..16].copy_from_slice(&hi.to_le_bytes());
                }
            }
            let mut native = input;
            page.run(code.as_ref().unwrap(), &mut native);
            native.rflags &= ARITH;
            let model = reference(&i, &input);
            if native != model {
                failures.push(format!(
                    "{name} ({i}): input {input:x?}\n  native {native:x?}\n  model  {model:x?}"
                ));
                break;
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} forms differ:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
