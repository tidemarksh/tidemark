//! The guest's memory in the browser: memory 1 of the VM module, 64-bit, which Rust cannot point into
//!. The store is reached through these functions. Each is a call into an import here (so
//! that nothing is assumed about what it does); `xtask` replaces every body, after linking, with the few
//! instructions on memory 1 its name says (`xtask/src/guest.rs`), and V8 compiles them into their callers. An
//! address is the byte's offset in memory 1. A function whose body was not replaced traps.

#[link(wasm_import_module = "env")]
unsafe extern "C" {
    /// (never called once the bodies are replaced; `which` keeps the bodies apart, so none is merged with another)
    fn tm_guest_unreplaced(which: u32, a: u64, b: u64, c: u64) -> u64;
}

macro_rules! guest_fns {
    ($( $(#[$m:meta])* $n:literal fn $name:ident($($p:ident: $t:ty),*) $(-> $r:ty)?; )*) => {$(
        $(#[$m])*
        #[unsafe(no_mangle)]
        #[inline(never)]
        pub extern "C" fn $name($($p: $t),*) $(-> $r)? {
            #[allow(clippy::unnecessary_cast)]
            let r = unsafe { guest_fns!(@call $n; $($p)*) };
            let _ = r;
            $( r as $r )?
        }
    )*};
    (@call $n:literal;) => { tm_guest_unreplaced($n, 0, 0, 0) };
    (@call $n:literal; $a:ident) => { tm_guest_unreplaced($n, $a as u64, 0, 0) };
    (@call $n:literal; $a:ident $b:ident) => { tm_guest_unreplaced($n, $a as u64, $b as u64, 0) };
    (@call $n:literal; $a:ident $b:ident $c:ident) => {
        tm_guest_unreplaced($n, $a as u64, $b as u64, $c as u64)
    };
}

guest_fns! {
    /// `len` bytes from memory 1 at `at` to this module's memory at `dst`.
    1 fn tm_guest_copy_out(dst: *mut u8, at: u64, len: usize);
    /// `len` bytes from this module's memory at `src` to memory 1 at `at`.
    2 fn tm_guest_copy_in(at: u64, src: *const u8, len: usize);
    /// `len` bytes of memory 1 at `at` become `byte`.
    3 fn tm_guest_fill(at: u64, byte: u32, len: u64);
    /// The byte, 2, 4 or 8 bytes (little endian) at `at`: plain loads, alignment not needed.
    4 fn tm_guest_get8(at: u64) -> u64;
    5 fn tm_guest_get16(at: u64) -> u64;
    6 fn tm_guest_get32(at: u64) -> u64;
    7 fn tm_guest_get64(at: u64) -> u64;
    /// Plain stores of the low 1, 2, 4 or 8 bytes of `v` at `at`.
    8 fn tm_guest_put8(at: u64, v: u64);
    9 fn tm_guest_put16(at: u64, v: u64);
    10 fn tm_guest_put32(at: u64, v: u64);
    11 fn tm_guest_put64(at: u64, v: u64);
    /// Atomic compare-and-exchange of the 1, 2, 4 or 8 bytes at `at` (aligned): the value it found.
    12 fn tm_guest_cmpxchg8(at: u64, old: u64, new: u64) -> u64;
    13 fn tm_guest_cmpxchg16(at: u64, old: u64, new: u64) -> u64;
    14 fn tm_guest_cmpxchg32(at: u64, old: u64, new: u64) -> u64;
    15 fn tm_guest_cmpxchg64(at: u64, old: u64, new: u64) -> u64;
    /// Atomic load and store of the 8 bytes at `at` (aligned).
    16 fn tm_guest_atomic_get64(at: u64) -> u64;
    17 fn tm_guest_atomic_put64(at: u64, v: u64);
    /// Memory 1's size in 64 KiB pages.
    18 fn tm_guest_pages() -> u64;
    /// Grow memory 1 by `pages`: its size before, in pages (`u64::MAX`: it cannot grow).
    19 fn tm_guest_grow(pages: u64) -> u64;
    /// 1 if memory 1 is 64-bit (a machine of more than 4 GiB of guest memory), 0 if 32-bit.
    20 fn tm_guest_is64() -> u64;
}
