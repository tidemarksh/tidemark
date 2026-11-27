//! tm-cpu-aarch64's step compared with QEMU's AArch64 (user mode, an Armv8.0 core: `-cpu cortex-a35`) on random
//! instructions at EL0.
//!
//! The harness (tests/qemu/probe.c, probe.S) is built with clang and rust-lld and run under qemu-aarch64-static;
//! each case is a few instructions with random registers and a random data page. The model runs the same
//! instructions from the same state; registers, flags, the stack pointer, the data page and the signal (for an
//! exception) must agree.
//!
//! Not run by default (it needs those tools): `cargo test -p tm-cpu-aarch64 --test qemu -- --ignored`.
//! `TM_A64_CASES` sets the number of cases (default 20000), `TM_A64_SEED` the seed.
#![allow(clippy::field_reassign_with_default)]

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use tm_cpu_aarch64::arch::ArchState;
use tm_cpu_aarch64::exc::{Fault, FaultKind, ec};
use tm_cpu_aarch64::mem::{Memory, NoPlatform, Priv};
use tm_cpu_aarch64::mmu::untag;
use tm_cpu_aarch64::platform::Platform;
use tm_cpu_aarch64::step::{Step, step};

const CODE: u64 = 0x7000_0000;
const DATA: u64 = 0x7100_0000;
const PAGE: usize = 4096;
const IN_BYTES: usize = 840;
const OUT_BYTES: usize = 832 + PAGE;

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
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("a64-probe");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/qemu");
    let clang = which("clang").ok_or("clang not found")?;
    let lld = find_rust_lld().ok_or("rust-lld not found")?;
    let run = |c: &mut Command| -> Result<(), String> {
        let o = c.output().map_err(|e| e.to_string())?;
        if o.status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&o.stderr).into_owned())
        }
    };
    let flags = [
        "--target=aarch64-linux-gnu",
        "-O2",
        "-ffreestanding",
        "-nostdlib",
        "-fno-builtin",
        "-fno-stack-protector",
        "-fno-pic",
        "-c",
    ];
    run(Command::new(&clang)
        .args(flags)
        .arg("-o")
        .arg(dir.join("probe.o"))
        .arg(src.join("probe.c")))?;
    run(Command::new(&clang)
        .args(flags)
        .arg("-o")
        .arg(dir.join("probe_s.o"))
        .arg(src.join("probe.S")))?;
    let exe = dir.join("probe");
    run(Command::new(&lld)
        .args(["-flavor", "gnu", "-static", "-o"])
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
    x: [u64; 31],
    sp: u64,
    nzcv: u64,
    fpcr: u64,
    fpsr: u64,
    v: [u64; 64],
    seed: u64,
    insn: Vec<u32>,
}

impl Case {
    fn bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(IN_BYTES);
        for x in self.x {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for x in [self.sp, self.nzcv, self.fpcr, self.fpsr] {
            b.extend_from_slice(&x.to_le_bytes());
        }
        for x in self.v {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b.extend_from_slice(&self.seed.to_le_bytes());
        b.extend_from_slice(&(self.insn.len() as u32).to_le_bytes());
        b.extend_from_slice(&0u32.to_le_bytes());
        for k in 0..8 {
            b.extend_from_slice(&self.insn.get(k).copied().unwrap_or(0).to_le_bytes());
        }
        assert_eq!(b.len(), IN_BYTES);
        b
    }
}

/// What a case did.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Outcome {
    x: [u64; 31],
    nzcv: u64,
    sp: u64,
    fpcr: u64,
    fpsr: u64,
    v: [u64; 64],
    /// the signal (0: none) and its address
    sig: u64,
    addr: u64,
    data: Vec<u8>,
}

