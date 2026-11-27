//! A renderer's room in the VM's memory: its module's static data and stack from the room's start (the link's
//! GLOBAL_BASE), its heap after them up to the room's end, never beyond: around it is the VM's own (design/memory-ja.md).
//! Each renderer's module defines `sbrk` (what Emscripten's malloc grows its heap with) over [`sbrk`] with its room's
//! end.

extern crate alloc;

use core::ffi::c_void;

use crate::Global;

unsafe extern "C" {
    fn __errno_location() -> *mut i32;
    static __heap_base: u8;
}

/// The heap's end so far (0: not started), from the end of the static data and stack (`__heap_base`).
static BRK: Global<usize> = Global::new(0);

/// `sbrk` inside the room that ends at `end`.
///
/// # Safety
/// As C's `sbrk`; the module's static data end below `end`.
pub unsafe fn sbrk(increment: isize, end: usize) -> *mut c_void {
    BRK.with(|brk| {
        if *brk == 0 {
            *brk = unsafe { &__heap_base as *const u8 as usize };
        }
        let old = *brk;
        if increment < 0 || end - old < increment as usize {
            unsafe { *__errno_location() = tm_emscripten_sys::ENOMEM as i32 };
            return usize::MAX as *mut c_void;
        }
        *brk = old + increment as usize;
        old as *mut c_void
    })
}

/// Whether the VM's memory leaves the module its room [`start`, `end`), and its static data and stack end inside it
/// (the link's GLOBAL_BASE and STACK_SIZE).
pub fn check(start: usize, end: usize) -> Result<(), alloc::string::String> {
    let heap = unsafe { &__heap_base as *const u8 as usize };
    if (core::arch::wasm32::memory_size(0) << 16) < end || !(start..end).contains(&heap) {
        return Err("the machine's memory does not leave the renderer its room".into());
    }
    Ok(())
}
