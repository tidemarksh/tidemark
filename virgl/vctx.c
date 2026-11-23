/* virglrenderer's GL contexts on the one WebGL2 context (design/gpu-ja.md 8.3). WebGL contexts share no objects, so
 * every context virglrenderer asks for is the same WebGL2 context; but virglrenderer keeps, per context, what it last
 * set (bindings, enables, its program, its vertex array object) and does not set it again. So the GL state of the
 * context (GLES 3.0's state tables, as WebGL2 has them) is saved when virglrenderer leaves a context and restored when
 * it comes back: each context sees its own state, as with separate contexts sharing objects. A new context starts
 * from the WebGL2 context's initial state, taken before anything was drawn.
 *
 * Not kept per context: the current values of vertex attributes (constant attributes; their type is not known to a
 * query) and queries left active across a switch. */
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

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
  current = NULL;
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

void tm_vctx_make_current(void *ctx) {
  struct tm_vctx *c = ctx;
  if (c == NULL || c == current) return;
  if (current != NULL) save(&current->s);
  restore(c->fresh ? &initial : &c->s);
  c->fresh = false;
  current = c;
}
