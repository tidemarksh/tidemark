//! Buffer maps. Emscripten's glMapBufferRange gives a copy to write, uploaded at unmap; it refuses MAP_READ and
//! MAP_UNSYNCHRONIZED. An unsynchronized write map is the same copy (the upload happens at unmap, in order with the
//! rest), so the flag is dropped. A read map is ours: the buffer's bytes read into a copy (WebGL2's
//! getBufferSubData), uploaded back at unmap if it was for writing too. One map per buffer, as in GL.

extern crate alloc;

use alloc::vec::Vec;
use core::ffi::c_void;

use tm_emscripten_sys::*;

use super::contexts;
use tm_gpu_rt::Global;

unsafe extern "C" {
    /// Emscripten's WebGL2 getBufferSubData (desktop GL's prototype: GLES 3.0 has none)
    fn glGetBufferSubData(target: GLenum, offset: GLintptr, size: GLsizeiptr, data: *mut c_void);
}

/// A read map: its buffer, where it was bound, its range and access, and the copy given out.
struct ReadMap {
    buffer: GLuint,
    offset: GLintptr,
    length: GLsizeiptr,
    access: GLbitfield,
    copy: Vec<u8>,
}

/// The read maps open (few at a time: virglrenderer maps to read back and unmaps at once).
static READ_MAPS: Global<Vec<ReadMap>> = Global::new(Vec::new());

#[unsafe(no_mangle)]
pub extern "C" fn tm_map_buffer_range(
    target: GLenum,
    offset: GLintptr,
    length: GLsizeiptr,
    access: GLbitfield,
) -> *mut c_void {
    if access & GL_MAP_READ_BIT == 0 {
        return unsafe {
            glMapBufferRange(target, offset, length, access & !GL_MAP_UNSYNCHRONIZED_BIT)
        };
    }
    // (the buffer as the contexts recorded it: reading it back from WebGL costs a query)
    let buffer = contexts::buffer_bound(target);
    if buffer == 0 || length <= 0 {
        return core::ptr::null_mut();
    }
    let mut copy = alloc::vec![0u8; length as usize];
    unsafe { glGetBufferSubData(target, offset, length, copy.as_mut_ptr() as *mut c_void) };
    let at = copy.as_mut_ptr() as *mut c_void;
    READ_MAPS.with(|maps| {
        maps.push(ReadMap {
            buffer,
            offset,
            length,
            access,
            copy,
        })
    });
    at
}

#[unsafe(no_mangle)]
pub extern "C" fn tm_unmap_buffer(target: GLenum) -> GLboolean {
    let buffer = contexts::buffer_bound(target);
    let map = READ_MAPS.with(|maps| {
        let k = maps
            .iter()
            .position(|m| m.buffer == buffer && buffer != 0)?;
        Some(maps.swap_remove(k))
    });
    match map {
        Some(m) => {
            if m.access & GL_MAP_WRITE_BIT != 0 {
                unsafe {
                    glBufferSubData(target, m.offset, m.length, m.copy.as_ptr() as *const c_void)
                };
            }
            GL_TRUE as GLboolean
        }
        None => unsafe { glUnmapBuffer(target) },
    }
}
