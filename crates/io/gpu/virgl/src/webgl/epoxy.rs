//! What virglrenderer asks libepoxy, answered for the one WebGL2 context: it is GLES 3.0, and its extensions are the
//! ones WebGL enabled (Emscripten names each WebGL extension with a GL_ prefix), and the memory objects `memory` does.

use core::ffi::{CStr, c_char};

use tm_emscripten_sys::*;

#[unsafe(no_mangle)]
pub extern "C" fn epoxy_is_desktop_gl() -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "C" fn epoxy_gl_version() -> i32 {
    30
}

#[unsafe(no_mangle)]
pub extern "C" fn epoxy_has_gl_extension(extension: *const c_char) -> bool {
    // SAFETY: virglrenderer's name of an extension
    let wanted = unsafe { CStr::from_ptr(extension) };
    if wanted == c"GL_EXT_memory_object" || wanted == c"GL_EXT_memory_object_fd" {
        return true;
    }
    let mut n = 0;
    unsafe { glGetIntegerv(GL_NUM_EXTENSIONS, &mut n) };
    (0..n.max(0) as GLuint).any(|i| {
        let name = unsafe { glGetStringi(GL_EXTENSIONS, i) };
        // SAFETY: WebGL's name of an extension, or null
        !name.is_null() && unsafe { CStr::from_ptr(name as *const c_char) } == wanted
    })
}
