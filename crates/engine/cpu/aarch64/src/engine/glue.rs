//! The glue functions (x86-64's form, `tm_cpu_x86_64`'s `emit::glue_modules`): what translated code calls when the
//! inline check of a load or a store misses. The unit passes what it has not written to the context block yet (the
//! general registers and SP named by a mask, the flags record) and where the instruction is. The glue calls the
//! runtime's `load` / `store`; if that raised an exception, it writes those values to the context block, with the
//! address of the instruction and the reason, and throws (`tm_engine::wasm::enter_module` catches). A store that
//! wrote translated code throws in the same way, for the reference to run the instruction again (a store of the
//! same bytes to RAM: code pages are RAM). So the unit checks nothing after the call, and emits no exit for it.
//! (2026-12-01: the check after the runtime's call was 21% of the bytes AArch64's units were translated into, about 54
//! bytes a load or store, on unkernel's image's comparison.)

use wasm_encoder::{
    BlockType, CodeSection, ExportKind, ExportSection, Function, FunctionSection, ImportSection,
    Instruction as W, Module, TagKind, TagSection, TagType, TypeSection, ValType,
};

use super::lower::{F_LOAD, F_STORE, RT_IMPORTS};
use super::rt::{ctx, why};
use tm_engine::layout::{GLUE_BASE, GLUE_REGS};
use tm_engine::wasm::{Memories, ma};

/// In a unit's module, the types of the glue functions it calls come after its own and the imports'.
pub const FIRST_GLUE_TYPE: u32 = 1 + RT_IMPORTS.len() as u32;

/// The glue function for a load or a store that passes the flags record or not, and `n` registers.
pub fn glue_kind(store: bool, flags: bool, n: u32) -> u32 {
    store as u32 * 18 + flags as u32 * 9 + n
}

/// Its type: the runtime function's own arguments (address, size and kind; for a store, the value), the mask of the
/// registers passed (bits 0..30: X0..X30, bit 31: SP), the address of the instruction, the flags record if passed
/// (its kind, and its three words), the registers in the order of their numbers. A load returns the value.
pub fn glue_type(kind: u32) -> (Vec<ValType>, Vec<ValType>) {
    use ValType::{I32, I64};
    let (store, flags, n) = (kind >= 18, kind % 18 >= 9, kind % 9);
    let mut p = vec![I64, I32];
    if store {
        p.push(I64);
    }
    p.extend([I32, I64]);
    if flags {
        p.extend([I32, I64, I64, I64]);
    }
    p.extend(std::iter::repeat_n(I64, n as usize));
    (p, if store { vec![] } else { vec![I64] })
}

