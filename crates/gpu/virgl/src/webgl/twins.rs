//! Index twins. WebGL fixes a buffer's kind at its first bind: an element array (index) buffer, or one of the others;
//! it is never bound as the other kind (GL has no such rule). The guest's Mesa streams vertices and indices through
//! one buffer (its upload buffer), and virglrenderer binds that resource as both. So a buffer bound as the kind it is
//! not gets a twin: another WebGL buffer of that kind, bound in its place there, holding the same bytes.
//!
//! The bytes come from a copy kept here once a buffer has a twin (read back from WebGL once, when the twin is made):
//! every write through the wrappers (`glBufferData`, `glBufferSubData`, `glCopyBufferSubData`'s destination, a write
//! map's unmap) goes to the copy too, and the range the other one of the pair lacks is sent to it when it is next
//! bound. Buffers that never meet both kinds cost a lookup at each bind.
//!
//! Which buffer is bound at the element array target is kept here (it is the vertex array object's state, which the
//! contexts do not record): the bytes written there are that buffer's.

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_void;

use tm_emscripten_sys::*;
use tm_gpu_rt::Global;

use super::contexts;

unsafe extern "C" {
    /// Emscripten's WebGL2 getBufferSubData (desktop GL's prototype: GLES 3.0 has none)
    fn glGetBufferSubData(target: GLenum, offset: GLintptr, size: GLsizeiptr, data: *mut c_void);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Element,
    Other,
}

fn kind(target: GLenum) -> Kind {
    if target == GL_ELEMENT_ARRAY_BUFFER {
        Kind::Element
    } else {
        Kind::Other
    }
}

/// A byte range a buffer of the pair lacks.
type Range = Option<(usize, usize)>;

fn widen(r: Range, start: usize, end: usize) -> Range {
    Some(r.map_or((start, end), |(a, b)| (a.min(start), b.max(end))))
}

struct Twin {
    id: GLuint,
    /// the buffer's bytes
    copy: Vec<u8>,
    /// what the buffer itself and its twin lack of the copy, and their sizes in WebGL
    lacks: [Range; 2],
    sizes: [usize; 2],
}

struct Buffer {
    /// its kind in WebGL (its first bind's)
    kind: Kind,
    /// its size, as last given by glBufferData (0: not known)
    size: usize,
    twin: Option<Twin>,
}

struct Twins {
    buffers: BTreeMap<GLuint, Buffer>,
    /// twin → its buffer
    of: BTreeMap<GLuint, GLuint>,
    /// the buffer bound at the element array target, and each vertex array object's
    element: GLuint,
    elements: BTreeMap<GLuint, GLuint>,
    vertex_array: GLuint,
}

static TWINS: Global<Twins> = Global::new(Twins {
    buffers: BTreeMap::new(),
    of: BTreeMap::new(),
    element: 0,
    elements: BTreeMap::new(),
    vertex_array: 0,
});

/// The buffer bound at `target`, as the renderer sees it.
fn bound(t: &Twins, target: GLenum) -> GLuint {
    if target == GL_ELEMENT_ARRAY_BUFFER {
        t.element
    } else {
        contexts::buffer_bound(target)
    }
}

/// The buffer's bytes as WebGL has them (`id` is of kind `k`): read once, when its twin is made.
fn read_back(id: GLuint, k: Kind, size: usize, element: GLuint) -> Vec<u8> {
    let mut bytes = vec![0u8; size];
    unsafe {
        let (target, back) = match k {
            Kind::Element => (GL_ELEMENT_ARRAY_BUFFER, element),
            Kind::Other => (
                GL_COPY_READ_BUFFER,
                contexts::buffer_bound(GL_COPY_READ_BUFFER),
            ),
        };
        glBindBuffer(target, id);
        if size > 0 {
            glGetBufferSubData(
                target,
                0,
                size as GLsizeiptr,
                bytes.as_mut_ptr() as *mut c_void,
            );
        }
        // (what was bound there, as WebGL has it)
        glBindBuffer(target, webgl(target, back));
    }
    bytes
}

