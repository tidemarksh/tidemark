//! The Advanced SIMD data processing translated AArch64 code computes itself (`engine::vec::data`) gives what the
//! reference gives (`simd::exec`), bit for bit: random instruction words of the vector data-processing groups, each
//! that the inline form takes run both ways on random registers (the inline form under wasmtime, on the registers in
//! its memory), and every register compared after.

use tm_cpu_aarch64::arch::ArchState;
use tm_cpu_aarch64::engine::vec::data;
use tm_cpu_aarch64::fpu::Fpu;
use wasm_encoder::{
    CodeSection, ExportKind, ExportSection, Function, FunctionSection, Instruction as W, MemArg,
    MemorySection, MemoryType, Module, TypeSection,
};
use wasmtime::{Engine, Instance, Store};

/// xorshift: the same values in every run
struct Bits(u64);
impl Bits {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    /// a register's value: random bits, or one with edge values in its bytes
    fn reg(&mut self) -> u128 {
        match self.next() % 4 {
            0 => (self.next() as u128) | (self.next() as u128) << 64,
            1 => {
                let edges = [0u8, 0x80, 0x7f, 0xff, 1, 0xfe];
                let mut b = [0u8; 16];
                for x in &mut b {
                    *x = edges[(self.next() % edges.len() as u64) as usize];
                }
                u128::from_le_bytes(b)
            }
            2 => self.next() as u128 & 0xff,
            _ => u128::MAX,
        }
    }
}

fn ma(offset: u64) -> MemArg {
    MemArg {
        offset,
        align: 0,
        memory_index: 0,
    }
}

/// A module whose function `f` runs the instruction's inline form on the registers at 16 * r of its memory.
fn module(code: &[W<'static>], rd: u32) -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([], []);
    let mut functions = FunctionSection::new();
    functions.function(0);
    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: 1,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    exports.export("memory", ExportKind::Memory, 0);
    // (local 0: the scratch v128 of `data`)
    let mut f = Function::new([(1, wasm_encoder::ValType::V128)]);
    f.instruction(&W::I32Const(0));
    for w in code {
        f.instruction(w);
    }
    f.instruction(&W::V128Store(ma(16 * rd as u64)));
    f.instruction(&W::End);
    let mut c = CodeSection::new();
    c.function(&f);
    let mut m = Module::new();
    m.section(&types)
        .section(&functions)
        .section(&memories)
        .section(&exports)
        .section(&c);
    m.finish()
}

#[test]
fn inline_vector_forms_give_what_the_reference_gives() {
    let engine = Engine::default();
    let mut bits = Bits(0x9e37_79b9_7f4a_7c15);
    let mut tried = 0usize;
    let mut forms = std::collections::BTreeSet::new();
    for _ in 0..400_000 {
        // the vector data-processing space: 0 Q U 0111x ...; and now and then the scalar ADDP
        let i = if bits.next() % 64 == 0 {
            0x5ef1_b800 | (bits.next() as u32 & 0x3ff)
        } else if bits.next() % 16 == 0 {
            // the scalar Advanced SIMD space: 01 U 1111x ...
            (bits.next() as u32 & 0x20ff_ffff) | if bits.next() & 1 == 0 { 0x5e00_0000 } else { 0x5f00_0000 }
        } else {
            (bits.next() as u32 & 0x60ff_ffff) | if bits.next() & 1 == 0 { 0x0e00_0000 } else { 0x0f00_0000 }
        };
        let Some((code, rd)) = data(
            i,
            &mut |out, r| {
                out.push(W::I32Const(0));
                out.push(W::V128Load(ma(16 * r as u64)));
            },
            0,
        ) else {
            continue;
        };
        tried += 1;
        forms.insert(i & 0xbfe0_fc00);
        for _ in 0..4 {
            let mut st = ArchState::default();
            for r in 0..32 {
                st.v[r] = bits.reg();
            }
            let before = st.v;
            let mut fpu = Fpu::new(st.fpcr, st.fpsr);
            let defined = tm_cpu_aarch64::simd::exec(&mut st, &mut fpu, i);
            assert!(defined, "{i:#010x}: the reference says it is undefined, the inline form takes it");
            assert_eq!(fpu.fpsr, st.fpsr, "{i:#010x}: the reference changed FPSR");
            let wasm = module(&code, rd);
            let mut store = Store::new(&engine, ());
            let m = wasmtime::Module::new(&engine, &wasm).expect("valid module");
            let inst = Instance::new(&mut store, &m, &[]).unwrap();
            let mem = inst.get_memory(&mut store, "memory").unwrap();
            for (r, v) in before.iter().enumerate() {
                mem.write(&mut store, 16 * r, &v.to_le_bytes()).unwrap();
            }
            inst.get_typed_func::<(), ()>(&mut store, "f")
                .unwrap()
                .call(&mut store, ())
                .unwrap();
            for r in 0..32 {
                let mut b = [0u8; 16];
                mem.read(&store, 16 * r, &mut b).unwrap();
                let got = u128::from_le_bytes(b);
                assert_eq!(
                    got, st.v[r],
                    "{i:#010x}: v{r} is {got:#034x}, the reference {:#034x} (the registers before: v{rd} {:#034x})",
                    st.v[r], before[rd as usize]
                );
            }
        }
    }
    eprintln!("{tried} instruction words of {} forms", forms.len());
    assert!(tried > 1000);
}

/// FNV-1a of the bytes.
fn fnv_bytes(b: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for x in b {
        h ^= *x as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// The code's bytes as wasm encodes it.
fn encoded(code: &[W<'static>]) -> Vec<u8> {
    use wasm_encoder::Encode;
    let mut b = Vec::new();
    for w in code {
        w.encode(&mut b);
    }
    b
}

/// The code of the inline forms, for the same instruction words as above, is as pinned.
#[test]
fn inline_forms_are_unchanged() {
    let mut bits = Bits(0x9e37_79b9_7f4a_7c15);
    let mut all = Vec::new();
    for _ in 0..400_000 {
        let i = if bits.next() % 64 == 0 {
            0x5ef1_b800 | (bits.next() as u32 & 0x3ff)
        } else if bits.next() % 16 == 0 {
            (bits.next() as u32 & 0x20ff_ffff) | if bits.next() & 1 == 0 { 0x5e00_0000 } else { 0x5f00_0000 }
        } else {
            (bits.next() as u32 & 0x60ff_ffff) | if bits.next() & 1 == 0 { 0x0e00_0000 } else { 0x0f00_0000 }
        };
        if let Some((code, rd)) = data(
            i,
            &mut |out, r| {
                out.push(W::I32Const(0));
                out.push(W::V128Load(ma(16 * r as u64)));
            },
            0,
        ) {
            all.extend(i.to_le_bytes());
            all.push(rd as u8);
            all.extend(encoded(&code));
        }
    }
    let h = fnv_bytes(&all);
    eprintln!("aarch64 inline SIMD forms: {} bytes, {h:#018x}", all.len());
    assert_eq!(h, PINNED, "AArch64's inline SIMD code changed");
}
const PINNED: u64 = 0xdf52_7a10_ae06_65aa;
