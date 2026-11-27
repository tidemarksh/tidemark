//! Command buffers: what is recorded (an `Op` list, WebGPU's objects made as it is recorded) and replayed into WebGPU
//! at each submission (`submit`). Also what a submission must do around it: the host visible buffers to send to the
//! GPU first, and what to read back after.

extern crate alloc;

use alloc::vec::Vec;

use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::buffer::Buffer;
use super::image::Image;
use super::instance::{zalloc, zfree};

/// A render pass's attachments (begun by `Op::Pass`, ended by `Op::EndPass`).
pub struct Pass {
    pub colors: Vec<WGPURenderPassColorAttachment>,
    pub depth: Option<WGPURenderPassDepthStencilAttachment>,
}

pub enum Op {
    Pass(Pass),
    EndPass,
    CopyBuffer {
        src: WGPUBuffer,
        src_offset: u64,
        dst: WGPUBuffer,
        dst_offset: u64,
        size: u64,
    },
    ClearBuffer {
        dst: WGPUBuffer,
        offset: u64,
        size: u64,
    },
    CopyBufferToTexture {
        src: WGPUTexelCopyBufferInfo,
        dst: WGPUTexelCopyTextureInfo,
        size: WGPUExtent3D,
    },
    CopyTextureToBuffer {
        src: WGPUTexelCopyTextureInfo,
        dst: WGPUTexelCopyBufferInfo,
        size: WGPUExtent3D,
    },
    CopyTexture {
        src: WGPUTexelCopyTextureInfo,
        dst: WGPUTexelCopyTextureInfo,
        size: WGPUExtent3D,
    },
    /// on the queue, between the encoders before and after (WebGPU's queue keeps the order): texels from host visible
    /// memory, at `data` in the guest's memory
    WriteTexture {
        data: u64,
        len: usize,
        layout: WGPUTexelCopyBufferLayout,
        dst: WGPUTexelCopyTextureInfo,
        size: WGPUExtent3D,
    },
    /// on the queue, as above: bytes kept with the command
    WriteBuffer {
        dst: WGPUBuffer,
        offset: u64,
        data: Vec<u8>,
    },
    // in a render pass
    SetPipeline(WGPURenderPipeline),
    SetBindGroup {
        index: u32,
        group: WGPUBindGroup,
        offsets: Vec<u32>,
    },
    SetVertexBuffer {
        slot: u32,
        buffer: WGPUBuffer,
        offset: u64,
        size: u64,
    },
    SetIndexBuffer {
        buffer: WGPUBuffer,
        format: WGPUIndexFormat,
        offset: u64,
        size: u64,
    },
    /// x, y, width, height, min and max depth
    SetViewport([f32; 6]),
    /// x, y, width, height
    SetScissor([u32; 4]),
    SetBlendConstant(WGPUColor),
    SetStencilReference(u32),
    Draw {
        vertices: u32,
        instances: u32,
        first_vertex: u32,
        first_instance: u32,
    },
    DrawIndexed {
        indices: u32,
        instances: u32,
        first_index: u32,
        base_vertex: i32,
        first_instance: u32,
    },
    DrawIndirect {
        buffer: WGPUBuffer,
        offset: u64,
        indexed: bool,
    },
}

#[derive(Clone, Copy)]
/// After a submission, bytes the GPU wrote copied into host visible memory: `size` bytes of `src` at `offset`, as
/// `rows` rows of `row` bytes `src_pitch` apart (one row: all of it), to `dst` in the guest's memory, rows `dst_pitch`
/// apart.
pub struct Readback {
    pub src: WGPUBuffer,
    pub offset: u64,
    pub size: u64,
    pub dst: u64,
    pub row: u64,
    pub rows: u64,
    pub src_pitch: u64,
    pub dst_pitch: u64,
    /// the count of read backs still to come of the buffer or image these bytes are of (its bytes in memory are older
    /// than the GPU's until they come back), if any
    pub pending: *mut u32,
}

#[derive(Default)]
pub struct Recording {
    pub ops: Vec<Op>,
    /// host visible buffers the commands read (sent to the GPU before them)
    pub uploads: Vec<*mut Buffer>,
    pub readbacks: Vec<Readback>,
    /// WebGPU objects made for the recording, released with it
    pub buffers: Vec<WGPUBuffer>,
    pub views: Vec<WGPUTextureView>,
    pub bind_groups: Vec<WGPUBindGroup>,
    /// linear images the commands read (their pixels sent to the GPU first) and write (read back after)
    pub image_reads: Vec<*mut Image>,
    pub image_writes: Vec<*mut Image>,
    pub in_pass: bool,
    /// what is bound for draws
    pub draw: super::draw::Bound,
}

