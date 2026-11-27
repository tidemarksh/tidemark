//! The guest's memory, as a renderer reaches it (design/memory-ja.md 0.2): the bytes a renderer shares with the guest
//! (the pages behind an OpenGL resource, the Vulkan pool) are in the guest's memory (memory 1 of the VM, 64-bit), not
//! in the renderer's (the VM's memory, where its room is). A place there is a u64; the renderer copies to and from it,
//! and loads and stores single words atomically, through the page's functions (`crates/gpu/rt/guest.js`, each module
//! links it), which take the place as two halves (a JavaScript number has 53 bits, an i64 would be a BigInt).
//!
//! The same, callable from C (vkr's rings and replies: `third_party/virglrenderer/vkr-guest.patch`), as
//! `tm_gpu_guest_*` with the place as a u64.

unsafe extern "C" {
    fn tm_gpu_guest_read(dst: *mut u8, at_lo: u32, at_hi: u32, len: usize);
    fn tm_gpu_guest_write(at_lo: u32, at_hi: u32, src: *const u8, len: usize);
    fn tm_gpu_guest_load32(at_lo: u32, at_hi: u32) -> u32;
    fn tm_gpu_guest_store32(at_lo: u32, at_hi: u32, v: u32);
    fn tm_gpu_guest_and32(at_lo: u32, at_hi: u32, mask: u32) -> u32;
    fn tm_gpu_guest_or32(at_lo: u32, at_hi: u32, mask: u32) -> u32;
    fn tm_gpu_guest_zero(at_lo: u32, at_hi: u32, len_lo: u32, len_hi: u32);
}

/// `dst.len()` bytes from the guest's memory at `at` into `dst`.
pub fn read(at: u64, dst: &mut [u8]) {
    // SAFETY: `dst` is this module's memory, `dst.len()` bytes
    unsafe { tm_gpu_guest_read(dst.as_mut_ptr(), at as u32, (at >> 32) as u32, dst.len()) }
}

/// `src` to the guest's memory at `at`.
pub fn write(at: u64, src: &[u8]) {
    // SAFETY: as in `read`
    unsafe { tm_gpu_guest_write(at as u32, (at >> 32) as u32, src.as_ptr(), src.len()) }
}

/// `len` bytes of the guest's memory at `at` become 0.
pub fn zero(at: u64, len: u64) {
    unsafe { tm_gpu_guest_zero(at as u32, (at >> 32) as u32, len as u32, (len >> 32) as u32) }
}

/// The 4 bytes at `at` (a multiple of 4), loaded atomically (sequentially consistent, as JavaScript's `Atomics`).
pub fn load32(at: u64) -> u32 {
    unsafe { tm_gpu_guest_load32(at as u32, (at >> 32) as u32) }
}

/// `v` stored atomically at `at` (a multiple of 4).
pub fn store32(at: u64, v: u32) {
    unsafe { tm_gpu_guest_store32(at as u32, (at >> 32) as u32, v) }
}

/// The 4 bytes at `at` (a multiple of 4) and-ed with `mask`, atomically: what they were.
pub fn and32(at: u64, mask: u32) -> u32 {
    unsafe { tm_gpu_guest_and32(at as u32, (at >> 32) as u32, mask) }
}

/// The 4 bytes at `at` (a multiple of 4) or-ed with `mask`, atomically: what they were.
pub fn or32(at: u64, mask: u32) -> u32 {
    unsafe { tm_gpu_guest_or32(at as u32, (at >> 32) as u32, mask) }
}

/// (for C) `len` bytes from the guest's memory at `at` to `dst`.
///
/// # Safety
/// `dst..dst + len` is this module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_gpu_guest_copy_out(dst: *mut u8, at: u64, len: usize) {
    unsafe { tm_gpu_guest_read(dst, at as u32, (at >> 32) as u32, len) }
}

/// (for C) `len` bytes from `src` to the guest's memory at `at`.
///
/// # Safety
/// `src..src + len` is this module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_gpu_guest_copy_in(at: u64, src: *const u8, len: usize) {
    unsafe { tm_gpu_guest_write(at as u32, (at >> 32) as u32, src, len) }
}

/// (for C) [`load32`].
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_guest_load_u32(at: u64) -> u32 {
    load32(at)
}

/// (for C) [`store32`].
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_guest_store_u32(at: u64, v: u32) {
    store32(at, v)
}

/// (for C) [`and32`].
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_guest_and_u32(at: u64, mask: u32) -> u32 {
    and32(at, mask)
}

/// (for C) [`or32`].
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_guest_or_u32(at: u64, mask: u32) -> u32 {
    or32(at, mask)
}
