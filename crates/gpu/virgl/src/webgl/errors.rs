//! GL errors: virglrenderer asks after every command, and only warns (this build has no CHECK_GL_ERRORS); in WebGL
//! each ask is a round trip to the browser's GPU process. So WebGL is asked only when the renderer's whole log is
//! wanted (the machine tab's `virgl-debug`); otherwise there is no error to report.

use core::sync::atomic::{AtomicBool, Ordering};

use tm_emscripten_sys::*;

static ASK: AtomicBool = AtomicBool::new(false);

/// Ask WebGL for the errors from now on, or not.
pub fn ask(on: bool) {
    ASK.store(on, Ordering::Relaxed);
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_get_error() -> GLenum {
    if ASK.load(Ordering::Relaxed) {
        unsafe { glGetError() }
    } else {
        GL_NO_ERROR
    }
}
