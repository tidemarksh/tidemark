//! The VM module's second memory, the guest's (design/memory-ja.md 0.2): after linking, the module imports it
//! (`env.guest`, 64-bit, shared, up to 16 GiB; memory 1, as the module imports its own memory first) and the
//! functions `crates/memory/src/guest.rs` declares get their bodies on it. Rust cannot address a second memory, so
//! it calls those functions, whose bodies until now call an import; here each body becomes the few instructions its
//! name says. They are found by their exports, keep their types and their indices (nothing is added to or taken from
//! the function space), and V8 compiles them into their callers.

use std::collections::HashMap;

use wasm_encoder::reencode::{Error, Reencode, utils};
use wasm_encoder::{CodeSection, Function, ImportSection, Instruction as I, MemArg, MemoryType};
use wasmparser::{ExternalKind, FunctionBody, ImportSectionReader, Parser, Payload, TypeRef};

/// The most pages the guest's memory may have: 16 GiB, V8's limit for a 64-bit memory (as `tm_engine::wasm`'s).
const GUEST_MAX_PAGES: u64 = 1 << 18;

/// An access to memory 1.
fn g(align: u32) -> MemArg {
    MemArg {
        offset: 0,
        align,
        memory_index: 1,
    }
}

/// The body of each function by its name (its parameters are locals 0, 1, 2 in `guest.rs`'s order).
fn body(name: &str) -> Option<Vec<I<'static>>> {
    use I::*;
    let get = |l: u32| LocalGet(l);
    Some(match name {
        // (memory 0 is the module's own: `dst`/`src` there are i32, `at` in memory 1 is i64, the length i32)
        "tm_guest_copy_out" => vec![
            get(0),
            get(1),
            get(2),
            MemoryCopy {
                dst_mem: 0,
                src_mem: 1,
            },
        ],
        "tm_guest_copy_in" => vec![
            get(0),
            get(1),
            get(2),
            MemoryCopy {
                dst_mem: 1,
                src_mem: 0,
            },
        ],
        "tm_guest_fill" => vec![get(0), get(1), get(2), MemoryFill(1)],
        "tm_guest_get8" => vec![get(0), I64Load8U(g(0))],
        "tm_guest_get16" => vec![get(0), I64Load16U(g(0))],
        "tm_guest_get32" => vec![get(0), I64Load32U(g(0))],
        "tm_guest_get64" => vec![get(0), I64Load(g(0))],
        "tm_guest_put8" => vec![get(0), get(1), I64Store8(g(0))],
        "tm_guest_put16" => vec![get(0), get(1), I64Store16(g(0))],
        "tm_guest_put32" => vec![get(0), get(1), I64Store32(g(0))],
        "tm_guest_put64" => vec![get(0), get(1), I64Store(g(0))],
        // (atomics name their natural alignment)
        "tm_guest_cmpxchg8" => vec![get(0), get(1), get(2), I64AtomicRmw8CmpxchgU(g(0))],
        "tm_guest_cmpxchg16" => vec![get(0), get(1), get(2), I64AtomicRmw16CmpxchgU(g(1))],
        "tm_guest_cmpxchg32" => vec![get(0), get(1), get(2), I64AtomicRmw32CmpxchgU(g(2))],
        "tm_guest_cmpxchg64" => vec![get(0), get(1), get(2), I64AtomicRmwCmpxchg(g(3))],
        "tm_guest_atomic_get64" => vec![get(0), I64AtomicLoad(g(3))],
        "tm_guest_atomic_put64" => vec![get(0), get(1), I64AtomicStore(g(3))],
        "tm_guest_pages" => vec![MemorySize(1)],
        "tm_guest_grow" => vec![get(0), MemoryGrow(1)],
        _ => return None,
    })
}

/// The module with the guest's memory imported and the guest functions' bodies replaced; an error names what is
/// missing (every function `guest.rs` declares must be there: a body left as it was would trap when called).
pub fn add_guest_memory(module: &[u8]) -> Result<Vec<u8>, String> {
    let (mut imported_funcs, mut memories, mut targets) = (0u32, 0u32, HashMap::new());
    for payload in Parser::new(0).parse_all(module) {
        match payload.map_err(|e| e.to_string())? {
            Payload::ImportSection(r) => {
                for imp in r.into_imports() {
                    match imp.map_err(|e| e.to_string())?.ty {
                        TypeRef::Func(_) | TypeRef::FuncExact(_) => imported_funcs += 1,
                        TypeRef::Memory(_) => memories += 1,
                        _ => {}
                    }
                }
            }
            Payload::MemorySection(r) => memories += r.count(),
            Payload::ExportSection(r) => {
                for e in r {
                    let e = e.map_err(|e| e.to_string())?;
                    if e.kind == ExternalKind::Func && body(e.name).is_some() {
                        targets.insert(e.index, e.name.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    // (the module imports its own memory and defines none: the guest's then is memory 1)
    if memories != 1 {
        return Err(format!("the module has {memories} memories, not one"));
    }
    if targets.len() != 19 {
        let mut found: Vec<&String> = targets.values().collect();
        found.sort();
        return Err(format!(
            "{} guest functions exported, not 19: {found:?}",
            targets.len()
        ));
    }
    let mut r = Rewrite {
        imported_funcs,
        targets,
        next: 0,
    };
    let mut out = wasm_encoder::Module::new();
    r.parse_core_module(&mut out, Parser::new(0), module)
        .map_err(|e| format!("{e:?}"))?;
    Ok(out.finish())
}

struct Rewrite {
    imported_funcs: u32,
    /// the functions to give bodies, by index
    targets: HashMap<u32, String>,
    /// the index among the defined functions of the next body
    next: u32,
}

impl Reencode for Rewrite {
    type Error = std::convert::Infallible;

    fn parse_import_section(
        &mut self,
        imports: &mut ImportSection,
        section: ImportSectionReader<'_>,
    ) -> Result<(), Error<Self::Error>> {
        for imp in section.into_imports() {
            let imp = imp?;
            let ty = self.entity_type(imp.ty)?;
            imports.import(imp.module, imp.name, ty);
        }
        imports.import(
            "env",
            "guest",
            MemoryType {
                minimum: 1,
                maximum: Some(GUEST_MAX_PAGES),
                memory64: true,
                shared: true,
                page_size_log2: None,
            },
        );
        Ok(())
    }

    fn parse_function_body(
        &mut self,
        code: &mut CodeSection,
        func: FunctionBody<'_>,
    ) -> Result<(), Error<Self::Error>> {
        let index = self.imported_funcs + self.next;
        self.next += 1;
        let Some(name) = self.targets.get(&index) else {
            return utils::parse_function_body(self, code, func);
        };
        let mut f = Function::new([]);
        for i in body(name).expect("a target has a body") {
            f.instruction(&i);
        }
        f.instruction(&I::End);
        code.function(&f);
        Ok(())
    }
}
