//! The wasm of a unit that does not depend on the instruction set: the module around the unit's one function (its
//! imports: the engine's memory, the guest's memory, the table of units, the vCPU's block, the runtime functions),
//! the head and the tail of the
//! function (whether it may run now, the depth of nesting, what it leaves in the context block), and the inline
//! lookup of the table of remembered translations. Each instruction set's emitter writes the body between them.

use wasm_encoder::{
    BlockType, CodeSection, Encode, EntityType, ExportKind, ExportSection, Function,
    FunctionSection, ImportSection, Instruction as W, MemArg, MemoryType, Module, RefType,
    TableType, TypeSection, ValType,
};

use crate::host::EXITED;
use crate::layout::{CELL_BYTES, CELL_USED, CELLS_OFF, TLB_ENTRY_SHIFT, TLB_SIZE, ctx, why};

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

/// The plain code of a function: its bytes and its branch hints.
#[derive(Default)]
pub struct Code {
    pub code: Vec<u8>,
    /// (offset in the body, 1 if likely)
    pub hints: Vec<(u32, u32)>,
}

impl Sink for Code {
    fn e(&mut self, i: W) {
        i.encode(&mut self.code);
    }
    fn at(&self) -> u32 {
        self.code.len() as u32
    }
    fn hint(&mut self, likely: u32) {
        self.hints.push((self.code.len() as u32, likely));
    }
}

/// The locals of the unit's function that its head and tail use.
#[derive(Clone, Copy)]
pub struct HeadLocals {
    /// the start of the vCPU's block
    pub ctx: u32,
    /// which entry to start at
    pub entry: u32,
    /// where the unit's code is now minus where it was when translated
    pub delta: u32,
    /// the PC to leave in the context block
    pub pc: u32,
    /// the status the function returns
    pub status: u32,
}

/// The head of a unit's function: the vCPU's block from the instance; the unit runs only if it was verified in this
/// mapping epoch (user code's, or kernel code's: `user`) with its code where the caller says it is now, nothing asks for attention, and the nesting is not
/// too deep (otherwise it leaves at once, the context untouched: the PC in it is where to continue). Then the depth
/// grows, the entry index and the delta are taken, and the PC (at `pc_off` in the context) is what the unit leaves
/// if the entry asked for is not one of its own.
pub fn head(s: &mut impl Sink, l: HeadLocals, slot: u32, user: bool, pc_off: u64) {
    let cell = CELLS_OFF + slot as u64 * CELL_BYTES;
    s.e(W::GlobalGet(0));
    s.e(W::LocalSet(l.ctx));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Load(ma(cell, 2)));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Load(ma(
        if user { ctx::EPOCH } else { ctx::EPOCH_K },
        2,
    )));
    s.e(W::I32Ne);
    // ... with its code where the caller says it is now
    s.e(W::LocalGet(l.ctx));
    s.e(W::I64Load(ma(cell + 8, 3)));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I64Load(ma(ctx::DELTA, 3)));
    s.e(W::I64Ne);
    s.e(W::I32Or);
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Load(ma(ctx::ATTN, 2)));
    s.e(W::I32Or);
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Load(ma(ctx::DEPTH, 2)));
    s.e(W::I32Const(MAX_DEPTH));
    s.e(W::I32GeS);
    s.e(W::I32Or);
    s.hint(0);
    s.e(W::If(BlockType::Empty));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Const(why::NOT_RUN as i32));
    s.e(W::I32Store(ma(ctx::WHY, 2)));
    s.e(W::I32Const(EXITED as i32));
    s.e(W::Return);
    s.e(W::End);
    // the unit ran (the vCPU looks at the mark now and then: a module none of whose units ran for a while is let go)
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Const(1));
    s.e(W::I32Store8(ma(cell + CELL_USED, 0)));
    s.e(W::LocalGet(l.ctx));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Load(ma(ctx::DEPTH, 2)));
    s.e(W::I32Const(1));
    s.e(W::I32Add);
    s.e(W::I32Store(ma(ctx::DEPTH, 2)));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Const(0));
    s.e(W::I32Store(ma(ctx::CALLT, 2)));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Load(ma(ctx::ENTRY, 2)));
    s.e(W::LocalSet(l.entry));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I64Load(ma(ctx::DELTA, 3)));
    s.e(W::LocalSet(l.delta));
    // if the entry index is not one of this unit's: leave as we came (the PC in the context is where to continue)
    s.e(W::LocalGet(l.ctx));
    s.e(W::I64Load(ma(pc_off, 3)));
    s.e(W::LocalSet(l.pc));
    s.e(W::I32Const(EXITED as i32));
    s.e(W::LocalSet(l.status));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Const(why::NOT_RUN as i32));
    s.e(W::I32Store(ma(ctx::WHY, 2)));
}

/// The tail of a unit's function (every exit has stored what was written): the PC to the context block, the depth
/// back, the status returned.
pub fn tail(s: &mut impl Sink, l: HeadLocals, pc_off: u64) {
    s.e(W::LocalGet(l.ctx));
    s.e(W::LocalGet(l.pc));
    s.e(W::I64Store(ma(pc_off, 3)));
    s.e(W::LocalGet(l.ctx));
    s.e(W::LocalGet(l.ctx));
    s.e(W::I32Load(ma(ctx::DEPTH, 2)));
    s.e(W::I32Const(1));
    s.e(W::I32Sub);
    s.e(W::I32Store(ma(ctx::DEPTH, 2)));
    s.e(W::LocalGet(l.status));
    s.e(W::End);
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

/// One unit's function in a module: its body (after the locals) and branch hints, and its name (V8 passes it on to
/// profilers).
pub struct UnitFn<'a> {
    pub code: &'a Code,
    pub name: &'a str,
}

fn memories_and_table(imports: &mut ImportSection, m: Memories) {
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

/// The module of some units: function `k` is exported as `f<k>: () -> i32` (the status); each has the locals
/// `locals` (count, type, in order). They import the two memories, the table of units, the vCPU's block (a global)
/// and the runtime functions `imports` (module "rt": name, parameters, results).
pub fn units_module(
    fns: &[UnitFn],
    imports: &[(&str, &[ValType], &[ValType])],
    locals: &[(u32, ValType)],
    m: Memories,
) -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([], [ValType::I32]);
    for (_, p, r) in imports {
        types.ty().function(p.iter().copied(), r.iter().copied());
    }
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
    for (k, u) in fns.iter().enumerate() {
        let index = own + k as u32;
        functions.function(0);
        exports.export(&format!("f{k}"), ExportKind::Func, index);
        let mut f = Function::new(locals.iter().copied());
        // hint offsets count from the start of the body, the declaration of the locals included
        let locals_len = f.byte_len() as u32;
        hints.function_hints(
            index,
            u.code
                .hints
                .iter()
                .map(|&(at, v)| wasm_encoder::BranchHint {
                    branch_func_offset: locals_len + at,
                    branch_hint_value: v,
                }),
        );
        f.raw(u.code.code.iter().copied());
        code.function(&f);
        fnames.append(index, u.name);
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
/// status. (For an instruction set whose translated code throws nothing.)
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
