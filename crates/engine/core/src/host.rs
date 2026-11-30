//! Where translated code lives and runs.
//!
//! Translated code is wasm: it can only address one linear memory, and something outside the engine must compile
//! it and call it: the browser's engine, reached through the VM module's own memory and function table.

/// The store of built modules is made of pieces of this size.
pub const STORE_PIECE: u64 = 1 << 30;

/// Status a unit returns: the guest function returned (the program counter in the context is the return address).
pub const RETURNED: u32 = 0;
/// Status a unit returns: it left for the dispatcher (the program counter in the context is where to continue).
pub const EXITED: u32 = 1;

/// Which module a place in the store holds, for the threads that keep the module compiled: a word in the engine's
/// memory, which holds `generation << 8` while the module lives (0 once it is gone) plus, in its low 8 bits, how many
/// processors' threads hold it compiled. A thread that holds it no longer needs its bytes: once every processor's
/// thread does, its room in the store is freed while it lives. `word` 0: no mark (the module is made from its bytes
/// wherever it is installed, and they stay as long as it lives).
#[derive(Clone, Copy, Debug, Default)]
pub struct Mark {
    pub word: u32,
    pub generation: u32,
}

/// A runtime function translated code imports (module "rt"): its name, its signature, and where it is in this
/// process (for a native host, which hands it to the modules it compiles; in the browser the page does).
#[derive(Clone, Copy, Debug)]
pub struct RtFn {
    pub name: &'static str,
    pub params: &'static [wasm_encoder::ValType],
    pub results: &'static [wasm_encoder::ValType],
    pub addr: *const (),
}

// SAFETY: the address of a function, which any thread may call
unsafe impl Send for RtFn {}
unsafe impl Sync for RtFn {}

/// The linear memory that the guest RAM, the engine's data and the translated code share, whatever thread they are
/// used from.
pub trait Space: Send + Sync {
    /// Address of offset 0 of the engine's memory (memory 0: each vCPU's block and tables), in this process (0 in
    /// the wasm build, where they are the same).
    fn base(&self) -> *mut u8;
    /// Address of offset 0 of the guest's memory (memory 1, 64-bit: the store of guest RAM), in this process; null
    /// in the wasm build, where Rust cannot point into it.
    fn guest_base(&self) -> *mut u8;
    /// Offset of the store of guest RAM in the guest's memory (it holds `ram_at() + bytes` when `new_ram` is asked
    /// for `bytes`).
    fn ram_at(&self) -> u64;
    /// Offsets (first, one past the last) of zeroed room for the engine's own data.
    fn arena(&self) -> (u64, u64);
    /// The memory is shared (a wasm module importing it must say so).
    fn shared_memory(&self) -> bool;
    /// The guest's memory is 64-bit (a machine of more than 4 GiB of guest memory) rather than 32-bit.
    fn guest64(&self) -> bool;
    /// What compiles and calls translated code on the calling thread.
    fn code_host(&self) -> Box<dyn CodeHost>;
    /// Bytes of room, outside the linear memory, in which built modules are kept for all threads: in pieces of
    /// `STORE_PIECE` bytes (a module lies inside one piece).
    fn store_bytes(&self) -> u64;
    /// Put a module into the store at `at`.
    fn store_put(&self, at: u64, wasm: &[u8]);
    /// The room at `at` is free again: whoever holds the module that was made of its bytes may let it go.
    fn store_freed(&self, _at: u64) {}
    /// Nanoseconds since some fixed moment (for how long a module has been idle).
    fn now_ns(&self) -> u64;
    /// The size of the engine's memory, in bytes, where the host can tell (0 where it cannot): for the log.
    fn memory_bytes(&self) -> u64 {
        0
    }
    /// A line for the machine's log.
    fn log(&self, line: &str) {
        eprintln!("{line}");
    }
}

/// Where the translated code of one vCPU is compiled and called: a function table of its thread.
pub trait CodeHost {
    /// The index in the function table of slot 0 (translated code calls slot `k` at table index `table_base() + k`).
    fn table_base(&self) -> u32 {
        0
    }
    /// Where this vCPU's block is in the linear memory: what the units' instances are given as their base.
    fn set_base(&mut self, at: u32);
    /// A slot is about to be referred to by translated code: it must be callable (and empty) from now on.
    fn reserve(&mut self, _slot: u32) {}
    /// The slot must be callable from now on; what it holds stays.
    fn reserve_once(&mut self, _slot: u32) {}
    /// Compile the module of `len` bytes at `at` in the store (`mark`: which module it is) and put its function into
    /// the table slot.
    fn install(&mut self, slot: u32, at: u64, len: u64, mark: Mark) -> Result<(), String>;
    /// Compile the module of `len` bytes at `at` in the store (its functions are exported as `f0`, `f1`, ...) and
    /// put, for each (slot, k), its function `k` into the table slot (several units in one module).
    fn install_fns(
        &mut self,
        fns: &[(u32, u32)],
        at: u64,
        len: u64,
        mark: Mark,
    ) -> Result<(), String>;
    /// Ask another thread to compile the module of `len` bytes at `at` in the store ahead of this one: it
    /// instantiates the module with `ctx` as its block (a block in which every unit returns at once), calls its
    /// `fns` functions once each (the host's engine then has their first-tier code, for every thread), hands it to
    /// every processor's thread (which count themselves in its mark), and stores 1 in the word at `flag`. False:
    /// the host has no such thread.
    fn precompile(
        &mut self,
        _at: u64,
        _len: u64,
        _mark: Mark,
        _fns: u32,
        _flag: u32,
        _ctx: u32,
    ) -> bool {
        false
    }
    /// True: the host has compiled modules for this thread that it can hand over only once the vCPU's run has
    /// returned (the modules the compiling threads made, as objects: making one again from the bytes is dear in a
    /// browser). The vCPU then returns `Exit::Stopped`, and is run again at once.
    fn inbox(&mut self) -> bool {
        false
    }
    /// Empty the slot (calls to it then return `EXITED`).
    fn clear(&mut self, slot: u32);
    /// Call the function in the slot.
    fn call(&mut self, slot: u32) -> u32;
}
