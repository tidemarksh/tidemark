/* In place of libepoxy's gl.h: the GL enums and functions virglrenderer names, from the Khronos headers Emscripten
 * ships (desktop GL 4.6 and the GLES extensions). Calls go to Emscripten's WebGL2 layer; what WebGL2 lacks is a
 * logging stub (virgl/missing.c). The context is GLES 3.0 (epoxy.c says so). */
#ifndef TM_EPOXY_GL_H
#define TM_EPOXY_GL_H

#define GL_GLEXT_PROTOTYPES 1
#include <GL/gl.h>
#include <GL/glext.h>
#include <GLES2/gl2platform.h>
#include <GLES2/gl2ext.h>

/* GLES 3.2 names the ASTC formats without the KHR suffix (the same values) */
#ifndef GL_COMPRESSED_RGBA_ASTC_4x4
#define GL_COMPRESSED_RGBA_ASTC_4x4 GL_COMPRESSED_RGBA_ASTC_4x4_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_4x4
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_4x4 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_4x4_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_5x4
#define GL_COMPRESSED_RGBA_ASTC_5x4 GL_COMPRESSED_RGBA_ASTC_5x4_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_5x4
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_5x4 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_5x4_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_5x5
#define GL_COMPRESSED_RGBA_ASTC_5x5 GL_COMPRESSED_RGBA_ASTC_5x5_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_5x5
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_5x5 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_5x5_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_6x5
#define GL_COMPRESSED_RGBA_ASTC_6x5 GL_COMPRESSED_RGBA_ASTC_6x5_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_6x5
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_6x5 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_6x5_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_6x6
#define GL_COMPRESSED_RGBA_ASTC_6x6 GL_COMPRESSED_RGBA_ASTC_6x6_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_6x6
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_6x6 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_6x6_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_8x5
#define GL_COMPRESSED_RGBA_ASTC_8x5 GL_COMPRESSED_RGBA_ASTC_8x5_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x5
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x5 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x5_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_8x6
#define GL_COMPRESSED_RGBA_ASTC_8x6 GL_COMPRESSED_RGBA_ASTC_8x6_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x6
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x6 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x6_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_8x8
#define GL_COMPRESSED_RGBA_ASTC_8x8 GL_COMPRESSED_RGBA_ASTC_8x8_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x8
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x8 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_8x8_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_10x5
#define GL_COMPRESSED_RGBA_ASTC_10x5 GL_COMPRESSED_RGBA_ASTC_10x5_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x5
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x5 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x5_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_10x6
#define GL_COMPRESSED_RGBA_ASTC_10x6 GL_COMPRESSED_RGBA_ASTC_10x6_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x6
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x6 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x6_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_10x8
#define GL_COMPRESSED_RGBA_ASTC_10x8 GL_COMPRESSED_RGBA_ASTC_10x8_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x8
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x8 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x8_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_10x10
#define GL_COMPRESSED_RGBA_ASTC_10x10 GL_COMPRESSED_RGBA_ASTC_10x10_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x10
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x10 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_10x10_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_12x10
#define GL_COMPRESSED_RGBA_ASTC_12x10 GL_COMPRESSED_RGBA_ASTC_12x10_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_12x10
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_12x10 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_12x10_KHR
#endif
#ifndef GL_COMPRESSED_RGBA_ASTC_12x12
#define GL_COMPRESSED_RGBA_ASTC_12x12 GL_COMPRESSED_RGBA_ASTC_12x12_KHR
#endif
#ifndef GL_COMPRESSED_SRGB8_ALPHA8_ASTC_12x12
#define GL_COMPRESSED_SRGB8_ALPHA8_ASTC_12x12 GL_COMPRESSED_SRGB8_ALPHA8_ASTC_12x12_KHR
#endif

/* KHR_debug and KHR_robustness are core in desktop GL, so the desktop header defines their guards and the GLES header
 * then skips its KHR-suffixed names: the same enums and functions */
#define GL_DEBUG_TYPE_MARKER_KHR GL_DEBUG_TYPE_MARKER
#define GL_DEBUG_SOURCE_APPLICATION_KHR GL_DEBUG_SOURCE_APPLICATION
#define GL_DEBUG_SEVERITY_NOTIFICATION_KHR GL_DEBUG_SEVERITY_NOTIFICATION
#define glDebugMessageInsertKHR glDebugMessageInsert
#define glReadnPixelsKHR glReadnPixels

/* Names virglrenderer uses for functions WebGL2 has as core ones (ARB_vertex_buffer_object, OES_single_precision) */
#define glGenBuffersARB glGenBuffers
#define glBindBufferARB glBindBuffer
#define glDepthRangefOES glDepthRangef

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Buffer maps through our wrappers (epoxy.c): Emscripten emulates glMapBufferRange for writing only, without
 * MAP_UNSYNCHRONIZED; virglrenderer also maps for reading */
void *tm_map_buffer_range(GLenum target, GLintptr offset, GLsizeiptr length, GLbitfield access);
GLboolean tm_unmap_buffer(GLenum target);
/* GL errors: virglrenderer asks after every command, and only warns (this build has no CHECK_GL_ERRORS); in WebGL each
 * ask is a round trip to the browser's GPU process. So WebGL is asked only when the renderer's log is wanted whole
 * (tm_virgl_log_level below warnings: the machine tab's virgl-debug); otherwise there is no error to report. */
GLenum tm_get_error(void);
void tm_ask_errors(bool ask);
#ifndef TM_EPOXY_REAL_MAP
#define glMapBufferRange tm_map_buffer_range
#define glUnmapBuffer tm_unmap_buffer
#define glGetError tm_get_error
#endif

bool epoxy_has_gl_extension(const char *extension);
bool epoxy_is_desktop_gl(void);
int epoxy_gl_version(void);

#ifdef __cplusplus
}
#endif

#endif
