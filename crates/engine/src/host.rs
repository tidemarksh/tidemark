//! Where translated code lives and runs.
//!
//! Translated code is wasm: it can only address one linear memory, and something outside the engine must compile
//! it and call it: the browser's engine, reached through the VM module's own memory and function table.

/// The store of built modules is made of pieces of this size.
pub const STORE_PIECE: u64 = 1 << 30;

/// Status a unit returns: the guest function returned (RIP in the context is the popped return address).
pub const RETURNED: u32 = 0;
/// Status a unit returns: it left for the dispatcher (RIP in the context is where to continue).
pub const EXITED: u32 = 1;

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
    /// in the wasm build, where Rust cannot point into it (design/memory-ja.md 0.2).
    fn guest_base(&self) -> *mut u8;
    /// Offset of the store of guest RAM in the guest's memory (it holds `ram_at() + bytes` when `new_ram` is asked
    /// for `bytes`).
    fn ram_at(&self) -> u64;
    /// Offsets (first, one past the last) of zeroed room for the engine's own data.
    fn arena(&self) -> (u64, u64);
    /// The memory is shared (a wasm module importing it must say so).
    fn shared_memory(&self) -> bool;
    /// What compiles and calls translated code on the calling thread.
    fn code_host(&self) -> Box<dyn CodeHost>;
    /// Bytes of room, outside the linear memory, in which built modules are kept for all threads: in pieces of
    /// `STORE_PIECE` bytes (a module lies inside one piece).
    fn store_bytes(&self) -> u64;
    /// Put a module into the store at `at`.
    fn store_put(&self, at: u64, wasm: &[u8]);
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
    /// Compile the module of `len` bytes at `at` in the store and put its function into the table slot.
    fn install(&mut self, slot: u32, at: u64, len: u64) -> Result<(), String>;
    /// Empty the slot (calls to it then return `EXITED`).
    fn clear(&mut self, slot: u32);
    /// Call the function in the slot.
    fn call(&mut self, slot: u32) -> u32;
}