impl Recording {
    /// Send `b` to the GPU before the commands, if it is in host visible memory.
    pub fn reads(&mut self, b: *mut Buffer) {
        if unsafe { (*b).place != 0 } && !self.uploads.contains(&b) {
            self.uploads.push(b);
        }
    }

    /// The GPU writes `size` bytes of `b` at `offset`: read them back after, if it is in host visible memory.
    pub fn writes(&mut self, b: *mut Buffer, offset: u64, size: u64) {
        unsafe {
            if (*b).place == 0 {
                return;
            }
            self.readbacks.push(Readback {
                src: (*b).gpu,
                offset,
                size,
                dst: (*b).place + offset,
                row: size,
                rows: 1,
                src_pitch: size,
                dst_pitch: size,
                pending: &mut (*b).pending,
            });
        }
    }

    /// The commands read `img`: if linear, send its pixels to the GPU first.
    pub fn reads_image(&mut self, img: *mut Image) {
        if unsafe { (*img).linear.as_ref() }.is_some_and(|l| l.place != 0)
            && !self.image_reads.contains(&img)
        {
            self.image_reads.push(img);
        }
    }

    /// The commands write `img`: if linear, read its pixels back after.
    pub fn writes_image(&mut self, img: *mut Image) {
        if unsafe { (*img).linear.as_ref() }.is_some_and(|l| l.place != 0)
            && !self.image_writes.contains(&img)
        {
            self.image_writes.push(img);
        }
    }

    fn release(&mut self) {
        for b in self.buffers.drain(..) {
            unsafe {
                wgpuBufferDestroy(b);
                wgpuBufferRelease(b);
            }
        }
        for v in self.views.drain(..) {
            unsafe { wgpuTextureViewRelease(v) };
        }
        for g in self.bind_groups.drain(..) {
            unsafe { wgpuBindGroupRelease(g) };
        }
        *self = Recording::default();
    }
}

#[repr(C)]
pub struct CommandBuffer {
    pub vk: vk_command_buffer,
    pub rec: Recording,
}

pub fn from(handle: VkCommandBuffer) -> *mut CommandBuffer {
    handle as *mut CommandBuffer
}

/// The recording of `handle`.
pub fn recording<'a>(handle: VkCommandBuffer) -> &'a mut Recording {
    // SAFETY: a command buffer being recorded is the recorder's alone
    unsafe { &mut (*from(handle)).rec }
}

pub static OPS: vk_command_buffer_ops = vk_command_buffer_ops {
    create: Some(create),
    reset: Some(reset),
    destroy: Some(destroy),
};

unsafe extern "C" fn create(
    pool: *mut vk_command_pool,
    level: VkCommandBufferLevel,
    out: *mut *mut vk_command_buffer,
) -> VkResult {
    unsafe {
        let cb = zalloc::<CommandBuffer>();
        core::ptr::write(&mut (*cb).rec, Recording::default());
        let r = vk_command_buffer_init(pool, &mut (*cb).vk, &OPS, level);
        if r != VkResult_VK_SUCCESS {
            zfree(cb);
            return r;
        }
        *out = &mut (*cb).vk;
        VkResult_VK_SUCCESS
    }
}

unsafe extern "C" fn reset(cmd: *mut vk_command_buffer, _flags: VkCommandBufferResetFlags) {
    unsafe {
        vk_command_buffer_reset(cmd);
        (*(cmd as *mut CommandBuffer)).rec.release();
    }
}

unsafe extern "C" fn destroy(cmd: *mut vk_command_buffer) {
    unsafe {
        let cb = cmd as *mut CommandBuffer;
        (*cb).rec.release();
        vk_command_buffer_finish(cmd);
        core::ptr::drop_in_place(&mut (*cb).rec);
        zfree(cb);
    }
}

pub unsafe extern "C" fn begin(
    handle: VkCommandBuffer,
    info: *const VkCommandBufferBeginInfo,
) -> VkResult {
    unsafe {
        let cb = from(handle);
        // (beginning again resets it)
        (*cb).rec.release();
        vk_command_buffer_begin(&mut (*cb).vk, info);
    }
    VkResult_VK_SUCCESS
}

pub unsafe extern "C" fn end(handle: VkCommandBuffer) -> VkResult {
    unsafe { vk_command_buffer_end(&mut (*from(handle)).vk) }
}

/// (WebGPU orders the uses of each resource itself)
pub unsafe extern "C" fn barrier(_handle: VkCommandBuffer, _info: *const VkDependencyInfo) {}
