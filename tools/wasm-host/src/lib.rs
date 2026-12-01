//! Translated code run natively, under wasmtime, for the engines' tests and the native tools. In the product the
//! browser compiles and runs translated code (the VM module's memories and function table); here one wasmtime engine
//! does, with the same two shared memories: the engine's (32-bit: each vCPU's block and
//! tables) and the guest's (64-bit: the store of guest RAM), and a store and a function table per vCPU thread.
//!
//! The host knows no instruction set: the runtime functions a unit imports (module "rt") are given by whoever
//! builds the space, in the order the instruction set's emitter declares them.

pub use wasmtime;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use tm_engine::host::{CodeHost, EXITED, Mark, STORE_PIECE, Space};
use wasmtime::{
    Config, Engine, Extern, Func, Global, GlobalType, Instance, MemoryType, Module, Mutability,
    Ref, RefType, SharedMemory, Store, StoreLimits, StoreLimitsBuilder, Table, TableType,
    TypedFunc, Val, ValType,
};

/// The guest RAM's store starts at the start of the guest's memory (as in the browser); the engine's own data after
/// the first 64 KiB of the engine's memory (offset 0 there is never a valid address of anything).
const RAM_AT: u64 = 0;
const ARENA_AT: u64 = 0x1_0000;
/// Room for the engine's own data (each vCPU's block, the tables of entries).
const ARENA: u64 = 256 << 20;
/// Slots of the function table (the engines have at most `tm_engine::layout::MAX_SLOTS` units).
const SLOTS: u32 = tm_engine::layout::MAX_SLOTS as u32;

/// The runtime functions of an instruction set's units, made in a vCPU's store.
pub type Imports = Arc<dyn Fn(&mut Store<StoreLimits>) -> Vec<Extern> + Send + Sync>;

/// The imports for an instruction set's runtime functions (its translating engine's `Target::runtime`): each called
/// directly, typed by its signature. A signature not listed here is a missing case (it panics when the first unit
/// is compiled).
pub fn runtime_imports(fns: Vec<tm_engine::host::RtFn>) -> Imports {
    Arc::new(move |store| fns.iter().map(|f| runtime_import(store, f)).collect())
}

fn runtime_import(store: &mut Store<StoreLimits>, f: &tm_engine::host::RtFn) -> Extern {
    use wasm_encoder::ValType::{I32, I64};
    use wasmtime::Func;
    // (the wasm types as Rust's: i32 as u32, i64 as u64; a function's signedness does not change how it is called)
    macro_rules! typed {
        ($($p:ident: $t:ty),* => $r:ty) => {{
            // SAFETY: the address is a function of exactly this signature (the instruction set lists them together)
            let g: extern "C" fn($($t),*) -> $r = unsafe { std::mem::transmute(f.addr) };
            Func::wrap(&mut *store, move |$($p: $t),*| g($($p),*)).into()
        }};
    }
    match (f.params, f.results) {
        ([], []) => typed!(=> ()),
        ([I32], []) => typed!(a: u32 => ()),
        ([I64], []) => typed!(a: u64 => ()),
        ([I32], [I64]) => typed!(a: u32 => u64),
        ([I64], [I32]) => typed!(a: u64 => u32),
        ([I32, I64], []) => typed!(a: u32, b: u64 => ()),
        ([I64, I32], []) => typed!(a: u64, b: u32 => ()),
        ([I64, I32], [I64]) => typed!(a: u64, b: u32 => u64),
        ([I64, I32, I64], []) => typed!(a: u64, b: u32, c: u64 => ()),
        ([I32, I32, I64, I32], []) => typed!(a: u32, b: u32, c: u64, d: u32 => ()),
        ([I64, I64, I32], [I64]) => typed!(a: u64, b: u64, c: u32 => u64),
        ([I32, I64, I64], [I64]) => typed!(a: u32, b: u64, c: u64 => u64),
        ([I32, I64, I64, I64], [I64]) => typed!(a: u32, b: u64, c: u64, d: u64 => u64),
        ([I64, I32, I64, I64], [I32]) => typed!(a: u64, b: u32, c: u64, d: u64 => u32),
        ([I64, I64, I64, I64, I64], [I64]) => typed!(a: u64, b: u64, c: u64, d: u64, e: u64 => u64),
        ([I32, I64, I64, I64, I32], [I64]) => {
            typed!(a: u32, b: u64, c: u64, d: u64, e: u32 => u64)
        }
        ([I32, I32, I64, I64, I64, I64], [I64]) => {
            typed!(a: u32, b: u32, c: u64, d: u64, e: u64, g6: u64 => u64)
        }
        (p, r) => panic!(
            "the runtime function {} has a signature not handled here: {p:?} -> {r:?}",
            f.name
        ),
    }
}

