//! The renderer's room in the VM's memory (`tm_gpu_rt::room`): from ROOM_BASE (the link's GLOBAL_BASE) to ROOM_END (the
//! link's INITIAL_MEMORY), after the OpenGL renderer's (design/memory-ja.md).

extern crate alloc;

use core::ffi::c_void;

pub const ROOM_BASE: usize = 256 << 20;
pub const ROOM_END: usize = 512 << 20;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sbrk(increment: isize) -> *mut c_void {
    unsafe { tm_gpu_rt::room::sbrk(increment, ROOM_END) }
}

/// Whether the VM's memory leaves the module its room.
pub fn room() -> Result<(), alloc::string::String> {
    tm_gpu_rt::room::check(ROOM_BASE, ROOM_END)
}
