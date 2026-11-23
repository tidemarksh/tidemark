/* virglrenderer's GL contexts on the one WebGL2 context (design/gpu-ja.md 8.3). WebGL contexts share no objects, so
 * every context virglrenderer asks for is the same WebGL2 context; but virglrenderer keeps, per context, what it last
 * set (bindings, enables, its program, its vertex array object) and does not set it again. So each context's GL state
 * (GLES 3.0's state tables, as WebGL2 has them) is kept, and the WebGL2 context is given the state of the context
 * virglrenderer makes current: each context sees its own state, as with separate contexts sharing objects. A new
 * context starts from the WebGL2 context's initial state, read once before anything was drawn.
 *
 * The state is not read back at a switch: in WebGL each query costs some 40 microseconds, and reading the whole state
 * took 10 to 14 ms a switch, three switches a frame (measured, design/gpu-ja.md 8.9). Instead the calls that set it
 * go through the wrappers below (epoxy/gl.h names them for virglrenderer and our own code), which record it as `live`,
 * the WebGL2 context's state; a switch keeps `live` as the leaving context's and sets the whole of the coming one's.
 * With virgl-debug, the recorded state is checked against WebGL's after each switch.
 *
 * Not kept per context: the current values of vertex attributes (constant attributes; their type is not known to a
 * query), queries left active across a switch, and the default vertex array object's element buffer. */
#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>
#include <stdlib.h>
#include <string.h>

#include <emscripten.h>
#include <emscripten/console.h>
#define TM_VCTX_REAL 1
#include <epoxy/gl.h>

#include "tm_virgl.h"

#define MAX_UNITS 64
#define MAX_UBOS 96

struct state {
  /* bindings */
  GLint vertex_array, array_buffer, copy_read, copy_write, pack_buffer, unpack_buffer;
  GLint uniform_buffer, transform_feedback, transform_feedback_buffer;
  GLint draw_framebuffer, read_framebuffer, renderbuffer, program, active_texture;
  GLint tex_2d[MAX_UNITS], tex_3d[MAX_UNITS], tex_2d_array[MAX_UNITS], tex_cube[MAX_UNITS], sampler[MAX_UNITS];
  GLint ubo[MAX_UBOS];
  GLint64 ubo_start[MAX_UBOS], ubo_size[MAX_UBOS];
  /* enables */
  GLboolean blend, cull_face, depth_test, dither, polygon_offset_fill, rasterizer_discard, sample_alpha_to_coverage,
    sample_coverage, scissor_test, stencil_test;
  /* the rest of the fixed state */
  GLfloat blend_color[4];
  GLint blend_eq_rgb, blend_eq_alpha, blend_src_rgb, blend_dst_rgb, blend_src_alpha, blend_dst_alpha;
  GLfloat color_clear[4];
  GLboolean color_mask[4];
  GLfloat depth_clear;
  GLint depth_func;
  GLfloat depth_range[2];
  GLboolean depth_mask;
  GLint stencil_clear;
  GLint stencil_func, stencil_ref, stencil_value_mask, stencil_fail, stencil_pass_depth_fail, stencil_pass_depth_pass,
    stencil_writemask;
  GLint stencil_back_func, stencil_back_ref, stencil_back_value_mask, stencil_back_fail, stencil_back_pass_depth_fail,
    stencil_back_pass_depth_pass, stencil_back_writemask;
  GLint cull_face_mode, front_face;
  GLfloat line_width, polygon_offset_factor, polygon_offset_units, sample_coverage_value;
  GLboolean sample_coverage_invert;
  GLint scissor_box[4], viewport[4];
  GLint pack_alignment, pack_row_length, pack_skip_rows, pack_skip_pixels;
  GLint unpack_alignment, unpack_row_length, unpack_image_height, unpack_skip_rows, unpack_skip_pixels,
    unpack_skip_images;
  GLint generate_mipmap_hint, derivative_hint;
  /* (the end, for check) */
  char last;
};

struct tm_vctx {
  int id;
  bool fresh;
  struct state s;
};

static int next_id = 1;
/* the context whose state the WebGL2 context holds now */
static struct tm_vctx *current;
/* the WebGL2 context's state before anything was drawn: a new context's */
static struct state initial;
/* the WebGL2 context's state now, as the wrappers recorded it */
static struct state live;
/* check the recorded state against WebGL's at each switch (virgl-debug) */
static bool checking;
static GLint units, ubos;

static GLint get_i(GLenum pname) {
  GLint v = 0;
  glGetIntegerv(pname, &v);
  return v;
}

static GLboolean on(GLenum cap) {
  return glIsEnabled(cap);
}

