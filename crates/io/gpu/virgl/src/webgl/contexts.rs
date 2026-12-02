//! virglrenderer's GL contexts on the one WebGL2 context. WebGL contexts share no objects, so every context
//! virglrenderer asks for is the same WebGL2 context; but virglrenderer keeps, per context, what it last set
//! (bindings, enables, its program, its vertex array object) and does not set it again. So each context's GL state
//! (GLES 3.0's state tables, as WebGL2 has them) is kept, and the WebGL2 context is given the state of the context
//! virglrenderer makes current: each context sees its own state, as with separate contexts sharing objects. A new
//! context starts from the WebGL2 context's initial state, read once before anything was drawn.
//!
//! The state is not read back at a switch: in WebGL each query costs some 40 microseconds, and reading the whole state
//! took 10 to 14 ms a switch, three switches a frame (measured). Instead the calls that set it go through the wrappers
//! below (`include/epoxy/gl.h` of `third_party/virglrenderer` points virglrenderer's calls at them; our own drawing
//! calls them too), which record it as `live`, the WebGL2 context's state; a switch keeps `live` as the leaving
//! context's and sets the whole of the coming one's. With checking on (the machine tab's `virgl-check`), the recorded
//! state is compared with WebGL's after each switch.
//!
//! A deleted object leaves every context's record, not only the current one's (GL's rule): GL keeps an object bound
//! elsewhere alive, but WebGL deletes it at once, and Emscripten's layer never gives its name again and binds and
//! reads a deleted name as none. So another context's record must not keep it, or the state set at a switch would
//! differ from the record (the check found it: a program virglrenderer deleted, recorded where WebGL had none).
//!
//! Not kept per context: the current values of vertex attributes (constant attributes; their type is not known to a
//! query), queries left active across a switch, and the default vertex array object's element buffer.

extern crate alloc;

use alloc::boxed::Box;
use alloc::string::String;
use core::ffi::c_void;
use core::fmt::Write;

use tm_emscripten_sys::*;

use tm_gpu_rt::{Global, log, now};

const MAX_UNITS: usize = 64;
const MAX_UBOS: usize = 96;

/// A context's GL state (what the wrappers record, what a switch sets).
#[derive(Clone, Copy, PartialEq)]
struct State {
    // bindings
    vertex_array: GLint,
    array_buffer: GLint,
    copy_read: GLint,
    copy_write: GLint,
    pack_buffer: GLint,
    unpack_buffer: GLint,
    uniform_buffer: GLint,
    transform_feedback: GLint,
    transform_feedback_buffer: GLint,
    draw_framebuffer: GLint,
    read_framebuffer: GLint,
    renderbuffer: GLint,
    program: GLint,
    active_texture: GLint,
    // texture units
    tex_2d: [GLint; MAX_UNITS],
    tex_3d: [GLint; MAX_UNITS],
    tex_2d_array: [GLint; MAX_UNITS],
    tex_cube: [GLint; MAX_UNITS],
    sampler: [GLint; MAX_UNITS],
    // uniform buffers
    ubo: [GLint; MAX_UBOS],
    ubo_start: [GLint64; MAX_UBOS],
    ubo_size: [GLint64; MAX_UBOS],
    // enables
    enables: Enables,
    // blending, depth and stencil
    blend_color: [GLfloat; 4],
    blend_eq_rgb: GLint,
    blend_eq_alpha: GLint,
    blend_src_rgb: GLint,
    blend_dst_rgb: GLint,
    blend_src_alpha: GLint,
    blend_dst_alpha: GLint,
    color_clear: [GLfloat; 4],
    color_mask: [GLboolean; 4],
    depth_clear: GLfloat,
    depth_func: GLint,
    depth_range: [GLfloat; 2],
    depth_mask: GLboolean,
    stencil_clear: GLint,
    front: Stencil,
    back: Stencil,
    // rasterization, scissor and viewport
    cull_face_mode: GLint,
    front_face: GLint,
    line_width: GLfloat,
    polygon_offset_factor: GLfloat,
    polygon_offset_units: GLfloat,
    sample_coverage_value: GLfloat,
    sample_coverage_invert: GLboolean,
    scissor_box: [GLint; 4],
    viewport: [GLint; 4],
    // pixel storage and hints
    pixels: Pixels,
    generate_mipmap_hint: GLint,
    derivative_hint: GLint,
}

/// The capabilities GLES 3.0 has, each enabled or not.
#[derive(Clone, Copy, PartialEq, Default)]
struct Enables {
    blend: GLboolean,
    cull_face: GLboolean,
    depth_test: GLboolean,
    dither: GLboolean,
    polygon_offset_fill: GLboolean,
    rasterizer_discard: GLboolean,
    sample_alpha_to_coverage: GLboolean,
    sample_coverage: GLboolean,
    scissor_test: GLboolean,
    stencil_test: GLboolean,
}

/// One face's stencil state.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
struct Stencil {
    func: GLint,
    reference: GLint,
    value_mask: GLint,
    fail: GLint,
    pass_depth_fail: GLint,
    pass_depth_pass: GLint,
    writemask: GLint,
}

/// The pixel storage modes GLES 3.0 has.
#[derive(Clone, Copy, PartialEq, Default, Debug)]
struct Pixels {
    pack_alignment: GLint,
    pack_row_length: GLint,
    pack_skip_rows: GLint,
    pack_skip_pixels: GLint,
    unpack_alignment: GLint,
    unpack_row_length: GLint,
    unpack_image_height: GLint,
    unpack_skip_rows: GLint,
    unpack_skip_pixels: GLint,
    unpack_skip_images: GLint,
}