fn parse(o: &[u8]) -> Outcome {
    let q = |k: usize| u64::from_le_bytes(o[k * 8..k * 8 + 8].try_into().unwrap());
    let mut x = [0; 31];
    for (k, r) in x.iter_mut().enumerate() {
        *r = q(k);
    }
    let mut v = [0; 64];
    for (k, r) in v.iter_mut().enumerate() {
        *r = q(36 + k);
    }
    Outcome {
        x,
        nzcv: q(31),
        sp: q(32),
        fpcr: q(33),
        fpsr: q(34),
        v,
        sig: q(100),
        addr: q(101),
        data: o[832..832 + PAGE].to_vec(),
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
        st: &ArchState,
        va: u64,
        len: usize,
        write: bool,
        fetch: bool,
    ) -> Result<(bool, usize), Fault> {
        let a = if fetch { va } else { untag(st, va) };
        let mut fault_at = va;
        for (base, is_data) in [(CODE, false), (DATA, true)] {
            if a >= base && a < base + PAGE as u64 {
                if a.checked_add(len as u64)
                    .is_some_and(|end| end <= base + PAGE as u64)
                {
                    return Ok((is_data, (a - base) as usize));
                }
                // an access that crosses into the next (absent) page faults at that page, as the walk reports it
                fault_at = va.wrapping_add(base + PAGE as u64 - a);
            }
        }
        Err(Fault {
            kind: FaultKind::Translation(3),
            va: fault_at,
            write,
            fetch,
        })
    }
}

impl Memory for TestMem {
    fn read(&mut self, st: &ArchState, va: u64, out: &mut [u8], _p: Priv) -> Result<(), Fault> {
        let (d, o) = self.locate(st, va, out.len(), false, false)?;
        let m = if d { &self.data } else { &self.code };
        out.copy_from_slice(&m[o..o + out.len()]);
        Ok(())
    }
    fn write(&mut self, st: &ArchState, va: u64, data: &[u8], _p: Priv) -> Result<(), Fault> {
        let (d, o) = self.locate(st, va, data.len(), true, false)?;
        let m = if d { &mut self.data } else { &mut self.code };
        m[o..o + data.len()].copy_from_slice(data);
        Ok(())
    }
    fn fetch(&mut self, st: &ArchState, va: u64) -> Result<u32, Fault> {
        let (d, o) = self.locate(st, va, 4, false, true)?;
        let m = if d { &self.data } else { &self.code };
        Ok(u32::from_le_bytes(m[o..o + 4].try_into().unwrap()))
    }
    fn platform(&mut self) -> &mut dyn Platform {
        &mut self.platform
    }
}

/// The signal Linux sends for the exception the model took (ESR_EL1), and the address it reports.
fn signal_of(st: &ArchState) -> (u64, Option<u64>) {
    let esr = st.sys.esr_el1;
    let class = (esr >> 26) as u32 & 0x3f;
    let far = untag(st, st.sys.far_el1);
    match class {
        ec::UNKNOWN => (4, None),
        ec::BRK64 => (5, None),
        ec::DABT_LOWER => {
            if esr & 0x3f == 0b100001 {
                (7, Some(far))
            } else {
                (11, Some(far))
            }
        }
        ec::IABT_LOWER => (11, Some(far)),
        ec::SP_ALIGN => (7, None),
        ec::PC_ALIGN => (7, Some(far)),
        c => (1000 + c as u64, None),
    }
}

/// The model on the case: Err for something it does not have.
fn model(case: &Case, prologue: usize, code: &[u8]) -> Result<Outcome, String> {
    let mut st = ArchState::default();
    st.x = case.x;
    st.sp_el0 = case.sp;
    st.pstate.el = 0;
    st.pstate.spsel = false;
    st.pstate.daif = 0;
    st.pstate.nzcv = case.nzcv as u32;
    st.fpcr = case.fpcr as u32;
    st.fpsr = case.fpsr as u32;
    for k in 0..32 {
        st.v[k] = case.v[2 * k] as u128 | (case.v[2 * k + 1] as u128) << 64;
    }
    // as Linux sets them for EL0: UCI, UCT, DZE; floating point enabled; top-byte-ignore for EL0's range. Linux
    // also sets SA0 (SP alignment checks), which QEMU does not implement: left clear here.
    st.sys.sctlr_el1 |= (1 << 26) | (1 << 15) | (1 << 14);
    st.sys.cpacr_el1 = 3 << 20;
    st.sys.tcr_el1 = 1 << 37;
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
    let start = CODE + 8 + prologue as u64;
    let stub = start + 4 * case.insn.len() as u64;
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
        if st.pstate.el == 1 {
            let (sig, addr) = signal_of(&st);
            return Ok(Outcome {
                x: [0; 31],
                nzcv: 0,
                sp: 0,
                fpcr: 0,
                fpsr: 0,
                v: [0; 64],
                sig,
                addr: addr.unwrap_or(0),
                data: Vec::new(),
            });
        }
    }
    if st.pc != stub {
        return Err(format!("did not reach the stub (pc {:#x})", st.pc));
    }
    let mut v = [0u64; 64];
    for k in 0..32 {
        v[2 * k] = st.v[k] as u64;
        v[2 * k + 1] = (st.v[k] >> 64) as u64;
    }
    Ok(Outcome {
        x: st.x,
        nzcv: st.pstate.nzcv as u64,
        sp: st.sp_el0,
        fpcr: st.fpcr as u64,
        fpsr: st.fpsr as u64,
        v,
        sig: 0,
        addr: 0,
        data: mem.data,
    })
}

