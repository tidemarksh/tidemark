//! virglrenderer started on a WebGL2 context of the worker's canvas: the context, virglrenderer's callbacks (its GL
//! contexts, its fences), its log.

extern crate alloc;

use alloc::format;
use alloc::string::String;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicU32, Ordering};

use tm_emscripten_sys as em;
use tm_virglrenderer_sys as v;

use crate::webgl::{contexts, errors};
use tm_gpu_rt::{Global, log};

/// virglrenderer's log lines below this level are not shown.
static LOG_LEVEL: AtomicU32 = AtomicU32::new(v::virgl_log_level_flags_VIRGL_LOG_LEVEL_WARNING);

unsafe extern "C" fn create_gl_context(
    _cookie: *mut c_void,
    _scanout: c_int,
    _param: *mut v::virgl_renderer_gl_ctx_param,
) -> v::virgl_renderer_gl_context {
    contexts::create()
}

unsafe extern "C" fn destroy_gl_context(_cookie: *mut c_void, ctx: v::virgl_renderer_gl_context) {
    contexts::destroy(ctx)
}

unsafe extern "C" fn make_current(
    _cookie: *mut c_void,
    _scanout: c_int,
    ctx: v::virgl_renderer_gl_context,
) -> c_int {
    contexts::make_current(ctx);
    0
}

unsafe extern "C" fn log_line(
    level: v::virgl_log_level_flags,
    message: *const c_char,
    _user: *mut c_void,
) {
    if level < LOG_LEVEL.load(Ordering::Relaxed) {
        return;
    }
    // SAFETY: virglrenderer's line
    let text = unsafe { core::ffi::CStr::from_ptr(message) }.to_string_lossy();
    log(
        &format!("virgl: {}", text.trim_end()),
        level >= v::virgl_log_level_flags_VIRGL_LOG_LEVEL_WARNING,
    );
}

static CALLBACKS: Global<v::virgl_renderer_callbacks> = Global::new(v::virgl_renderer_callbacks {
    // (3: the context fences, of a context's ring)
    version: 3,
    write_fence: Some(crate::fences::passed),
    create_gl_context: Some(create_gl_context),
    destroy_gl_context: Some(destroy_gl_context),
    make_current: Some(make_current),
    get_drm_fd: None,
    write_context_fence: Some(crate::fences::context_passed),
    get_server_fd: None,
    get_egl_display: None,
});

/// Start: the WebGL2 context on the canvas (`#canvas`, the worker's Module.canvas), then virglrenderer on it. With
/// `debug`, virglrenderer's whole log and WebGL's errors; with `check`, the recorded GL state compared with WebGL's at
/// each context switch.
pub fn start(debug: bool, check: bool) -> Result<(), String> {
    let mut a = core::mem::MaybeUninit::<em::EmscriptenWebGLContextAttributes>::uninit();
    let gl = unsafe {
        em::emscripten_webgl_init_context_attributes(a.as_mut_ptr());
        let mut a = a.assume_init();
        a.majorVersion = 2;
        a.minorVersion = 0;
        a.alpha = false;
        a.depth = false;
        a.stencil = false;
        a.antialias = false;
        a.premultipliedAlpha = false;
        a.preserveDrawingBuffer = false;
        a.enableExtensionsByDefault = true;
        em::emscripten_webgl_create_context(c"#canvas".as_ptr(), &a)
    };
    if (gl as isize) <= 0 {
        return Err(format!(
            "the renderer could not start on WebGL2 (no context: {})",
            gl as isize
        ));
    }
    if unsafe { em::emscripten_webgl_make_context_current(gl) }
        != em::EMSCRIPTEN_RESULT_SUCCESS as i32
    {
        return Err(
            "the renderer could not start on WebGL2 (its context cannot be made current)".into(),
        );
    }
    contexts::init();
    contexts::set_checking(check);
    if debug {
        LOG_LEVEL.store(
            v::virgl_log_level_flags_VIRGL_LOG_LEVEL_DEBUG,
            Ordering::Relaxed,
        );
        errors::ask(true);
    }
    // (a cookie is required; the callbacks have no use for one)
    static COOKIE: Global<u32> = Global::new(0);
    let r = unsafe {
        v::virgl_set_log_callback(Some(log_line), core::ptr::null_mut(), None);
        v::virgl_renderer_init(
            COOKIE.with(|c| c as *mut u32 as *mut c_void),
            v::VIRGL_RENDERER_USE_GLES as c_int,
            CALLBACKS.with(|c| c as *mut v::virgl_renderer_callbacks),
        )
    };
    if r < 0 {
        return Err(format!("the renderer could not start on WebGL2 ({r})"));
    }
    Ok(())
}