/// The modules of the glue, each with the slot its function `f` goes into (in every vCPU's table): at `GLUE_BASE`
/// the function that enters a unit and catches; after it, the glue functions by kind.
pub fn glue_modules(m: Memories) -> Vec<(u32, Vec<u8>)> {
    use ValType::{I32, I64};
    let mut out = vec![(GLUE_BASE as u32, tm_engine::wasm::enter_module(m))];
    // the types and the imports every unit's module has, in the same order
    let header = || {
        let mut types = TypeSection::new();
        types.ty().function([], [I32]);
        for (_, p, r) in RT_IMPORTS {
            types.ty().function(p.iter().copied(), r.iter().copied());
        }
        let mut imports = ImportSection::new();
        tm_engine::wasm::memories_and_table(&mut imports, m);
        for (k, (name, _, _)) in RT_IMPORTS.iter().enumerate() {
            imports.import("rt", name, wasm_encoder::EntityType::Function(1 + k as u32));
        }
        (types, imports)
    };
    let own = RT_IMPORTS.len() as u32;
    for kind in 0..36u32 {
        let (store, flags, n) = (kind >= 18, kind % 18 >= 9, kind % 9);
        if n > GLUE_REGS {
            continue;
        }
        let (mut types, imports) = header();
        let (p, r) = glue_type(kind);
        let params = p.len() as u32;
        types.ty().function(p, r);
        types.ty().function([], []);
        let mut functions = FunctionSection::new();
        functions.function(FIRST_GLUE_TYPE);
        let mut tags = TagSection::new();
        tags.tag(TagType {
            kind: TagKind::Exception,
            func_type_idx: FIRST_GLUE_TYPE + 1,
        });
        let mut exports = ExportSection::new();
        exports.export("f", ExportKind::Func, own);
        // the parameters: (address, size and kind[, value], mask, instruction, [flags record], registers); one
        // local more (a load's value, or what the store left in EXC)
        let mask = if store { 3 } else { 2 };
        let pc = mask + 1;
        let fl = pc + 1;
        let regs = fl + if flags { 4 } else { 0 };
        let extra = params;
        let mut f = Function::new([(1, if store { I32 } else { I64 })]);
        // (`exc`: the local with what the runtime left in EXC, 1 an exception, else the store wrote translated code;
        // `u32::MAX`: an exception)
        let state_and_throw = |f: &mut Function, exc: u32| {
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::LocalGet(pc));
            f.instruction(&W::I64Store(ma(ctx::PC, 3)));
            f.instruction(&W::GlobalGet(0));
            if exc == u32::MAX {
                f.instruction(&W::I32Const(why::EXCEPTION as i32));
            } else {
                f.instruction(&W::I32Const(why::REFERENCE as i32));
                f.instruction(&W::I32Const(why::EXCEPTION as i32));
                f.instruction(&W::LocalGet(exc));
                f.instruction(&W::I32Const(1));
                f.instruction(&W::I32Ne);
                f.instruction(&W::Select);
            }
            f.instruction(&W::I32Store(ma(ctx::WHY, 2)));
            if flags {
                f.instruction(&W::GlobalGet(0));
                f.instruction(&W::LocalGet(fl));
                f.instruction(&W::I32Store(ma(ctx::FK, 2)));
                for (k, off) in [ctx::FA, ctx::FB, ctx::FR].into_iter().enumerate() {
                    f.instruction(&W::GlobalGet(0));
                    f.instruction(&W::LocalGet(fl + 1 + k as u32));
                    f.instruction(&W::I64Store(ma(off, 3)));
                }
            }
            for j in 0..n {
                // the lowest register of the mask gets the next value (SP's word follows X30's)
                f.instruction(&W::GlobalGet(0));
                f.instruction(&W::LocalGet(mask));
                f.instruction(&W::I32Ctz);
                f.instruction(&W::I32Const(3));
                f.instruction(&W::I32Shl);
                f.instruction(&W::I32Add);
                f.instruction(&W::LocalGet(regs + j));
                f.instruction(&W::I64Store(ma(ctx::X, 3)));
                f.instruction(&W::LocalGet(mask));
                f.instruction(&W::LocalGet(mask));
                f.instruction(&W::I32Const(1));
                f.instruction(&W::I32Sub);
                f.instruction(&W::I32And);
                f.instruction(&W::LocalSet(mask));
            }
            f.instruction(&W::Throw(0));
        };
        f.instruction(&W::LocalGet(0));
        f.instruction(&W::LocalGet(1));
        if store {
            f.instruction(&W::LocalGet(2));
            f.instruction(&W::Call(F_STORE));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Load(ma(ctx::EXC, 2)));
            f.instruction(&W::LocalTee(extra));
            f.instruction(&W::If(BlockType::Empty));
            f.instruction(&W::LocalGet(extra));
            f.instruction(&W::I32Const(1));
            f.instruction(&W::I32Ne);
            f.instruction(&W::If(BlockType::Empty));
            // the store wrote translated code: the reference runs the instruction again
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Const(0));
            f.instruction(&W::I32Store(ma(ctx::EXC, 2)));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Const(1));
            f.instruction(&W::I32Store(ma(ctx::STEP, 2)));
            f.instruction(&W::End);
            state_and_throw(&mut f, extra);
            f.instruction(&W::End);
        } else {
            f.instruction(&W::Call(F_LOAD));
            f.instruction(&W::LocalSet(extra));
            f.instruction(&W::GlobalGet(0));
            f.instruction(&W::I32Load(ma(ctx::EXC, 2)));
            f.instruction(&W::I32Const(1));
            f.instruction(&W::I32Eq);
            f.instruction(&W::If(BlockType::Empty));
            state_and_throw(&mut f, u32::MAX);
            f.instruction(&W::End);
            f.instruction(&W::LocalGet(extra));
        }
        f.instruction(&W::End);
        let mut code = CodeSection::new();
        code.function(&f);
        let mut module = Module::new();
        module
            .section(&types)
            .section(&imports)
            .section(&functions)
            .section(&tags)
            .section(&exports)
            .section(&code);
        out.push((GLUE_BASE as u32 + 1 + kind, module.finish()));
    }
    out
}
