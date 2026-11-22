/* virglrenderer's GL contexts on the one WebGL2 context (design/gpu-ja.md 8.3). First version: contexts are handles
 * only; switching saves and restores nothing yet. */
#include <stdint.h>
#include <stdlib.h>

#include "tm_virgl.h"

struct tm_vctx {
  int id;
};

static int next_id = 1;

void *tm_vctx_create(void) {
  struct tm_vctx *c = calloc(1, sizeof *c);
  if (c != NULL) c->id = next_id++;
  return c;
}

void tm_vctx_destroy(void *ctx) {
  free(ctx);
}

void tm_vctx_make_current(void *ctx) {
  (void)ctx;
}
