//! Where translated code lives and runs in the browser: the engine's module's own memory and function table, the
//! page compiling the units (`host_install`).

use tm_engine::host::{CodeHost, Mark};

/// The room for the engine's own data in the module's memory (taken first, at low addresses, which the compiler of
/// translated code folds into its instructions: above 2 GiB it cannot).
pub const ARENA: u64 = 512 << 20;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// compile the module of `len` bytes at `at` in the store (its mark: the word and generation, `host::Mark`) and
    /// put its function `f` into table index `index`; 0 = failed
    fn host_install(index: u32, at: f64, len: usize, word: u32, generation: u32) -> i32;
    /// compile the module of `len` bytes at `at` in the store and put, for each of the `count` pairs (table index,
    /// k) at `pairs`, its function `f<k>` into the table index; 0 = failed
    fn host_install_fns(
        pairs: *const u32,
        count: usize,
        at: f64,
        len: usize,
        word: u32,
        generation: u32,
    ) -> i32;
    /// hand the module at `at` in the store to a thread that compiles ahead (`CodeHost::precompile`); 0 = there is
    /// none, or it has too much to do
    fn host_precompile(
        at: f64,
        len: usize,
        word: u32,
        generation: u32,
        fns: u32,
        flag: u32,
        ctx: u32,
    ) -> i32;
    /// nonzero: the host has compiled modules for this thread that it can hand over only outside the VM's run
    /// (`CodeHost::inbox`)
    fn host_inbox() -> i32;
    /// monotonic time (ns)
    fn host_now_ns() -> f64;
    /// a line for the machine's log
    fn host_log(ptr: *const u8, len: usize);
    /// copy (ptr, len) into the store of built modules at `at`
    fn host_store_put(at: f64, ptr: *const u8, len: usize);
    /// bytes of the store of built modules
    fn host_store_bytes() -> f64;
    /// put the stub back into table index `index`
    fn host_clear(index: u32);
    /// make table index `index` exist (holding the stub if it is new)
    fn host_ensure(index: u32);
    /// the units' instances of this thread are to be given this as their base (the vCPU's block)
    fn host_set_base(at: u32);
    /// the first table index of the region for translated code (every index from there holds the stub or a unit)
    fn host_table_base() -> u32;
}

/// What an empty slot of the table of units holds: a call to it returns `EXITED`.
#[unsafe(no_mangle)]
pub extern "C" fn tm_stub() -> u32 {
    tm_engine::host::EXITED
}

/// Translated code lives in this module's own memory and function table, and reaches guest RAM in the guest's memory
/// (the module's memory 1); the JavaScript host compiles it.
pub struct JsSpace {
    pub ram_at: u64,
    pub arena: (u64, u64),
    /// the guest's memory is 64-bit (the machine has more than 4 GiB of guest memory)
    pub guest64: bool,
}

impl tm_engine::host::Space for JsSpace {
    fn base(&self) -> *mut u8 {
        // offsets in the module's memory are addresses
        std::ptr::null_mut()
    }
    fn guest_base(&self) -> *mut u8 {
        // (Rust cannot point into the guest's memory: the store is reached through `tm_memory::guest`)
        std::ptr::null_mut()
    }
    fn ram_at(&self) -> u64 {
        self.ram_at
    }
    fn arena(&self) -> (u64, u64) {
        self.arena
    }
    fn shared_memory(&self) -> bool {
        true
    }
    fn guest64(&self) -> bool {
        self.guest64
    }
    fn code_host(&self) -> Box<dyn CodeHost> {
        Box::new(JsHost {
            tbase: unsafe { host_table_base() },
        })
    }
    fn store_bytes(&self) -> u64 {
        unsafe { host_store_bytes() as u64 }
    }
    fn store_put(&self, at: u64, wasm: &[u8]) {
        unsafe { host_store_put(at as f64, wasm.as_ptr(), wasm.len()) }
    }
    fn memory_bytes(&self) -> u64 {
        (core::arch::wasm32::memory_size(0) as u64) << 16
    }
    fn now_ns(&self) -> u64 {
        unsafe { host_now_ns() as u64 }
    }
    fn log(&self, line: &str) {
        unsafe { host_log(line.as_ptr(), line.len()) }
    }
}

struct JsHost {
    tbase: u32,
}

impl CodeHost for JsHost {
    fn set_base(&mut self, at: u32) {
        unsafe { host_set_base(at) }
    }
    fn table_base(&self) -> u32 {
        self.tbase
    }
    fn reserve(&mut self, slot: u32) {
        unsafe { host_clear(self.tbase + slot) }
    }
    fn reserve_once(&mut self, slot: u32) {
        unsafe { host_ensure(self.tbase + slot) }
    }
    fn install(&mut self, slot: u32, at: u64, len: u64, mark: Mark) -> Result<(), String> {
        if unsafe {
            host_install(
                self.tbase + slot,
                at as f64,
                len as usize,
                mark.word,
                mark.generation,
            )
        } != 0
        {
            Ok(())
        } else {
            Err("the host could not compile the module".into())
        }
    }
    fn install_fns(
        &mut self,
        fns: &[(u32, u32)],
        at: u64,
        len: u64,
        mark: Mark,
    ) -> Result<(), String> {
        let pairs: Vec<u32> = fns
            .iter()
            .flat_map(|&(slot, k)| [self.tbase + slot, k])
            .collect();
        if unsafe {
            host_install_fns(
                pairs.as_ptr(),
                fns.len(),
                at as f64,
                len as usize,
                mark.word,
                mark.generation,
            )
        } != 0
        {
            Ok(())
        } else {
            Err("the host could not compile the module".into())
        }
    }
    fn precompile(&mut self, at: u64, len: u64, mark: Mark, fns: u32, flag: u32, ctx: u32) -> bool {
        unsafe {
            host_precompile(
                at as f64,
                len as usize,
                mark.word,
                mark.generation,
                fns,
                flag,
                ctx,
            ) != 0
        }
    }
    fn inbox(&mut self) -> bool {
        inbox()
    }
    fn clear(&mut self, slot: u32) {
        unsafe { host_clear(self.tbase + slot) }
    }
    fn call(&mut self, slot: u32) -> u32 {
        // SAFETY: a function pointer is a table index, and every index of the region holds a `() -> i32` function
        let f: extern "C" fn() -> u32 =
            unsafe { std::mem::transmute((self.tbase + slot) as usize) };
        f()
    }
}

/// Other threads have sent this thread something it has not been handed yet (the modules the threads that compile
/// ahead made): the run gives the thread back to the page for a while.
pub(crate) fn inbox() -> bool {
    unsafe { host_inbox() != 0 }
}