static void save(struct state *s) {
  s->vertex_array = get_i(GL_VERTEX_ARRAY_BINDING);
  s->array_buffer = get_i(GL_ARRAY_BUFFER_BINDING);
  s->copy_read = get_i(GL_COPY_READ_BUFFER_BINDING);
  s->copy_write = get_i(GL_COPY_WRITE_BUFFER_BINDING);
  s->pack_buffer = get_i(GL_PIXEL_PACK_BUFFER_BINDING);
  s->unpack_buffer = get_i(GL_PIXEL_UNPACK_BUFFER_BINDING);
  s->uniform_buffer = get_i(GL_UNIFORM_BUFFER_BINDING);
  s->transform_feedback = get_i(GL_TRANSFORM_FEEDBACK_BINDING);
  s->transform_feedback_buffer = get_i(GL_TRANSFORM_FEEDBACK_BUFFER_BINDING);
  s->draw_framebuffer = get_i(GL_DRAW_FRAMEBUFFER_BINDING);
  s->read_framebuffer = get_i(GL_READ_FRAMEBUFFER_BINDING);
  s->renderbuffer = get_i(GL_RENDERBUFFER_BINDING);
  s->program = get_i(GL_CURRENT_PROGRAM);
  s->active_texture = get_i(GL_ACTIVE_TEXTURE);
  for (GLint u = 0; u < units; u++) {
    glActiveTexture(GL_TEXTURE0 + (GLenum)u);
    s->tex_2d[u] = get_i(GL_TEXTURE_BINDING_2D);
    s->tex_3d[u] = get_i(GL_TEXTURE_BINDING_3D);
    s->tex_2d_array[u] = get_i(GL_TEXTURE_BINDING_2D_ARRAY);
    s->tex_cube[u] = get_i(GL_TEXTURE_BINDING_CUBE_MAP);
    s->sampler[u] = get_i(GL_SAMPLER_BINDING);
  }
  glActiveTexture((GLenum)s->active_texture);
  for (GLint k = 0; k < ubos; k++) {
    glGetIntegeri_v(GL_UNIFORM_BUFFER_BINDING, (GLuint)k, &s->ubo[k]);
    glGetInteger64i_v(GL_UNIFORM_BUFFER_START, (GLuint)k, &s->ubo_start[k]);
    glGetInteger64i_v(GL_UNIFORM_BUFFER_SIZE, (GLuint)k, &s->ubo_size[k]);
  }
  s->blend = on(GL_BLEND);
  s->cull_face = on(GL_CULL_FACE);
  s->depth_test = on(GL_DEPTH_TEST);
  s->dither = on(GL_DITHER);
  s->polygon_offset_fill = on(GL_POLYGON_OFFSET_FILL);
  s->rasterizer_discard = on(GL_RASTERIZER_DISCARD);
  s->sample_alpha_to_coverage = on(GL_SAMPLE_ALPHA_TO_COVERAGE);
  s->sample_coverage = on(GL_SAMPLE_COVERAGE);
  s->scissor_test = on(GL_SCISSOR_TEST);
  s->stencil_test = on(GL_STENCIL_TEST);
  glGetFloatv(GL_BLEND_COLOR, s->blend_color);
  s->blend_eq_rgb = get_i(GL_BLEND_EQUATION_RGB);
  s->blend_eq_alpha = get_i(GL_BLEND_EQUATION_ALPHA);
  s->blend_src_rgb = get_i(GL_BLEND_SRC_RGB);
  s->blend_dst_rgb = get_i(GL_BLEND_DST_RGB);
  s->blend_src_alpha = get_i(GL_BLEND_SRC_ALPHA);
  s->blend_dst_alpha = get_i(GL_BLEND_DST_ALPHA);
  glGetFloatv(GL_COLOR_CLEAR_VALUE, s->color_clear);
  glGetBooleanv(GL_COLOR_WRITEMASK, s->color_mask);
  glGetFloatv(GL_DEPTH_CLEAR_VALUE, &s->depth_clear);
  s->depth_func = get_i(GL_DEPTH_FUNC);
  glGetFloatv(GL_DEPTH_RANGE, s->depth_range);
  glGetBooleanv(GL_DEPTH_WRITEMASK, &s->depth_mask);
  s->stencil_clear = get_i(GL_STENCIL_CLEAR_VALUE);
  s->stencil_func = get_i(GL_STENCIL_FUNC);
  s->stencil_ref = get_i(GL_STENCIL_REF);
  s->stencil_value_mask = get_i(GL_STENCIL_VALUE_MASK);
  s->stencil_fail = get_i(GL_STENCIL_FAIL);
  s->stencil_pass_depth_fail = get_i(GL_STENCIL_PASS_DEPTH_FAIL);
  s->stencil_pass_depth_pass = get_i(GL_STENCIL_PASS_DEPTH_PASS);
  s->stencil_writemask = get_i(GL_STENCIL_WRITEMASK);
  s->stencil_back_func = get_i(GL_STENCIL_BACK_FUNC);
  s->stencil_back_ref = get_i(GL_STENCIL_BACK_REF);
  s->stencil_back_value_mask = get_i(GL_STENCIL_BACK_VALUE_MASK);
  s->stencil_back_fail = get_i(GL_STENCIL_BACK_FAIL);
  s->stencil_back_pass_depth_fail = get_i(GL_STENCIL_BACK_PASS_DEPTH_FAIL);
  s->stencil_back_pass_depth_pass = get_i(GL_STENCIL_BACK_PASS_DEPTH_PASS);
  s->stencil_back_writemask = get_i(GL_STENCIL_BACK_WRITEMASK);
  s->cull_face_mode = get_i(GL_CULL_FACE_MODE);
  s->front_face = get_i(GL_FRONT_FACE);
  glGetFloatv(GL_LINE_WIDTH, &s->line_width);
  glGetFloatv(GL_POLYGON_OFFSET_FACTOR, &s->polygon_offset_factor);
  glGetFloatv(GL_POLYGON_OFFSET_UNITS, &s->polygon_offset_units);
  glGetFloatv(GL_SAMPLE_COVERAGE_VALUE, &s->sample_coverage_value);
  glGetBooleanv(GL_SAMPLE_COVERAGE_INVERT, &s->sample_coverage_invert);
  glGetIntegerv(GL_SCISSOR_BOX, s->scissor_box);
  glGetIntegerv(GL_VIEWPORT, s->viewport);
  s->pack_alignment = get_i(GL_PACK_ALIGNMENT);
  s->pack_row_length = get_i(GL_PACK_ROW_LENGTH);
  s->pack_skip_rows = get_i(GL_PACK_SKIP_ROWS);
  s->pack_skip_pixels = get_i(GL_PACK_SKIP_PIXELS);
  s->unpack_alignment = get_i(GL_UNPACK_ALIGNMENT);
  s->unpack_row_length = get_i(GL_UNPACK_ROW_LENGTH);
  s->unpack_image_height = get_i(GL_UNPACK_IMAGE_HEIGHT);
  s->unpack_skip_rows = get_i(GL_UNPACK_SKIP_ROWS);
  s->unpack_skip_pixels = get_i(GL_UNPACK_SKIP_PIXELS);
  s->unpack_skip_images = get_i(GL_UNPACK_SKIP_IMAGES);
  s->generate_mipmap_hint = get_i(GL_GENERATE_MIPMAP_HINT);
  s->derivative_hint = get_i(GL_FRAGMENT_SHADER_DERIVATIVE_HINT);
}

