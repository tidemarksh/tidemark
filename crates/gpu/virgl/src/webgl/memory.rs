//! GL's memory objects (`GL_EXT_memory_object`, `GL_EXT_memory_object_fd`), which WebGL2 lacks, for the one use
//! virglrenderer makes of them without EGL: a texture whose storage is an imported dma-buf (`shared`: a Vulkan blob
//! where the Vulkan renderer keeps it, in the VM's memory, which is this module's too). Here the texture is an
//! ordinary one, and its pixels are sent from that memory when it is bound and has not been sent since the command
//! stream being run began (`frame`): its rows as the Vulkan driver lays out a linear image's (256-byte multiples
//! apart), in the formats a swapchain's images have (four or eight bytes a pixel). WebGL reads them where they are
//! (`tm_gpu_virgl_upload_shared`, `library.js`).

extern crate alloc;

use alloc::collections::BTreeMap;
use core::sync::atomic::{AtomicBool, Ordering};

use tm_emscripten_sys::*;
use tm_gpu_rt::{Global, log};

use super::contexts;
use crate::shared;

unsafe extern "C" {
    /// (library.js) the bound `target`'s level 0 from `width`×`height` pixels of `format` and `ty` at `addr` (low and
    /// high halves) in the guest's memory, `bytes` long, rows as GL_UNPACK_ROW_LENGTH says
    fn tm_gpu_virgl_upload_shared(
        target: GLenum,
        addr_lo: u32,
        addr_hi: u32,
        width: i32,
        height: i32,
        bytes: u32,
        format: GLenum,
        ty: GLenum,
    );
}

/// (`GL_EXT_memory_object_fd`'s `GL_TEXTURE_TILING_EXT`)
pub const TEXTURE_TILING: GLenum = 0x9580;

/// A pixel as GL is given it: bytes, format, type.
type Pixel = (u32, GLenum, GLenum);

struct Texture {
    addr: u64,
    pitch: u32,
    width: i32,
    height: i32,
    pixel: Pixel,
    sent: u64,
}

/// The pixels of a texture of `internal` format, as a swapchain's image has them.
fn pixel(internal: GLenum) -> Option<Pixel> {
    Some(match internal {
        GL_RGBA8 | GL_SRGB8_ALPHA8 => (4, GL_RGBA, GL_UNSIGNED_BYTE),
        GL_RGB10_A2 => (4, GL_RGBA, GL_UNSIGNED_INT_2_10_10_10_REV),
        GL_RGBA16F => (8, GL_RGBA, GL_HALF_FLOAT),
        _ => return None,
    })
}

struct Objects {
    next: GLuint,
    /// memory object → (address, size), in the VM's memory
    memory: BTreeMap<GLuint, (u64, u64)>,
    /// texture → where its pixels are
    textures: BTreeMap<GLuint, Texture>,
    /// the command streams run so far
    frame: u64,
}

static OBJECTS: Global<Objects> = Global::new(Objects {
    next: 1,
    memory: BTreeMap::new(),
    textures: BTreeMap::new(),
    frame: 1,
});

/// A command stream is to run: shared textures bound in it are sent again (once).
pub fn next_frame() {
    OBJECTS.with(|o| o.frame += 1);
}

