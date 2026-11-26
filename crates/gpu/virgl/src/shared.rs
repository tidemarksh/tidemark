//! Vulkan blobs given to this renderer (the device's `SHARE_BLOB`): a guest's OpenGL context imported one, as a
//! compositor imports a Vulkan program's swapchain image. Its bytes stay in the Vulkan renderer's memory (another
//! module's, which the GPU worker gives this one as `Module.vulkanMemory`); here it is a resource made from a
//! descriptor naming that place, which virglrenderer imports as a dma-buf (`webgl::memory` reads it).

extern crate alloc;

use alloc::collections::BTreeMap;

use tm_gpu_rt::{Global, log};
use tm_virglrenderer_sys as v;

/// Descriptors are numbered from here (far above the C library's own).
const BASE: i32 = 0x4000_0000;

struct Table {
    next: i32,
    /// descriptor → (address in the Vulkan renderer's memory, size)
    places: BTreeMap<i32, (u32, u64)>,
}

static TABLE: Global<Table> = Global::new(Table {
    next: BASE,
    places: BTreeMap::new(),
});

fn add(addr: u32, size: u64) -> i32 {
    TABLE.with(|t| {
        let fd = t.next;
        t.next += 1;
        t.places.insert(fd, (addr, size));
        fd
    })
}

/// Where a descriptor's bytes are in the Vulkan renderer's memory, and how many.
pub fn place(fd: i32) -> Option<(u32, u64)> {
    TABLE.with(|t| t.places.get(&fd).copied())
}

/// Another descriptor for the same place.
pub fn dup(fd: i32) -> Option<i32> {
    let (addr, size) = place(fd)?;
    Some(add(addr, size))
}

/// False: not one of these.
pub fn close(fd: i32) -> bool {
    TABLE.with(|t| t.places.remove(&fd).is_some())
}

/// Make resource `id` of the Vulkan blob at `addr` of the Vulkan renderer's memory, `size` bytes.
pub fn share(id: u32, addr: u32, size: u64) {
    let fd = add(addr, size);
    let args = v::virgl_renderer_resource_import_blob_args {
        res_handle: id,
        blob_mem: v::VIRGL_RENDERER_BLOB_MEM_HOST3D,
        fd_type: v::VIRGL_RENDERER_BLOB_FD_TYPE_DMABUF,
        fd,
        size,
    };
    // (virglrenderer keeps the descriptor, and closes it with the resource)
    if unsafe { v::virgl_renderer_resource_import_blob(&args) } != 0 {
        close(fd);
        log(
            &alloc::format!("virgl: the Vulkan blob {id} could not be shared"),
            true,
        );
    }
}