/// The two shared memories; a store and a table per thread.
pub struct WasmtimeSpace {
    engine: Engine,
    /// the engine's memory (memory 0)
    memory: SharedMemory,
    /// the guest's memory (memory 1), and whether it is 64-bit
    guest: SharedMemory,
    guest64: bool,
    modules: Arc<Mutex<HashMap<u64, Arc<Vec<u8>>>>>,
    /// the modules compiled, by their place in the store: each once, for every vCPU (the browser's engine keeps
    /// what it compiled for a module's bytes for every thread, and compiles a function when it is first called;
    /// here a module is compiled whole)
    compiled: Arc<Mutex<HashMap<u64, Module>>>,
    imports: Imports,
    /// when the space was made (`Space::now_ns`)
    start: std::time::Instant,
}

impl WasmtimeSpace {
    /// The guest's memory with room for `ram` bytes of guest RAM, the engine's with the arena; `imports` makes the
    /// runtime functions.
    pub fn new(ram: u64, imports: Imports) -> WasmtimeSpace {
        let mut config = Config::new();
        config.wasm_threads(true);
        config.shared_memory(true);
        config.wasm_tail_call(true);
        config.wasm_multi_memory(true);
        config.wasm_memory64(true);
        // (the glue functions of the x86 engine throw to leave a unit)
        config.wasm_exceptions(true);
        // (TM_WASM_OPT=none: compiled faster, run slower; the browser starts with its baseline compiler)
        if std::env::var("TM_WASM_OPT").as_deref() == Ok("none") {
            config.cranelift_opt_level(wasmtime::OptLevel::None);
        }
        // (TM_PERFMAP: the compiled code's names in /tmp/perf-<pid>.map, for perf)
        if std::env::var_os("TM_PERFMAP").is_some() {
            config.profiler(wasmtime::ProfilingStrategy::PerfMap);
        }
        let engine = Engine::new(&config).expect("wasmtime engine");
        let pages = (ARENA_AT + ARENA).div_ceil(65536) as u32;
        let memory =
            SharedMemory::new(&engine, MemoryType::shared(pages, pages)).expect("engine memory");
        let guest_pages = (RAM_AT + ram).div_ceil(65536);
        assert!(
            guest_pages <= tm_engine::wasm::GUEST_MAX_PAGES,
            "more than 16 GiB of guest memory"
        );
        // (a 32-bit memory for a machine of at most 4 GiB of guest memory, as in the browser)
        let guest64 = guest_pages > 65536;
        let guest = SharedMemory::new(
            &engine,
            MemoryType::builder()
                .memory64(guest64)
                .shared(true)
                .min(guest_pages)
                .max(Some(guest_pages))
                .build()
                .expect("a memory type"),
        )
        .expect("guest memory");
        WasmtimeSpace {
            engine,
            memory,
            guest,
            guest64,
            modules: Default::default(),
            compiled: Default::default(),
            imports,
            start: std::time::Instant::now(),
        }
    }
}

