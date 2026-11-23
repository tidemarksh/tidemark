/* The renderer's entry points for the machine tab's GPU worker: the WebGL2 context on the worker's canvas, virglrenderer
 * started on it with our callbacks, and the fences that have passed, for the worker to hand to the device. */
#include <stdint.h>
#include <stdio.h>

#include <emscripten.h>
#include <emscripten/console.h>
#include <emscripten/html5.h>

#include <epoxy/gl.h>

#include "tm_virgl.h"
#include "virgl_hw.h"
#include "virglrenderer.h"

/* fences that passed, not yet taken */
#define FENCES 1024
static uint32_t fences[FENCES];
static unsigned fences_n;

static void write_fence(void *cookie, uint32_t fence) {
  (void)cookie;
  if (fences_n < FENCES) fences[fences_n++] = fence;
}

static virgl_renderer_gl_context create_gl_context(void *cookie, int scanout, struct virgl_renderer_gl_ctx_param *param) {
  (void)cookie;
  (void)scanout;
  (void)param;
  return tm_vctx_create();
}

static void destroy_gl_context(void *cookie, virgl_renderer_gl_context ctx) {
  (void)cookie;
  tm_vctx_destroy(ctx);
}

static int make_current(void *cookie, int scanout, virgl_renderer_gl_context ctx) {
  (void)cookie;
  (void)scanout;
  tm_vctx_make_current(ctx);
  return 0;
}

static struct virgl_renderer_callbacks callbacks = {
  .version = 1,
  .write_fence = write_fence,
  .create_gl_context = create_gl_context,
  .destroy_gl_context = destroy_gl_context,
  .make_current = make_current,
};

static EMSCRIPTEN_WEBGL_CONTEXT_HANDLE gl;
/* our own drawing (the scanout onto the canvas) is a context of its own, as virglrenderer's are */
static void *present_ctx;

/* virglrenderer's log, to the worker's console (warnings and errors; its debug and info lines too when asked) */
static int log_level = VIRGL_LOG_LEVEL_WARNING;

static void log_line(enum virgl_log_level_flags level, const char *message, void *user) {
  (void)user;
  if ((int)level < log_level) return;
  if (level >= VIRGL_LOG_LEVEL_WARNING)
    emscripten_errf("virgl: %s", message);
  else
    emscripten_outf("virgl: %s", message);
}

EMSCRIPTEN_KEEPALIVE void tm_virgl_log_level(int level) {
  log_level = level;
  tm_ask_errors(level < VIRGL_LOG_LEVEL_WARNING);
  tm_vctx_check(level < VIRGL_LOG_LEVEL_WARNING);
}

/* The WebGL2 context on the canvas the worker set as Module.canvas, and virglrenderer on it. Returns 0, or why not: an
 * EMSCRIPTEN_RESULT (negative) or -100 (no context) from the context's creation, -2 if it cannot be made current, or
 * virglrenderer's (negative errno). */
EMSCRIPTEN_KEEPALIVE int tm_virgl_init(void) {
  EmscriptenWebGLContextAttributes a;
  emscripten_webgl_init_context_attributes(&a);
  a.majorVersion = 2;
  a.minorVersion = 0;
  a.alpha = 0;
  a.depth = 0;
  a.stencil = 0;
  a.antialias = 0;
  a.premultipliedAlpha = 0;
  a.preserveDrawingBuffer = 0;
  a.enableExtensionsByDefault = 1;
  gl = emscripten_webgl_create_context("#canvas", &a);
  if (gl <= 0) return gl < 0 ? (int)gl : -100;
  if (emscripten_webgl_make_context_current(gl) != EMSCRIPTEN_RESULT_SUCCESS) return -2;
  tm_vctx_init();
  present_ctx = tm_vctx_create();
  virgl_set_log_callback(log_line, NULL, NULL);
  /* (a cookie is required; the callbacks have no use for one) */
  static int cookie;
  int r = virgl_renderer_init(&cookie, VIRGL_RENDERER_USE_GLES, &callbacks);
  return r < 0 ? r : 0;
}

/* The room the renderer was linked for, for the worker to check against the VM's memory. */
EMSCRIPTEN_KEEPALIVE uintptr_t tm_virgl_base(void) {
  return TM_VIRGL_BASE;
}
EMSCRIPTEN_KEEPALIVE uintptr_t tm_virgl_end(void) {
  return TM_VIRGL_END;
}