static void enable(GLenum cap, GLboolean v) {
  if (v)
    glEnable(cap);
  else
    glDisable(cap);
}

static void restore(const struct state *s) {
  /* the vertex array object first: it holds the element array binding */
  glBindVertexArray((GLuint)s->vertex_array);
  glBindBuffer(GL_ARRAY_BUFFER, (GLuint)s->array_buffer);
  glBindBuffer(GL_COPY_READ_BUFFER, (GLuint)s->copy_read);
  glBindBuffer(GL_COPY_WRITE_BUFFER, (GLuint)s->copy_write);
  glBindBuffer(GL_PIXEL_PACK_BUFFER, (GLuint)s->pack_buffer);
  glBindBuffer(GL_PIXEL_UNPACK_BUFFER, (GLuint)s->unpack_buffer);
  /* indexed uniform buffers, then the generic binding (binding an index sets it too) */
  for (GLint k = 0; k < ubos; k++) {
    if (s->ubo[k] != 0 && s->ubo_size[k] > 0)
      glBindBufferRange(GL_UNIFORM_BUFFER, (GLuint)k, (GLuint)s->ubo[k], (GLintptr)s->ubo_start[k],
                        (GLsizeiptr)s->ubo_size[k]);
    else
      glBindBufferBase(GL_UNIFORM_BUFFER, (GLuint)k, (GLuint)s->ubo[k]);
  }
  glBindBuffer(GL_UNIFORM_BUFFER, (GLuint)s->uniform_buffer);
  /* the transform feedback object holds its indexed buffers; the generic binding after it */
  glBindTransformFeedback(GL_TRANSFORM_FEEDBACK, (GLuint)s->transform_feedback);
  glBindBuffer(GL_TRANSFORM_FEEDBACK_BUFFER, (GLuint)s->transform_feedback_buffer);
  glBindFramebuffer(GL_DRAW_FRAMEBUFFER, (GLuint)s->draw_framebuffer);
  glBindFramebuffer(GL_READ_FRAMEBUFFER, (GLuint)s->read_framebuffer);
  glBindRenderbuffer(GL_RENDERBUFFER, (GLuint)s->renderbuffer);
  glUseProgram((GLuint)s->program);
  for (GLint u = 0; u < units; u++) {
    glActiveTexture(GL_TEXTURE0 + (GLenum)u);
    glBindTexture(GL_TEXTURE_2D, (GLuint)s->tex_2d[u]);
    glBindTexture(GL_TEXTURE_3D, (GLuint)s->tex_3d[u]);
    glBindTexture(GL_TEXTURE_2D_ARRAY, (GLuint)s->tex_2d_array[u]);
    glBindTexture(GL_TEXTURE_CUBE_MAP, (GLuint)s->tex_cube[u]);
    glBindSampler((GLuint)u, (GLuint)s->sampler[u]);
  }
  glActiveTexture((GLenum)s->active_texture);
  enable(GL_BLEND, s->blend);
  enable(GL_CULL_FACE, s->cull_face);
  enable(GL_DEPTH_TEST, s->depth_test);
  enable(GL_DITHER, s->dither);
  enable(GL_POLYGON_OFFSET_FILL, s->polygon_offset_fill);
  enable(GL_RASTERIZER_DISCARD, s->rasterizer_discard);
  enable(GL_SAMPLE_ALPHA_TO_COVERAGE, s->sample_alpha_to_coverage);
  enable(GL_SAMPLE_COVERAGE, s->sample_coverage);
  enable(GL_SCISSOR_TEST, s->scissor_test);
  enable(GL_STENCIL_TEST, s->stencil_test);
  glBlendColor(s->blend_color[0], s->blend_color[1], s->blend_color[2], s->blend_color[3]);
  glBlendEquationSeparate((GLenum)s->blend_eq_rgb, (GLenum)s->blend_eq_alpha);
  glBlendFuncSeparate((GLenum)s->blend_src_rgb, (GLenum)s->blend_dst_rgb, (GLenum)s->blend_src_alpha,
                      (GLenum)s->blend_dst_alpha);
  glClearColor(s->color_clear[0], s->color_clear[1], s->color_clear[2], s->color_clear[3]);
  glColorMask(s->color_mask[0], s->color_mask[1], s->color_mask[2], s->color_mask[3]);
  glClearDepthf(s->depth_clear);
  glDepthFunc((GLenum)s->depth_func);
  glDepthRangef(s->depth_range[0], s->depth_range[1]);
  glDepthMask(s->depth_mask);
  glClearStencil(s->stencil_clear);
  glStencilFuncSeparate(GL_FRONT, (GLenum)s->stencil_func, s->stencil_ref, (GLuint)s->stencil_value_mask);
  glStencilFuncSeparate(GL_BACK, (GLenum)s->stencil_back_func, s->stencil_back_ref,
                        (GLuint)s->stencil_back_value_mask);
  glStencilOpSeparate(GL_FRONT, (GLenum)s->stencil_fail, (GLenum)s->stencil_pass_depth_fail,
                      (GLenum)s->stencil_pass_depth_pass);
  glStencilOpSeparate(GL_BACK, (GLenum)s->stencil_back_fail, (GLenum)s->stencil_back_pass_depth_fail,
                      (GLenum)s->stencil_back_pass_depth_pass);
  glStencilMaskSeparate(GL_FRONT, (GLuint)s->stencil_writemask);
  glStencilMaskSeparate(GL_BACK, (GLuint)s->stencil_back_writemask);
  glCullFace((GLenum)s->cull_face_mode);
  glFrontFace((GLenum)s->front_face);
  glLineWidth(s->line_width);
  glPolygonOffset(s->polygon_offset_factor, s->polygon_offset_units);
  glSampleCoverage(s->sample_coverage_value, s->sample_coverage_invert);
  glScissor(s->scissor_box[0], s->scissor_box[1], s->scissor_box[2], s->scissor_box[3]);
  glViewport(s->viewport[0], s->viewport[1], s->viewport[2], s->viewport[3]);
  glPixelStorei(GL_PACK_ALIGNMENT, s->pack_alignment);
  glPixelStorei(GL_PACK_ROW_LENGTH, s->pack_row_length);
  glPixelStorei(GL_PACK_SKIP_ROWS, s->pack_skip_rows);
  glPixelStorei(GL_PACK_SKIP_PIXELS, s->pack_skip_pixels);
  glPixelStorei(GL_UNPACK_ALIGNMENT, s->unpack_alignment);
  glPixelStorei(GL_UNPACK_ROW_LENGTH, s->unpack_row_length);
  glPixelStorei(GL_UNPACK_IMAGE_HEIGHT, s->unpack_image_height);
  glPixelStorei(GL_UNPACK_SKIP_ROWS, s->unpack_skip_rows);
  glPixelStorei(GL_UNPACK_SKIP_PIXELS, s->unpack_skip_pixels);
  glPixelStorei(GL_UNPACK_SKIP_IMAGES, s->unpack_skip_images);
  glHint(GL_GENERATE_MIPMAP_HINT, (GLenum)s->generate_mipmap_hint);
  glHint(GL_FRAGMENT_SHADER_DERIVATIVE_HINT, (GLenum)s->derivative_hint);
}

