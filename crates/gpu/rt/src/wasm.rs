//! (the module's parts: wasm only)

pub mod fds;
pub mod guest;
pub mod pool;
pub mod room;

extern crate alloc;

use alloc::vec::Vec;
use core::alloc::{GlobalAlloc, Layout};
use core::cell::UnsafeCell;
use core::ffi::c_void;

unsafe extern "C" {
    fn malloc(size: usize) -> *mut c_void;
    fn aligned_alloc(align: usize, size: usize) -> *mut c_void;
    fn realloc(p: *mut c_void, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
    fn abort() -> !;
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
    let _ = core::fmt::write(&mut line, format_args!("renderer: {info}"));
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
