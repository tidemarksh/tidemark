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

unsafe extern "C" {
    fn __syscall_fcntl64(fd: i32, cmd: i32, varargs: *const u32) -> i32;
    fn __errno_location() -> *mut i32;
}

#[link(wasm_import_module = "wasi_snapshot_preview1")]
unsafe extern "C" {
    /// (Emscripten's close: WASI's)
    fn fd_close(fd: i32) -> u16;
}

/// fcntl, as wasm passes C's variable arguments (a pointer to them): duplicating a shared blob's descriptor names the
/// same place (`shared`); anything else is Emscripten's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fcntl(fd: i32, cmd: i32, varargs: *const u32) -> i32 {
    const F_DUPFD: i32 = 0;
    const F_DUPFD_CLOEXEC: i32 = 1030;
    if crate::shared::place(fd).is_some() {
        return match cmd {
            F_DUPFD | F_DUPFD_CLOEXEC => crate::shared::dup(fd).unwrap_or(-1),
            _ => 0,
        };
    }
    let r = unsafe { __syscall_fcntl64(fd, cmd, varargs) };
    if r < 0 {
        unsafe { *__errno_location() = -r };
        return -1;
    }
    r
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn close(fd: i32) -> i32 {
    if crate::shared::close(fd) {
        return 0;
    }
    let e = unsafe { fd_close(fd) };
    if e != 0 {
        unsafe { *__errno_location() = e as i32 };
        return -1;
    }
    0
}
