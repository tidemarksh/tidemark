/* The GL functions virglrenderer names that WebGL2 (Emscripten's GL layer) does not have: those wasm-ld finds
 * undefined when virglrenderer 1.3.0 is linked with Emscripten 7.0.1 (prototypes from the Khronos headers it ships).
 * The renderer reaches them only through features the context does not report (GLES 3.1 and 3.2, desktop GL,
 * extensions WebGL lacks), so a call is a mismatch between the reported caps and the renderer: each says so once, and
 * does nothing (or returns 0). Made again when either version changes. */
#include <errno.h>
#include <pthread.h>

#include <emscripten/console.h>
#include <epoxy/gl.h>

static void missing(const char *name, int *said) {
  if (*said) return;
  *said = 1;
  emscripten_errf("virgl: %s is not in WebGL2: the call did nothing", name);
}

#define MISSING(name) \
  static int said;    \
  missing(#name, &said)

void glActiveShaderProgram(GLuint pipeline, GLuint program) {
  MISSING(glActiveShaderProgram);
}

void glAlphaFunc(GLenum func, GLclampf ref) {
  MISSING(glAlphaFunc);
}

void glBeginConditionalRender(GLuint id, GLenum mode) {
  MISSING(glBeginConditionalRender);
}

void glBeginConditionalRenderNV(GLuint id, GLenum mode) {
  MISSING(glBeginConditionalRenderNV);
}

void glBeginQueryIndexed(GLenum target, GLuint index, GLuint id) {
  MISSING(glBeginQueryIndexed);
}

void glBindBufferARB(GLenum target, GLuint buffer) {
  MISSING(glBindBufferARB);
}

void glBindFragDataLocationIndexed(GLuint program, GLuint colorNumber, GLuint index, const GLchar *name) {
  MISSING(glBindFragDataLocationIndexed);
}

void glBindFragDataLocationIndexedEXT(GLuint program, GLuint colorNumber, GLuint index, const GLchar *name) {
  MISSING(glBindFragDataLocationIndexedEXT);
}

void glBindImageTexture(GLuint unit, GLuint texture, GLint level, GLboolean layered, GLint layer, GLenum access, GLenum format) {
  MISSING(glBindImageTexture);
}

void glBindProgramPipeline(GLuint pipeline) {
  MISSING(glBindProgramPipeline);
}

void glBindVertexBuffer(GLuint bindingindex, GLuint buffer, GLintptr offset, GLsizei stride) {
  MISSING(glBindVertexBuffer);
}

void glBindVertexBuffers(GLuint first, GLsizei count, const GLuint *buffers, const GLintptr *offsets, const GLsizei *strides) {
  MISSING(glBindVertexBuffers);
}

void glBlendBarrierKHR(void) {
  MISSING(glBlendBarrierKHR);
}

void glBlendEquationSeparateiARB(GLuint buf, GLenum modeRGB, GLenum modeAlpha) {
  MISSING(glBlendEquationSeparateiARB);
}

void glBlendFuncSeparateiARB(GLuint buf, GLenum srcRGB, GLenum dstRGB, GLenum srcAlpha, GLenum dstAlpha) {
  MISSING(glBlendFuncSeparateiARB);
}

void glBufferStorage(GLenum target, GLsizeiptr size, const void *data, GLbitfield flags) {
  MISSING(glBufferStorage);
}

void glClampColor(GLenum target, GLenum clamp) {
  MISSING(glClampColor);
}

void glClearTexSubImage(GLuint texture, GLint level, GLint xoffset, GLint yoffset, GLint zoffset, GLsizei width, GLsizei height, GLsizei depth, GLenum format, GLenum type, const void *data) {
  MISSING(glClearTexSubImage);
}

void glClearTexSubImageEXT(GLuint texture, GLint level, GLint xoffset, GLint yoffset, GLint zoffset, GLsizei width, GLsizei height, GLsizei depth, GLenum format, GLenum type, const void *data) {
  MISSING(glClearTexSubImageEXT);
}

void glClipControl(GLenum origin, GLenum depth) {
  MISSING(glClipControl);
}

void glClipPlane(GLenum plane, const GLdouble *equation) {
  MISSING(glClipPlane);
}

void glColorMaskIndexedEXT(GLuint index, GLboolean r, GLboolean g, GLboolean b, GLboolean a) {
  MISSING(glColorMaskIndexedEXT);
}

void glCompressedTexSubImage1D(GLenum target, GLint level, GLint xoffset, GLsizei width, GLenum format, GLsizei imageSize, const GLvoid *data) {
  MISSING(glCompressedTexSubImage1D);
}

void glCopyImageSubData(GLuint srcName, GLenum srcTarget, GLint srcLevel, GLint srcX, GLint srcY, GLint srcZ, GLuint dstName, GLenum dstTarget, GLint dstLevel, GLint dstX, GLint dstY, GLint dstZ, GLsizei srcWidth, GLsizei srcHeight, GLsizei srcDepth) {
  MISSING(glCopyImageSubData);
}

void glCreateMemoryObjectsEXT(GLsizei n, GLuint *memoryObjects) {
  MISSING(glCreateMemoryObjectsEXT);
}

void glDebugMessageCallback(GLDEBUGPROC callback, const void *userParam) {
  MISSING(glDebugMessageCallback);
}

void glDebugMessageInsert(GLenum source, GLenum type, GLuint id, GLenum severity, GLsizei length, const GLchar *buf) {
  MISSING(glDebugMessageInsert);
}

void glDeleteMemoryObjectsEXT(GLsizei n, const GLuint *memoryObjects) {
  MISSING(glDeleteMemoryObjectsEXT);
}

void glDeleteProgramPipelines(GLsizei n, const GLuint *pipelines) {
  MISSING(glDeleteProgramPipelines);
}

void glDepthRangefOES(GLclampf n, GLclampf f) {
  MISSING(glDepthRangefOES);
}

void glDepthRangeIndexed(GLuint index, GLdouble n, GLdouble f) {
  MISSING(glDepthRangeIndexed);
}

void glDepthRangeIndexedfOES(GLuint index, GLfloat n, GLfloat f) {
  MISSING(glDepthRangeIndexedfOES);
}

void glDisableClientState(GLenum cap) {
  MISSING(glDisableClientState);
}

void glDisableIndexedEXT(GLenum target, GLuint index) {
  MISSING(glDisableIndexedEXT);
}

void glDispatchCompute(GLuint num_groups_x, GLuint num_groups_y, GLuint num_groups_z) {
  MISSING(glDispatchCompute);
}

void glDispatchComputeIndirect(GLintptr indirect) {
  MISSING(glDispatchComputeIndirect);
}

void glDrawArraysIndirect(GLenum mode, const void *indirect) {
  MISSING(glDrawArraysIndirect);
}

void glDrawElementsBaseVertex(GLenum mode, GLsizei count, GLenum type, const void *indices, GLint basevertex) {
  MISSING(glDrawElementsBaseVertex);
}

void glDrawElementsIndirect(GLenum mode, GLenum type, const void *indirect) {
  MISSING(glDrawElementsIndirect);
}

void glDrawElementsInstancedBaseInstance(GLenum mode, GLsizei count, GLenum type, const void *indices, GLsizei instancecount, GLuint baseinstance) {
  MISSING(glDrawElementsInstancedBaseInstance);
}

void glDrawElementsInstancedBaseVertex(GLenum mode, GLsizei count, GLenum type, const void *indices, GLsizei instancecount, GLint basevertex) {
  MISSING(glDrawElementsInstancedBaseVertex);
}

void glDrawElementsInstancedBaseVertexBaseInstance(GLenum mode, GLsizei count, GLenum type, const void *indices, GLsizei instancecount, GLint basevertex, GLuint baseinstance) {
  MISSING(glDrawElementsInstancedBaseVertexBaseInstance);
}

void glDrawPixels(GLsizei width, GLsizei height, GLenum format, GLenum type, const GLvoid *pixels) {
  MISSING(glDrawPixels);
}

void glDrawRangeElementsBaseVertex(GLenum mode, GLuint start, GLuint end, GLsizei count, GLenum type, const void *indices, GLint basevertex) {
  MISSING(glDrawRangeElementsBaseVertex);
}

void glEGLImageTargetTexStorageEXT(GLenum target, GLeglImageOES image, const GLint* attrib_list) {
  MISSING(glEGLImageTargetTexStorageEXT);
}

void glEGLImageTargetTexture2DOES(GLenum target, GLeglImageOES image) {
  MISSING(glEGLImageTargetTexture2DOES);
}

void glEnableClientState(GLenum cap) {
  MISSING(glEnableClientState);
}

void glEnableIndexedEXT(GLenum target, GLuint index) {
  MISSING(glEnableIndexedEXT);
}

void glEndConditionalRender(void) {
  MISSING(glEndConditionalRender);
}

void glEndConditionalRenderNV(void) {
  MISSING(glEndConditionalRenderNV);
}

void glEndQueryIndexed(GLenum target, GLuint index) {
  MISSING(glEndQueryIndexed);
}

void glFramebufferParameteri(GLenum target, GLenum pname, GLint param) {
  MISSING(glFramebufferParameteri);
}

void glFramebufferTexture(GLenum target, GLenum attachment, GLuint texture, GLint level) {
  MISSING(glFramebufferTexture);
}

void glFramebufferTexture1D(GLenum target, GLenum attachment, GLenum textarget, GLuint texture, GLint level) {
  MISSING(glFramebufferTexture1D);
}

void glFramebufferTexture2DMultisampleEXT(GLenum target, GLenum attachment, GLenum textarget, GLuint texture, GLint level, GLsizei samples) {
  MISSING(glFramebufferTexture2DMultisampleEXT);
}

void glFramebufferTexture3D(GLenum target, GLenum attachment, GLenum textarget, GLuint texture, GLint level, GLint zoffset) {
  MISSING(glFramebufferTexture3D);
}

void glFramebufferTexture3DOES(GLenum target, GLenum attachment, GLenum textarget, GLuint texture, GLint level, GLint zoffset) {
  MISSING(glFramebufferTexture3DOES);
}

void glGenBuffersARB(GLsizei n, GLuint *buffers) {
  MISSING(glGenBuffersARB);
}

void glGenProgramPipelines(GLsizei n, GLuint *pipelines) {
  MISSING(glGenProgramPipelines);
}

void glGetCompressedTexImage(GLenum target, GLint lod, GLvoid *img) {
  MISSING(glGetCompressedTexImage);
}

void glGetMultisamplefv(GLenum pname, GLuint index, GLfloat *val) {
  MISSING(glGetMultisamplefv);
}

void glGetnCompressedTexImageARB(GLenum target, GLint lod, GLsizei bufSize, void *img) {
  MISSING(glGetnCompressedTexImageARB);
}

void glGetnTexImageARB(GLenum target, GLint level, GLenum format, GLenum type, GLsizei bufSize, void *img) {
  MISSING(glGetnTexImageARB);
}

void glGetProgramPipelineiv(GLuint pipeline, GLenum pname, GLint *params) {
  MISSING(glGetProgramPipelineiv);
}

void glGetQueryObjecti64v(GLuint id, GLenum pname, GLint64 *params) {
  MISSING(glGetQueryObjecti64v);
}

void glGetQueryObjectiv(GLuint id, GLenum pname, GLint *params) {
  MISSING(glGetQueryObjectiv);
}

void glGetQueryObjectui64v(GLuint id, GLenum pname, GLuint64 *params) {
  MISSING(glGetQueryObjectui64v);
}

void glGetTexImage(GLenum target, GLint level, GLenum format, GLenum type, GLvoid *pixels) {
  MISSING(glGetTexImage);
}

void glImportMemoryFdEXT(GLuint memory, GLuint64 size, GLenum handleType, GLint fd) {
  MISSING(glImportMemoryFdEXT);
}

void glLineStipple(GLint factor, GLushort pattern) {
  MISSING(glLineStipple);
}

void glLogicOp(GLenum opcode) {
  MISSING(glLogicOp);
}

void glMemoryBarrier(GLbitfield barriers) {
  MISSING(glMemoryBarrier);
}

void glMemoryObjectParameterivEXT(GLuint memoryObject, GLenum pname, const GLint *params) {
  MISSING(glMemoryObjectParameterivEXT);
}

void glMinSampleShading(GLfloat value) {
  MISSING(glMinSampleShading);
}

void glMultiDrawArraysIndirect(GLenum mode, const void *indirect, GLsizei drawcount, GLsizei stride) {
  MISSING(glMultiDrawArraysIndirect);
}

void glMultiDrawArraysIndirectCountARB(GLenum mode, const void *indirect, GLintptr drawcount, GLsizei maxdrawcount, GLsizei stride) {
  MISSING(glMultiDrawArraysIndirectCountARB);
}

void glMultiDrawElementsIndirect(GLenum mode, GLenum type, const void *indirect, GLsizei drawcount, GLsizei stride) {
  MISSING(glMultiDrawElementsIndirect);
}

void glMultiDrawElementsIndirectCountARB(GLenum mode, GLenum type, const void *indirect, GLintptr drawcount, GLsizei maxdrawcount, GLsizei stride) {
  MISSING(glMultiDrawElementsIndirectCountARB);
}

void glPatchParameterfv(GLenum pname, const GLfloat *values) {
  MISSING(glPatchParameterfv);
}

void glPatchParameteri(GLenum pname, GLint value) {
  MISSING(glPatchParameteri);
}

void glPixelTransferf(GLenum pname, GLfloat param) {
  MISSING(glPixelTransferf);
}

void glPixelZoom(GLfloat xfactor, GLfloat yfactor) {
  MISSING(glPixelZoom);
}

void glPointParameteri(GLenum pname, GLint param) {
  MISSING(glPointParameteri);
}

void glPointSize(GLfloat size) {
  MISSING(glPointSize);
}

void glPolygonMode(GLenum face, GLenum mode) {
  MISSING(glPolygonMode);
}

void glPolygonStipple(const GLubyte *mask) {
  MISSING(glPolygonStipple);
}

void glPrimitiveRestartIndex(GLuint index) {
  MISSING(glPrimitiveRestartIndex);
}

void glPrimitiveRestartIndexNV(GLuint index) {
  MISSING(glPrimitiveRestartIndexNV);
}

void glProvokingVertexEXT(GLenum mode) {
  MISSING(glProvokingVertexEXT);
}

void glQueryCounter(GLuint id, GLenum target) {
  MISSING(glQueryCounter);
}

void glReadnPixels(GLint x, GLint y, GLsizei width, GLsizei height, GLenum format, GLenum type, GLsizei bufSize, void *data) {
  MISSING(glReadnPixels);
}

void glReadnPixelsARB(GLint x, GLint y, GLsizei width, GLsizei height, GLenum format, GLenum type, GLsizei bufSize, void *data) {
  MISSING(glReadnPixelsARB);
}

void glRenderbufferStorageMultisampleEXT(GLenum target, GLsizei samples, GLenum internalformat, GLsizei width, GLsizei height) {
  MISSING(glRenderbufferStorageMultisampleEXT);
}

void glSampleMaski(GLuint maskNumber, GLbitfield mask) {
  MISSING(glSampleMaski);
}

void glSamplerParameterIuiv(GLuint sampler, GLenum pname, const GLuint *param) {
  MISSING(glSamplerParameterIuiv);
}

void glScissorIndexed(GLuint index, GLint left, GLint bottom, GLsizei width, GLsizei height) {
  MISSING(glScissorIndexed);
}

void glShadeModel(GLenum mode) {
  MISSING(glShadeModel);
}

void glTexBuffer(GLenum target, GLenum internalformat, GLuint buffer) {
  MISSING(glTexBuffer);
}

void glTexBufferRange(GLenum target, GLenum internalformat, GLuint buffer, GLintptr offset, GLsizeiptr size) {
  MISSING(glTexBufferRange);
}

void glTexImage1D(GLenum target, GLint level, GLint internalFormat, GLsizei width, GLint border, GLenum format, GLenum type, const GLvoid *pixels) {
  MISSING(glTexImage1D);
}

void glTexImage2DMultisample(GLenum target, GLsizei samples, GLenum internalformat, GLsizei width, GLsizei height, GLboolean fixedsamplelocations) {
  MISSING(glTexImage2DMultisample);
}

void glTexImage3DMultisample(GLenum target, GLsizei samples, GLenum internalformat, GLsizei width, GLsizei height, GLsizei depth, GLboolean fixedsamplelocations) {
  MISSING(glTexImage3DMultisample);
}

void glTexParameterIuiv(GLenum target, GLenum pname, const GLuint *params) {
  MISSING(glTexParameterIuiv);
}

void glTexStorage1D(GLenum target, GLsizei levels, GLenum internalformat, GLsizei width) {
  MISSING(glTexStorage1D);
}

void glTexStorage2DMultisample(GLenum target, GLsizei samples, GLenum internalformat, GLsizei width, GLsizei height, GLboolean fixedsamplelocations) {
  MISSING(glTexStorage2DMultisample);
}

void glTexStorage3DMultisample(GLenum target, GLsizei samples, GLenum internalformat, GLsizei width, GLsizei height, GLsizei depth, GLboolean fixedsamplelocations) {
  MISSING(glTexStorage3DMultisample);
}

void glTexStorageMem2DEXT(GLenum target, GLsizei levels, GLenum internalFormat, GLsizei width, GLsizei height, GLuint memory, GLuint64 offset) {
  MISSING(glTexStorageMem2DEXT);
}

void glTexSubImage1D(GLenum target, GLint level, GLint xoffset, GLsizei width, GLenum format, GLenum type, const GLvoid *pixels) {
  MISSING(glTexSubImage1D);
}

void glTextureBarrier(void) {
  MISSING(glTextureBarrier);
}

void glTextureView(GLuint texture, GLenum target, GLuint origtexture, GLenum internalformat, GLuint minlevel, GLuint numlevels, GLuint minlayer, GLuint numlayers) {
  MISSING(glTextureView);
}

void glUseProgramStages(GLuint pipeline, GLbitfield stages, GLuint program) {
  MISSING(glUseProgramStages);
}

void glValidateProgramPipeline(GLuint pipeline) {
  MISSING(glValidateProgramPipeline);
}

void glVertexAttribBinding(GLuint attribindex, GLuint bindingindex) {
  MISSING(glVertexAttribBinding);
}

void glVertexAttribFormat(GLuint attribindex, GLint size, GLenum type, GLboolean normalized, GLuint relativeoffset) {
  MISSING(glVertexAttribFormat);
}

void glVertexAttribIFormat(GLuint attribindex, GLint size, GLenum type, GLuint relativeoffset) {
  MISSING(glVertexAttribIFormat);
}

void glVertexBindingDivisor(GLuint bindingindex, GLuint divisor) {
  MISSING(glVertexBindingDivisor);
}

void glViewportIndexedf(GLuint index, GLfloat x, GLfloat y, GLfloat w, GLfloat h) {
  MISSING(glViewportIndexedf);
}

void glWindowPos2i(GLint x, GLint y) {
  MISSING(glWindowPos2i);
}

/* The renderer runs on one thread and is not asked for its sync thread: mesa's mutexes and condition variables have
 * nothing to guard or wait for (Emscripten's libc for wasm workers has no pthreads), and a thread cannot start. */
int pthread_mutex_init(pthread_mutex_t *m, const pthread_mutexattr_t *a) { return 0; }
int pthread_mutex_destroy(pthread_mutex_t *m) { return 0; }
int pthread_mutex_lock(pthread_mutex_t *m) { return 0; }
int pthread_mutex_unlock(pthread_mutex_t *m) { return 0; }
int pthread_cond_init(pthread_cond_t *c, const pthread_condattr_t *a) { return 0; }
int pthread_cond_destroy(pthread_cond_t *c) { return 0; }
int pthread_cond_signal(pthread_cond_t *c) { return 0; }
int pthread_cond_wait(pthread_cond_t *c, pthread_mutex_t *m) { return 0; }
int pthread_cond_timedwait(pthread_cond_t *c, pthread_mutex_t *m, const struct timespec *t) { return ETIMEDOUT; }
int pthread_create(pthread_t *t, const pthread_attr_t *a, void *(*f)(void *), void *arg) { return EAGAIN; }
int pthread_join(pthread_t t, void **r) { return ESRCH; }
pthread_t pthread_self(void) { return (pthread_t)0; }
int pthread_setname_np(pthread_t t, const char *name) { return 0; }