/// The size WebGL has for the buffer bound at `target`.
fn size_bound(target: GLenum) -> usize {
    let mut n: GLint = 0;
    unsafe { glGetBufferParameteriv(target, GL_BUFFER_SIZE, &mut n) };
    n.max(0) as usize
}

/// The WebGL buffer to bind at `target` for buffer `id` (it, or its twin: made now if it is needed and has none).
pub fn webgl(target: GLenum, id: GLuint) -> GLuint {
    if id == 0 {
        return 0;
    }
    let want = kind(target);
    let made = TWINS.with(|t| {
        let b = t.buffers.entry(id).or_insert(Buffer {
            kind: want,
            size: 0,
            twin: None,
        });
        if b.kind == want {
            return Ok(id);
        }
        match &b.twin {
            Some(tw) => Ok(tw.id),
            None => Err((b.kind, b.size, t.element)),
        }
    });
    let (k, size, element) = match made {
        Ok(w) => return w,
        Err(e) => e,
    };
    // the twin: the buffer's bytes read back, and given to a new buffer of the wanted kind
    let size = if size > 0 {
        size
    } else {
        unsafe {
            let (target, back) = match k {
                Kind::Element => (GL_ELEMENT_ARRAY_BUFFER, element),
                Kind::Other => (
                    GL_COPY_READ_BUFFER,
                    contexts::buffer_bound(GL_COPY_READ_BUFFER),
                ),
            };
            glBindBuffer(target, id);
            let n = size_bound(target);
            glBindBuffer(target, webgl(target, back));
            n
        }
    };
    let copy = read_back(id, k, size, element);
    let mut twin: GLuint = 0;
    unsafe { glGenBuffers(1, &mut twin) };
    TWINS.with(|t| {
        t.of.insert(twin, id);
        let b = t.buffers.get_mut(&id).unwrap();
        b.size = size;
        // (the twin has nothing yet: all of it is sent when it is bound)
        b.twin = Some(Twin {
            id: twin,
            lacks: [None, widen(None, 0, size)],
            sizes: [size, 0],
            copy,
        });
    });
    twin
}

/// `w` (buffer `id`, or its twin) was bound at `target`: send it what it lacks.
pub fn bound_now(target: GLenum, id: GLuint, w: GLuint) {
    if id == 0 {
        return;
    }
    TWINS.with(|t| {
        if target == GL_ELEMENT_ARRAY_BUFFER {
            t.element = id;
            let v = t.vertex_array;
            t.elements.insert(v, id);
        }
        let Some(tw) = t.buffers.get_mut(&id).and_then(|b| b.twin.as_mut()) else {
            return;
        };
        let k = usize::from(w != id);
        let Some((start, end)) = tw.lacks[k].take() else {
            return;
        };
        unsafe {
            if tw.sizes[k] != tw.copy.len() {
                glBufferData(
                    target,
                    tw.copy.len() as GLsizeiptr,
                    tw.copy.as_ptr() as *const c_void,
                    GL_DYNAMIC_DRAW,
                );
                tw.sizes[k] = tw.copy.len();
            } else if end > start {
                let end = end.min(tw.copy.len());
                glBufferSubData(
                    target,
                    start as GLintptr,
                    (end - start) as GLsizeiptr,
                    tw.copy.as_ptr().add(start) as *const c_void,
                );
            }
        }
    });
}

