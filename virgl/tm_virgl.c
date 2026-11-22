/* The renderer's entry points for the machine tab's GPU worker: the WebGL2 context on the worker's canvas, virglrenderer
 * started on it with our callbacks, and the fences that have passed, for the worker to hand to the device. */
#include <stdint.h>
#include <stdio.h>

#include <emscripten.h>
#include <emscripten/console.h>
#include <emscripten/html5.h>

#include "tm_virgl.h"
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
