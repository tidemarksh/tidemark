//! tm-cpu-riscv64's step compared with QEMU's RISC-V (user mode, `-cpu rva23s64` with the extensions the model adds)
//! on random instructions at U-mode.
//!
//! The harness (tests/qemu/probe.c, probe.S) is built with clang and rust-lld and run under qemu-riscv64; each case
//! is a few instructions with random registers and a random data page. The model runs the same instructions from the
//! same state; the integer and floating-point registers, `fcsr`, the data page and the signal (for an exception) must
//! agree.
//!
//! Not run by default (it needs those tools, `nix develop` has them): `cargo test -p tm-cpu-riscv64 --test qemu --
//! --ignored`. `TM_RV_CASES` sets the number of cases (default 20000), `TM_RV_SEED` the seed, `TM_RV_CLASSES` the
//! classes (`int`, `fp`, or a class's name).
#![allow(clippy::field_reassign_with_default)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tm_cpu_riscv64::arch::{ArchState, level, sstatus};
use tm_cpu_riscv64::exc::{Fault, FaultKind, cause};
use tm_cpu_riscv64::mem::{Memory, NoPlatform};
use tm_cpu_riscv64::platform::Platform;
use tm_cpu_riscv64::step::{Step, step};

const CODE: u64 = 0x7000_0000;
const DATA: u64 = 0x7100_0000;
const PAGE: usize = 4096;
const IN_BYTES: usize = 1104;
const OUT_BYTES: usize = 1088 + PAGE;

fn find_rust_lld() -> Option<PathBuf> {
    let sysroot = Command::new("rustc")
        .args(["--print", "sysroot"])
        .output()
        .ok()?;
    let sysroot = String::from_utf8(sysroot.stdout).ok()?;
    let lib = Path::new(sysroot.trim()).join("lib/rustlib");
    for e in std::fs::read_dir(&lib).ok()?.flatten() {
        let p = e.path().join("bin/rust-lld");
        if p.exists() {
            return Some(p);
        }
    }
    None
}

fn which(name: &str) -> Option<PathBuf> {
    std::env::var_os("PATH")?
        .to_str()?
        .split(':')
        .map(|d| Path::new(d).join(name))
        .find(|p| p.exists())
}

/// The harness, built into the test's directory.
fn build_probe() -> Result<PathBuf, String> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("rv-probe");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/qemu");
    let clang = which("clang").ok_or("clang not found")?;
    let lld = find_rust_lld().ok_or("rust-lld not found")?;
    let run = |c: &mut Command| -> Result<(), String> {
        // (Nix's compiler wrapper adds hardening flags for the host, some of which riscv64 does not have)
        let o = c
            .env("NIX_HARDENING_ENABLE", "")
            .output()
            .map_err(|e| e.to_string())?;
        if o.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).into_owned())
        }
    };
    let flags = [
        "--target=riscv64-linux-gnu",
        "-march=rv64gc",
        "-mabi=lp64d",
        "-mno-relax",
        "-O2",
        "-ffreestanding",
        "-nostdlib",
        "-fno-builtin",
        "-fno-stack-protector",
        "-fno-pic",
        "-c",
    ];
    for (s, o) in [("probe.c", "probe.o"), ("probe.S", "probe_s.o")] {
        run(Command::new(&clang)
            .args(flags)
            .arg("-o")
            .arg(dir.join(o))
            .arg(src.join(s)))?;
    }
    let exe = dir.join("probe");
    run(Command::new(&lld)
        .args(["-flavor", "gnu", "-static", "--no-relax", "-o"])
        .arg(&exe)
        .arg(dir.join("probe.o"))
        .arg(dir.join("probe_s.o")))?;
    Ok(exe)
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Clone)]
struct Case {
    x: [u64; 32],
    f: [u64; 32],
    fcsr: u64,
    /// v0..v31 as 64-bit halves, `vl`, `vtype` (valid, `vl` within its VLMAX), `vcsr`
    v: [u64; 64],
    vl: u64,
    vtype: u64,
    vcsr: u64,
    seed: u64,
    code: Vec<u8>,
}

