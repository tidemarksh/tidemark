//! The vector instructions translated RISC-V code computes itself (`engine::vec`) give what the reference gives
//! (`vec::exec`), bit for bit: random OP-V instruction words, each that a form takes run both ways on random registers
//! under a random valid configuration and length (the form under wasmtime, on the registers in its memory), and every
//! register compared after (and vmv.x.s's result). A form must take only what the reference runs.

use tm_cpu_riscv64::arch::{ArchState, sstatus};
use tm_cpu_riscv64::engine::vec::{self, Locals, Places};
use tm_cpu_riscv64::mem::{FlatMem, NoPlatform};
use wasm_encoder::{
    CodeSection, ExportKind, ExportSection, Function, FunctionSection, Instruction as W,
    MemorySection, MemoryType, Module, TypeSection, ValType,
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
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    /// a register's value: random bits, or edge values in its bytes
    fn reg(&mut self) -> u128 {
        match self.below(3) {
            0 => {
                let edges = [0u8, 0x80, 0x7f, 0xff, 1, 0xfe];
                let mut b = [0u8; 16];
                for x in &mut b {
                    *x = edges[self.below(edges.len() as u64) as usize];
                }
                u128::from_le_bytes(b)
            }
            _ => (self.next() as u128) | (self.next() as u128) << 64,
        }
    }
}

/// The registers' place in the module's memory, and vl's.
const P: Places = Places { v: 0, vl: 512 };
/// x: the function's parameter; ctx, c, vl: i32 locals; two v128 locals
const L: Locals = Locals {
    ctx: 1,
    c: 2,
    vl: 3,
    x: 0,
    t: [4, 5],
};

/// The module: `f(x: i64) -> i64` running `code` (its i64 result, or 0), on an exported memory.
fn module(code: &[W<'static>], returns: bool) -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([ValType::I64], [ValType::I64]);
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
    exports.export("m", ExportKind::Memory, 0);
    let mut f = Function::new([(3, ValType::I32), (2, ValType::V128)]);
    f.instruction(&W::I32Const(0));
    f.instruction(&W::LocalSet(L.ctx));
    for w in code {
        f.instruction(w);
    }
    if !returns {
        f.instruction(&W::I64Const(0));
    }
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

/// A random valid configuration: (vtype, SEW log2, LMUL log2).
fn config(bits: &mut Bits) -> (u64, i32, i32) {
    loop {
        let vtype = bits.below(0x100);
        if let Some((sew, lmul)) = tm_cpu_riscv64::vec::decode_vtype(vtype) {
            return (vtype, sew, lmul);
        }
    }
}

/// A random OP-V instruction of the groups the forms take, mostly: unmasked, register groups mostly aligned.
fn instruction(bits: &mut Bits) -> u32 {
    let f6s = [
        0b000000u32,
        0b000010,
        0b000011,
        0b000100,
        0b000101,
        0b000110,
        0b000111,
        0b001001,
        0b001010,
        0b001011,
        0b010111,
        0b100101,
        0b101000,
        0b101001,
        0b010100,
        0b010000,
    ];
    let f6 = f6s[bits.below(f6s.len() as u64) as usize];
    let f3 = [0u32, 2, 3, 4, 6][bits.below(5) as usize];
    let reg = |bits: &mut Bits| -> u32 {
        if bits.below(3) == 0 {
            bits.below(32) as u32
        } else {
            8 * bits.below(4) as u32
        }
    };
    let (vd, mut vs1, mut vs2) = (reg(bits), reg(bits), reg(bits));
    // (vid.v, vmv.x.s, vmv.s.x, vmv.v.*: their fixed fields, often)
    if bits.below(2) == 0 {
        match f6 {
            0b010100 => (vs1, vs2) = (0b10001, 0),
            0b010000 if f3 == 2 => vs1 = 0,
            0b010000 | 0b010111 => vs2 = 0,
            _ => {}
        }
    }
    let vm = (bits.below(8) != 0) as u32;
    f6 << 26 | vm << 25 | vs2 << 20 | vs1 << 15 | f3 << 12 | vd << 7 | 0x57
}

#[test]
fn inline_vector_forms_give_what_the_reference_gives() {
    let engine = Engine::default();
    let mut bits = Bits(0x9e37_79b9_7f4a_7c15);
    let mut taken = 0;
    for _ in 0..40_000 {
        let i = instruction(&mut bits);
        let (vtype, sew, lmul) = config(&mut bits);
        let max = tm_cpu_riscv64::vec::vlmax(sew, lmul);
        let vl = if bits.below(3) == 0 {
            max
        } else {
            bits.below(max + 1)
        };
        let (code, returns, rd) = if let Some((c, r)) = vec::to_x(i, sew, P, L) {
            (c, true, Some(r))
        } else if let Some(c) = vec::from_x(i, sew, P, L) {
            (c, false, None)
        } else if let Some(c) = vec::arith(i, sew, lmul, P, L) {
            (c, false, None)
        } else {
            continue;
        };
        taken += 1;
        let regs: Vec<u128> = (0..32).map(|_| bits.reg()).collect();
        let x = bits.next();
        // the reference
        let mut st = ArchState::default();
        st.csr.sstatus = sstatus::VS | sstatus::FS;
        st.v.copy_from_slice(&regs);
        st.vtype = vtype;
        st.vl = vl;
        st.x[((i >> 15) & 31) as usize] = x;
        let rs1 = ((i >> 15) & 31) as usize;
        if rs1 == 0 {
            st.x[0] = 0;
        }
        let x = st.x[rs1];
        let mut mem = FlatMem {
            base: 0,
            bytes: vec![0; 16],
            platform: NoPlatform,
        };
        let r = tm_cpu_riscv64::vec::exec(&mut st, &mut mem, i);
        assert_eq!(
            r,
            tm_cpu_riscv64::sys::Sys::Next,
            "{i:#010x} (vtype {vtype:#x}, vl {vl}): the form takes what the reference does not run"
        );
        // the form
        let wasm = module(&code, returns);
        let mut store = Store::new(&engine, ());
        let m = wasmtime::Module::new(&engine, &wasm).unwrap_or_else(|e| panic!("{i:#010x}: {e}"));
        let inst = Instance::new(&mut store, &m, &[]).unwrap();
        let memory = inst.get_memory(&mut store, "m").unwrap();
        let mut bytes = vec![0u8; 520];
        for (r, v) in regs.iter().enumerate() {
            bytes[16 * r..16 * r + 16].copy_from_slice(&v.to_le_bytes());
        }
        bytes[512..520].copy_from_slice(&vl.to_le_bytes());
        memory.write(&mut store, 0, &bytes).unwrap();
        let f = inst.get_typed_func::<i64, i64>(&mut store, "f").unwrap();
        let got = f.call(&mut store, x as i64).unwrap();
        memory.read(&store, 0, &mut bytes).unwrap();
        for r in 0..32 {
            let v = u128::from_le_bytes(bytes[16 * r..16 * r + 16].try_into().unwrap());
            assert_eq!(
                v, st.v[r],
                "{i:#010x} (vtype {vtype:#x}, vl {vl}, x {x:#x}): v{r} inline {v:#034x}, reference {:#034x} (was {:#034x})",
                st.v[r], regs[r]
            );
        }
        if let Some(rd) = rd
            && rd != 0
        {
            assert_eq!(got as u64, st.x[rd as usize], "{i:#010x}: vmv.x.s");
        }
    }
    eprintln!("{taken} instructions taken by the forms");
    assert!(taken > 5_000, "only {taken} taken");
}
