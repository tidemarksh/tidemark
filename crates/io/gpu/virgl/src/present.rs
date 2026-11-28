//! What the screen shows: the scanout (the resource the guest set, and its size), when a picture of it is due (it was
//! flushed, and the last picture is at least PRESENT_MS old), and the picture drawn over the worker's canvas: the
//! resource's texture over the whole of it, in a GL context of its own (one of `webgl::contexts`', as
//! virglrenderer's are).

use core::ffi::c_void;

use tm_emscripten_sys as gl;
use tm_virglrenderer_sys as v;

// (the calls that set the context's state go through the contexts' wrappers, so that the switches know the state)
use crate::webgl::contexts::{
    self, tm_glActiveTexture, tm_glBindFramebuffer, tm_glBindTexture, tm_glBindVertexArray,
    tm_glUseProgram, tm_glViewport,
};

/// The shortest time between two pictures sent to the page (it shows them at the display's rate): a scanout flushed
/// sooner waits, and the last one is always sent.
const PRESENT_MS: f64 = 8.0;

/// The program that draws a scanout; the canvas has no alpha. The renderer keeps a resource marked
/// VIRGL_RESOURCE_Y_0_TOP (a 2D one the guest fills, its first row the image's top) bottom-up, as GL's textures are,
/// and one it renders into top row first: the latter is drawn flipped (seen on Debian's console, a Y_0_TOP dumb
/// buffer). Of a B8G8R8 format, the bytes the guest writes into a Y_0_TOP resource are kept as they are (blue in the
/// red channel: virglrenderer's upload of such a resource does not reorder them), so they are read back in that
/// order; what it renders into one of its own is kept in order (2026-11-28, Hyprland on Omarchy: red and blue swapped
/// when both were read back reordered).
const VERTEX: &core::ffi::CStr = c"#version 300 es
uniform bool flip;
out vec2 uv;
void main() {
  vec2 p = vec2(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0);
  uv = p * 0.5 + 0.5;
  if (flip) uv.y = 1.0 - uv.y;
  gl_Position = vec4(p, 0.0, 1.0);
}
";
const FRAGMENT: &core::ffi::CStr = c"#version 300 es
precision mediump float;
uniform sampler2D image;
uniform bool swap;
in vec2 uv;
out vec4 color;
void main() {
  vec4 c = texture(image, uv);
  color = vec4(swap ? c.bgr : c.rgb, 1.0);
}
";

/// The scanout: the resource and its size.
#[derive(Clone, Copy)]
struct Scanout {
    resource: u32,
    width: u32,
    height: u32,
}

pub struct Present {
    scanout: Option<Scanout>,
    /// the scanout was flushed since its last picture
    flushed: bool,
    presented_at: f64,
    /// our GL context (made at the first picture)
    ctx: *mut c_void,
    /// made at the first picture: the program, its vertex array, and its two settings' places
    program: Option<(gl::GLuint, gl::GLuint, gl::GLint, gl::GLint)>,
}

fn shader(kind: gl::GLenum, text: &core::ffi::CStr) -> gl::GLuint {
    unsafe {
        let s = gl::glCreateShader(kind);
        let p = text.as_ptr();
        gl::glShaderSource(s, 1, &p, core::ptr::null());
        gl::glCompileShader(s);
        s
    }
}

impl Present {
    pub fn new() -> Present {
        Present {
            scanout: None,
            flushed: false,
            presented_at: f64::NEG_INFINITY,
            ctx: core::ptr::null_mut(),
            program: None,
        }
    }

    /// The guest set the scanout (resource 0: none).
    pub fn scanout(&mut self, resource: u32, width: u32, height: u32) {
        self.scanout = (resource != 0).then_some(Scanout {
            resource,
            width,
            height,
        });
        self.flushed = self.scanout.is_some();
    }

    /// The guest flushed `resource`.
    pub fn flushed(&mut self, resource: u32) {
        if self.scanout.is_some_and(|s| s.resource == resource) {
            self.flushed = true;
        }
    }

    /// `resource` is gone.
    pub fn forget(&mut self, resource: u32) {
        if self.scanout.is_some_and(|s| s.resource == resource) {
            self.scanout = None;
        }
    }

    /// Whether a picture is due at `time`: the scanout's size, for the worker to size the canvas.
    pub fn due(&mut self, time: f64) -> Option<(u32, u32)> {
        let s = self.scanout?;
        if !self.flushed || time - self.presented_at < PRESENT_MS {
            return None;
        }
        self.flushed = false;
        self.presented_at = time;
        Some((s.width, s.height))
    }

    /// How long until a picture waiting is due, in ms (None: none waits).
    pub fn wait(&self, time: f64) -> Option<f64> {
        (self.flushed && self.scanout.is_some()).then_some(PRESENT_MS - (time - self.presented_at))
    }

    /// Draw the scanout over the canvas (the worker sized it as `due` said). False: it shows no texture.
    pub fn draw(&mut self) -> bool {
        let Some(Scanout {
            resource: id,
            width,
            height,
        }) = self.scanout
        else {
            return false;
        };
        let mut info = core::mem::MaybeUninit::<v::virgl_renderer_resource_info>::zeroed();
        if unsafe { v::virgl_renderer_resource_get_info(id as i32, info.as_mut_ptr()) } != 0 {
            return false;
        }
        let info = unsafe { info.assume_init() };
        if info.tex_id == 0 {
            return false;
        }
        if self.ctx.is_null() {
            self.ctx = contexts::create();
        }
        contexts::make_current(self.ctx);
        let (program, vao, swap, flip) = *self.program.get_or_insert_with(|| unsafe {
            let p = gl::glCreateProgram();
            gl::glAttachShader(p, shader(gl::GL_VERTEX_SHADER, VERTEX));
            gl::glAttachShader(p, shader(gl::GL_FRAGMENT_SHADER, FRAGMENT));
            gl::glLinkProgram(p);
            let mut vao = 0;
            gl::glGenVertexArrays(1, &mut vao);
            (
                p,
                vao,
                gl::glGetUniformLocation(p, c"swap".as_ptr()),
                gl::glGetUniformLocation(p, c"flip".as_ptr()),
            )
        });
        tm_glBindFramebuffer(gl::GL_FRAMEBUFFER, 0);
        tm_glViewport(0, 0, width as i32, height as i32);
        tm_glUseProgram(program);
        tm_glBindVertexArray(vao);
        tm_glActiveTexture(gl::GL_TEXTURE0);
        tm_glBindTexture(gl::GL_TEXTURE_2D, info.tex_id);
        unsafe {
            gl::glTexParameteri(
                gl::GL_TEXTURE_2D,
                gl::GL_TEXTURE_MIN_FILTER,
                gl::GL_NEAREST as i32,
            );
            gl::glTexParameteri(
                gl::GL_TEXTURE_2D,
                gl::GL_TEXTURE_MAG_FILTER,
                gl::GL_NEAREST as i32,
            );
            let bgr = info.virgl_format == v::virgl_formats_VIRGL_FORMAT_B8G8R8A8_UNORM
                || info.virgl_format == v::virgl_formats_VIRGL_FORMAT_B8G8R8X8_UNORM;
            let filled = info.flags & v::VIRGL_RESOURCE_Y_0_TOP != 0;
            gl::glUniform1i(swap, (bgr && filled) as i32);
            gl::glUniform1i(flip, !filled as i32);
            gl::glDrawArrays(gl::GL_TRIANGLES, 0, 3);
        }
        true
    }
}
