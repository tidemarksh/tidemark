//! The renderer's room in the VM's memory: its static data and stack from ROOM_BASE (the link's GLOBAL_BASE), its heap
//! after them up to ROOM_END (the link's INITIAL_MEMORY), never beyond: above is the VM's own.

extern crate alloc;

use core::ffi::c_void;

use tm_gpu_rt::Global;

pub const ROOM_BASE: usize = 64 << 20;
pub const ROOM_END: usize = 256 << 20;

unsafe extern "C" {
    fn __errno_location() -> *mut i32;
    static __heap_base: u8;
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