/* Take the fences that passed: up to `max` ids into `out`; returns how many. */
EMSCRIPTEN_KEEPALIVE unsigned tm_virgl_take_fences(uint32_t *out, unsigned max) {
  unsigned n = fences_n < max ? fences_n : max;
  for (unsigned k = 0; k < n; k++) out[k] = fences[k];
  for (unsigned k = n; k < fences_n; k++) fences[k - n] = fences[k];
  fences_n -= n;
  return n;
}

/* The program that draws a scanout: the resource's texture over the whole canvas. A B8G8R8 format is kept by the
 * renderer on GLES as its bytes are (blue in the red channel), so it is read back in that order; the canvas has no
 * alpha. The renderer keeps a resource marked VIRGL_RESOURCE_Y_0_TOP (a 2D one the guest fills, its first row the
 * image's top) bottom-up, as GL's textures are, and one it renders into top row first: the latter is drawn flipped
 * (seen on Debian's console, a Y_0_TOP dumb buffer). */
static GLuint present_program, present_vao, present_swap, present_flip;

static GLuint shader(GLenum kind, const char *text) {
  GLuint s = glCreateShader(kind);
  glShaderSource(s, 1, &text, NULL);
  glCompileShader(s);
  return s;
}

static void present_setup(void) {
  const char *vs = "#version 300 es\n"
                   "uniform bool flip;\n"
                   "out vec2 uv;\n"
                   "void main() {\n"
                   "  vec2 p = vec2(float((gl_VertexID & 1) << 2) - 1.0, float((gl_VertexID & 2) << 1) - 1.0);\n"
                   "  uv = p * 0.5 + 0.5;\n"
                   "  if (flip) uv.y = 1.0 - uv.y;\n"
                   "  gl_Position = vec4(p, 0.0, 1.0);\n"
                   "}\n";
  const char *fs = "#version 300 es\n"
                   "precision mediump float;\n"
                   "uniform sampler2D image;\n"
                   "uniform bool swap;\n"
                   "in vec2 uv;\n"
                   "out vec4 color;\n"
                   "void main() {\n"
                   "  vec4 c = texture(image, uv);\n"
                   "  color = vec4(swap ? c.bgr : c.rgb, 1.0);\n"
                   "}\n";
  present_program = glCreateProgram();
  glAttachShader(present_program, shader(GL_VERTEX_SHADER, vs));
  glAttachShader(present_program, shader(GL_FRAGMENT_SHADER, fs));
  glLinkProgram(present_program);
  present_swap = (GLuint)glGetUniformLocation(present_program, "swap");
  present_flip = (GLuint)glGetUniformLocation(present_program, "flip");
  glGenVertexArrays(1, &present_vao);
}

/* Draw resource `id` (a 3D resource on the scanout) over the canvas, which the worker sized as the scanout's
 * rectangle (`width` x `height` from (`x`, `y`) of the resource). Returns 0, or -1 if it is not a texture. */
EMSCRIPTEN_KEEPALIVE int tm_virgl_present(uint32_t id, uint32_t x, uint32_t y, uint32_t width, uint32_t height) {
  struct virgl_renderer_resource_info info;
  if (virgl_renderer_resource_get_info((int)id, &info) != 0 || info.tex_id == 0) return -1;
  tm_vctx_make_current(present_ctx);
  if (present_program == 0) present_setup();
  glBindFramebuffer(GL_FRAMEBUFFER, 0);
  glViewport(0, 0, (GLsizei)width, (GLsizei)height);
  glUseProgram(present_program);
  glBindVertexArray(present_vao);
  glActiveTexture(GL_TEXTURE0);
  glBindTexture(GL_TEXTURE_2D, info.tex_id);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
  glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
  bool bgr = info.virgl_format == VIRGL_FORMAT_B8G8R8A8_UNORM || info.virgl_format == VIRGL_FORMAT_B8G8R8X8_UNORM;
  glUniform1i((GLint)present_swap, bgr);
  glUniform1i((GLint)present_flip, (info.flags & VIRGL_RESOURCE_Y_0_TOP) == 0);
  /* (the scanout's rectangle of the resource: the texture coordinates cover the whole of it for now) */
  (void)x;
  (void)y;
  glDrawArrays(GL_TRIANGLES, 0, 3);
  return 0;
}
