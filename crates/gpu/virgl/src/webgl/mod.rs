//! virglrenderer on WebGL2: where virglrenderer's GL calls come that WebGL2 does not answer as GL does
//! (`third_party/virglrenderer/include/epoxy/gl.h` points them here). It knows WebGL2 and GLES 3.0, not the VM or the
//! ring.

pub mod contexts;
pub mod epoxy;
pub mod errors;
pub mod maps;
pub mod missing;
