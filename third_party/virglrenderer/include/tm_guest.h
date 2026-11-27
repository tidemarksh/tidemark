/*
 * The guest's memory, beside the renderer's (design/memory-ja.md 0.2): the bytes the renderer shares with the guest (a
 * resource's backing pages, Venus's rings and reply streams) are in the guest's memory, which C here cannot point
 * into. guest-memory.patch has virglrenderer reach them through these (crates/gpu/rt/src/wasm/guest.rs; the OpenGL
 * renderer's iovec records: crates/gpu/virgl/src/commands.rs).
 */
#ifndef TM_GUEST_H
#define TM_GUEST_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

/* `len` bytes from the guest's memory at `at` to `dst`; from `src` to the guest's memory at `at` */
void tm_gpu_guest_copy_out(void *dst, uint64_t at, size_t len);
void tm_gpu_guest_copy_in(uint64_t at, const void *src, size_t len);
/* the 4 bytes at `at` (a multiple of 4), atomically: loaded; stored; and-ed, or-ed (what they were) */
uint32_t tm_gpu_guest_load_u32(uint64_t at);
void tm_gpu_guest_store_u32(uint64_t at, uint32_t v);
uint32_t tm_gpu_guest_and_u32(uint64_t at, uint32_t mask);
uint32_t tm_gpu_guest_or_u32(uint64_t at, uint32_t mask);
/* (the OpenGL renderer) whether an iovec's base is the record of a place in the guest's memory, and the place
 * (`place` may be null) */
bool tm_gpu_guest_iov(const void *base, uint64_t *place);
/* (the Vulkan renderer) where a shared-memory descriptor's bytes are in the guest's memory; 0: in the renderer's */
uint64_t tm_gpu_shm_guest(int fd);

#endif