void tm_vctx_init(void) {
  units = get_i(GL_MAX_COMBINED_TEXTURE_IMAGE_UNITS);
  if (units > MAX_UNITS) units = MAX_UNITS;
  ubos = get_i(GL_MAX_UNIFORM_BUFFER_BINDINGS);
  if (ubos > MAX_UBOS) ubos = MAX_UBOS;
  save(&initial);
  live = initial;
  current = NULL;
}

void tm_vctx_check(bool check) {
  checking = check;
}

/* After a switch with checking on: the recorded state against WebGL's, a line for each part that differs. */
static void check(void) {
  struct state real;
  /* (zeroed: the parts are compared byte for byte, padding included) */
  memset(&real, 0, sizeof real);
  save(&real);
#define PART(name, from, to)                                                                    \
  if (memcmp((const char *)&live + offsetof(struct state, from), (const char *)&real + offsetof(struct state, from), \
             offsetof(struct state, to) - offsetof(struct state, from)) != 0)                  \
    emscripten_errf("virgl: the recorded GL state differs from WebGL's: %s", name);
  PART("bindings", vertex_array, tex_2d)
  PART("texture units", tex_2d, ubo)
  PART("uniform buffers", ubo, blend)
  PART("enables", blend, blend_color)
  PART("blending, depth and stencil", blend_color, cull_face_mode)
  PART("rasterization, scissor and viewport", cull_face_mode, pack_alignment)
  PART("pixel storage and hints", pack_alignment, last)
#undef PART
}