impl Case {
    fn bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(IN_BYTES);
        for x in self.x {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for f in self.f {
            b.extend_from_slice(&f.to_le_bytes());
        }
        b.extend_from_slice(&self.fcsr.to_le_bytes());
        for v in self.v {
            b.extend_from_slice(&v.to_le_bytes());
        }
        for w in [self.vl, self.vtype, self.vcsr] {
            b.extend_from_slice(&w.to_le_bytes());
        }
        b.extend_from_slice(&self.seed.to_le_bytes());
        b.extend_from_slice(&(self.code.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        let mut code = [0u8; 32];
        code[..self.code.len()].copy_from_slice(&self.code);
        b.extend_from_slice(&code);
        assert_eq!(b.len(), IN_BYTES);
        b
    }
}

/// What a case did.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Outcome {
    x: [u64; 32],
    f: [u64; 32],
    fcsr: u64,
    v: Vec<u64>,
    vl: u64,
    vtype: u64,
    vcsr: u64,
    vstart: u64,
    /// the signal (0: none) and its address
    sig: u64,
    addr: u64,
    data: Vec<u8>,
}

fn parse(o: &[u8]) -> Outcome {
    let q = |k: usize| u64::from_le_bytes(o[k * 8..k * 8 + 8].try_into().unwrap());
    let mut x = [0; 32];
    let mut f = [0; 32];
    for k in 0..32 {
        x[k] = q(k);
        f[k] = q(32 + k);
    }
    Outcome {
        x,
        f,
        fcsr: q(64),
        sig: q(65),
        addr: q(66),
        v: (0..64).map(|k| q(68 + k)).collect(),
        vl: q(132),
        vtype: q(133),
        vcsr: q(134),
        vstart: q(135),
        data: o[1088..1088 + PAGE].to_vec(),
    }
}

/// The model's memory: the code page and the data page, as the harness has them.
struct TestMem {
    code: Vec<u8>,
    data: Vec<u8>,
    platform: NoPlatform,
}

impl TestMem {
    fn locate(
        &mut self,
        va: u64,
        len: usize,
        write: bool,
        fetch: bool,
    ) -> Result<(bool, usize), Fault> {
        let mut fault_at = va;
        for (base, is_data) in [(CODE, false), (DATA, true)] {
            if va >= base && va < base + PAGE as u64 {
                if va
                    .checked_add(len as u64)
                    .is_some_and(|end| end <= base + PAGE as u64)
                {
                    return Ok((is_data, (va - base) as usize));
                }
                // an access that crosses into the next (absent) page faults at that page
                fault_at = base + PAGE as u64;
            }
        }
        Err(Fault {
            kind: FaultKind::Page,
            va: fault_at,
            write,
            fetch,
        })
    }
}

impl Memory for TestMem {
    fn read(&mut self, _st: &ArchState, va: u64, out: &mut [u8]) -> Result<(), Fault> {
        let (d, o) = self.locate(va, out.len(), false, false)?;
        let m = if d { &self.data } else { &self.code };
        out.copy_from_slice(&m[o..o + out.len()]);
        Ok(())
    }
    fn write(&mut self, _st: &ArchState, va: u64, data: &[u8]) -> Result<(), Fault> {
        let (d, o) = self.locate(va, data.len(), true, false)?;
        if !d {
            // (the code page is not written by the cases)
            return Err(Fault {
                kind: FaultKind::Page,
                va,
                write: true,
                fetch: false,
            });
        }
        self.data[o..o + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn fetch16(&mut self, _st: &ArchState, va: u64) -> Result<u16, Fault> {
        let (d, o) = self.locate(va, 2, false, true)?;
        let m = if d { &self.data } else { &self.code };
        Ok(u16::from_le_bytes([m[o], m[o + 1]]))
    }
    fn platform(&mut self) -> &mut dyn Platform {
        &mut self.platform
    }
}

/// The signal Linux sends for the exception the model took (`scause`), and the address it reports.
fn signal_of(st: &ArchState) -> (u64, Option<u64>) {
    let tval = st.csr.stval;
    match st.csr.scause as u32 {
        cause::ILLEGAL => (4, None),
        cause::BREAKPOINT => (5, None),
        cause::LOAD_MISALIGNED | cause::STORE_MISALIGNED | cause::INSN_MISALIGNED => {
            (7, Some(tval))
        }
        cause::LOAD_PAGE
        | cause::STORE_PAGE
        | cause::INSN_PAGE
        | cause::LOAD_ACCESS
        | cause::STORE_ACCESS
        | cause::INSN_ACCESS => (11, Some(tval)),
        c => (1000 + c as u64, None),
    }
}

/// The model on the case: Err for something it does not have.
fn model(case: &Case, prologue: usize, code: &[u8]) -> Result<Outcome, String> {
    let mut st = ArchState::default();
    st.x = case.x;
    st.x[0] = 0;
    st.f = case.f;
    st.fcsr = case.fcsr as u32;
    for k in 0..32 {
        st.v[k] = case.v[2 * k] as u128 | (case.v[2 * k + 1] as u128) << 64;
    }
    st.vl = case.vl;
    st.vtype = case.vtype;
    st.vcsr = case.vcsr as u32;
    st.level = level::U;
    // the floating-point unit on, CBO.ZERO allowed and the other cache-block instructions not (as QEMU's user mode
    // has them)
    st.csr.sstatus = sstatus::FS | sstatus::VS;
    st.csr.senvcfg = 1 << 7;
    let mut data = vec![0u8; PAGE];
    let mut s = case.seed | 1;
    for k in 0..PAGE / 8 {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        data[k * 8..k * 8 + 8].copy_from_slice(&s.to_le_bytes());
    }
    let mut mem = TestMem {
        code: code.to_vec(),
        data,
        platform: NoPlatform,
    };
    let start = CODE + prologue as u64;
    let stub = start + case.code.len() as u64;
    st.pc = start;
    let mut fx = Vec::new();
    for _ in 0..64 {
        if st.pc == stub {
            break;
        }
        match step(&mut st, &mut mem, &mut fx) {
            Step::Done => {}
            Step::Unsupported(what) => return Err(what),
            other => return Err(format!("{other:?}")),
        }
        if st.level == level::S {
            let (sig, addr) = signal_of(&st);
            return Ok(Outcome {
                x: [0; 32],
                f: [0; 32],
                fcsr: 0,
                v: Vec::new(),
                vl: 0,
                vtype: 0,
                vcsr: 0,
                vstart: 0,
                sig,
                addr: addr.unwrap_or(0),
                data: Vec::new(),
            });
        }
    }
    if st.pc != stub {
        return Err(format!("did not reach the stub (pc {:#x})", st.pc));
    }
    Ok(Outcome {
        x: st.x,
        f: st.f,
        fcsr: st.fcsr as u64,
        v: st
            .v
            .iter()
            .flat_map(|v| [*v as u64, (*v >> 64) as u64])
            .collect(),
        vl: st.vl,
        vtype: st.vtype,
        vcsr: st.vcsr as u64,
        vstart: st.vstart,
        sig: 0,
        addr: 0,
        data: mem.data,
    })
}

/// The instruction classes the cases draw from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Class {
    Alu,
    LoadStore,
    Atomic,
    Branch,
    Compressed,
    Misc,
    Fp,
    FpLoadStore,
    FpCsr,
    Vector,
    VectorFp,
    VectorMem,
    VectorCfg,
}

impl Class {
    fn of_name(s: &str) -> Option<Vec<Class>> {
        use Class::*;
        Some(match s {
            "int" => vec![Alu, LoadStore, Atomic, Branch, Compressed, Misc],
            "fp" => vec![Fp, FpLoadStore, FpCsr],
            "v" => vec![Vector, VectorFp, VectorMem, VectorCfg],
            "vint" => vec![Vector],
            "vfp" => vec![VectorFp],
            "vmem" => vec![VectorMem],
            "vcfg" => vec![VectorCfg],
            "alu" => vec![Alu],
            "ls" => vec![LoadStore],
            "atomic" => vec![Atomic],
            "branch" => vec![Branch],
            "rvc" => vec![Compressed],
            "misc" => vec![Misc],
            "fparith" => vec![Fp],
            "fpls" => vec![FpLoadStore],
            "fpcsr" => vec![FpCsr],
            _ => return None,
        })
    }
}

/// A floating-point value of `bits` bits worth testing: special values often, else random.
fn fp_value(rng: &mut Rng, bits: u32) -> u64 {
    let (sign, expm, frac) = match bits {
        16 => (1u64 << 15, 0x1fu64 << 10, (1u64 << 10) - 1),
        32 => (1u64 << 31, 0xffu64 << 23, (1u64 << 23) - 1),
        _ => (1u64 << 63, 0x7ffu64 << 52, (1u64 << 52) - 1),
    };
    let s = if rng.below(2) == 0 { 0 } else { sign };
    let one = (expm >> 1) & expm;
    match rng.below(14) {
        0 => s,
        1 => s | expm,
        2 => s | expm | ((frac >> 1) + 1 + rng.below(frac >> 2)),
        3 => s | expm | (1 + rng.below(frac >> 2)),
        4 => s | (1 + rng.below(frac)),
        5 => s | one,
        6 => s | (rng.next() & frac) | (1 << frac.count_ones()),
        7 => s | (expm - (1 << frac.count_ones())) | (rng.next() & frac),
        8 => s | one | (rng.below(8) << frac.count_ones()) | (rng.next() & frac),
        _ => rng.next() & (sign | expm | frac),
    }
}

/// A register's value: an address in the data page often, else small or random.
fn reg_value(rng: &mut Rng) -> u64 {
    match rng.below(10) {
        0..=3 => DATA + rng.below(PAGE as u64),
        4..=5 => DATA + rng.below(PAGE as u64 / 16) * 16,
        6..=7 => rng.below(256),
        _ => rng.next(),
    }
}

/// Whether the compressed instruction `c` transfers control (a random target could run anywhere) or traps on purpose.
fn rvc_control(c: u16) -> bool {
    let (q, f3) = (c & 3, c >> 13);
    let (rs1, rs2) = ((c >> 7) & 31, (c >> 2) & 31);
    matches!((q, f3), (1, 5) | (1, 6) | (1, 7))
        || (q == 2 && f3 == 4 && rs2 == 0 && (rs1 != 0 || c >> 12 & 1 == 1))
}

fn gen_case(rng: &mut Rng, class: Class) -> Case {
    let mut x = [0u64; 32];
    for r in x.iter_mut().skip(1) {
        *r = reg_value(rng);
    }
    let mut f = [0u64; 32];
    for v in f.iter_mut() {
        *v = match rng.below(4) {
            0 => fp_value(rng, 64),
            1 => 0xffff_ffff_0000_0000 | fp_value(rng, 32),
            2 => 0xffff_ffff_ffff_0000 | fp_value(rng, 16),
            _ => rng.next(),
        };
    }
    // the vector configuration: a SEW and LMUL VLEN 128 has, a vl within VLMAX, the tail and mask policies
    let fp_class = class == Class::VectorFp;
    let (sew_log, lmul) = loop {
        // (floating point: single or double, at LMUL 1 or 2 mostly)
        let s = if fp_class {
            2 + rng.below(2) as i32
        } else {
            rng.below(4) as i32
        };
        let l = [0i32, 1, 2, 3, -1, -2, -3][rng.below(7) as usize];
        if l >= 0 || s <= 3 + l {
            break (s, l);
        }
    };
    let vlmax = 1u64 << (7 + lmul - 3 - sew_log);
    let vtype = (rng.below(4) << 6) | ((sew_log as u64) << 3) | (lmul as u64 & 7);
    let vl = match rng.below(4) {
        0 => vlmax,
        _ => rng.below(vlmax + 1),
    };
    let mut v = [0u64; 64];
    for (k, w) in v.iter_mut().enumerate() {
        *w = match rng.below(6) {
            0 => fp_value(rng, 64),
            1 => fp_value(rng, 32) | fp_value(rng, 32) << 32,
            2 => (rng.below(64) * 0x0101_0101_0101_0101) & 0x0f0f_0f0f_0f0f_0f0f,
            // (index registers into the data page)
            3 => {
                let o = rng.below(PAGE as u64 / 2) & !7;
                o | o << 16 | o << 32 | o << 48
            }
            _ => rng.next(),
        };
        let _ = k;
    }
    let vcsr = rng.below(8);
    let mut r = rng.next() as u32;
    // mostly: register groups at multiples of 8 apart (legal at any LMUL), unmasked, a destination other than v0
    if matches!(class, Class::Vector | Class::VectorFp | Class::VectorMem) && rng.below(4) != 0 {
        let g = |rng: &mut Rng| 8 * (1 + rng.below(3) as u32);
        let (vd, vs2) = (g(rng), g(rng));
        r = (r & !(31 << 7)) | vd << 7;
        if class != Class::VectorMem {
            r = (r & !(31 << 20)) | vs2 << 20;
            if rng.below(2) == 0 {
                r = (r & !(31 << 15)) | g(rng) << 15;
            }
        }
        if rng.below(3) != 0 {
            r |= 1 << 25;
        }
    }
    let word = |w: u32| w.to_le_bytes().to_vec();
    let code: Vec<u8> = match class {
        Class::Alu => {
            let op = [0x33, 0x13, 0x3b, 0x1b, 0x37, 0x17][rng.below(6) as usize];
            word((r & !0x7f) | op)
        }
        Class::LoadStore => {
            let op = [0x03, 0x23][rng.below(2) as usize];
            word((r & !0x7f) | op)
        }
        Class::Atomic => {
            // (aligned addresses in the data page mostly: a register of the data page's doublewords)
            let rs1 = 1 + rng.below(31) as u32;
            x[rs1 as usize] = DATA + rng.below(PAGE as u64 / 8) * 8;
            word((r & !0x7f & !(31 << 15)) | (rs1 << 15) | 0x2f)
        }
        Class::Branch => {
            // a transfer that, taken, skips the next instruction (ADDI a5, zero, 0x123)
            let (rs1, rs2) = (rng.below(32) as u32, rng.below(32) as u32);
            let skip = 0x0123_0793u32;
            let b = match rng.below(4) {
                0 => {
                    let f3 = [0, 1, 4, 5, 6, 7][rng.below(6) as usize];
                    // beq-type, offset +8
                    (rs2 << 20) | (rs1 << 15) | (f3 << 12) | (8 << 7) | 0x63
                }
                1 => {
                    let rd = [0, 1, 5, rng.below(32) as u32][rng.below(4) as usize];
                    // jal rd, +8
                    (8 << 21) | (rd << 7) | 0x6f
                }
                _ => {
                    // jalr rd, 0(rs1) to the end: through a register set to it
                    let n = 1 + rng.below(31) as u32;
                    let rd = [0, 1, 5, rng.below(32) as u32][rng.below(4) as usize];
                    x[n as usize] = u64::MAX;
                    (n << 15) | (rd << 7) | 0x67
                }
            };
            let mut c = word(b);
            c.extend(word(skip));
            c
        }
        Class::Compressed => {
            let mut c = Vec::new();
            while c.len() < 4 {
                let h = rng.next() as u16;
                if h & 3 != 3 && !rvc_control(h) {
                    c.extend_from_slice(&h.to_le_bytes());
                }
            }
            c
        }
        Class::Misc => {
            let rs1 = 1 + rng.below(31) as u32;
            let w = match rng.below(8) {
                // FENCE (any sets), FENCE.TSO, PAUSE
                0 => (r & 0xfff0_0000) | 0x0f,
                1 => 0x8330_000f,
                2 => 0x0100_000f,
                // CBO.INVAL, CLEAN, FLUSH, ZERO
                3 => {
                    ([0u32, 1, 2, 4][rng.below(4) as usize] << 20) | (rs1 << 15) | (2 << 12) | 0x0f
                }
                // WRS.NTO, WRS.STO
                4 => [0x00d0_0073, 0x01d0_0073][rng.below(2) as usize],
                // MOP.R.n, MOP.RR.n
                5 => (r & 0x4c3f_8f80) | 0x81c0_4073,
                6 => (r & 0x4dff_8f80) | 0x8200_4073,
                // FENCE.I
                _ => 0x0000_100f,
            };
            word(w)
        }
        Class::Fp => {
            let op = [0x53, 0x53, 0x53, 0x43, 0x47, 0x4b, 0x4f][rng.below(7) as usize];
            // (fmt Q is not offered by either: kept rare)
            let mut w = (r & !0x7f) | op;
            if (w >> 25) & 3 == 3 && rng.below(4) != 0 {
                w &= !(1 << 26);
            }
            word(w)
        }
        Class::FpLoadStore => {
            let op = [0x07, 0x27][rng.below(2) as usize];
            let width = 1 + rng.below(3) as u32;
            word((r & !0x7f & !(7 << 12)) | (width << 12) | op)
        }
        Class::FpCsr => {
            let csr = 1 + rng.below(3) as u32;
            let f3 = [1, 2, 3, 5, 6, 7][rng.below(6) as usize];
            word((csr << 20) | (r & 0x000f_8f80) | (f3 << 12) | 0x73)
        }
        Class::Vector => {
            // OPIVV, OPIVX, OPIVI, OPMVV, OPMVX: register operands small numbers mostly (overlaps tested by chance)
            let f3 = [0u32, 2, 3, 4, 6][rng.below(5) as usize];
            word((r & 0xffff_8f80) | (f3 << 12) | 0x57)
        }
        Class::VectorFp => {
            let f3 = [1u32, 5][rng.below(2) as usize];
            word((r & 0xfff0_8f80) | (f3 << 12) | 0x57)
        }
        Class::VectorMem => {
            // a base register in the data page, near its start; a small stride
            let rs1 = 1 + rng.below(31) as u32;
            x[rs1 as usize] = DATA + rng.below(64) * 8;
            let rs2 = 1 + rng.below(31) as u32;
            if rs2 != rs1 {
                x[rs2 as usize] = rng.below(16);
            }
            let width = [0u32, 5, 6, 7][rng.below(4) as usize];
            let op = [0x07, 0x27][rng.below(2) as usize];
            let lumop = [0u32, 0b01000, 0b01011, 0b10000, rs2][rng.below(5) as usize];
            word((r & 0xfe00_0f80) | (r & 0x0c00_0000) | lumop << 20 | rs1 << 15 | width << 12 | op)
        }
        Class::VectorCfg => {
            let rs1 = 1 + rng.below(31) as u32;
            x[rs1 as usize] = rng.below(200);
            word(match rng.below(3) {
                0 => {
                    (r & 0x7ff0_0f80) & !(0x7f8 << 20)
                        | ((r >> 20) & 0x3f) << 20
                        | rs1 << 15
                        | 0x7057
                }
                1 => 0xc000_7057 | (r & 0x3ff0_0f80) & !(0x3c0 << 20) | ((r >> 20) & 0x3f) << 20,
                _ => {
                    let rs2 = 1 + rng.below(31) as u32;
                    x[rs2 as usize] = rng.below(0x100);
                    0x8000_7057 | rs2 << 20 | rs1 << 15 | (r & 0xf80)
                }
            })
        }
    };
    let fp = matches!(
        class,
        Class::Fp | Class::FpLoadStore | Class::FpCsr | Class::VectorFp
    );
    // fcsr: a rounding mode (sometimes a reserved one) and some flags
    let fcsr = if fp {
        (rng.below(8) << 5) | if rng.below(4) == 0 { rng.below(32) } else { 0 }
    } else {
        0
    };
    Case {
        x,
        f,
        fcsr,
        v,
        vl,
        vtype,
        vcsr,
        seed: rng.next(),
        code,
    }
}

#[test]
#[ignore = "needs clang, rust-lld and qemu-riscv64"]
fn step_matches_qemu() {
    let probe = build_probe().expect("building the harness");
    let qemu = which("qemu-riscv64").expect("qemu-riscv64 not found");
    let cases: usize = std::env::var("TM_RV_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20000);
    let seed: u64 = std::env::var("TM_RV_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed_1234_abcd);
    let cpu = std::env::var("TM_RV_CPU")
        .unwrap_or_else(|_| "rva23s64,zbc=true,zfh=true,zacas=true,zabha=true".to_string());
    let mut child = Command::new(qemu)
        .args(["-cpu", &cpu])
        .arg(&probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("starting qemu");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    // the fixed code: the prologue's length and bytes
    let mut ask = Case {
        x: [0; 32],
        f: [0; 32],
        fcsr: 0,
        v: [0; 64],
        vl: 0,
        vtype: 0,
        vcsr: 0,
        seed: 0,
        code: Vec::new(),
    }
    .bytes();
    ask[1064..1068].copy_from_slice(&u32::MAX.to_le_bytes());
    stdin.write_all(&ask).unwrap();
    let mut len = [0u8; 8];
    stdout.read_exact(&mut len).unwrap();
    let plen = u64::from_le_bytes(len) as usize;
    let mut prologue = vec![0u8; plen];
    stdout.read_exact(&mut prologue).unwrap();

    let mut rng = Rng(seed | 1);
    let classes: Vec<Class> = std::env::var("TM_RV_CLASSES")
        .ok()
        .and_then(|s| Class::of_name(&s))
        .unwrap_or_else(|| {
            let mut c = Class::of_name("int").unwrap();
            c.extend(Class::of_name("fp").unwrap());
            c.extend(Class::of_name("v").unwrap());
            c
        });
    let all: Vec<(Class, Case)> = (0..cases)
        .map(|k| {
            let class = classes[k % classes.len()];
            let mut c = gen_case(&mut rng, class);
            let stub_at = CODE + plen as u64 + c.code.len() as u64;
            for r in c.x.iter_mut() {
                if *r == u64::MAX {
                    *r = stub_at;
                }
            }
            (class, c)
        })
        .collect();
    let feed: Vec<u8> = all.iter().flat_map(|(_, c)| c.bytes()).collect();
    let writer = std::thread::spawn(move || {
        stdin.write_all(&feed).unwrap();
    });
    let mut mismatches = Vec::new();
    let mut unsupported = std::collections::BTreeMap::<String, usize>::new();
    let mut per_class = std::collections::BTreeMap::<Class, (usize, usize, usize)>::new();
    let mut buf = vec![0u8; OUT_BYTES];
    for (class, case) in &all {
        stdout.read_exact(&mut buf).expect("reading the harness");
        let q = parse(&buf);
        let mut code = vec![0u8; PAGE];
        code[..plen].copy_from_slice(&prologue);
        code[plen..plen + case.code.len()].copy_from_slice(&case.code);
        let s = plen + case.code.len();
        code[s..s + 4].copy_from_slice(&0x0010_0073u32.to_le_bytes());
        let e = per_class.entry(*class).or_default();
        e.0 += 1;
        if q.sig != 0 {
            e.2 += 1;
        }
        match model(case, plen, &code) {
            Err(what) => {
                *unsupported
                    .entry(what.chars().take(60).collect())
                    .or_default() += 1;
            }
            // (an access below the code page reaches the harness's own memory under QEMU, which the model does not
            // have: such a case says nothing, and is not compared)
            Ok(m) if q.sig == 0 && m.sig == 11 && m.addr < CODE => {
                *unsupported
                    .entry("reaches the harness's memory".into())
                    .or_default() += 1;
            }
            Ok(m) => {
                // (QEMU reports address 0 for a fault far outside the user address space)
                let same = if q.sig != 0 || m.sig != 0 {
                    q.sig == m.sig
                        && (q.sig == 4
                            || q.sig == 5
                            || q.addr == m.addr
                            || (q.addr == 0 && m.addr >= 1 << 47)
                            // (QEMU reports a vector element's fault at its address rounded down to its size)
                            || (*class == Class::VectorMem && q.addr >> 12 == m.addr >> 12))
                } else {
                    m == q
                };
                if !same {
                    if mismatches.is_empty()
                        && let Some(path) = std::env::var_os("TM_RV_DUMP")
                    {
                        let _ = std::fs::write(path, case.bytes());
                    }
                    e.1 += 1;
                    if mismatches.len() < 40 {
                        mismatches.push(describe(case, &q, &m));
                    }
                }
            }
        }
    }
    writer.join().unwrap();
    let _ = child.wait();
    eprintln!("cases by class (run, mismatched, ended by a signal): {per_class:?}");
    if !unsupported.is_empty() {
        eprintln!("not run by the model: {unsupported:?}");
    }
    for m in &mismatches {
        eprintln!("{m}");
    }
    assert!(
        mismatches.is_empty(),
        "{} mismatches (first ones above)",
        per_class.values().map(|v| v.1).sum::<usize>()
    );
}

fn describe(case: &Case, q: &Outcome, m: &Outcome) -> String {
    let mut s = format!("code {:02x?}: ", case.code);
    if q.sig != 0 || m.sig != 0 {
        return s + &format!(
            "qemu signal {} at {:#x}, model {} at {:#x} [vl {} vtype {:#x} fcsr {:#x}]",
            q.sig, q.addr, m.sig, m.addr, case.vl, case.vtype, case.fcsr
        );
    }
    for k in 1..32 {
        if q.x[k] != m.x[k] {
            s += &format!(
                "x{k}: qemu {:#x} model {:#x} (was {:#x}); ",
                q.x[k], m.x[k], case.x[k]
            );
        }
    }
    for k in 0..32 {
        if q.f[k] != m.f[k] {
            s += &format!(
                "f{k}: qemu {:#x} model {:#x} (was {:#x}); ",
                q.f[k], m.f[k], case.f[k]
            );
        }
    }
    for k in 0..32 {
        let (qv, mv) = ((q.v[2 * k], q.v[2 * k + 1]), (m.v[2 * k], m.v[2 * k + 1]));
        if qv != mv {
            s += &format!(
                "v{k}: qemu {:016x}{:016x} model {:016x}{:016x} (was {:016x}{:016x}); ",
                qv.1,
                qv.0,
                mv.1,
                mv.0,
                case.v[2 * k + 1],
                case.v[2 * k]
            );
        }
    }
    if (q.vl, q.vtype, q.vcsr, q.vstart) != (m.vl, m.vtype, m.vcsr, m.vstart) {
        s += &format!(
            "vl/vtype/vcsr/vstart: qemu {}/{:#x}/{}/{} model {}/{:#x}/{}/{}; ",
            q.vl, q.vtype, q.vcsr, q.vstart, m.vl, m.vtype, m.vcsr, m.vstart
        );
    }
    if case.code.len() == 4 && case.code[0] & 0x7f == 0x57
        || matches!(case.code[0] & 0x7f, 0x07 | 0x27)
    {
        s += &format!("[vl {} vtype {:#x}] ", case.vl, case.vtype);
    }
    if q.fcsr != m.fcsr {
        s += &format!(
            "fcsr: qemu {:#x} model {:#x} (was {:#x}); ",
            q.fcsr, m.fcsr, case.fcsr
        );
    }
    if q.data != m.data {
        let k = q
            .data
            .iter()
            .zip(&m.data)
            .position(|(a, b)| a != b)
            .unwrap_or(0);
        s += &format!("data differs from byte {k:#x}; ");
    }
    if s.ends_with(": ") {
        s += "(registers alike)";
    }
    if (q.f != m.f || q.fcsr != m.fcsr) && case.code.len() >= 4 {
        let i = u32::from_le_bytes(case.code[..4].try_into().unwrap());
        for (name, r) in [("1", i >> 15 & 31), ("2", i >> 20 & 31), ("3", i >> 27)] {
            s += &format!("[f{r} (rs{name}) was {:#x}] ", case.f[r as usize]);
        }
    }
    s
}
