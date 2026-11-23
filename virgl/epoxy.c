/* What virglrenderer asks libepoxy, answered for the one WebGL2 context: it is GLES 3.0, and its extensions are the
 * ones WebGL enabled (Emscripten names each WebGL extension with a GL_ prefix). */
#include <stdlib.h>
#include <string.h>

#define TM_EPOXY_REAL_MAP 1
#include <epoxy/gl.h>

bool epoxy_is_desktop_gl(void) {
  return false;
}

int epoxy_gl_version(void) {
  return 30;
}

bool epoxy_has_gl_extension(const char *extension) {
  GLint n = 0;
  glGetIntegerv(GL_NUM_EXTENSIONS, &n);
  for (GLint i = 0; i < n; i++) {
    const char *name = (const char *)glGetStringi(GL_EXTENSIONS, (GLuint)i);
    if (name != NULL && strcmp(name, extension) == 0) return true;
  }
  return false;
}

/* Buffer maps. Emscripten's glMapBufferRange gives a copy to write, uploaded at unmap; it refuses MAP_READ and
 * MAP_UNSYNCHRONIZED. An unsynchronized write map is the same copy (the upload happens at unmap, in order with the
 * rest), so the flag is dropped. A read map is ours: the buffer's bytes read into a copy (glGetBufferSubData, WebGL2's
 * getBufferSubData), uploaded back at unmap if it was for writing too. One map per buffer, as in GL. */
#define READ_MAPS 16
static struct {
  GLuint buffer;
  GLenum target;
  GLintptr offset;
  GLsizeiptr length;
  GLbitfield access;
  void *copy;
} read_maps[READ_MAPS];

static GLuint bound(GLenum target) {
  GLenum binding;
  switch (target) {
  case GL_ARRAY_BUFFER: binding = GL_ARRAY_BUFFER_BINDING; break;
  case GL_ELEMENT_ARRAY_BUFFER: binding = GL_ELEMENT_ARRAY_BUFFER_BINDING; break;
  case GL_COPY_READ_BUFFER: binding = GL_COPY_READ_BUFFER_BINDING; break;
  case GL_COPY_WRITE_BUFFER: binding = GL_COPY_WRITE_BUFFER_BINDING; break;
  case GL_PIXEL_PACK_BUFFER: binding = GL_PIXEL_PACK_BUFFER_BINDING; break;
  case GL_PIXEL_UNPACK_BUFFER: binding = GL_PIXEL_UNPACK_BUFFER_BINDING; break;
  case GL_TRANSFORM_FEEDBACK_BUFFER: binding = GL_TRANSFORM_FEEDBACK_BUFFER_BINDING; break;
  case GL_UNIFORM_BUFFER: binding = GL_UNIFORM_BUFFER_BINDING; break;
  default: return 0;
  }
  GLint id = 0;
  glGetIntegerv(binding, &id);
  return (GLuint)id;
}

void *tm_map_buffer_range(GLenum target, GLintptr offset, GLsizeiptr length, GLbitfield access) {
  if ((access & GL_MAP_READ_BIT) == 0) return glMapBufferRange(target, offset, length, access & ~GL_MAP_UNSYNCHRONIZED_BIT);
  GLuint buffer = bound(target);
  if (buffer == 0 || length <= 0) return NULL;
  for (int k = 0; k < READ_MAPS; k++) {
    if (read_maps[k].buffer != 0) continue;
    void *copy = malloc((size_t)length);
    if (copy == NULL) return NULL;
    glGetBufferSubData(target, offset, length, copy);
    read_maps[k].buffer = buffer;
    read_maps[k].target = target;
    read_maps[k].offset = offset;
    read_maps[k].length = length;
    read_maps[k].access = access;
    read_maps[k].copy = copy;
    return copy;
  }
  return NULL;
}

GLboolean tm_unmap_buffer(GLenum target) {
  GLuint buffer = bound(target);
  for (int k = 0; k < READ_MAPS; k++) {
    if (read_maps[k].buffer != buffer || buffer == 0) continue;
    if (read_maps[k].access & GL_MAP_WRITE_BIT)
      glBufferSubData(target, read_maps[k].offset, read_maps[k].length, read_maps[k].copy);
    free(read_maps[k].copy);
    read_maps[k].buffer = 0;
    return GL_TRUE;
  }
  return glUnmapBuffer(target);
}

static bool ask_errors;

void tm_ask_errors(bool ask) {
  ask_errors = ask;
}

GLenum tm_get_error(void) {
  return ask_errors ? glGetError() : GL_NO_ERROR;
}