void *tm_vctx_create(void) {
  struct tm_vctx *c = calloc(1, sizeof *c);
  if (c == NULL) return NULL;
  c->id = next_id++;
  c->fresh = true;
  return c;
}

void tm_vctx_destroy(void *ctx) {
  if (ctx == current) current = NULL;
  free(ctx);
}

/* switches made, and the time they took (the worker's virgl-stats) */
static unsigned switches;
static double switch_ms, save_ms;

void tm_vctx_make_current(void *ctx) {
  struct tm_vctx *c = ctx;
  if (c == NULL || c == current) return;
  double t0 = emscripten_get_now();
  if (current != NULL) current->s = live;
  double t1 = emscripten_get_now();
  const struct state *to = c->fresh ? &initial : &c->s;
  restore(to);
  live = *to;
  c->fresh = false;
  current = c;
  switches++;
  save_ms += t1 - t0;
  switch_ms += emscripten_get_now() - t0;
  if (checking) check();
}

/* The switches since the last ask: their count, and the milliseconds they and their saves took (as 1/1000s). */
EMSCRIPTEN_KEEPALIVE void tm_virgl_switch_stats(uint32_t *out) {
  out[0] = switches;
  out[1] = (uint32_t)(switch_ms * 1000);
  out[2] = (uint32_t)(save_ms * 1000);
  switches = 0;
  switch_ms = save_ms = 0;
}

/* The wrappers: each records what it sets in `live`, then sets it. */

static GLuint *unit_binding(GLenum target) {
  GLint u = live.active_texture - (GLint)GL_TEXTURE0;
  if (u < 0 || u >= MAX_UNITS) return NULL;
  switch (target) {
  case GL_TEXTURE_2D: return (GLuint *)&live.tex_2d[u];
  case GL_TEXTURE_3D: return (GLuint *)&live.tex_3d[u];
  case GL_TEXTURE_2D_ARRAY: return (GLuint *)&live.tex_2d_array[u];
  case GL_TEXTURE_CUBE_MAP: return (GLuint *)&live.tex_cube[u];
  default: return NULL;
  }
}

static GLint *buffer_binding(GLenum target) {
  switch (target) {
  case GL_ARRAY_BUFFER: return &live.array_buffer;
  case GL_COPY_READ_BUFFER: return &live.copy_read;
  case GL_COPY_WRITE_BUFFER: return &live.copy_write;
  case GL_PIXEL_PACK_BUFFER: return &live.pack_buffer;
  case GL_PIXEL_UNPACK_BUFFER: return &live.unpack_buffer;
  case GL_UNIFORM_BUFFER: return &live.uniform_buffer;
  case GL_TRANSFORM_FEEDBACK_BUFFER: return &live.transform_feedback_buffer;
  default: return NULL;
  }
}

/* The buffer bound to `target` now (for the buffer maps in epoxy.c), 0 if none or not recorded. */
GLuint tm_vctx_buffer_binding(GLenum target) {
  GLint *b = buffer_binding(target);
  return b == NULL ? 0 : (GLuint)*b;
}

void tm_glBindVertexArray(GLuint array) {
  live.vertex_array = (GLint)array;
  glBindVertexArray(array);
}

void tm_glBindBuffer(GLenum target, GLuint buffer) {
  GLint *b = buffer_binding(target);
  if (b != NULL) *b = (GLint)buffer;
  glBindBuffer(target, buffer);
}

