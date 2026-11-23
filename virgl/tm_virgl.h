/* The renderer's room in the VM's memory (design/gpu-ja.md 8.1); the link's GLOBAL_BASE is TM_VIRGL_BASE. */
#ifndef TM_VIRGL_H
#define TM_VIRGL_H

#define TM_VIRGL_BASE ((uintptr_t)64 << 20)
#define TM_VIRGL_END ((uintptr_t)256 << 20)

/* the GL contexts virglrenderer asks for, all on the one WebGL2 context (vctx.c); init takes the context's initial
 * state, before anything is drawn */
void tm_vctx_init(void);
void *tm_vctx_create(void);
void tm_vctx_destroy(void *ctx);
void tm_vctx_make_current(void *ctx);

#endif
