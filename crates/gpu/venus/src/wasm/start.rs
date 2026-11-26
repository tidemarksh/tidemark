//! vkr started: its log to the worker's, and its fences' retirement to `fences`.

use core::ffi::{c_char, c_void};

use tm_gpu_rt::log;
use tm_vkr_sys as vkr;

/// virglrenderer's log levels (`enum virgl_log_level_flags`): all but debugging are shown (vkr says what fails at its
/// informational level).
const LOG_INFO: u32 = 1;

unsafe extern "C" fn log_line(level: u32, message: *const c_char, _user: *mut c_void) {
    if level < LOG_INFO {
        return;
    }
    // SAFETY: vkr's line
    let text = unsafe { core::ffi::CStr::from_ptr(message) }.to_string_lossy();
    log(&alloc::format!("vkr: {}", text.trim_end()), true);
}

extern crate alloc;

static CALLBACKS: vkr::vkr_renderer_callbacks = vkr::vkr_renderer_callbacks {
    debug_logger: Some(log_line),
    retire_fence: Some(super::fences::retired),
};

pub fn start() -> Result<(), &'static str> {
    // (vkr's renderer API needs a thread per queue to retire fences, and calls back from it: here a fiber)
    let flags = vkr::VKR_RENDERER_THREAD_SYNC | vkr::VKR_RENDERER_ASYNC_FENCE_CB;
    if unsafe { vkr::vkr_renderer_init(flags, &CALLBACKS) } {
        Ok(())
    } else {
        Err("vkr could not start")
    }
}