void tm_glBindBufferBase(GLenum target, GLuint index, GLuint buffer) {
  if (target == GL_UNIFORM_BUFFER && index < (GLuint)MAX_UBOS) {
    live.ubo[index] = (GLint)buffer;
    live.ubo_start[index] = 0;
    live.ubo_size[index] = 0;
  }
  GLint *b = buffer_binding(target);
  if (b != NULL) *b = (GLint)buffer;
  glBindBufferBase(target, index, buffer);
}

void tm_glBindBufferRange(GLenum target, GLuint index, GLuint buffer, GLintptr offset, GLsizeiptr size) {
  if (target == GL_UNIFORM_BUFFER && index < (GLuint)MAX_UBOS) {
    live.ubo[index] = (GLint)buffer;
    live.ubo_start[index] = offset;
    live.ubo_size[index] = size;
  }
  GLint *b = buffer_binding(target);
  if (b != NULL) *b = (GLint)buffer;
  glBindBufferRange(target, index, buffer, offset, size);
}

void tm_glBindTransformFeedback(GLenum target, GLuint id) {
  live.transform_feedback = (GLint)id;
  glBindTransformFeedback(target, id);
}

void tm_glBindFramebuffer(GLenum target, GLuint framebuffer) {
  if (target == GL_FRAMEBUFFER || target == GL_DRAW_FRAMEBUFFER) live.draw_framebuffer = (GLint)framebuffer;
  if (target == GL_FRAMEBUFFER || target == GL_READ_FRAMEBUFFER) live.read_framebuffer = (GLint)framebuffer;
  glBindFramebuffer(target, framebuffer);
}

void tm_glBindRenderbuffer(GLenum target, GLuint renderbuffer) {
  live.renderbuffer = (GLint)renderbuffer;
  glBindRenderbuffer(target, renderbuffer);
}

void tm_glUseProgram(GLuint program) {
  live.program = (GLint)program;
  glUseProgram(program);
}

void tm_glActiveTexture(GLenum texture) {
  live.active_texture = (GLint)texture;
  glActiveTexture(texture);
}

void tm_glBindTexture(GLenum target, GLuint texture) {
  GLuint *b = unit_binding(target);
  if (b != NULL) *b = texture;
  glBindTexture(target, texture);
}

void tm_glBindSampler(GLuint unit, GLuint sampler) {
  if (unit < (GLuint)MAX_UNITS) live.sampler[unit] = (GLint)sampler;
  glBindSampler(unit, sampler);
}

static GLboolean *cap(GLenum c) {
  switch (c) {
  case GL_BLEND: return &live.blend;
  case GL_CULL_FACE: return &live.cull_face;
  case GL_DEPTH_TEST: return &live.depth_test;
  case GL_DITHER: return &live.dither;
  case GL_POLYGON_OFFSET_FILL: return &live.polygon_offset_fill;
  case GL_RASTERIZER_DISCARD: return &live.rasterizer_discard;
  case GL_SAMPLE_ALPHA_TO_COVERAGE: return &live.sample_alpha_to_coverage;
  case GL_SAMPLE_COVERAGE: return &live.sample_coverage;
  case GL_SCISSOR_TEST: return &live.scissor_test;
  case GL_STENCIL_TEST: return &live.stencil_test;
  default: return NULL;
  }
}

void tm_glEnable(GLenum c) {
  GLboolean *v = cap(c);
  if (v != NULL) *v = GL_TRUE;
  glEnable(c);
}

void tm_glDisable(GLenum c) {
  GLboolean *v = cap(c);
  if (v != NULL) *v = GL_FALSE;
  glDisable(c);
}

void tm_glBlendColor(GLfloat r, GLfloat g, GLfloat b, GLfloat a) {
  live.blend_color[0] = r;
  live.blend_color[1] = g;
  live.blend_color[2] = b;
  live.blend_color[3] = a;
  glBlendColor(r, g, b, a);
}

void tm_glBlendEquation(GLenum mode) {
  live.blend_eq_rgb = live.blend_eq_alpha = (GLint)mode;
  glBlendEquation(mode);
}

void tm_glBlendEquationSeparate(GLenum rgb, GLenum alpha) {
  live.blend_eq_rgb = (GLint)rgb;
  live.blend_eq_alpha = (GLint)alpha;
  glBlendEquationSeparate(rgb, alpha);
}

void tm_glBlendFunc(GLenum src, GLenum dst) {
  live.blend_src_rgb = live.blend_src_alpha = (GLint)src;
  live.blend_dst_rgb = live.blend_dst_alpha = (GLint)dst;
  glBlendFunc(src, dst);
}

void tm_glBlendFuncSeparate(GLenum src_rgb, GLenum dst_rgb, GLenum src_alpha, GLenum dst_alpha) {
  live.blend_src_rgb = (GLint)src_rgb;
  live.blend_dst_rgb = (GLint)dst_rgb;
  live.blend_src_alpha = (GLint)src_alpha;
  live.blend_dst_alpha = (GLint)dst_alpha;
  glBlendFuncSeparate(src_rgb, dst_rgb, src_alpha, dst_alpha);
}