/// A module whose function returns `EXITED` at once: what an empty slot holds.
fn stub_module() -> Vec<u8> {
    use wasm_encoder::{
        CodeSection, ExportKind, ExportSection, Function, FunctionSection, Instruction, Module,
        TypeSection,
    };
    let mut types = TypeSection::new();
    types.ty().function([], [wasm_encoder::ValType::I32]);
    let mut functions = FunctionSection::new();
    functions.function(0);
    let mut exports = ExportSection::new();
    exports.export("f", ExportKind::Func, 0);
    let mut f = Function::new([]);
    f.instruction(&Instruction::I32Const(EXITED as i32));
    f.instruction(&Instruction::End);
    let mut code = CodeSection::new();
    code.function(&f);
    let mut m = Module::new();
    m.section(&types)
        .section(&functions)
        .section(&exports)
        .section(&code);
    m.finish()
}

impl Space for WasmtimeSpace {
    fn base(&self) -> *mut u8 {
        self.memory.data().as_ptr() as *mut u8
    }
    fn guest_base(&self) -> *mut u8 {
        self.guest.data().as_ptr() as *mut u8
    }
    fn ram_at(&self) -> u64 {
        RAM_AT
    }
    fn arena(&self) -> (u64, u64) {
        (ARENA_AT, ARENA_AT + ARENA)
    }
    fn shared_memory(&self) -> bool {
        true
    }
    fn guest64(&self) -> bool {
        self.guest64
    }
    fn store_bytes(&self) -> u64 {
        4 * STORE_PIECE
    }
    fn store_put(&self, at: u64, wasm: &[u8]) {
        self.modules
            .lock()
            .unwrap()
            .insert(at, Arc::new(wasm.to_vec()));
        // (the room holds other bytes now)
        self.compiled.lock().unwrap().remove(&at);
    }
    fn now_ns(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }
    fn code_host(&self) -> Box<dyn CodeHost> {
        // one instance per unit: far more than the default limit
        let limits = StoreLimitsBuilder::new()
            .instances(usize::MAX)
            .memories(usize::MAX)
            .tables(usize::MAX)
            .build();
        let mut store = Store::new(&self.engine, limits);
        store.limiter(|l| l);
        let stub = Module::new(&self.engine, stub_module()).expect("stub module");
        let stub = Instance::new(&mut store, &stub, &[])
            .expect("stub instance")
            .get_func(&mut store, "f")
            .expect("stub function");
        let table = Table::new(
            &mut store,
            TableType::new(RefType::FUNCREF, SLOTS, None),
            Ref::Func(Some(stub)),
        )
        .expect("function table");
        // (the global with the vCPU's block is put in when the vCPU says where its block is)
        let base = Global::new(
            &mut store,
            GlobalType::new(ValType::I32, Mutability::Const),
            Val::I32(0),
        )
        .expect("global");
        let mut imports: Vec<Extern> = vec![
            self.memory.clone().into(),
            self.guest.clone().into(),
            table.into(),
            base.into(),
        ];
        imports.extend((self.imports)(&mut store));
        Box::new(WasmtimeHost {
            engine: self.engine.clone(),
            store,
            table,
            imports,
            stub,
            modules: self.modules.clone(),
            compiled: self.compiled.clone(),
            funcs: Vec::new(),
        })
    }
}

struct WasmtimeHost {
    engine: Engine,
    store: Store<StoreLimits>,
    table: Table,
    imports: Vec<Extern>,
    stub: Func,
    modules: Arc<Mutex<HashMap<u64, Arc<Vec<u8>>>>>,
    /// the modules compiled, by their place in the store: each once, for every vCPU (the browser's engine keeps
    /// what it compiled for a module's bytes for every thread, and compiles a function when it is first called;
    /// here a module is compiled whole)
    compiled: Arc<Mutex<HashMap<u64, Module>>>,
    /// by slot: the unit's function, typed once (looking its type up at each call is slow)
    funcs: Vec<Option<TypedFunc<(), i32>>>,
}