/// The instruction classes the cases draw from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Class {
    DpImm,
    DpReg,
    LoadStore,
    Branch,
    FpSimd,
    FpSimdLoadStore,
}

/// The cryptographic extension's encodings (AES, SHA, PMULL of doublewords): the Cortex-A35 has them, the model's
/// processor does not.
fn crypto(i: u32) -> bool {
    let aes = i >> 24 == 0b0100_1110 && (i >> 17) & 0x1f == 0b10100 && (i >> 10) & 3 == 0b10;
    let sha3 =
        i >> 24 == 0b0101_1110 && (i >> 21) & 1 == 0 && (i >> 15) & 1 == 0 && (i >> 10) & 3 == 0;
    let sha2 = i >> 24 == 0b0101_1110 && (i >> 17) & 0x1f == 0b10100 && (i >> 10) & 3 == 0b10;
    let pmull64 = (i >> 24) & 0x9f == 0b0000_1110
        && (i >> 21) & 1 == 1
        && (i >> 22) & 3 == 3
        && (i >> 12) & 0xf == 0b1110
        && (i >> 10) & 3 == 0;
    aes || sha3 || sha2 || pmull64
}

/// A floating-point value of `bits` bits worth testing: special values often, else random.
fn fp_value(rng: &mut Rng, bits: u32) -> u64 {
    let (sign, expm, frac) = match bits {
        32 => (1u64 << 31, 0xffu64 << 23, (1u64 << 23) - 1),
        _ => (1u64 << 63, 0x7ffu64 << 52, (1u64 << 52) - 1),
    };
    let s = if rng.below(2) == 0 { 0 } else { sign };
    match rng.below(12) {
        0 => s,
        1 => s | expm,
        2 => s | expm | ((frac >> 1) + 1 + rng.below(frac >> 2)),
        3 => s | expm | (1 + rng.below(frac >> 2)),
        4 => s | (1 + rng.below(frac)),
        5 => s | (expm >> 1) & expm,
        6 => s | (rng.next() & frac) | (1u64 << (frac.count_ones())),
        _ => rng.next() & if bits == 32 { 0xffff_ffff } else { u64::MAX },
    }
}