/// Bytes written to the buffer bound at `target` (`None`: written by WebGL itself, read back if it has a twin) at
/// `offset`; `size`: the buffer's new size, if it was given storage anew.
fn written(
    target: GLenum,
    offset: usize,
    len: usize,
    data: Option<*const u8>,
    size: Option<usize>,
) {
    TWINS.with(|t| {
        let id = bound(t, target);
        let Some(b) = t.buffers.get_mut(&id) else {
            return;
        };
        if let Some(n) = size {
            b.size = n;
        }
        let k = usize::from(b.kind != kind(target));
        let Some(tw) = b.twin.as_mut() else {
            return;
        };
        if let Some(n) = size {
            tw.copy.resize(n, 0);
            tw.sizes[k] = n;
        }
        let end = (offset + len).min(tw.copy.len());
        if end <= offset {
            return;
        }
        match data {
            Some(p) => unsafe {
                core::ptr::copy_nonoverlapping(p, tw.copy.as_mut_ptr().add(offset), end - offset)
            },
            None => unsafe {
                glGetBufferSubData(
                    target,
                    offset as GLintptr,
                    (end - offset) as GLsizeiptr,
                    tw.copy.as_mut_ptr().add(offset) as *mut c_void,
                )
            },
        }
        tw.lacks[1 - k] = widen(tw.lacks[1 - k], offset, end);
    });
}

/// A vertex array object was bound (by the renderer, or at a switch): its element array buffer is bound with it.
pub fn vertex_array(v: GLuint) {
    TWINS.with(|t| {
        t.vertex_array = v;
        t.element = t.elements.get(&v).copied().unwrap_or(0);
    });
}

/// Vertex array objects deleted.
pub fn vertex_arrays_deleted(list: impl Iterator<Item = GLuint>) {
    TWINS.with(|t| {
        for v in list {
            t.elements.remove(&v);
        }
    });
}

/// Buffers deleted: their twins with them.
pub fn deleted(list: impl Iterator<Item = GLuint>) {
    let twins: Vec<GLuint> = TWINS.with(|t| {
        let mut out = Vec::new();
        for id in list {
            if let Some(tw) = t.buffers.remove(&id).and_then(|b| b.twin) {
                t.of.remove(&tw.id);
                out.push(tw.id);
            }
            if t.element == id {
                t.element = 0;
            }
            t.elements.retain(|_, e| *e != id);
        }
        out
    });
    if !twins.is_empty() {
        unsafe { glDeleteBuffers(twins.len() as GLsizei, twins.as_ptr()) };
    }
}

/// The buffer a WebGL buffer stands for (itself, unless it is a twin).
pub fn standing_for(w: GLuint) -> GLuint {
    TWINS.with(|t| t.of.get(&w).copied().unwrap_or(w))
}

/// A write map's bytes, at its unmap (before WebGL takes them).
pub fn unmapping(target: GLenum, offset: usize, bytes: &[u8]) {
    written(target, offset, bytes.len(), Some(bytes.as_ptr()), None);
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_glBufferData(
    target: GLenum,
    size: GLsizeiptr,
    data: *const c_void,
    usage: GLenum,
) {
    unsafe { glBufferData(target, size, data, usage) };
    let n = size.max(0) as usize;
    if data.is_null() {
        // (new storage of zeros)
        let zeros = vec![0u8; n];
        written(target, 0, n, Some(zeros.as_ptr()), Some(n));
    } else {
        written(target, 0, n, Some(data as *const u8), Some(n));
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_glBufferSubData(
    target: GLenum,
    offset: GLintptr,
    size: GLsizeiptr,
    data: *const c_void,
) {
    unsafe { glBufferSubData(target, offset, size, data) };
    written(
        target,
        offset.max(0) as usize,
        size.max(0) as usize,
        Some(data as *const u8),
        None,
    );
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_glCopyBufferSubData(
    read: GLenum,
    write: GLenum,
    read_offset: GLintptr,
    write_offset: GLintptr,
    size: GLsizeiptr,
) {
    unsafe { glCopyBufferSubData(read, write, read_offset, write_offset, size) };
    written(
        write,
        write_offset.max(0) as usize,
        size.max(0) as usize,
        None,
        None,
    );
}
