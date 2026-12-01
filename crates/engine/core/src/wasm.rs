//! The wasm of a unit that does not depend on the instruction set: the module around the unit's one function (its
//! imports: the engine's memory, the guest's memory, the table of units, the vCPU's block, the runtime functions),
//! the head and the tail of the
//! function (whether it may run now, the depth of nesting, what it leaves in the context block), and the inline
//! lookup of the table of remembered translations. Each instruction set's emitter writes the body between them.

use wasm_encoder::{
    BlockType, CodeSection, EntityType, ExportKind, ExportSection, Function, FunctionSection,
    ImportSection, Instruction as W, MemArg, MemoryType, Module, RefType, TableType, TypeSection,
    ValType,
};

use crate::layout::{TLB_ENTRY_SHIFT, TLB_SIZE};

/// Deepest nesting of unit calls: beyond it a call goes through the dispatcher (which starts again at depth 0).
pub const MAX_DEPTH: i32 = 200;

/// An access to the engine's memory (memory 0, 32-bit: the vCPU's block and tables).
pub fn ma(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        memory_index: 0,
    }
}

/// An access to the guest's memory (memory 1, 64-bit: the store of guest RAM; its addresses are i64).
pub fn ga(offset: u64, align: u32) -> MemArg {
    MemArg {
        offset,
        align,
        memory_index: 1,
    }
}

/// The most pages the guest's memory may have (16 GiB: V8's limit for a 64-bit memory).
pub const GUEST_MAX_PAGES: u64 = 1 << 18;

/// Where instructions are written: an emitter's code.
pub trait Sink {
    fn e(&mut self, i: W);
    /// The offset in the body the next instruction will have (for branch hints).
    fn at(&self) -> u32;
    /// A branch hint for the `if` about to be written at the current offset (1: likely taken, 0: not).
    fn hint(&mut self, likely: u32);
}

/// The high 64 bits of the 128-bit product of the i64 locals `a` and `b`, pushed: from four 32 x 32 products (in the
/// i64 temporaries `t` and `u`), less `y` where `x` is negative for each pair of `signed` (a signed by signed product:
/// both pairs; signed by unsigned: one). (Here rather than by a runtime call: a division by a constant compiles to a
/// high half, about 490,000 of them a second in a bash loop.)
pub fn mul_high(s: &mut impl Sink, a: u32, b: u32, [t, u]: [u32; 2], signed: &[(u32, u32)]) {
    let lo = |s: &mut dyn FnMut(W<'static>), l: u32| {
        s(W::LocalGet(l));
        s(W::I64Const(0xffff_ffff));
        s(W::I64And);
    };
    let hi = |s: &mut dyn FnMut(W<'static>), l: u32| {
        s(W::LocalGet(l));
        s(W::I64Const(32));
        s(W::I64ShrU);
    };
    let e = &mut |w: W<'static>| s.e(w);
    lo(e, a);
    lo(e, b);
    e(W::I64Mul);
    e(W::LocalSet(t));
    hi(e, a);
    lo(e, b);
    e(W::I64Mul);
    hi(e, t);
    e(W::I64Add);
    e(W::LocalSet(u));
    lo(e, a);
    hi(e, b);
    e(W::I64Mul);
    lo(e, u);
    e(W::I64Add);
    e(W::LocalSet(t));
    hi(e, a);
    hi(e, b);
    e(W::I64Mul);
    hi(e, u);
    e(W::I64Add);
    hi(e, t);
    e(W::I64Add);
    for &(x, y) in signed {
        e(W::LocalGet(x));
        e(W::I64Const(63));
        e(W::I64ShrS);
        e(W::LocalGet(y));
        e(W::I64And);
        e(W::I64Sub);
    }
}

/// Which part of a 128-bit carry-less product [`carryless`] gives: its low 64 bits, its high 64 bits, or bits 126..63
/// (RISC-V's CLMUL, CLMULH, CLMULR).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Carryless {
    Low,
    High,
    Reversed,
}