fn gen_case(rng: &mut Rng, class: Class) -> Case {
    let mut x = [0u64; 31];
    for r in x.iter_mut() {
        *r = match rng.below(10) {
            0..=3 => DATA + rng.below(PAGE as u64),
            4..=5 => DATA + (rng.below(PAGE as u64 / 16) * 16),
            6..=7 => rng.below(256),
            _ => rng.next(),
        };
    }
    let sp = if rng.below(10) == 0 {
        DATA + 0x800 + rng.below(16)
    } else {
        DATA + 0x800
    };
    let mut r = rng.next() as u32;
    let insn = match class {
        Class::DpImm => vec![(r & !(0b111 << 26)) | (0b100 << 26)],
        Class::DpReg => {
            // (CRC32, an optional Armv8.0 extension the model does not have and the Cortex-A35 does: skipped)
            loop {
                let i = (r & !(0b111 << 25)) | (0b101 << 25);
                let crc = i >> 21 & 0xff == 0b1101_0110 && (i >> 13 & 0x7) == 0b010;
                if !crc {
                    break vec![i];
                }
                r = rng.next() as u32;
            }
        }
        Class::LoadStore => vec![(r & !(1 << 26) & !(1 << 25)) | (1 << 27)],
        Class::FpSimd => loop {
            let i = (r & !(0b111 << 25)) | (0b111 << 25);
            if !crypto(i) {
                break vec![i];
            }
            r = rng.next() as u32;
        },
        Class::FpSimdLoadStore => vec![(r & !(1 << 25)) | (1 << 27) | (1 << 26)],
        Class::Branch => {
            // a branch that, taken, skips the next instruction (MOVZ X0, #0x1234)
            let rt = rng.below(31) as u32;
            let skip = 2u32;
            let b = match rng.below(7) {
                0 => 0x1400_0000 | skip,
                1 => 0x9400_0000 | skip,
                2 => 0x5400_0000 | (skip << 5) | rng.below(16) as u32,
                3 => 0x3400_0000 | (rng.below(4) as u32) << 30 & 0x8000_0000 | (skip << 5) | rt,
                4 => 0x3500_0000 | (rng.below(2) as u32) << 31 | (skip << 5) | rt,
                5 => {
                    let b = rng.below(64) as u32;
                    0x3600_0000
                        | ((b >> 5) << 31)
                        | ((b & 31) << 19)
                        | (skip << 5)
                        | rt
                        | (rng.below(2) as u32) << 24
                }
                _ => {
                    // BR, BLR, RET to the stub: through a register set to it
                    let n = 1 + rng.below(29) as u32;
                    let op = [0xd61f_0000u32, 0xd63f_0000, 0xd65f_0000][rng.below(3) as usize];
                    x[n as usize] = u64::MAX; // replaced by the stub's address below
                    op | (n << 5)
                }
            };
            vec![b, 0xd282_4680]
        }
    };
    let mut v = [0u64; 64];
    for e in v.iter_mut() {
        *e = match rng.below(3) {
            0 => rng.next(),
            1 => fp_value(rng, 64),
            _ => fp_value(rng, 32) | fp_value(rng, 32) << 32,
        };
    }
    let fp = matches!(class, Class::FpSimd | Class::FpSimdLoadStore);
    // FPCR: the rounding mode, flush-to-zero, default NaN; FPSR: clear, or with some flags
    let fpcr = if fp && rng.below(2) == 0 {
        (rng.below(4) << 22) | (rng.below(2) << 24) | (rng.below(2) << 25)
    } else {
        0
    };
    let fpsr = if fp && rng.below(4) == 0 {
        rng.next() & 0xf800_009f
    } else {
        0
    };
    Case {
        x,
        sp,
        nzcv: rng.below(16) << 28,
        fpcr,
        fpsr,
        v,
        seed: rng.next(),
        insn,
    }
}