impl WasmtimeHost {
    /// The module of the bytes at `at` in the store, compiled once.
    fn compile(&self, at: u64, wasm: &[u8]) -> Result<Module, String> {
        if let Some(m) = self.compiled.lock().unwrap().get(&at) {
            return Ok(m.clone());
        }
        let m = Module::new(&self.engine, wasm).map_err(|e| format!("{e:#}"))?;
        self.compiled.lock().unwrap().insert(at, m.clone());
        Ok(m)
    }
}

impl CodeHost for WasmtimeHost {
    fn set_base(&mut self, at: u32) {
        self.imports[3] = Global::new(
            &mut self.store,
            GlobalType::new(ValType::I32, Mutability::Const),
            Val::I32(at as i32),
        )
        .expect("global")
        .into();
    }
    fn install(&mut self, slot: u32, at: u64, len: u64, _mark: Mark) -> Result<(), String> {
        let wasm = self
            .modules
            .lock()
            .unwrap()
            .get(&at)
            .cloned()
            .ok_or("nothing in the store there")?;
        assert_eq!(wasm.len() as u64, len);
        let module = self.compile(at, &wasm)?;
        // (the imports a module declares are a prefix of the full list: the memories, the table, the block's global,
        // then the runtime functions; a helper function's module stops before the runtime functions)
        let inst = Instance::new(
            &mut self.store,
            &module,
            &self.imports[..module.imports().len()],
        )
        .map_err(|e| format!("{e:#}"))?;
        let f = inst.get_func(&mut self.store, "f").ok_or("no export f")?;
        // (a unit is `() -> i32` and can be called from here; an engine's helper functions, which units call
        // through the table with arguments, are only put into the table)
        if let Ok(typed) = f.typed::<(), i32>(&self.store) {
            if self.funcs.len() <= slot as usize {
                self.funcs.resize(slot as usize + 1, None);
            }
            self.funcs[slot as usize] = Some(typed);
        }
        self.table
            .set(&mut self.store, slot as u64, Ref::Func(Some(f)))
            .map_err(|e| format!("{e:#}"))
    }
    fn install_fns(
        &mut self,
        fns: &[(u32, u32)],
        at: u64,
        len: u64,
        _mark: Mark,
    ) -> Result<(), String> {
        let wasm = self
            .modules
            .lock()
            .unwrap()
            .get(&at)
            .cloned()
            .ok_or("nothing in the store there")?;
        assert_eq!(wasm.len() as u64, len);
        let module = self.compile(at, &wasm)?;
        // (the imports a module declares are a prefix of the full list: the memories, the table, the block's global,
        // then the runtime functions; a helper function's module stops before the runtime functions)
        let inst = Instance::new(
            &mut self.store,
            &module,
            &self.imports[..module.imports().len()],
        )
        .map_err(|e| format!("{e:#}"))?;
        for &(slot, k) in fns {
            let f = inst
                .get_func(&mut self.store, &format!("f{k}"))
                .ok_or_else(|| format!("no export f{k}"))?;
            let typed = f
                .typed::<(), i32>(&self.store)
                .map_err(|e| format!("{e:#}"))?;
            if self.funcs.len() <= slot as usize {
                self.funcs.resize(slot as usize + 1, None);
            }
            self.funcs[slot as usize] = Some(typed);
            self.table
                .set(&mut self.store, slot as u64, Ref::Func(Some(f)))
                .map_err(|e| format!("{e:#}"))?;
        }
        Ok(())
    }

    fn clear(&mut self, slot: u32) {
        if let Some(f) = self.funcs.get_mut(slot as usize) {
            *f = None;
        }
        self.table
            .set(&mut self.store, slot as u64, Ref::Func(Some(self.stub)))
            .expect("table slot");
    }
    fn call(&mut self, slot: u32) -> u32 {
        match self.funcs.get(slot as usize) {
            Some(Some(f)) => f
                .call(&mut self.store, ())
                .expect("translated code trapped") as u32,
            _ => EXITED,
        }
    }
}
