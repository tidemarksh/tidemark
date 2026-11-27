//! The C library as vkr and Mesa's util see it in this module: threads are fibers (`fibers`), and the memory they share
//! by file descriptor is the module's (`tm_gpu_rt::fds`: an anonymous file is new memory; `mmap` of one of these
//! descriptors is where its memory is; any other goes to Emscripten's own). Each is declared by its parameters' types as
//! wasm has them.

use core::ffi::c_void;

use tm_emscripten_sys::ETIMEDOUT;
use tm_gpu_rt::{fds, now};

use super::fibers;

type Ptr = *mut c_void;

unsafe extern "C" {
    fn emscripten_builtin_mmap(
        addr: Ptr,
        len: usize,
        prot: i32,
        flags: i32,
        fd: i32,
        off: i64,
    ) -> Ptr;
    fn emscripten_builtin_munmap(addr: Ptr, len: usize) -> i32;
}

// Threads.

#[unsafe(no_mangle)]
pub extern "C" fn pthread_create(
    t: *mut usize,
    _attr: Ptr,
    f: unsafe extern "C" fn(Ptr) -> Ptr,
    arg: Ptr,
) -> i32 {
    unsafe { *t = fibers::spawn(f, arg) };
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_join(t: usize, ret: *mut Ptr) -> i32 {
    fibers::join(t);
    if !ret.is_null() {
        unsafe { *ret = core::ptr::null_mut() };
    }
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_detach(_t: usize) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_self() -> usize {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_equal(a: usize, b: usize) -> i32 {
    (a == b) as i32
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_setname_np(_t: usize, _name: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_init(_m: Ptr, _a: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_destroy(_m: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_lock(_m: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_trylock(_m: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutex_unlock(_m: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_init(_c: Ptr, _a: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_destroy(_c: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_wait(c: Ptr, _m: Ptr) -> i32 {
    let _ = fibers::wait_on(c as usize, None);
    0
}
/// (struct timespec: seconds, a 64-bit time_t, then nanoseconds; on the realtime clock)
///
/// (`sched_yield` stays Emscripten's: its malloc spins on it, and a switch there would reach every allocation. vkr's
/// threads yield by sleeping.)
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_timedwait(c: Ptr, _m: Ptr, abstime: *const i64) -> i32 {
    // the deadline as the worker's clock: what is left of it, from the wall clock now
    let (sec, nsec) = unsafe { (*abstime, *(abstime.add(1) as *const i32)) };
    let wall_ms = unsafe { tm_wall_ms() };
    let left = (sec as f64 * 1000.0 + nsec as f64 / 1e6 - wall_ms).max(0.0);
    if fibers::wait_on(c as usize, Some(now() + left)) {
        0
    } else {
        ETIMEDOUT as i32
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_signal(c: Ptr) -> i32 {
    fibers::wake(c as usize);
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_cond_broadcast(c: Ptr) -> i32 {
    fibers::wake(c as usize);
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutexattr_init(_a: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutexattr_destroy(_a: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_mutexattr_settype(_a: Ptr, _t: i32) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_condattr_init(_a: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_condattr_destroy(_a: Ptr) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_condattr_setclock(_a: Ptr, _clock: i32) -> i32 {
    0
}
#[unsafe(no_mangle)]
pub extern "C" fn pthread_setcancelstate(_state: i32, old: *mut i32) -> i32 {
    if !old.is_null() {
        unsafe { *old = 0 };
    }
    0
}
/// (pthread_once_t: an int, 0 until done)
#[unsafe(no_mangle)]
pub extern "C" fn pthread_once(once: *mut i32, f: unsafe extern "C" fn()) -> i32 {
    unsafe {
        if *once == 0 {
            *once = 1;
            f();
        }
    }
    0
}

/// The thread's block, as musl's libc asks for it (`__get_tp`: its random names, dlerror's message, the stack guard):
/// one, the renderer's thread's, zeroed.
#[repr(C, align(16))]
struct ThreadBlock([u8; 1024]);
static mut THREAD: ThreadBlock = ThreadBlock([0; 1024]);

#[unsafe(no_mangle)]
pub extern "C" fn __get_tp() -> Ptr {
    core::ptr::addr_of_mut!(THREAD) as Ptr
}

#[unsafe(no_mangle)]
pub extern "C" fn clock_nanosleep(_clock: i32, _flags: i32, _req: Ptr, _rem: Ptr) -> i32 {
    fibers::yield_turn();
    0
}

unsafe extern "C" {
    /// the wall clock (ms since 1970: Emscripten's)
    #[link_name = "emscripten_date_now"]
    fn tm_wall_ms() -> f64;
}

// Memory shared by descriptor.

#[unsafe(no_mangle)]
pub extern "C" fn os_create_anonymous_file(size: i64, _name: Ptr) -> i32 {
    fds::create(size.max(0) as usize).unwrap_or(-1)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn mmap(
    addr: Ptr,
    len: usize,
    prot: i32,
    flags: i32,
    fd: i32,
    off: i64,
) -> Ptr {
    if fds::place(fd).is_none() {
        return unsafe { emscripten_builtin_mmap(addr, len, prot, flags, fd, off) };
    }
    // (memory in the guest's memory: a copy here, see tm_gpu_rt::fds)
    match (off >= 0)
        .then(|| fds::map(fd, off as usize, len))
        .flatten()
    {
        Some(p) => p as Ptr,
        None => usize::MAX as Ptr,
    }
}

unsafe extern "C" {
    fn __lseek(fd: i32, offset: i64, whence: i32) -> i64;
    fn __syscall_fcntl64(fd: i32, cmd: i32, varargs: *const u32) -> i32;
    fn __errno_location() -> *mut i32;
}

#[link(wasm_import_module = "wasi_snapshot_preview1")]
unsafe extern "C" {
    /// (Emscripten's close: WASI's)
    fn fd_close(fd: i32) -> u16;
}

/// (a dma-buf's size is asked by seeking to its end)
#[unsafe(no_mangle)]
pub unsafe extern "C" fn lseek(fd: i32, offset: i64, whence: i32) -> i64 {
    const SEEK_END: i32 = 2;
    match fds::place(fd) {
        Some((_, size)) if whence == SEEK_END => size as i64 + offset,
        Some(_) => offset,
        None => unsafe { __lseek(fd, offset, whence) },
    }
}

/// fcntl, as wasm passes C's variable arguments (a pointer to them): duplicating one of the module's descriptors names
/// the same memory; anything else is Emscripten's.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn fcntl(fd: i32, cmd: i32, varargs: *const u32) -> i32 {
    const F_DUPFD: i32 = 0;
    const F_DUPFD_CLOEXEC: i32 = 1030;
    if fds::place(fd).is_some() {
        return match cmd {
            F_DUPFD | F_DUPFD_CLOEXEC => fds::dup(fd).unwrap_or(-1),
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
    if fds::close(fd) {
        return 0;
    }
    let e = unsafe { fd_close(fd) };
    if e != 0 {
        unsafe { *__errno_location() = e as i32 };
        return -1;
    }
    0
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn munmap(addr: Ptr, len: usize) -> i32 {
    // (a descriptor's memory stays until the descriptor is closed; a copy of the guest's goes now)
    if fds::unmap(addr as usize) {
        return 0;
    }
    unsafe { emscripten_builtin_munmap(addr, len) }
}