/// The carry-less product of the i64 locals `a` and `b` (the part `part`), pushed: a loop over `b`'s 64 bits, `a`
/// shifted by each that is set, gathered by exclusive or (in the i64 temporaries `r` and `k`).
pub fn carryless(s: &mut impl Sink, a: u32, b: u32, [r, k]: [u32; 2], part: Carryless) {
    use wasm_encoder::BlockType;
    s.e(W::I64Const(0));
    s.e(W::LocalSet(r));
    s.e(W::I64Const(0));
    s.e(W::LocalSet(k));
    s.e(W::Loop(BlockType::Empty));
    s.e(W::LocalGet(r));
    // a's part shifted by k: a << k; for the high half a >> (64 - k), as (a >> 1) >> (63 - k) (0 for k = 0); for
    // bits 126..63, a >> (63 - k)
    s.e(W::LocalGet(a));
    match part {
        Carryless::Low => {
            s.e(W::LocalGet(k));
            s.e(W::I64Shl);
        }
        Carryless::High | Carryless::Reversed => {
            if part == Carryless::High {
                s.e(W::I64Const(1));
                s.e(W::I64ShrU);
            }
            s.e(W::I64Const(63));
            s.e(W::LocalGet(k));
            s.e(W::I64Sub);
            s.e(W::I64ShrU);
        }
    }
    // where bit k of b is set: 0 - ((b >> k) & 1), all ones or none
    s.e(W::I64Const(0));
    s.e(W::LocalGet(b));
    s.e(W::LocalGet(k));
    s.e(W::I64ShrU);
    s.e(W::I64Const(1));
    s.e(W::I64And);
    s.e(W::I64Sub);
    s.e(W::I64And);
    s.e(W::I64Xor);
    s.e(W::LocalSet(r));
    s.e(W::LocalGet(k));
    s.e(W::I64Const(1));
    s.e(W::I64Add);
    s.e(W::LocalTee(k));
    s.e(W::I64Const(64));
    s.e(W::I64LtU);
    s.e(W::BrIf(0));
    s.e(W::End);
    s.e(W::LocalGet(r));
}

/// The inline lookup of the table of remembered translations, in two steps around the caller's pushes of the
/// address: after the address is pushed, [`tlb_last_page`] leaves the page of the access's last byte; after the
/// address is pushed again, [`tlb_slot`] finds the entry (its offset to local `e`) and compares, leaving whether the
/// access is covered (`write`: by a translation that allows writing). The entry's page must equal the last byte's:
/// an access that crosses into the next page never hits.
pub fn tlb_last_page(s: &mut impl Sink, size: u32) {
    if size > 1 {
        s.e(W::I64Const(size as i64 - 1));
        s.e(W::I64Add);
    }
    s.e(W::I64Const(!0xfff));
    s.e(W::I64And);
}

pub fn tlb_slot(s: &mut impl Sink, ctx_local: u32, e: u32, table: u64, write: bool) {
    s.e(W::I64Const(12 - TLB_ENTRY_SHIFT as i64));
    s.e(W::I64ShrU);
    s.e(W::I32WrapI64);
    s.e(W::I32Const(((TLB_SIZE as i32) - 1) << TLB_ENTRY_SHIFT));
    s.e(W::I32And);
    s.e(W::LocalGet(ctx_local));
    s.e(W::I32Add);
    s.e(W::LocalTee(e));
    s.e(W::I64Load(ma(table + if write { 8 } else { 0 }, 3)));
    s.e(W::I64Eq);
}

/// After the address is pushed: its offset in the guest's memory (for an access with `ga`), for the entry in local
/// `e`.
pub fn tlb_address(s: &mut impl Sink, e: u32, table: u64, guest64: bool) {
    s.e(W::LocalGet(e));
    s.e(W::I64Load(ma(table + 16, 3)));
    s.e(W::I64Add);
    guest_address(s, guest64);
}

/// The memories a module of translated code imports: whether they are shared, and whether the guest's memory is
/// 64-bit (a machine of more than 4 GiB of guest memory) or 32-bit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Memories {
    pub shared: bool,
    pub guest64: bool,
}

impl Memories {
    /// The guest's memory (memory 1), as a module imports it.
    pub fn guest(self) -> MemoryType {
        MemoryType {
            minimum: 1,
            maximum: match (self.shared, self.guest64) {
                (false, _) => None,
                (true, true) => Some(GUEST_MAX_PAGES),
                (true, false) => Some(65536),
            },
            memory64: self.guest64,
            shared: self.shared,
            page_size_log2: None,
        }
    }
}

/// After an address in the guest's memory is pushed (an i64): its form for a load or a store there (an i32 when the
/// guest's memory is 32-bit).
pub fn guest_address(s: &mut impl Sink, guest64: bool) {
    if !guest64 {
        s.e(W::I32WrapI64);
    }
}

pub fn memories_and_table(imports: &mut ImportSection, m: Memories) {
    imports.import(
        "env",
        "memory",
        EntityType::Memory(MemoryType {
            minimum: 1,
            maximum: if m.shared { Some(65536) } else { None },
            memory64: false,
            shared: m.shared,
            page_size_log2: None,
        }),
    );
    // the guest's memory (memory 1): the store of guest RAM
    imports.import("env", "guest", EntityType::Memory(m.guest()));
    imports.import(
        "env",
        "table",
        EntityType::Table(TableType {
            element_type: RefType::FUNCREF,
            minimum: 1,
            maximum: None,
            table64: false,
            shared: false,
        }),
    );
    // where the block of the vCPU that runs this instance is
    imports.import(
        "env",
        "ctx",
        EntityType::Global(wasm_encoder::GlobalType {
            val_type: ValType::I32,
            mutable: false,
            shared: false,
        }),
    );
}

