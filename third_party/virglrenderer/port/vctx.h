/* virglrenderer's GL contexts on the one WebGL2 context (vctx.c), for the renderer's entry (crates/gpu/virgl): init
 * takes the context's initial state, before anything is drawn. */
#ifndef TM_VCTX_H
#define TM_VCTX_H

#include <stdbool.h>
#include <stdint.h>

void tm_vctx_init(void);
void *tm_vctx_create(void);
void tm_vctx_destroy(void *ctx);
void tm_vctx_make_current(void *ctx);
/* the context switches since the last call: how many, and the time they took and the time saving took (in us) */
void tm_vctx_switch_stats(uint32_t out[3]);

#endif