#[test]
#[ignore = "needs clang, rust-lld and qemu-aarch64-static"]
fn step_matches_qemu() {
    let probe = build_probe().expect("building the harness");
    let qemu = which("qemu-aarch64-static")
        .or_else(|| which("qemu-aarch64"))
        .expect("qemu-aarch64-static not found");
    let cases: usize = std::env::var("TM_A64_CASES")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(20000);
    let seed: u64 = std::env::var("TM_A64_SEED")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(0x5eed_1234_abcd);
    let mut child = Command::new(qemu)
        .args(["-cpu", "cortex-a35"])
        .arg(&probe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("starting qemu");
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = child.stdout.take().unwrap();
    // the fixed code: the prologue's and stub's lengths and bytes
    let mut ask = Case {
        x: [0; 31],
        sp: 0,
        nzcv: 0,
        fpcr: 0,
        fpsr: 0,
        v: [0; 64],
        seed: 0,
        insn: Vec::new(),
    }
    .bytes();
    ask[IN_BYTES - 32 - 8..IN_BYTES - 32 - 4].copy_from_slice(&u32::MAX.to_le_bytes());
    stdin.write_all(&ask).unwrap();
    let mut lens = [0u8; 16];
    stdout.read_exact(&mut lens).unwrap();
    let plen = u64::from_le_bytes(lens[..8].try_into().unwrap()) as usize;
    let slen = u64::from_le_bytes(lens[8..].try_into().unwrap()) as usize;
    let mut prologue = vec![0u8; plen];
    let mut stub = vec![0u8; slen];
    stdout.read_exact(&mut prologue).unwrap();
    stdout.read_exact(&mut stub).unwrap();

    let mut rng = Rng(seed | 1);
    let classes: Vec<Class> = match std::env::var("TM_A64_CLASSES").ok().as_deref() {
        Some("fp") => vec![Class::FpSimd, Class::FpSimdLoadStore],
        Some("int") => vec![Class::DpImm, Class::DpReg, Class::LoadStore, Class::Branch],
        _ => vec![
            Class::DpImm,
            Class::DpReg,
            Class::LoadStore,
            Class::Branch,
            Class::FpSimd,
            Class::FpSimdLoadStore,
        ],
    };
    let all: Vec<(Class, Case)> = (0..cases)
        .map(|k| {
            let class = classes[k % classes.len()];
            let mut c = gen_case(&mut rng, class);
            let stub_at = CODE + 8 + plen as u64 + 4 * c.insn.len() as u64;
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
    let mut per_class = std::collections::BTreeMap::<Class, (usize, usize)>::new();
    let mut buf = vec![0u8; OUT_BYTES];
    for (class, case) in &all {
        stdout.read_exact(&mut buf).expect("reading the harness");
        let q = parse(&buf);
        let mut code = vec![0u8; PAGE];
        code[..8].copy_from_slice(&case.x[30].to_le_bytes());
        code[8..8 + plen].copy_from_slice(&prologue);
        let at = 8 + plen;
        for (k, i) in case.insn.iter().enumerate() {
            code[at + 4 * k..at + 4 * k + 4].copy_from_slice(&i.to_le_bytes());
        }
        let s = at + 4 * case.insn.len();
        code[s..s + slen].copy_from_slice(&stub);
        let e = per_class.entry(*class).or_default();
        e.0 += 1;
        match model(case, plen, &code) {
            Err(what) => {
                *unsupported
                    .entry(what.chars().take(60).collect())
                    .or_default() += 1;
            }
            Ok(m) => {
                // (QEMU reports address 0 for a fault far outside the user address space. And a store exclusive
                // whose monitor check fails does no access in QEMU, so no alignment fault, where the architecture
                // checks alignment first: accepted when QEMU's status register says it failed.)
                let insn = case.insn[0];
                let stxr = insn >> 24 & 0x3f == 0b001000 && insn >> 22 & 3 == 0;
                let rs = (insn >> 16 & 31) as usize;
                if stxr && q.sig == 0 && m.sig == 7 && (rs == 31 || q.x[rs] == 1) {
                    continue;
                }
                let same = if q.sig != 0 || m.sig != 0 {
                    q.sig == m.sig
                        && (m.addr == 0 || q.addr == m.addr || (q.addr == 0 && m.addr >= 1 << 47))
                } else {
                    m == q
                };
                if !same {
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
    eprintln!("cases by class (run, mismatched): {per_class:?}");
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
    let mut s = format!("insn {:08x?}: ", case.insn);
    if q.sig != 0 || m.sig != 0 {
        return s + &format!(
            "qemu signal {} at {:#x}, model {} at {:#x}",
            q.sig, q.addr, m.sig, m.addr
        );
    }
    for k in 0..31 {
        if q.x[k] != m.x[k] {
            s += &format!(
                "x{k}: qemu {:#x} model {:#x} (was {:#x}); ",
                q.x[k], m.x[k], case.x[k]
            );
        }
    }
    if q.nzcv != m.nzcv {
        s += &format!(
            "nzcv: qemu {:#x} model {:#x} (was {:#x}); ",
            q.nzcv, m.nzcv, case.nzcv
        );
    }
    if q.sp != m.sp {
        s += &format!("sp: qemu {:#x} model {:#x}; ", q.sp, m.sp);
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
    if q.v != m.v {
        for k in 0..32 {
            if (q.v[2 * k], q.v[2 * k + 1]) != (m.v[2 * k], m.v[2 * k + 1]) {
                s += &format!(
                    "v{k}: qemu {:016x}{:016x} model {:016x}{:016x}; ",
                    q.v[2 * k + 1],
                    q.v[2 * k],
                    m.v[2 * k + 1],
                    m.v[2 * k]
                );
            }
        }
    }
    if (q.v != m.v || q.fpsr != m.fpsr) && case.insn[0] >> 25 & 7 == 7 {
        let i = case.insn[0];
        for (name, r) in [("n", i >> 5 & 31), ("m", i >> 16 & 31), ("a", i >> 10 & 31)] {
            let r = r as usize;
            s += &format!(
                "[v{r} ({name}) was {:016x}{:016x}] ",
                case.v[2 * r + 1],
                case.v[2 * r]
            );
        }
        s += &format!("[fpcr {:#x} fpsr {:#x}] ", case.fpcr, case.fpsr);
    }
    if (q.fpcr, q.fpsr) != (m.fpcr, m.fpsr) {
        s += &format!(
            "fpcr/fpsr: qemu {:#x}/{:#x} model {:#x}/{:#x}; ",
            q.fpcr, q.fpsr, m.fpcr, m.fpsr
        );
    }
    s
}
