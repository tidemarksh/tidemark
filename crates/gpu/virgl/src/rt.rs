//! What a no_std library linked into an Emscripten module needs: its allocator (Emscripten's malloc), its panic,
//! the heap's bounds (`sbrk`), the log, the clock, and its state on the worker's one thread.

extern crate alloc;

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;

/// The renderer's room in the VM's memory: its static data and stack from ROOM_BASE (the link's GLOBAL_BASE), its
/// heap after them up to ROOM_END (the link's INITIAL_MEMORY), never beyond: above is the VM's own.
pub const ROOM_BASE: usize = 64 << 20;
pub const ROOM_END: usize = 256 << 20;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn aligned_alloc(align: usize, size: usize) -> *mut c_void;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn abort() -> !;
    fn __errno_location() -> *mut i32;
    static __heap_base: u8;
}

/// Emscripten's malloc (dlmalloc: 8-byte alignment).
struct Malloc;

unsafe impl GlobalAlloc for Malloc {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe {
            if l.align() <= 8 {
                malloc(l.size()) as *mut u8
            } else {
                aligned_alloc(l.align(), l.size().next_multiple_of(l.align())) as *mut u8
            }
        }
    }
    unsafe fn dealloc(&self, p: *mut u8, _: Layout) {
        unsafe { free(p as *mut c_void) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        unsafe {
            if l.align() <= 8 {
                realloc(p as *mut c_void, size) as *mut u8
            } else {
                let q = self.alloc(Layout::from_size_align_unchecked(size, l.align()));
                if !q.is_null() {
                    core::ptr::copy_nonoverlapping(p, q, l.size().min(size));
                    self.dealloc(p, l);
                }
                q
            }
        }
    }
}

#[global_allocator]
static ALLOC: Malloc = Malloc;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    // (a line without allocating: the panic may be the allocator's)
    let mut line = Line([0; 256], 0);
    let _ = core::fmt::write(&mut line, format_args!("3D renderer: {info}"));
    let n = line.1.min(255);
    line.0[n] = 0;
    unsafe {
        tm_emscripten_sys::emscripten_err(line.0.as_ptr() as *const core::ffi::c_char);
        abort()
    }
}

struct Line([u8; 256], usize);

impl core::fmt::Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let room = 255 - self.1.min(255);
        let n = s.len().min(room);
        self.0[self.1..self.1 + n].copy_from_slice(&s.as_bytes()[..n]);
        self.1 += n;
        Ok(())
    }
}

/// The heap, inside the room: from the end of the static data and stack (`__heap_base`) up to ROOM_END.
static BRK: Global<usize> = Global::new(0);

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sbrk(increment: isize) -> *mut c_void {
    BRK.with(|brk| {
        if *brk == 0 {
            *brk = unsafe { &__heap_base as *const u8 as usize };
        }
        let old = *brk;
        if increment < 0 || ROOM_END - old < increment as usize {
            unsafe { *__errno_location() = tm_emscripten_sys::ENOMEM as i32 };
            return usize::MAX as *mut c_void;
        }
        *brk = old + increment as usize;
        old as *mut c_void
    })
}

/// Whether the VM's memory leaves the module its room, and its static data and stack end inside it (the link's
/// GLOBAL_BASE and STACK_SIZE).
pub fn room() -> Result<(), alloc::string::String> {
    let heap = unsafe { &__heap_base as *const u8 as usize };
    if (core::arch::wasm32::memory_size(0) << 16) < ROOM_END
        || !(ROOM_BASE..ROOM_END).contains(&heap)
    {
        return Err("the machine's memory does not leave the renderer its room".into());
    }
    Ok(())
}

/// A line to the worker's log (Emscripten's `out`: the worker's `print`); `error`: to its `printErr`.
pub fn log(text: &str, error: bool) {
    let mut c: Vec<u8> = Vec::with_capacity(text.len() + 1);
    c.extend_from_slice(text.as_bytes());
    c.retain(|&b| b != 0);
    c.push(0);
    let p = c.as_ptr() as *const core::ffi::c_char;
    unsafe {
        if error {
            tm_emscripten_sys::emscripten_err(p)
        } else {
            tm_emscripten_sys::emscripten_out(p)
        }
    }
}

/// The time in milliseconds (the worker's `performance.now()`).
pub fn now() -> f64 {
    unsafe { tm_emscripten_sys::emscripten_get_now() }
}

/// State of the worker's one thread: the renderer runs there only, and its callbacks come while it runs.
pub struct Global<T>(UnsafeCell<T>);

// SAFETY: the module runs on one thread (the GPU worker's); nothing is shared with another
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub const fn new(v: T) -> Global<T> {
        Global(UnsafeCell::new(v))
    }
    /// The state, for `f`. A `with` of the same state must not run inside `f`.
    pub fn with<R>(&self, f: impl FnOnce(&mut T) -> R) -> R {
        // SAFETY: one thread, and no nested `with` of the same state (each state's users are listed by it)
        unsafe { f(&mut *self.0.get()) }
    }
}