/// `texture` was bound at `target`: send its pixels if it is a shared one not sent in this frame.
pub fn bound(target: GLenum, texture: GLuint) {
    let due = OBJECTS.with(|o| {
        let frame = o.frame;
        let t = o.textures.get_mut(&texture)?;
        if t.sent == frame {
            return None;
        }
        t.sent = frame;
        Some((t.addr, t.pitch, t.width, t.height, t.pixel))
    });
    let Some((addr, pitch, width, height, (size, format, ty))) = due else {
        return;
    };
    // (the unpack state as the copy wants it, then as it was: the contexts' record does not change)
    let (buffer, alignment, row_length, skip_rows, skip_pixels) = contexts::unpack();
    let bytes = pitch * (height.max(1) as u32 - 1) + size * width as u32;
    unsafe {
        glBindBuffer(GL_PIXEL_UNPACK_BUFFER, 0);
        glPixelStorei(GL_UNPACK_ALIGNMENT, 4);
        glPixelStorei(GL_UNPACK_ROW_LENGTH, (pitch / size) as GLint);
        glPixelStorei(GL_UNPACK_SKIP_ROWS, 0);
        glPixelStorei(GL_UNPACK_SKIP_PIXELS, 0);
        tm_gpu_virgl_upload_shared(
            target,
            addr as u32,
            (addr >> 32) as u32,
            width,
            height,
            bytes,
            format,
            ty,
        );
        glPixelStorei(GL_UNPACK_ALIGNMENT, alignment);
        glPixelStorei(GL_UNPACK_ROW_LENGTH, row_length);
        glPixelStorei(GL_UNPACK_SKIP_ROWS, skip_rows);
        glPixelStorei(GL_UNPACK_SKIP_PIXELS, skip_pixels);
        glBindBuffer(GL_PIXEL_UNPACK_BUFFER, buffer as GLuint);
    }
}

/// Textures deleted: no longer shared.
pub fn deleted(textures: impl Iterator<Item = GLuint>) {
    OBJECTS.with(|o| {
        for t in textures {
            o.textures.remove(&t);
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn glCreateMemoryObjectsEXT(n: GLsizei, out: *mut GLuint) {
    OBJECTS.with(|o| {
        for k in 0..n.max(0) as usize {
            unsafe { *out.add(k) = o.next };
            o.next += 1;
        }
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn glDeleteMemoryObjectsEXT(n: GLsizei, list: *const GLuint) {
    OBJECTS.with(|o| {
        for k in 0..n.max(0) as usize {
            o.memory.remove(unsafe { &*list.add(k) });
        }
    });
}

/// (dedicated or not: the same here)
#[unsafe(no_mangle)]
pub extern "C" fn glMemoryObjectParameterivEXT(
    _object: GLuint,
    _pname: GLenum,
    _params: *const GLint,
) {
}

/// The memory object names the descriptor's place (the descriptor is GL's now: closed).
#[unsafe(no_mangle)]
pub extern "C" fn glImportMemoryFdEXT(object: GLuint, size: u64, _handle_type: GLenum, fd: GLint) {
    match shared::place(fd) {
        Some((addr, _)) => OBJECTS.with(|o| {
            o.memory.insert(object, (addr, size));
        }),
        None => log(
            "virgl: GL imported memory from a descriptor that is not a shared blob's",
            true,
        ),
    }
    shared::close(fd);
}

static SAID_FORMAT: AtomicBool = AtomicBool::new(false);

/// The bound texture's storage, and where its pixels come from.
#[unsafe(no_mangle)]
pub extern "C" fn glTexStorageMem2DEXT(
    target: GLenum,
    levels: GLsizei,
    internal: GLenum,
    width: GLsizei,
    height: GLsizei,
    object: GLuint,
    offset: u64,
) {
    unsafe { glTexStorage2D(target, levels, internal, width, height) };
    let Some(px) = pixel(internal) else {
        if !SAID_FORMAT.swap(true, Ordering::Relaxed) {
            log(
                &alloc::format!(
                    "virgl: a shared image of GL format {internal:#x} is not shown (not a swapchain's format)"
                ),
                true,
            );
        }
        return;
    };
    let texture = contexts::bound_texture(target);
    OBJECTS.with(|o| {
        let Some(&(addr, _)) = o.memory.get(&object) else {
            return;
        };
        let pitch = (px.0 * width as u32).next_multiple_of(256);
        o.textures.insert(
            texture,
            Texture {
                addr: addr + offset,
                pitch,
                width,
                height,
                pixel: px,
                sent: 0,
            },
        );
    });
}
