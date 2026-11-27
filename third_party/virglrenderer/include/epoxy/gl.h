/* In place of libepoxy's gl.h: the GL enums and functions virglrenderer names, from the Khronos headers Emscripten
 * ships (desktop GL 4.6 and the GLES extensions). Calls go to Emscripten's WebGL2 layer, but for those WebGL2 does not
 * answer as GL does, which go to the renderer's own (crates/io/gpu/virgl/src/webgl: the buffer maps, the errors, the
 * calls that set the context's state, the functions WebGL2 lacks, libepoxy's answers: the context is GLES 3.0). */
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
 * (the machine tab's virgl-debug); otherwise there is no error to report. */
GLenum tm_get_error(void);
/* Buffer writes, through the index twins (webgl/twins.rs: WebGL binds a buffer as an index buffer or as another
 * kind, never both) */
void tm_glBufferData(GLenum target, GLsizeiptr size, const void *data, GLenum usage);
void tm_glBufferSubData(GLenum target, GLintptr offset, GLsizeiptr size, const void *data);
void tm_glCopyBufferSubData(GLenum read, GLenum write, GLintptr read_offset, GLintptr write_offset, GLsizeiptr size);
#define glBufferData tm_glBufferData
#define glBufferSubData tm_glBufferSubData
#define glCopyBufferSubData tm_glCopyBufferSubData
#define glMapBufferRange tm_map_buffer_range
#define glUnmapBuffer tm_unmap_buffer
#define glGetError tm_get_error

/* The calls that set the context's state are recorded (webgl/contexts.rs), for the switches between virglrenderer's
 * contexts on the one WebGL2 context */
void tm_glBindVertexArray(GLuint array);
void tm_glBindBuffer(GLenum target, GLuint buffer);
void tm_glBindBufferBase(GLenum target, GLuint index, GLuint buffer);
void tm_glBindBufferRange(GLenum target, GLuint index, GLuint buffer, GLintptr offset, GLsizeiptr size);
void tm_glBindTransformFeedback(GLenum target, GLuint id);
void tm_glBindFramebuffer(GLenum target, GLuint framebuffer);
void tm_glBindRenderbuffer(GLenum target, GLuint renderbuffer);
void tm_glUseProgram(GLuint program);
void tm_glActiveTexture(GLenum texture);
void tm_glBindTexture(GLenum target, GLuint texture);
void tm_glBindSampler(GLuint unit, GLuint sampler);
void tm_glEnable(GLenum c);
void tm_glDisable(GLenum c);
void tm_glBlendColor(GLfloat r, GLfloat g, GLfloat b, GLfloat a);
void tm_glBlendEquation(GLenum mode);
void tm_glBlendEquationSeparate(GLenum rgb, GLenum alpha);
void tm_glBlendFunc(GLenum src, GLenum dst);
void tm_glBlendFuncSeparate(GLenum src_rgb, GLenum dst_rgb, GLenum src_alpha, GLenum dst_alpha);
void tm_glClearColor(GLfloat r, GLfloat g, GLfloat b, GLfloat a);
void tm_glColorMask(GLboolean r, GLboolean g, GLboolean b, GLboolean a);
void tm_glClearDepthf(GLfloat d);
void tm_glDepthFunc(GLenum func);
void tm_glDepthRangef(GLfloat n, GLfloat f);
void tm_glDepthMask(GLboolean flag);
void tm_glClearStencil(GLint s);
void tm_glStencilFunc(GLenum func, GLint ref, GLuint mask);
void tm_glStencilFuncSeparate(GLenum face, GLenum func, GLint ref, GLuint mask);
void tm_glStencilOp(GLenum fail, GLenum zfail, GLenum zpass);
void tm_glStencilOpSeparate(GLenum face, GLenum fail, GLenum zfail, GLenum zpass);
void tm_glStencilMask(GLuint mask);
void tm_glStencilMaskSeparate(GLenum face, GLuint mask);
void tm_glCullFace(GLenum mode);
void tm_glFrontFace(GLenum mode);
void tm_glLineWidth(GLfloat width);
void tm_glPolygonOffset(GLfloat factor, GLfloat units_);
void tm_glSampleCoverage(GLfloat value, GLboolean invert);
void tm_glScissor(GLint x, GLint y, GLsizei w, GLsizei h);
void tm_glViewport(GLint x, GLint y, GLsizei w, GLsizei h);
void tm_glPixelStorei(GLenum pname, GLint param);
void tm_glTexParameteri(GLenum target, GLenum pname, GLint param);
void tm_glHint(GLenum target, GLenum mode);
void tm_glDeleteBuffers(GLsizei n, const GLuint *ids);
void tm_glDeleteTextures(GLsizei n, const GLuint *ids);
void tm_glDeleteFramebuffers(GLsizei n, const GLuint *ids);
void tm_glDeleteRenderbuffers(GLsizei n, const GLuint *ids);
void tm_glDeleteVertexArrays(GLsizei n, const GLuint *ids);
void tm_glDeleteSamplers(GLsizei n, const GLuint *ids);
void tm_glDeleteTransformFeedbacks(GLsizei n, const GLuint *ids);
void tm_glDeleteProgram(GLuint program);
#define glBindVertexArray tm_glBindVertexArray
#define glBindBuffer tm_glBindBuffer
#define glBindBufferBase tm_glBindBufferBase
#define glBindBufferRange tm_glBindBufferRange
#define glBindTransformFeedback tm_glBindTransformFeedback
#define glBindFramebuffer tm_glBindFramebuffer
#define glBindRenderbuffer tm_glBindRenderbuffer
#define glUseProgram tm_glUseProgram
#define glActiveTexture tm_glActiveTexture
#define glBindTexture tm_glBindTexture
#define glBindSampler tm_glBindSampler
#define glEnable tm_glEnable
#define glDisable tm_glDisable
#define glBlendColor tm_glBlendColor
#define glBlendEquation tm_glBlendEquation
#define glBlendEquationSeparate tm_glBlendEquationSeparate
#define glBlendFunc tm_glBlendFunc
#define glBlendFuncSeparate tm_glBlendFuncSeparate
#define glClearColor tm_glClearColor
#define glColorMask tm_glColorMask
#define glClearDepthf tm_glClearDepthf
#define glDepthFunc tm_glDepthFunc
#define glDepthRangef tm_glDepthRangef
#define glDepthMask tm_glDepthMask
#define glClearStencil tm_glClearStencil
#define glStencilFunc tm_glStencilFunc
#define glStencilFuncSeparate tm_glStencilFuncSeparate
#define glStencilOp tm_glStencilOp
#define glStencilOpSeparate tm_glStencilOpSeparate
#define glStencilMask tm_glStencilMask
#define glStencilMaskSeparate tm_glStencilMaskSeparate
#define glCullFace tm_glCullFace
#define glFrontFace tm_glFrontFace
#define glLineWidth tm_glLineWidth
#define glPolygonOffset tm_glPolygonOffset
#define glSampleCoverage tm_glSampleCoverage
#define glScissor tm_glScissor
#define glViewport tm_glViewport
#define glPixelStorei tm_glPixelStorei
#define glTexParameteri tm_glTexParameteri
#define glHint tm_glHint
#define glDeleteBuffers tm_glDeleteBuffers
#define glDeleteTextures tm_glDeleteTextures
#define glDeleteFramebuffers tm_glDeleteFramebuffers
#define glDeleteRenderbuffers tm_glDeleteRenderbuffers
#define glDeleteVertexArrays tm_glDeleteVertexArrays
#define glDeleteSamplers tm_glDeleteSamplers
#define glDeleteTransformFeedbacks tm_glDeleteTransformFeedbacks
#define glDeleteProgram tm_glDeleteProgram

bool epoxy_has_gl_extension(const char *extension);
bool epoxy_is_desktop_gl(void);
int epoxy_gl_version(void);

#ifdef __cplusplus
}
#endif

#endif
