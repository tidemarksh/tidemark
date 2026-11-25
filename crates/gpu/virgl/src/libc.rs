//! The threads virglrenderer's C (mesa's c11 threads) names, for a renderer that runs on one thread and is not asked
//! for its sync thread: mutexes and condition variables have nothing to guard or wait for (the module is built without
//! Emscripten's pthreads), and a thread cannot start. Each is declared by its parameters' types as wasm has them:
//! pointers, and `pthread_t` (a pointer in Emscripten's libc).

use core::ffi::c_void;

use tm_emscripten_sys::{EAGAIN, ESRCH, ETIMEDOUT};

type Ptr = *mut c_void;

#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_init(_: Ptr, _: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_destroy(_: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_lock(_: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_unlock(_: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_init(_: Ptr, _: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_destroy(_: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_signal(_: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_wait(_: Ptr, _: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_timedwait(_: Ptr, _: Ptr, _: Ptr) -> i32 {
    ETIMEDOUT as i32
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_create(_: Ptr, _: Ptr, _: Ptr, _: Ptr) -> i32 {
    EAGAIN as i32
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_join(_: Ptr, _: Ptr) -> i32 {
    ESRCH as i32
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_self() -> Ptr {
    core::ptr::null_mut()
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_setname_np(_: Ptr, _: Ptr) -> i32 {
    0
}