impl Enables {
    /// Each capability's name and whether it is enabled.
    fn fields(&self) -> [(&'static str, GLboolean); 10] {
        [
            ("blend", self.blend),
            ("cull_face", self.cull_face),
            ("depth_test", self.depth_test),
            ("dither", self.dither),
            ("polygon_offset_fill", self.polygon_offset_fill),
            ("rasterizer_discard", self.rasterizer_discard),
            ("sample_alpha_to_coverage", self.sample_alpha_to_coverage),
            ("sample_coverage", self.sample_coverage),
            ("scissor_test", self.scissor_test),
            ("stencil_test", self.stencil_test),
        ]
    }
}

impl State {
    const ZERO: State = State {
        vertex_array: 0,
        array_buffer: 0,
        copy_read: 0,
        copy_write: 0,
        pack_buffer: 0,
        unpack_buffer: 0,
        uniform_buffer: 0,
        transform_feedback: 0,
        transform_feedback_buffer: 0,
        draw_framebuffer: 0,
        read_framebuffer: 0,
        renderbuffer: 0,
        program: 0,
        active_texture: 0,
        tex_2d: [0; MAX_UNITS],
        tex_3d: [0; MAX_UNITS],
        tex_2d_array: [0; MAX_UNITS],
        tex_cube: [0; MAX_UNITS],
        sampler: [0; MAX_UNITS],
        ubo: [0; MAX_UBOS],
        ubo_start: [0; MAX_UBOS],
        ubo_size: [0; MAX_UBOS],
        enables: Enables {
            blend: 0,
            cull_face: 0,
            depth_test: 0,
            dither: 0,
            polygon_offset_fill: 0,
            rasterizer_discard: 0,
            sample_alpha_to_coverage: 0,
            sample_coverage: 0,
            scissor_test: 0,
            stencil_test: 0,
        },
        blend_color: [0.0; 4],
        blend_eq_rgb: 0,
        blend_eq_alpha: 0,
        blend_src_rgb: 0,
        blend_dst_rgb: 0,
        blend_src_alpha: 0,
        blend_dst_alpha: 0,
        color_clear: [0.0; 4],
        color_mask: [0; 4],
        depth_clear: 0.0,
        depth_func: 0,
        depth_range: [0.0; 2],
        depth_mask: 0,
        stencil_clear: 0,
        front: Stencil {
            func: 0,
            reference: 0,
            value_mask: 0,
            fail: 0,
            pass_depth_fail: 0,
            pass_depth_pass: 0,
            writemask: 0,
        },
        back: Stencil {
            func: 0,
            reference: 0,
            value_mask: 0,
            fail: 0,
            pass_depth_fail: 0,
            pass_depth_pass: 0,
            writemask: 0,
        },
        cull_face_mode: 0,
        front_face: 0,
        line_width: 0.0,
        polygon_offset_factor: 0.0,
        polygon_offset_units: 0.0,
        sample_coverage_value: 0.0,
        sample_coverage_invert: 0,
        scissor_box: [0; 4],
        viewport: [0; 4],
        pixels: Pixels {
            pack_alignment: 0,
            pack_row_length: 0,
            pack_skip_rows: 0,
            pack_skip_pixels: 0,
            unpack_alignment: 0,
            unpack_row_length: 0,
            unpack_image_height: 0,
            unpack_skip_rows: 0,
            unpack_skip_pixels: 0,
            unpack_skip_images: 0,
        },
        generate_mipmap_hint: 0,
        derivative_hint: 0,
    };
}

/// A context virglrenderer asked for (its handle is a pointer to this).
struct Context {
    /// not made current yet: its state is the initial one
    fresh: bool,
    state: State,
}

struct Contexts {
    /// every context made and not destroyed
    all: alloc::vec::Vec<*mut Context>,
    /// the context whose state the WebGL2 context holds now
    current: *mut Context,
    /// the WebGL2 context's state before anything was drawn: a new context's
    initial: State,
    /// the WebGL2 context's state now, as the wrappers recorded it
    live: State,
    /// compare the recorded state with WebGL's at each switch; the parts found differing (each said once)
    checking: bool,
    said: [bool; 7],
    /// switches made since the start
    all_switches: u64,
    /// the texture units and uniform buffer bindings WebGL2 has (up to the arrays' sizes)
    units: usize,
    ubos: usize,
    /// switches made, and the time they took and the time saving took (ms)
    switches: u32,
    switch_ms: f64,
    save_ms: f64,
}

static CONTEXTS: Global<Contexts> = Global::new(Contexts {
    all: alloc::vec::Vec::new(),
    current: core::ptr::null_mut(),
    initial: State::ZERO,
    live: State::ZERO,
    checking: false,
    said: [false; 7],
    all_switches: 0,
    units: 0,
    ubos: 0,
    switches: 0,
    switch_ms: 0.0,
    save_ms: 0.0,
});

fn get_i(pname: GLenum) -> GLint {
    let mut v = 0;
    unsafe { glGetIntegerv(pname, &mut v) };
    v
}

fn get_f(pname: GLenum, out: &mut [GLfloat]) {
    unsafe { glGetFloatv(pname, out.as_mut_ptr()) };
}

/// The WebGL2 context's whole state, read back (queries: slow; at the start, and when checking).
fn read(units: usize, ubos: usize) -> State {
    let mut s = State::ZERO;
    // (a buffer's index twin read as the buffer it stands for, as the record has it)
    let buffer = |pname| super::twins::standing_for(get_i(pname) as GLuint) as GLint;
    s.vertex_array = get_i(GL_VERTEX_ARRAY_BINDING);
    s.array_buffer = buffer(GL_ARRAY_BUFFER_BINDING);
    s.copy_read = buffer(GL_COPY_READ_BUFFER_BINDING);
    s.copy_write = buffer(GL_COPY_WRITE_BUFFER_BINDING);
    s.pack_buffer = buffer(GL_PIXEL_PACK_BUFFER_BINDING);
    s.unpack_buffer = buffer(GL_PIXEL_UNPACK_BUFFER_BINDING);
    s.uniform_buffer = buffer(GL_UNIFORM_BUFFER_BINDING);
    s.transform_feedback = get_i(GL_TRANSFORM_FEEDBACK_BINDING);
    s.transform_feedback_buffer = buffer(GL_TRANSFORM_FEEDBACK_BUFFER_BINDING);
    s.draw_framebuffer = get_i(GL_DRAW_FRAMEBUFFER_BINDING);
    s.read_framebuffer = get_i(GL_READ_FRAMEBUFFER_BINDING);
    s.renderbuffer = get_i(GL_RENDERBUFFER_BINDING);
    s.program = get_i(GL_CURRENT_PROGRAM);
    s.active_texture = get_i(GL_ACTIVE_TEXTURE);
    for u in 0..units {
        unsafe { glActiveTexture(GL_TEXTURE0 + u as GLenum) };
        s.tex_2d[u] = get_i(GL_TEXTURE_BINDING_2D);
        s.tex_3d[u] = get_i(GL_TEXTURE_BINDING_3D);
        s.tex_2d_array[u] = get_i(GL_TEXTURE_BINDING_2D_ARRAY);
        s.tex_cube[u] = get_i(GL_TEXTURE_BINDING_CUBE_MAP);
        s.sampler[u] = get_i(GL_SAMPLER_BINDING);
    }
    unsafe { glActiveTexture(s.active_texture as GLenum) };
    for k in 0..ubos {
        unsafe {
            glGetIntegeri_v(GL_UNIFORM_BUFFER_BINDING, k as GLuint, &mut s.ubo[k]);
            glGetInteger64i_v(GL_UNIFORM_BUFFER_START, k as GLuint, &mut s.ubo_start[k]);
            glGetInteger64i_v(GL_UNIFORM_BUFFER_SIZE, k as GLuint, &mut s.ubo_size[k]);
        }
    }
    let on = |cap| unsafe { glIsEnabled(cap) };
    s.enables = Enables {
        blend: on(GL_BLEND),
        cull_face: on(GL_CULL_FACE),
        depth_test: on(GL_DEPTH_TEST),
        dither: on(GL_DITHER),
        polygon_offset_fill: on(GL_POLYGON_OFFSET_FILL),
        rasterizer_discard: on(GL_RASTERIZER_DISCARD),
        sample_alpha_to_coverage: on(GL_SAMPLE_ALPHA_TO_COVERAGE),
        sample_coverage: on(GL_SAMPLE_COVERAGE),
        scissor_test: on(GL_SCISSOR_TEST),
        stencil_test: on(GL_STENCIL_TEST),
    };
    get_f(GL_BLEND_COLOR, &mut s.blend_color);
    s.blend_eq_rgb = get_i(GL_BLEND_EQUATION_RGB);
    s.blend_eq_alpha = get_i(GL_BLEND_EQUATION_ALPHA);
    s.blend_src_rgb = get_i(GL_BLEND_SRC_RGB);
    s.blend_dst_rgb = get_i(GL_BLEND_DST_RGB);
    s.blend_src_alpha = get_i(GL_BLEND_SRC_ALPHA);
    s.blend_dst_alpha = get_i(GL_BLEND_DST_ALPHA);
    get_f(GL_COLOR_CLEAR_VALUE, &mut s.color_clear);
    unsafe { glGetBooleanv(GL_COLOR_WRITEMASK, s.color_mask.as_mut_ptr()) };
    get_f(
        GL_DEPTH_CLEAR_VALUE,
        core::slice::from_mut(&mut s.depth_clear),
    );
    s.depth_func = get_i(GL_DEPTH_FUNC);
    get_f(GL_DEPTH_RANGE, &mut s.depth_range);
    unsafe { glGetBooleanv(GL_DEPTH_WRITEMASK, &mut s.depth_mask) };
    s.stencil_clear = get_i(GL_STENCIL_CLEAR_VALUE);
    s.front = Stencil {
        func: get_i(GL_STENCIL_FUNC),
        reference: get_i(GL_STENCIL_REF),
        value_mask: get_i(GL_STENCIL_VALUE_MASK),
        fail: get_i(GL_STENCIL_FAIL),
        pass_depth_fail: get_i(GL_STENCIL_PASS_DEPTH_FAIL),
        pass_depth_pass: get_i(GL_STENCIL_PASS_DEPTH_PASS),
        writemask: get_i(GL_STENCIL_WRITEMASK),
    };
    s.back = Stencil {
        func: get_i(GL_STENCIL_BACK_FUNC),
        reference: get_i(GL_STENCIL_BACK_REF),
        value_mask: get_i(GL_STENCIL_BACK_VALUE_MASK),
        fail: get_i(GL_STENCIL_BACK_FAIL),
        pass_depth_fail: get_i(GL_STENCIL_BACK_PASS_DEPTH_FAIL),
        pass_depth_pass: get_i(GL_STENCIL_BACK_PASS_DEPTH_PASS),
        writemask: get_i(GL_STENCIL_BACK_WRITEMASK),
    };
    s.cull_face_mode = get_i(GL_CULL_FACE_MODE);
    s.front_face = get_i(GL_FRONT_FACE);
    get_f(GL_LINE_WIDTH, core::slice::from_mut(&mut s.line_width));
    get_f(
        GL_POLYGON_OFFSET_FACTOR,
        core::slice::from_mut(&mut s.polygon_offset_factor),
    );
    get_f(
        GL_POLYGON_OFFSET_UNITS,
        core::slice::from_mut(&mut s.polygon_offset_units),
    );
    get_f(
        GL_SAMPLE_COVERAGE_VALUE,
        core::slice::from_mut(&mut s.sample_coverage_value),
    );
    unsafe {
        glGetBooleanv(GL_SAMPLE_COVERAGE_INVERT, &mut s.sample_coverage_invert);
        glGetIntegerv(GL_SCISSOR_BOX, s.scissor_box.as_mut_ptr());
        glGetIntegerv(GL_VIEWPORT, s.viewport.as_mut_ptr());
    }
    s.pixels = Pixels {
        pack_alignment: get_i(GL_PACK_ALIGNMENT),
        pack_row_length: get_i(GL_PACK_ROW_LENGTH),
        pack_skip_rows: get_i(GL_PACK_SKIP_ROWS),
        pack_skip_pixels: get_i(GL_PACK_SKIP_PIXELS),
        unpack_alignment: get_i(GL_UNPACK_ALIGNMENT),
        unpack_row_length: get_i(GL_UNPACK_ROW_LENGTH),
        unpack_image_height: get_i(GL_UNPACK_IMAGE_HEIGHT),
        unpack_skip_rows: get_i(GL_UNPACK_SKIP_ROWS),
        unpack_skip_pixels: get_i(GL_UNPACK_SKIP_PIXELS),
        unpack_skip_images: get_i(GL_UNPACK_SKIP_IMAGES),
    };
    s.generate_mipmap_hint = get_i(GL_GENERATE_MIPMAP_HINT);
    s.derivative_hint = get_i(GL_FRAGMENT_SHADER_DERIVATIVE_HINT);
    s
}

fn enable(cap: GLenum, v: GLboolean) {
    unsafe {
        if v != 0 {
            glEnable(cap)
        } else {
            glDisable(cap)
        }
    }
}

/// Give the WebGL2 context the whole of `s` (calls straight to WebGL: not recorded).
fn set(s: &State, units: usize, ubos: usize) {
    unsafe {
        // the vertex array object first: it holds the element array binding
        glBindVertexArray(s.vertex_array as GLuint);
        super::twins::vertex_array(s.vertex_array as GLuint);
        // (each buffer as WebGL has it: it, or its index twin)
        bind(GL_ARRAY_BUFFER, s.array_buffer as GLuint);
        bind(GL_COPY_READ_BUFFER, s.copy_read as GLuint);
        bind(GL_COPY_WRITE_BUFFER, s.copy_write as GLuint);
        bind(GL_PIXEL_PACK_BUFFER, s.pack_buffer as GLuint);
        bind(GL_PIXEL_UNPACK_BUFFER, s.unpack_buffer as GLuint);
        // indexed uniform buffers, then the generic binding (binding an index sets it too)
        for k in 0..ubos {
            if s.ubo[k] != 0 && s.ubo_size[k] > 0 {
                glBindBufferRange(
                    GL_UNIFORM_BUFFER,
                    k as GLuint,
                    super::twins::webgl(GL_UNIFORM_BUFFER, s.ubo[k] as GLuint),
                    s.ubo_start[k] as GLintptr,
                    s.ubo_size[k] as GLsizeiptr,
                );
            } else {
                glBindBufferBase(
                    GL_UNIFORM_BUFFER,
                    k as GLuint,
                    super::twins::webgl(GL_UNIFORM_BUFFER, s.ubo[k] as GLuint),
                );
            }
        }
        bind(GL_UNIFORM_BUFFER, s.uniform_buffer as GLuint);
        // the transform feedback object holds its indexed buffers; the generic binding after it
        glBindTransformFeedback(GL_TRANSFORM_FEEDBACK, s.transform_feedback as GLuint);
        bind(
            GL_TRANSFORM_FEEDBACK_BUFFER,
            s.transform_feedback_buffer as GLuint,
        );
        glBindFramebuffer(GL_DRAW_FRAMEBUFFER, s.draw_framebuffer as GLuint);
        glBindFramebuffer(GL_READ_FRAMEBUFFER, s.read_framebuffer as GLuint);
        glBindRenderbuffer(GL_RENDERBUFFER, s.renderbuffer as GLuint);
        glUseProgram(s.program as GLuint);
        for u in 0..units {
            glActiveTexture(GL_TEXTURE0 + u as GLenum);
            glBindTexture(GL_TEXTURE_2D, s.tex_2d[u] as GLuint);
            glBindTexture(GL_TEXTURE_3D, s.tex_3d[u] as GLuint);
            glBindTexture(GL_TEXTURE_2D_ARRAY, s.tex_2d_array[u] as GLuint);
            glBindTexture(GL_TEXTURE_CUBE_MAP, s.tex_cube[u] as GLuint);
            glBindSampler(u as GLuint, s.sampler[u] as GLuint);
        }
        glActiveTexture(s.active_texture as GLenum);
    }
    let e = &s.enables;
    enable(GL_BLEND, e.blend);
    enable(GL_CULL_FACE, e.cull_face);
    enable(GL_DEPTH_TEST, e.depth_test);
    enable(GL_DITHER, e.dither);
    enable(GL_POLYGON_OFFSET_FILL, e.polygon_offset_fill);
    enable(GL_RASTERIZER_DISCARD, e.rasterizer_discard);
    enable(GL_SAMPLE_ALPHA_TO_COVERAGE, e.sample_alpha_to_coverage);
    enable(GL_SAMPLE_COVERAGE, e.sample_coverage);
    enable(GL_SCISSOR_TEST, e.scissor_test);
    enable(GL_STENCIL_TEST, e.stencil_test);
    unsafe {
        let [r, g, b, a] = s.blend_color;
        glBlendColor(r, g, b, a);
        glBlendEquationSeparate(s.blend_eq_rgb as GLenum, s.blend_eq_alpha as GLenum);
        glBlendFuncSeparate(
            s.blend_src_rgb as GLenum,
            s.blend_dst_rgb as GLenum,
            s.blend_src_alpha as GLenum,
            s.blend_dst_alpha as GLenum,
        );
        let [r, g, b, a] = s.color_clear;
        glClearColor(r, g, b, a);
        let [r, g, b, a] = s.color_mask;
        glColorMask(r, g, b, a);
        glClearDepthf(s.depth_clear);
        glDepthFunc(s.depth_func as GLenum);
        glDepthRangef(s.depth_range[0], s.depth_range[1]);
        glDepthMask(s.depth_mask);
        glClearStencil(s.stencil_clear);
        for (face, st) in [(GL_FRONT, &s.front), (GL_BACK, &s.back)] {
            glStencilFuncSeparate(
                face,
                st.func as GLenum,
                st.reference,
                st.value_mask as GLuint,
            );
            glStencilOpSeparate(
                face,
                st.fail as GLenum,
                st.pass_depth_fail as GLenum,
                st.pass_depth_pass as GLenum,
            );
            glStencilMaskSeparate(face, st.writemask as GLuint);
        }
        glCullFace(s.cull_face_mode as GLenum);
        glFrontFace(s.front_face as GLenum);
        glLineWidth(s.line_width);
        glPolygonOffset(s.polygon_offset_factor, s.polygon_offset_units);
        glSampleCoverage(s.sample_coverage_value, s.sample_coverage_invert);
        let [x, y, w, h] = s.scissor_box;
        glScissor(x, y, w, h);
        let [x, y, w, h] = s.viewport;
        glViewport(x, y, w, h);
        let p = &s.pixels;
        glPixelStorei(GL_PACK_ALIGNMENT, p.pack_alignment);
        glPixelStorei(GL_PACK_ROW_LENGTH, p.pack_row_length);
        glPixelStorei(GL_PACK_SKIP_ROWS, p.pack_skip_rows);
        glPixelStorei(GL_PACK_SKIP_PIXELS, p.pack_skip_pixels);
        glPixelStorei(GL_UNPACK_ALIGNMENT, p.unpack_alignment);
        glPixelStorei(GL_UNPACK_ROW_LENGTH, p.unpack_row_length);
        glPixelStorei(GL_UNPACK_IMAGE_HEIGHT, p.unpack_image_height);
        glPixelStorei(GL_UNPACK_SKIP_ROWS, p.unpack_skip_rows);
        glPixelStorei(GL_UNPACK_SKIP_PIXELS, p.unpack_skip_pixels);
        glPixelStorei(GL_UNPACK_SKIP_IMAGES, p.unpack_skip_images);
        glHint(GL_GENERATE_MIPMAP_HINT, s.generate_mipmap_hint as GLenum);
        glHint(
            GL_FRAGMENT_SHADER_DERIVATIVE_HINT,
            s.derivative_hint as GLenum,
        );
    }
}

/// The fields of `live` and `real` that differ, as "name recorded/real", into `out`.
macro_rules! differ {
    ($out:expr, $live:expr, $real:expr, $($field:ident).+) => {
        if $live.$($field).+ != $real.$($field).+ {
            let _ = write!(
                $out,
                " {} {:?}/{:?}",
                stringify!($($field).+),
                $live.$($field).+,
                $real.$($field).+
            );
        }
    };
}

/// The slots of an array that differ, as "name[k] recorded/real" (the first few).
fn differ_slots<T: PartialEq + core::fmt::Debug>(
    out: &mut String,
    name: &str,
    live: &[T],
    real: &[T],
) {
    for (k, (a, b)) in live
        .iter()
        .zip(real)
        .enumerate()
        .filter(|(_, (a, b))| a != b)
        .take(4)
    {
        let _ = write!(out, " {name}[{k}] {a:?}/{b:?}");
    }
}

/// The recorded state against WebGL's after switch number `switch`: a line the first time each part differs, with
/// what differs (recorded/real).
fn check(live: &State, units: usize, ubos: usize, switch: u64, said: &mut [bool; 7]) {
    let real = read(units, ubos);
    let mut parts: [(&str, String); 7] = Default::default();
    {
        let (name, o) = &mut parts[0];
        *name = "bindings";
        differ!(o, live, real, vertex_array);
        differ!(o, live, real, array_buffer);
        differ!(o, live, real, copy_read);
        differ!(o, live, real, copy_write);
        differ!(o, live, real, pack_buffer);
        differ!(o, live, real, unpack_buffer);
        differ!(o, live, real, uniform_buffer);
        differ!(o, live, real, transform_feedback);
        differ!(o, live, real, transform_feedback_buffer);
        differ!(o, live, real, draw_framebuffer);
        differ!(o, live, real, read_framebuffer);
        differ!(o, live, real, renderbuffer);
        differ!(o, live, real, program);
        differ!(o, live, real, active_texture);
    }
    {
        let (name, o) = &mut parts[1];
        *name = "texture units";
        differ_slots(o, "2d", &live.tex_2d[..units], &real.tex_2d[..units]);
        differ_slots(o, "3d", &live.tex_3d[..units], &real.tex_3d[..units]);
        differ_slots(
            o,
            "2d_array",
            &live.tex_2d_array[..units],
            &real.tex_2d_array[..units],
        );
        differ_slots(o, "cube", &live.tex_cube[..units], &real.tex_cube[..units]);
        differ_slots(o, "sampler", &live.sampler[..units], &real.sampler[..units]);
    }
    {
        let (name, o) = &mut parts[2];
        *name = "uniform buffers";
        differ_slots(o, "ubo", &live.ubo[..ubos], &real.ubo[..ubos]);
        differ_slots(
            o,
            "ubo_start",
            &live.ubo_start[..ubos],
            &real.ubo_start[..ubos],
        );
        differ_slots(
            o,
            "ubo_size",
            &live.ubo_size[..ubos],
            &real.ubo_size[..ubos],
        );
    }
    {
        let (name, o) = &mut parts[3];
        *name = "enables";
        for (field, a, b) in live
            .enables
            .fields()
            .into_iter()
            .zip(real.enables.fields())
            .map(|((f, a), (_, b))| (f, a, b))
        {
            if a != b {
                let _ = write!(o, " {field} {a}/{b}");
            }
        }
    }
    {
        let (name, o) = &mut parts[4];
        *name = "blending, depth and stencil";
        differ!(o, live, real, blend_color);
        differ!(o, live, real, blend_eq_rgb);
        differ!(o, live, real, blend_eq_alpha);
        differ!(o, live, real, blend_src_rgb);
        differ!(o, live, real, blend_dst_rgb);
        differ!(o, live, real, blend_src_alpha);
        differ!(o, live, real, blend_dst_alpha);
        differ!(o, live, real, color_clear);
        differ!(o, live, real, color_mask);
        differ!(o, live, real, depth_clear);
        differ!(o, live, real, depth_func);
        differ!(o, live, real, depth_range);
        differ!(o, live, real, depth_mask);
        differ!(o, live, real, stencil_clear);
        for (face, a, b) in [
            ("front", &live.front, &real.front),
            ("back", &live.back, &real.back),
        ] {
            if a != b {
                let _ = write!(o, " {face} stencil {a:?}/{b:?}");
            }
        }
    }
    {
        let (name, o) = &mut parts[5];
        *name = "rasterization, scissor and viewport";
        differ!(o, live, real, cull_face_mode);
        differ!(o, live, real, front_face);
        differ!(o, live, real, line_width);
        differ!(o, live, real, polygon_offset_factor);
        differ!(o, live, real, polygon_offset_units);
        differ!(o, live, real, sample_coverage_value);
        differ!(o, live, real, sample_coverage_invert);
        differ!(o, live, real, scissor_box);
        differ!(o, live, real, viewport);
    }
    {
        let (name, o) = &mut parts[6];
        *name = "pixel storage and hints";
        if live.pixels != real.pixels {
            let _ = write!(o, " pixels {:?}/{:?}", live.pixels, real.pixels);
        }
        differ!(o, live, real, generate_mipmap_hint);
        differ!(o, live, real, derivative_hint);
    }
    for (k, (name, what)) in parts.iter().enumerate() {
        if !what.is_empty() && !said[k] {
            said[k] = true;
            log(
                &alloc::format!(
                    "virgl: the recorded GL state differs from WebGL's after switch {switch}: {name} (recorded/real):{what}"
                ),
                true,
            );
        }
    }
}

/// Read the WebGL2 context's initial state (before anything is drawn): every new context starts from it.
pub fn init() {
    CONTEXTS.with(|c| {
        c.units = (get_i(GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS).max(0) as usize).min(MAX_UNITS);
        c.ubos = (get_i(GL_MAX_UNIFORM_BUFFER_BINDINGS).max(0) as usize).min(MAX_UBOS);
        c.initial = read(c.units, c.ubos);
        c.live = c.initial;
        c.current = core::ptr::null_mut();
    });
}

/// Compare the recorded state with WebGL's after each switch (the machine tab's `virgl-check`).
pub fn set_checking(on: bool) {
    CONTEXTS.with(|c| c.checking = on);
}

/// A new context (its handle, for virglrenderer).
pub fn create() -> *mut c_void {
    let ctx = Box::into_raw(Box::new(Context {
        fresh: true,
        state: State::ZERO,
    }));
    CONTEXTS.with(|c| c.all.push(ctx));
    ctx as *mut c_void
}

pub fn destroy(ctx: *mut c_void) {
    if ctx.is_null() {
        return;
    }
    CONTEXTS.with(|c| {
        if c.current == ctx as *mut Context {
            c.current = core::ptr::null_mut();
        }
        c.all.retain(|&k| k != ctx as *mut Context);
    });
    // SAFETY: a handle `create` made, given back once
    drop(unsafe { Box::from_raw(ctx as *mut Context) });
}

/// Make `ctx` current: the leaving context keeps the recorded state, the WebGL2 context gets the coming one's.
pub fn make_current(ctx: *mut c_void) {
    let to = ctx as *mut Context;
    CONTEXTS.with(|c| {
        if to.is_null() || to == c.current {
            return;
        }
        let t0 = now();
        if !c.current.is_null() {
            // SAFETY: the current context is alive (destroy clears it)
            unsafe { (*c.current).state = c.live };
        }
        let t1 = now();
        // SAFETY: a handle `create` made, not destroyed
        let next = unsafe { &mut *to };
        let state = if next.fresh { c.initial } else { next.state };
        set(&state, c.units, c.ubos);
        c.live = state;
        next.fresh = false;
        c.current = to;
        c.switches += 1;
        c.all_switches += 1;
        c.save_ms += t1 - t0;
        c.switch_ms += now() - t0;
        if c.checking {
            check(&c.live, c.units, c.ubos, c.all_switches, &mut c.said);
        }
    });
}

/// The switches since the last call: how many, and the ms they took and their saves took.
pub fn take_switch_stats() -> (u32, f64, f64) {
    CONTEXTS.with(|c| {
        let r = (c.switches, c.switch_ms, c.save_ms);
        c.switches = 0;
        c.switch_ms = 0.0;
        c.save_ms = 0.0;
        r
    })
}

/// The buffer bound to `target` now, as recorded (0 if none, or a target not recorded): for the buffer maps.
pub fn buffer_bound(target: GLenum) -> GLuint {
    CONTEXTS.with(|c| buffer_binding(&mut c.live, target).map_or(0, |b| *b as GLuint))
}

// The wrappers: each records what it sets in `live`, then sets it.

fn live<R>(f: impl FnOnce(&mut State) -> R) -> R {
    CONTEXTS.with(|c| f(&mut c.live))
}

fn unit_binding(s: &mut State, target: GLenum) -> Option<&mut GLint> {
    let u = s.active_texture - GL_TEXTURE0 as GLint;
    if !(0..MAX_UNITS as GLint).contains(&u) {
        return None;
    }
    let u = u as usize;
    match target {
        GL_TEXTURE_2D => Some(&mut s.tex_2d[u]),
        GL_TEXTURE_3D => Some(&mut s.tex_3d[u]),
        GL_TEXTURE_2D_ARRAY => Some(&mut s.tex_2d_array[u]),
        GL_TEXTURE_CUBE_MAP => Some(&mut s.tex_cube[u]),
        _ => None,
    }
}

fn buffer_binding(s: &mut State, target: GLenum) -> Option<&mut GLint> {
    match target {
        GL_ARRAY_BUFFER => Some(&mut s.array_buffer),
        GL_COPY_READ_BUFFER => Some(&mut s.copy_read),
        GL_COPY_WRITE_BUFFER => Some(&mut s.copy_write),
        GL_PIXEL_PACK_BUFFER => Some(&mut s.pack_buffer),
        GL_PIXEL_UNPACK_BUFFER => Some(&mut s.unpack_buffer),
        GL_UNIFORM_BUFFER => Some(&mut s.uniform_buffer),
        GL_TRANSFORM_FEEDBACK_BUFFER => Some(&mut s.transform_feedback_buffer),
        _ => None,
    }
}

fn cap(s: &mut State, c: GLenum) -> Option<&mut GLboolean> {
    let e = &mut s.enables;
    match c {
        GL_BLEND => Some(&mut e.blend),
        GL_CULL_FACE => Some(&mut e.cull_face),
        GL_DEPTH_TEST => Some(&mut e.depth_test),
        GL_DITHER => Some(&mut e.dither),
        GL_POLYGON_OFFSET_FILL => Some(&mut e.polygon_offset_fill),
        GL_RASTERIZER_DISCARD => Some(&mut e.rasterizer_discard),
        GL_SAMPLE_ALPHA_TO_COVERAGE => Some(&mut e.sample_alpha_to_coverage),
        GL_SAMPLE_COVERAGE => Some(&mut e.sample_coverage),
        GL_SCISSOR_TEST => Some(&mut e.scissor_test),
        GL_STENCIL_TEST => Some(&mut e.stencil_test),
        _ => None,
    }
}

/// The faces a call for `face` sets (GL_FRONT, GL_BACK or GL_FRONT_AND_BACK).
fn faces(s: &mut State, face: GLenum, mut f: impl FnMut(&mut Stencil)) {
    if face != GL_BACK {
        f(&mut s.front);
    }
    if face != GL_FRONT {
        f(&mut s.back);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindVertexArray(array: GLuint) {
    live(|s| s.vertex_array = array as GLint);
    unsafe { glBindVertexArray(array) };
    super::twins::vertex_array(array);
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindBuffer(target: GLenum, buffer: GLuint) {
    live(|s| {
        if let Some(b) = buffer_binding(s, target) {
            *b = buffer as GLint;
        }
    });
    bind(target, buffer);
}

/// Bind `buffer` at `target` in WebGL: it, or its index twin (`twins`), given what it lacks.
fn bind(target: GLenum, buffer: GLuint) {
    let w = super::twins::webgl(target, buffer);
    unsafe { glBindBuffer(target, w) };
    super::twins::bound_now(target, buffer, w);
}

/// An indexed uniform buffer binding (also the generic binding, as GL has it).
fn bind_indexed(target: GLenum, index: GLuint, buffer: GLuint, start: GLint64, size: GLint64) {
    live(|s| {
        if target == GL_UNIFORM_BUFFER && (index as usize) < MAX_UBOS {
            let k = index as usize;
            s.ubo[k] = buffer as GLint;
            s.ubo_start[k] = start;
            s.ubo_size[k] = size;
        }
        if let Some(b) = buffer_binding(s, target) {
            *b = buffer as GLint;
        }
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindBufferBase(target: GLenum, index: GLuint, buffer: GLuint) {
    bind_indexed(target, index, buffer, 0, 0);
    let w = super::twins::webgl(target, buffer);
    unsafe { glBindBufferBase(target, index, w) };
    super::twins::bound_now(target, buffer, w);
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindBufferRange(
    target: GLenum,
    index: GLuint,
    buffer: GLuint,
    offset: GLintptr,
    size: GLsizeiptr,
) {
    bind_indexed(target, index, buffer, offset as GLint64, size as GLint64);
    let w = super::twins::webgl(target, buffer);
    unsafe { glBindBufferRange(target, index, w, offset, size) };
    super::twins::bound_now(target, buffer, w);
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindTransformFeedback(target: GLenum, id: GLuint) {
    live(|s| s.transform_feedback = id as GLint);
    unsafe { glBindTransformFeedback(target, id) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindFramebuffer(target: GLenum, framebuffer: GLuint) {
    live(|s| {
        if target == GL_FRAMEBUFFER || target == GL_DRAW_FRAMEBUFFER {
            s.draw_framebuffer = framebuffer as GLint;
        }
        if target == GL_FRAMEBUFFER || target == GL_READ_FRAMEBUFFER {
            s.read_framebuffer = framebuffer as GLint;
        }
    });
    unsafe { glBindFramebuffer(target, framebuffer) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindRenderbuffer(target: GLenum, renderbuffer: GLuint) {
    live(|s| s.renderbuffer = renderbuffer as GLint);
    unsafe { glBindRenderbuffer(target, renderbuffer) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glUseProgram(program: GLuint) {
    live(|s| s.program = program as GLint);
    unsafe { glUseProgram(program) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glActiveTexture(texture: GLenum) {
    live(|s| s.active_texture = texture as GLint);
    unsafe { glActiveTexture(texture) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindTexture(target: GLenum, texture: GLuint) {
    live(|s| {
        if let Some(b) = unit_binding(s, target) {
            *b = texture as GLint;
        }
    });
    unsafe { glBindTexture(target, texture) };
    // (a shared Vulkan image: its pixels, if new)
    super::memory::bound(target, texture);
}

/// The texture bound at `target` (of the active unit), as recorded.
pub fn bound_texture(target: GLenum) -> GLuint {
    live(|s| unit_binding(s, target).map_or(0, |b| *b as GLuint))
}

/// The unpack state as recorded: the pixel unpack buffer, and the alignment, row length, rows and pixels skipped.
pub fn unpack() -> (GLint, GLint, GLint, GLint, GLint) {
    live(|s| {
        let p = &s.pixels;
        (
            s.unpack_buffer,
            p.unpack_alignment,
            p.unpack_row_length,
            p.unpack_skip_rows,
            p.unpack_skip_pixels,
        )
    })
}

/// (`GL_TEXTURE_TILING_EXT` is the memory objects' and WebGL's error, and WebGL2 has no texture swizzle
/// (`GL_TEXTURE_SWIZZLE_R` to `_A`: the shaders apply the views' swizzles, `texture-swizzle.patch` of
/// `third_party/virglrenderer`): left out)
#[unsafe(no_mangle)]
pub extern "C" fn tm_glTexParameteri(target: GLenum, pname: GLenum, param: GLint) {
    const SWIZZLE: core::ops::RangeInclusive<GLenum> = 0x8E42..=0x8E45;
    if pname != super::memory::TEXTURE_TILING && !SWIZZLE.contains(&pname) {
        unsafe { glTexParameteri(target, pname, param) };
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBindSampler(unit: GLuint, sampler: GLuint) {
    live(|s| {
        if (unit as usize) < MAX_UNITS {
            s.sampler[unit as usize] = sampler as GLint;
        }
    });
    unsafe { glBindSampler(unit, sampler) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glEnable(c: GLenum) {
    live(|s| {
        if let Some(v) = cap(s, c) {
            *v = GL_TRUE as GLboolean;
        }
    });
    unsafe { glEnable(c) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDisable(c: GLenum) {
    live(|s| {
        if let Some(v) = cap(s, c) {
            *v = GL_FALSE as GLboolean;
        }
    });
    unsafe { glDisable(c) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBlendColor(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat) {
    live(|s| s.blend_color = [r, g, b, a]);
    unsafe { glBlendColor(r, g, b, a) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBlendEquation(mode: GLenum) {
    live(|s| {
        s.blend_eq_rgb = mode as GLint;
        s.blend_eq_alpha = mode as GLint;
    });
    unsafe { glBlendEquation(mode) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBlendEquationSeparate(rgb: GLenum, alpha: GLenum) {
    live(|s| {
        s.blend_eq_rgb = rgb as GLint;
        s.blend_eq_alpha = alpha as GLint;
    });
    unsafe { glBlendEquationSeparate(rgb, alpha) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBlendFunc(src: GLenum, dst: GLenum) {
    live(|s| {
        s.blend_src_rgb = src as GLint;
        s.blend_src_alpha = src as GLint;
        s.blend_dst_rgb = dst as GLint;
        s.blend_dst_alpha = dst as GLint;
    });
    unsafe { glBlendFunc(src, dst) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glBlendFuncSeparate(
    src_rgb: GLenum,
    dst_rgb: GLenum,
    src_alpha: GLenum,
    dst_alpha: GLenum,
) {
    live(|s| {
        s.blend_src_rgb = src_rgb as GLint;
        s.blend_dst_rgb = dst_rgb as GLint;
        s.blend_src_alpha = src_alpha as GLint;
        s.blend_dst_alpha = dst_alpha as GLint;
    });
    unsafe { glBlendFuncSeparate(src_rgb, dst_rgb, src_alpha, dst_alpha) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glClearColor(r: GLfloat, g: GLfloat, b: GLfloat, a: GLfloat) {
    live(|s| s.color_clear = [r, g, b, a]);
    unsafe { glClearColor(r, g, b, a) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glColorMask(r: GLboolean, g: GLboolean, b: GLboolean, a: GLboolean) {
    live(|s| s.color_mask = [r, g, b, a]);
    unsafe { glColorMask(r, g, b, a) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glClearDepthf(d: GLfloat) {
    live(|s| s.depth_clear = d);
    unsafe { glClearDepthf(d) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDepthFunc(func: GLenum) {
    live(|s| s.depth_func = func as GLint);
    unsafe { glDepthFunc(func) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDepthRangef(n: GLfloat, f: GLfloat) {
    live(|s| s.depth_range = [n, f]);
    unsafe { glDepthRangef(n, f) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDepthMask(flag: GLboolean) {
    live(|s| s.depth_mask = flag);
    unsafe { glDepthMask(flag) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glClearStencil(v: GLint) {
    live(|s| s.stencil_clear = v);
    unsafe { glClearStencil(v) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glStencilFunc(func: GLenum, reference: GLint, mask: GLuint) {
    tm_stencil_func(GL_FRONT_AND_BACK, func, reference, mask);
    unsafe { glStencilFunc(func, reference, mask) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glStencilFuncSeparate(
    face: GLenum,
    func: GLenum,
    reference: GLint,
    mask: GLuint,
) {
    tm_stencil_func(face, func, reference, mask);
    unsafe { glStencilFuncSeparate(face, func, reference, mask) };
}

fn tm_stencil_func(face: GLenum, func: GLenum, reference: GLint, mask: GLuint) {
    live(|s| {
        faces(s, face, |st| {
            st.func = func as GLint;
            st.reference = reference;
            st.value_mask = mask as GLint;
        })
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glStencilOp(fail: GLenum, zfail: GLenum, zpass: GLenum) {
    tm_stencil_op(GL_FRONT_AND_BACK, fail, zfail, zpass);
    unsafe { glStencilOp(fail, zfail, zpass) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glStencilOpSeparate(face: GLenum, fail: GLenum, zfail: GLenum, zpass: GLenum) {
    tm_stencil_op(face, fail, zfail, zpass);
    unsafe { glStencilOpSeparate(face, fail, zfail, zpass) };
}

fn tm_stencil_op(face: GLenum, fail: GLenum, zfail: GLenum, zpass: GLenum) {
    live(|s| {
        faces(s, face, |st| {
            st.fail = fail as GLint;
            st.pass_depth_fail = zfail as GLint;
            st.pass_depth_pass = zpass as GLint;
        })
    });
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glStencilMask(mask: GLuint) {
    live(|s| faces(s, GL_FRONT_AND_BACK, |st| st.writemask = mask as GLint));
    unsafe { glStencilMask(mask) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glStencilMaskSeparate(face: GLenum, mask: GLuint) {
    live(|s| faces(s, face, |st| st.writemask = mask as GLint));
    unsafe { glStencilMaskSeparate(face, mask) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glCullFace(mode: GLenum) {
    live(|s| s.cull_face_mode = mode as GLint);
    unsafe { glCullFace(mode) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glFrontFace(mode: GLenum) {
    live(|s| s.front_face = mode as GLint);
    unsafe { glFrontFace(mode) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glLineWidth(width: GLfloat) {
    live(|s| s.line_width = width);
    unsafe { glLineWidth(width) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glPolygonOffset(factor: GLfloat, units: GLfloat) {
    live(|s| {
        s.polygon_offset_factor = factor;
        s.polygon_offset_units = units;
    });
    unsafe { glPolygonOffset(factor, units) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glSampleCoverage(value: GLfloat, invert: GLboolean) {
    live(|s| {
        s.sample_coverage_value = value;
        s.sample_coverage_invert = invert;
    });
    unsafe { glSampleCoverage(value, invert) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glScissor(x: GLint, y: GLint, w: GLsizei, h: GLsizei) {
    live(|s| s.scissor_box = [x, y, w, h]);
    unsafe { glScissor(x, y, w, h) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glViewport(x: GLint, y: GLint, w: GLsizei, h: GLsizei) {
    live(|s| s.viewport = [x, y, w, h]);
    unsafe { glViewport(x, y, w, h) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glPixelStorei(pname: GLenum, param: GLint) {
    live(|s| {
        let p = &mut s.pixels;
        match pname {
            GL_PACK_ALIGNMENT => p.pack_alignment = param,
            GL_PACK_ROW_LENGTH => p.pack_row_length = param,
            GL_PACK_SKIP_ROWS => p.pack_skip_rows = param,
            GL_PACK_SKIP_PIXELS => p.pack_skip_pixels = param,
            GL_UNPACK_ALIGNMENT => p.unpack_alignment = param,
            GL_UNPACK_ROW_LENGTH => p.unpack_row_length = param,
            GL_UNPACK_IMAGE_HEIGHT => p.unpack_image_height = param,
            GL_UNPACK_SKIP_ROWS => p.unpack_skip_rows = param,
            GL_UNPACK_SKIP_PIXELS => p.unpack_skip_pixels = param,
            GL_UNPACK_SKIP_IMAGES => p.unpack_skip_images = param,
            _ => {}
        }
    });
    unsafe { glPixelStorei(pname, param) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glHint(target: GLenum, mode: GLenum) {
    live(|s| match target {
        GL_GENERATE_MIPMAP_HINT => s.generate_mipmap_hint = mode as GLint,
        GL_FRAGMENT_SHADER_DERIVATIVE_HINT => s.derivative_hint = mode as GLint,
        _ => {}
    });
    unsafe { glHint(target, mode) };
}

// Deleting an object unbinds it from every context's record (see the module's comment): the live state, and each
// other context's kept state (a fresh context's is the initial state, which binds nothing).

/// `f` on every context's record.
fn everywhere(mut f: impl FnMut(&mut State)) {
    CONTEXTS.with(|c| {
        f(&mut c.live);
        for &ctx in &c.all {
            if ctx != c.current {
                // SAFETY: a context made and not destroyed (destroy takes it out of `all`)
                f(unsafe { &mut (*ctx).state });
            }
        }
    });
}

/// The ids of a delete call, but 0 (which names no object).
fn ids<'a>(n: GLsizei, ids: *const GLuint) -> impl Iterator<Item = GLint> + 'a {
    let ids: &[GLuint] = if n > 0 && !ids.is_null() {
        // SAFETY: the caller's array of n ids
        unsafe { core::slice::from_raw_parts(ids, n as usize) }
    } else {
        &[]
    };
    ids.iter().filter(|&&id| id != 0).map(|&id| id as GLint)
}

/// Unbind `id` from each of `slots`.
fn unbind(slots: &mut [GLint], id: GLint) {
    for s in slots.iter_mut().filter(|s| **s == id) {
        *s = 0;
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteBuffers(n: GLsizei, list: *const GLuint) {
    everywhere(|s| {
        for id in ids(n, list) {
            for b in [
                &mut s.array_buffer,
                &mut s.copy_read,
                &mut s.copy_write,
                &mut s.pack_buffer,
                &mut s.unpack_buffer,
                &mut s.uniform_buffer,
                &mut s.transform_feedback_buffer,
            ] {
                if *b == id {
                    *b = 0;
                }
            }
            for k in 0..MAX_UBOS {
                if s.ubo[k] == id {
                    s.ubo[k] = 0;
                    s.ubo_start[k] = 0;
                    s.ubo_size[k] = 0;
                }
            }
        }
    });
    unsafe { glDeleteBuffers(n, list) };
    super::twins::deleted(ids(n, list).map(|id| id as GLuint));
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteTextures(n: GLsizei, list: *const GLuint) {
    everywhere(|s| {
        for id in ids(n, list) {
            unbind(&mut s.tex_2d, id);
            unbind(&mut s.tex_3d, id);
            unbind(&mut s.tex_2d_array, id);
            unbind(&mut s.tex_cube, id);
        }
    });
    unsafe { glDeleteTextures(n, list) };
    super::memory::deleted(ids(n, list).map(|id| id as GLuint));
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteFramebuffers(n: GLsizei, list: *const GLuint) {
    everywhere(|s| {
        for id in ids(n, list) {
            unbind(core::slice::from_mut(&mut s.draw_framebuffer), id);
            unbind(core::slice::from_mut(&mut s.read_framebuffer), id);
        }
    });
    unsafe { glDeleteFramebuffers(n, list) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteRenderbuffers(n: GLsizei, list: *const GLuint) {
    everywhere(|s| {
        for id in ids(n, list) {
            unbind(core::slice::from_mut(&mut s.renderbuffer), id);
        }
    });
    unsafe { glDeleteRenderbuffers(n, list) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteVertexArrays(n: GLsizei, list: *const GLuint) {
    everywhere(|s| {
        for id in ids(n, list) {
            unbind(core::slice::from_mut(&mut s.vertex_array), id);
        }
    });
    unsafe { glDeleteVertexArrays(n, list) };
    super::twins::vertex_arrays_deleted(ids(n, list).map(|id| id as GLuint));
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteSamplers(n: GLsizei, list: *const GLuint) {
    everywhere(|s| {
        for id in ids(n, list) {
            unbind(&mut s.sampler, id);
        }
    });
    unsafe { glDeleteSamplers(n, list) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteTransformFeedbacks(n: GLsizei, list: *const GLuint) {
    everywhere(|s| {
        for id in ids(n, list) {
            unbind(core::slice::from_mut(&mut s.transform_feedback), id);
        }
    });
    unsafe { glDeleteTransformFeedbacks(n, list) };
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_glDeleteProgram(program: GLuint) {
    if program != 0 {
        everywhere(|s| unbind(core::slice::from_mut(&mut s.program), program as GLint));
    }
    unsafe { glDeleteProgram(program) };
}