void tm_glClearColor(GLfloat r, GLfloat g, GLfloat b, GLfloat a) {
  live.color_clear[0] = r;
  live.color_clear[1] = g;
  live.color_clear[2] = b;
  live.color_clear[3] = a;
  glClearColor(r, g, b, a);
}

void tm_glColorMask(GLboolean r, GLboolean g, GLboolean b, GLboolean a) {
  live.color_mask[0] = r;
  live.color_mask[1] = g;
  live.color_mask[2] = b;
  live.color_mask[3] = a;
  glColorMask(r, g, b, a);
}

void tm_glClearDepthf(GLfloat d) {
  live.depth_clear = d;
  glClearDepthf(d);
}

void tm_glDepthFunc(GLenum func) {
  live.depth_func = (GLint)func;
  glDepthFunc(func);
}

void tm_glDepthRangef(GLfloat n, GLfloat f) {
  live.depth_range[0] = n;
  live.depth_range[1] = f;
  glDepthRangef(n, f);
}

void tm_glDepthMask(GLboolean flag) {
  live.depth_mask = flag;
  glDepthMask(flag);
}

void tm_glClearStencil(GLint s) {
  live.stencil_clear = s;
  glClearStencil(s);
}

static void stencil_func(GLenum face, GLenum func, GLint ref, GLuint mask) {
  if (face != GL_BACK) {
    live.stencil_func = (GLint)func;
    live.stencil_ref = ref;
    live.stencil_value_mask = (GLint)mask;
  }
  if (face != GL_FRONT) {
    live.stencil_back_func = (GLint)func;
    live.stencil_back_ref = ref;
    live.stencil_back_value_mask = (GLint)mask;
  }
}

void tm_glStencilFunc(GLenum func, GLint ref, GLuint mask) {
  stencil_func(GL_FRONT_AND_BACK, func, ref, mask);
  glStencilFunc(func, ref, mask);
}

void tm_glStencilFuncSeparate(GLenum face, GLenum func, GLint ref, GLuint mask) {
  stencil_func(face, func, ref, mask);
  glStencilFuncSeparate(face, func, ref, mask);
}

static void stencil_op(GLenum face, GLenum fail, GLenum zfail, GLenum zpass) {
  if (face != GL_BACK) {
    live.stencil_fail = (GLint)fail;
    live.stencil_pass_depth_fail = (GLint)zfail;
    live.stencil_pass_depth_pass = (GLint)zpass;
  }
  if (face != GL_FRONT) {
    live.stencil_back_fail = (GLint)fail;
    live.stencil_back_pass_depth_fail = (GLint)zfail;
    live.stencil_back_pass_depth_pass = (GLint)zpass;
  }
}

void tm_glStencilOp(GLenum fail, GLenum zfail, GLenum zpass) {
  stencil_op(GL_FRONT_AND_BACK, fail, zfail, zpass);
  glStencilOp(fail, zfail, zpass);
}

void tm_glStencilOpSeparate(GLenum face, GLenum fail, GLenum zfail, GLenum zpass) {
  stencil_op(face, fail, zfail, zpass);
  glStencilOpSeparate(face, fail, zfail, zpass);
}

void tm_glStencilMask(GLuint mask) {
  live.stencil_writemask = live.stencil_back_writemask = (GLint)mask;
  glStencilMask(mask);
}

void tm_glStencilMaskSeparate(GLenum face, GLuint mask) {
  if (face != GL_BACK) live.stencil_writemask = (GLint)mask;
  if (face != GL_FRONT) live.stencil_back_writemask = (GLint)mask;
  glStencilMaskSeparate(face, mask);
}

void tm_glCullFace(GLenum mode) {
  live.cull_face_mode = (GLint)mode;
  glCullFace(mode);
}

void tm_glFrontFace(GLenum mode) {
  live.front_face = (GLint)mode;
  glFrontFace(mode);
}

void tm_glLineWidth(GLfloat width) {
  live.line_width = width;
  glLineWidth(width);
}

void tm_glPolygonOffset(GLfloat factor, GLfloat units_) {
  live.polygon_offset_factor = factor;
  live.polygon_offset_units = units_;
  glPolygonOffset(factor, units_);
}

void tm_glSampleCoverage(GLfloat value, GLboolean invert) {
  live.sample_coverage_value = value;
  live.sample_coverage_invert = invert;
  glSampleCoverage(value, invert);
}

void tm_glScissor(GLint x, GLint y, GLsizei w, GLsizei h) {
  live.scissor_box[0] = x;
  live.scissor_box[1] = y;
  live.scissor_box[2] = w;
  live.scissor_box[3] = h;
  glScissor(x, y, w, h);
}

