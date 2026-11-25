//! The scanout drawn over the worker's canvas: the resource's texture over the whole of it, in a GL context of its own
//! (as virglrenderer's are, on the one WebGL2 context: the port's vctx keeps each one's state).

use core::ffi::c_void;

use tm_emscripten_sys as gl;
use tm_virglrenderer_sys as v;

// The port's wrappers of the calls that set the context's state (third_party/virglrenderer/include/epoxy/gl.h): our
// own drawing goes through them too, so that the switches between contexts know the state.
unsafe extern "C" {
    fn tm_vctx_make_current(ctx: *mut c_void);
    fn tm_glBindFramebuffer(target: gl::GLenum, framebuffer: gl::GLuint);
    fn tm_glViewport(x: gl::GLint, y: gl::GLint, w: gl::GLsizei, h: gl::GLsizei);
    fn tm_glUseProgram(program: gl::GLuint);
    fn tm_glBindVertexArray(array: gl::GLuint);
    fn tm_glActiveTexture(texture: gl::GLenum);
    fn tm_glBindTexture(target: gl::GLenum, texture: gl::GLuint);
}

/// The program that draws a scanout. A B8G8R8 format is kept by the renderer on GLES as its bytes are (blue in the red
/// channel), so it is read back in that order; the canvas has no alpha. The renderer keeps a resource marked
/// VIRGL_RESOURCE_Y_0_TOP (a 2D one the guest fills, its first row the image's top) bottom-up, as GL's textures are,
/// and one it renders into top row first: the latter is drawn flipped (seen on Debian's console, a Y_0_TOP dumb
/// buffer).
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

pub struct Present {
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
    pub fn new(ctx: *mut c_void) -> Present {
        Present { ctx, program: None }
    }

    /// Draw resource `id` over the canvas of `width` x `height`. False: it is not a texture.
    pub fn draw(&mut self, id: u32, width: u32, height: u32) -> bool {
        let mut info = core::mem::MaybeUninit::<v::virgl_renderer_resource_info>::zeroed();
        if unsafe { v::virgl_renderer_resource_get_info(id as i32, info.as_mut_ptr()) } != 0 {
            return false;
        }
        let info = unsafe { info.assume_init() };
        if info.tex_id == 0 {
            return false;
        }
        unsafe {
            tm_vctx_make_current(self.ctx);
            let (program, vao, swap, flip) = *self.program.get_or_insert_with(|| {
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
            gl::glUniform1i(swap, bgr as i32);
            gl::glUniform1i(flip, (info.flags & v::VIRGL_RESOURCE_Y_0_TOP == 0) as i32);
            gl::glDrawArrays(gl::GL_TRIANGLES, 0, 3);
        }
        true
    }
}
