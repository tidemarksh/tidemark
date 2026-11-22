/* The renderer's heap, inside the room the VM's memory leaves it (design/gpu-ja.md 8.1): from the end of its static
 * data and stack (the link puts them at TM_VIRGL_BASE) up to TM_VIRGL_END, never beyond, and the memory is never grown
 * (above TM_VIRGL_END is the VM's own). */
#include <errno.h>
#include <stdint.h>

#include "tm_virgl.h"

extern unsigned char __heap_base;
static uintptr_t brk_now;

void *sbrk(intptr_t increment) {
  if (brk_now == 0) brk_now = (uintptr_t)&__heap_base;
  uintptr_t old = brk_now;
  if (increment < 0 || TM_VIRGL_END - old < (uintptr_t)increment) {
    errno = ENOMEM;
    return (void *)-1;
  }
  brk_now = old + (uintptr_t)increment;
  return (void *)old;
}