void tm_glViewport(GLint x, GLint y, GLsizei w, GLsizei h) {
  live.viewport[0] = x;
  live.viewport[1] = y;
  live.viewport[2] = w;
  live.viewport[3] = h;
  glViewport(x, y, w, h);
}

void tm_glPixelStorei(GLenum pname, GLint param) {
  switch (pname) {
  case GL_PACK_ALIGNMENT: live.pack_alignment = param; break;
  case GL_PACK_ROW_LENGTH: live.pack_row_length = param; break;
  case GL_PACK_SKIP_ROWS: live.pack_skip_rows = param; break;
  case GL_PACK_SKIP_PIXELS: live.pack_skip_pixels = param; break;
  case GL_UNPACK_ALIGNMENT: live.unpack_alignment = param; break;
  case GL_UNPACK_ROW_LENGTH: live.unpack_row_length = param; break;
  case GL_UNPACK_IMAGE_HEIGHT: live.unpack_image_height = param; break;
  case GL_UNPACK_SKIP_ROWS: live.unpack_skip_rows = param; break;
  case GL_UNPACK_SKIP_PIXELS: live.unpack_skip_pixels = param; break;
  case GL_UNPACK_SKIP_IMAGES: live.unpack_skip_images = param; break;
  default: break;
  }
  glPixelStorei(pname, param);
}

void tm_glHint(GLenum target, GLenum mode) {
  if (target == GL_GENERATE_MIPMAP_HINT) live.generate_mipmap_hint = (GLint)mode;
  if (target == GL_FRAGMENT_SHADER_DERIVATIVE_HINT) live.derivative_hint = (GLint)mode;
  glHint(target, mode);
}

/* Deleting an object bound in the current context unbinds it there (GL's rule). */

void tm_glDeleteBuffers(GLsizei n, const GLuint *ids) {
  for (GLsizei k = 0; k < n; k++) {
    GLint id = (GLint)ids[k];
    if (id == 0) continue;
    GLint *all[] = {&live.array_buffer, &live.copy_read, &live.copy_write, &live.pack_buffer, &live.unpack_buffer,
                    &live.uniform_buffer, &live.transform_feedback_buffer};
    for (size_t j = 0; j < sizeof all / sizeof all[0]; j++)
      if (*all[j] == id) *all[j] = 0;
    for (GLint u = 0; u < MAX_UBOS; u++)
      if (live.ubo[u] == id) live.ubo[u] = 0, live.ubo_start[u] = 0, live.ubo_size[u] = 0;
  }
  glDeleteBuffers(n, ids);
}

void tm_glDeleteTextures(GLsizei n, const GLuint *ids) {
  for (GLsizei k = 0; k < n; k++) {
    GLint id = (GLint)ids[k];
    if (id == 0) continue;
    for (GLint u = 0; u < MAX_UNITS; u++) {
      if (live.tex_2d[u] == id) live.tex_2d[u] = 0;
      if (live.tex_3d[u] == id) live.tex_3d[u] = 0;
      if (live.tex_2d_array[u] == id) live.tex_2d_array[u] = 0;
      if (live.tex_cube[u] == id) live.tex_cube[u] = 0;
    }
  }
  glDeleteTextures(n, ids);
}

void tm_glDeleteFramebuffers(GLsizei n, const GLuint *ids) {
  for (GLsizei k = 0; k < n; k++) {
    if (ids[k] == 0) continue;
    if (live.draw_framebuffer == (GLint)ids[k]) live.draw_framebuffer = 0;
    if (live.read_framebuffer == (GLint)ids[k]) live.read_framebuffer = 0;
  }
  glDeleteFramebuffers(n, ids);
}

void tm_glDeleteRenderbuffers(GLsizei n, const GLuint *ids) {
  for (GLsizei k = 0; k < n; k++)
    if (ids[k] != 0 && live.renderbuffer == (GLint)ids[k]) live.renderbuffer = 0;
  glDeleteRenderbuffers(n, ids);
}

void tm_glDeleteVertexArrays(GLsizei n, const GLuint *ids) {
  for (GLsizei k = 0; k < n; k++)
    if (ids[k] != 0 && live.vertex_array == (GLint)ids[k]) live.vertex_array = 0;
  glDeleteVertexArrays(n, ids);
}

void tm_glDeleteSamplers(GLsizei n, const GLuint *ids) {
  for (GLsizei k = 0; k < n; k++)
    for (GLint u = 0; u < MAX_UNITS; u++)
      if (ids[k] != 0 && live.sampler[u] == (GLint)ids[k]) live.sampler[u] = 0;
  glDeleteSamplers(n, ids);
}

void tm_glDeleteTransformFeedbacks(GLsizei n, const GLuint *ids) {
  for (GLsizei k = 0; k < n; k++)
    if (ids[k] != 0 && live.transform_feedback == (GLint)ids[k]) live.transform_feedback = 0;
  glDeleteTransformFeedbacks(n, ids);
}

