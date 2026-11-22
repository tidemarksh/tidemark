/* What virglrenderer asks libepoxy, answered for the one WebGL2 context: it is GLES 3.0, and its extensions are the
 * ones WebGL enabled (Emscripten names each WebGL extension with a GL_ prefix). */
#include <string.h>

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