/// The module of some units' functions (made by `flow::assemble`): function `k` is exported as `f<k>: () -> i32`
/// (the status). They import the two memories, the table of units, the vCPU's block (a global) and the runtime
/// functions `imports` (module "rt": name, parameters, results); the types of the glue functions they call follow
/// (`glue_type` of each kind, up to the largest a function calls). (One module costs the host a fixed time to make,
/// whatever is in it: measured 2026-11-17, about 124 microseconds a module besides 3.8 microseconds per KiB.)
pub fn units_module(
    fns: &[&crate::flow::Emitted],
    imports: &[(&str, &[ValType], &[ValType])],
    glue_type: &dyn Fn(u32) -> (Vec<ValType>, Vec<ValType>),
    m: Memories,
) -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    // the runtime functions' (types 1..)
    for (_, p, r) in imports {
        types.ty().function(p.iter().copied(), r.iter().copied());
    }
    // the types of the glue functions the functions call, by kind (the bodies, which name each kind's type as the
    // first glue type plus the kind, are renumbered below). (2026-12-01: every kind up to the largest one called was
    // declared, some 30 types in most modules.)
    let mut kinds: Vec<u32> = fns.iter().flat_map(|f| f.glue.iter().copied()).collect();
    kinds.sort_unstable();
    kinds.dedup();
    for &k in &kinds {
        let (p, r) = glue_type(k);
        types.ty().function(p, r);
    }
    let first_glue = 1 + imports.len() as u32;
    let mut section = ImportSection::new();
    memories_and_table(&mut section, m);
    for (k, (name, _, _)) in imports.iter().enumerate() {
        section.import("rt", name, EntityType::Function(1 + k as u32));
    }
    let own = imports.len() as u32;
    let mut functions = FunctionSection::new();
    let mut exports = ExportSection::new();
    let mut hints = wasm_encoder::BranchHints::new();
    let mut code = CodeSection::new();
    let mut fnames = wasm_encoder::NameMap::new();
    for (k, f) in fns.iter().enumerate() {
        let index = own + k as u32;
        functions.function(0);
        exports.export(&format!("f{k}"), ExportKind::Func, index);
        hints.function_hints(
            index,
            f.hints.iter().map(|&(at, v)| wasm_encoder::BranchHint {
                branch_func_offset: at,
                branch_hint_value: v as u32,
            }),
        );
        if f.glue_at.is_empty() {
            code.raw(&f.body);
        } else {
            let mut body = f.body.clone();
            for &(at, k) in &f.glue_at {
                let rank = kinds.binary_search(&k).expect("a kind the module declares") as u32;
                // (the byte names the kind's type as emitted: anything else would call another function's type)
                assert_eq!(
                    body[at as usize] as u32,
                    first_glue + k,
                    "a glue call's type in a unit's body"
                );
                body[at as usize] = (first_glue + rank) as u8;
            }
            code.raw(&body);
        }
        fnames.append(index, &f.name);
    }
    let mut m = Module::new();
    m.section(&types)
        .section(&section)
        .section(&functions)
        .section(&exports)
        .section(&hints)
        .section(&code);
    let mut names = wasm_encoder::NameSection::new();
    names.functions(&fnames);
    m.section(&names);
    m.finish()
}

/// The module of the function the dispatcher enters translated code through (`f: () -> i32`, put at
/// `layout::GLUE_BASE`): it calls the unit whose table index is in the context block's `ENTER` word and returns its
/// status; if something is thrown out of it (a glue function's: the context block is then as the thrower left it), it
/// returns `EXITED`.
pub fn enter_module(m: Memories) -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    let mut section = ImportSection::new();
    memories_and_table(&mut section, m);
    let mut functions = FunctionSection::new();
    functions.function(0);
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    let mut f = Function::new([]);
    f.instruction(&W::Block(BlockType::Empty));
    f.instruction(&W::TryTable(
        BlockType::Result(ValType::I32),
        vec![wasm_encoder::Catch::All { label: 0 }].into(),
    ));
    f.instruction(&W::GlobalGet(0));
    f.instruction(&W::I32Load(MemArg {
        offset: crate::layout::ctx::ENTER,
        align: 2,
        memory_index: 0,
    }));
    f.instruction(&W::CallIndirect {
        type_index: 0,
        table_index: 0,
    });
    f.instruction(&W::End);
    f.instruction(&W::Return);
    f.instruction(&W::End);
    f.instruction(&W::I32Const(crate::host::EXITED as i32));
    f.instruction(&W::End);
    let mut code = CodeSection::new();
    code.function(&f);
    let mut m = Module::new();
    m.section(&types)
        .section(&section)
        .section(&functions)
        .section(&exports)
        .section(&code);
    m.finish()
}
