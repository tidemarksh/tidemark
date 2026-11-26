//! A submission: each command buffer's host visible buffers sent to the GPU, its commands replayed into WebGPU, what
//! the GPU wrote of host visible memory copied out to buffers WebGPU can map; then, when WebGPU says the work is done
//! and the maps are ready (callbacks on the worker's event loop), the bytes written into host visible memory and the
//! submission's syncs signaled.

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_void;

use tm_gpu_rt::log;
use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::command::{CommandBuffer, Op, Readback};
use super::webgpu;

/// A submission until the GPU is done with it.
struct Pending {
    device: *mut vk_device,
    /// callbacks still to come
    remaining: u32,
    readbacks: Vec<(WGPUBuffer, Readback)>,
    signals: Vec<(*mut vk_sync, u64)>,
}

/// Replay `cb`'s commands into WebGPU.
unsafe fn replay(cb: *mut CommandBuffer, pending: &mut Pending) {
    unsafe {
        let rec = &(*cb).rec;
        let queue = webgpu::queue();
        // the host visible buffers it reads, unless the GPU's bytes are newer (a read back still to come)
        for &b in &rec.uploads {
            if (*b).pending == 0 {
                wgpuQueueWriteBuffer(
                    queue,
                    (*b).gpu,
                    0,
                    (*b).shadow as *const c_void,
                    (*b).gpu_size as usize,
                );
            }
        }
        // the linear images it reads, likewise
        for &img in &rec.image_reads {
            let l = (*img).linear.as_ref().unwrap();
            if l.pending == 0 {
                let (w, h) = ((*img).vk.extent.width, (*img).vk.extent.height);
                let dst = WGPUTexelCopyTextureInfo {
                    texture: (*img).texture,
                    mipLevel: 0,
                    origin: WGPUOrigin3D { x: 0, y: 0, z: 0 },
                    aspect: WGPUTextureAspect_WGPUTextureAspect_All,
                };
                let layout = WGPUTexelCopyBufferLayout {
                    offset: 0,
                    bytesPerRow: l.pitch,
                    rowsPerImage: h,
                };
                let size = WGPUExtent3D {
                    width: w,
                    height: h,
                    depthOrArrayLayers: 1,
                };
                wgpuQueueWriteTexture(
                    queue,
                    &dst,
                    l.shadow as *const c_void,
                    (l.pitch * h) as usize,
                    &layout,
                    &size,
                );
            }
        }
        let mut enc = webgpu::encoder();
        let mut used = false;
        let mut pass: WGPURenderPassEncoder = core::ptr::null_mut();
        for op in &rec.ops {
            match op {
                Op::Pass(p) => {
                    let desc = WGPURenderPassDescriptor {
                        nextInChain: core::ptr::null_mut(),
                        label: webgpu::NO_LABEL,
                        colorAttachmentCount: p.colors.len(),
                        colorAttachments: p.colors.as_ptr(),
                        depthStencilAttachment: p
                            .depth
                            .as_ref()
                            .map_or(core::ptr::null(), |d| d as *const _),
                        occlusionQuerySet: core::ptr::null_mut(),
                        timestampWrites: core::ptr::null(),
                    };
                    pass = wgpuCommandEncoderBeginRenderPass(enc, &desc);
                    used = true;
                }
                Op::EndPass => {
                    wgpuRenderPassEncoderEnd(pass);
                    wgpuRenderPassEncoderRelease(pass);
                    pass = core::ptr::null_mut();
                }
                Op::CopyBuffer {
                    src,
                    src_offset,
                    dst,
                    dst_offset,
                    size,
                } => {
                    wgpuCommandEncoderCopyBufferToBuffer(
                        enc,
                        *src,
                        *src_offset,
                        *dst,
                        *dst_offset,
                        *size,
                    );
                    used = true;
                }
                Op::ClearBuffer { dst, offset, size } => {
                    wgpuCommandEncoderClearBuffer(enc, *dst, *offset, *size);
                    used = true;
                }
                Op::CopyBufferToTexture { src, dst, size } => {
                    wgpuCommandEncoderCopyBufferToTexture(enc, src, dst, size);
                    used = true;
                }
                Op::CopyTextureToBuffer { src, dst, size } => {
                    wgpuCommandEncoderCopyTextureToBuffer(enc, src, dst, size);
                    used = true;
                }
                Op::CopyTexture { src, dst, size } => {
                    wgpuCommandEncoderCopyTextureToTexture(enc, src, dst, size);
                    used = true;
                }
                Op::WriteTexture {
                    data,
                    len,
                    layout,
                    dst,
                    size,
                } => {
                    if used {
                        webgpu::submit(enc);
                        enc = webgpu::encoder();
                        used = false;
                    }
                    wgpuQueueWriteTexture(queue, dst, *data as *const c_void, *len, layout, size);
                }
                Op::SetPipeline(p) => wgpuRenderPassEncoderSetPipeline(pass, *p),
                Op::SetBindGroup {
                    index,
                    group,
                    offsets,
                } => wgpuRenderPassEncoderSetBindGroup(
                    pass,
                    *index,
                    *group,
                    offsets.len(),
                    offsets.as_ptr(),
                ),
                Op::SetVertexBuffer {
                    slot,
                    buffer,
                    offset,
                    size,
                } => wgpuRenderPassEncoderSetVertexBuffer(pass, *slot, *buffer, *offset, *size),
                Op::SetIndexBuffer {
                    buffer,
                    format,
                    offset,
                    size,
                } => wgpuRenderPassEncoderSetIndexBuffer(pass, *buffer, *format, *offset, *size),
                Op::SetViewport(v) => {
                    wgpuRenderPassEncoderSetViewport(pass, v[0], v[1], v[2], v[3], v[4], v[5])
                }
                Op::SetScissor(s) => {
                    wgpuRenderPassEncoderSetScissorRect(pass, s[0], s[1], s[2], s[3])
                }
                Op::SetBlendConstant(c) => wgpuRenderPassEncoderSetBlendConstant(pass, c),
                Op::SetStencilReference(r) => wgpuRenderPassEncoderSetStencilReference(pass, *r),
                Op::Draw {
                    vertices,
                    instances,
                    first_vertex,
                    first_instance,
                } => wgpuRenderPassEncoderDraw(
                    pass,
                    *vertices,
                    *instances,
                    *first_vertex,
                    *first_instance,
                ),
                Op::DrawIndexed {
                    indices,
                    instances,
                    first_index,
                    base_vertex,
                    first_instance,
                } => wgpuRenderPassEncoderDrawIndexed(
                    pass,
                    *indices,
                    *instances,
                    *first_index,
                    *base_vertex,
                    *first_instance,
                ),
                Op::DrawIndirect {
                    buffer,
                    offset,
                    indexed: false,
                } => wgpuRenderPassEncoderDrawIndirect(pass, *buffer, *offset),
                Op::DrawIndirect {
                    buffer,
                    offset,
                    indexed: true,
                } => wgpuRenderPassEncoderDrawIndexedIndirect(pass, *buffer, *offset),
                Op::WriteBuffer { dst, offset, data } => {
                    if used {
                        webgpu::submit(enc);
                        enc = webgpu::encoder();
                        used = false;
                    }
                    wgpuQueueWriteBuffer(
                        queue,
                        *dst,
                        *offset,
                        data.as_ptr() as *const c_void,
                        data.len(),
                    );
                }
            }
        }
        // what the GPU wrote of host visible memory, to buffers that can be mapped
        for r in &rec.readbacks {
            let size = r.size.next_multiple_of(4);
            let staging = webgpu::buffer(size, webgpu::MAP_READ | webgpu::COPY_DST);
            wgpuCommandEncoderCopyBufferToBuffer(enc, r.src, r.offset, staging, 0, size);
            if !r.pending.is_null() {
                *r.pending += 1;
            }
            pending.readbacks.push((staging, *r));
        }
        // the linear images it wrote: straight to buffers that can be mapped
        for &img in &rec.image_writes {
            let f = (*img).format;
            let (w, h) = ((*img).vk.extent.width, (*img).vk.extent.height);
            let row = (w * f.bytes) as u64;
            let src_pitch = row.next_multiple_of(256);
            let staging = webgpu::buffer(src_pitch * h as u64, webgpu::MAP_READ | webgpu::COPY_DST);
            let src = WGPUTexelCopyTextureInfo {
                texture: (*img).texture,
                mipLevel: 0,
                origin: WGPUOrigin3D { x: 0, y: 0, z: 0 },
                aspect: WGPUTextureAspect_WGPUTextureAspect_All,
            };
            let dst = WGPUTexelCopyBufferInfo {
                layout: WGPUTexelCopyBufferLayout {
                    offset: 0,
                    bytesPerRow: src_pitch as u32,
                    rowsPerImage: h,
                },
                buffer: staging,
            };
            let size = WGPUExtent3D {
                width: w,
                height: h,
                depthOrArrayLayers: 1,
            };
            wgpuCommandEncoderCopyTextureToBuffer(enc, &src, &dst, &size);
            let l = (*img).linear.as_mut().unwrap();
            l.pending += 1;
            pending.readbacks.push((
                staging,
                Readback {
                    src: staging,
                    offset: 0,
                    size: src_pitch * h as u64,
                    dst: l.shadow,
                    row,
                    rows: h as u64,
                    src_pitch,
                    dst_pitch: l.pitch as u64,
                    pending: &mut l.pending,
                },
            ));
        }
        webgpu::submit(enc);
    }
}

/// `len` bytes at `offset` (a multiple of 8) of the mapped `staging` buffer to `dst`. WebGPU gives a mapped range from
/// a multiple of 8, a multiple of 4 long, not overlapping another: the whole multiples of 8 go straight to `dst`, the
/// last bytes through a word (the mapping covers the buffer's size rounded up to 4). False: WebGPU refused.
unsafe fn read_mapped(staging: WGPUBuffer, offset: u64, dst: *mut u8, len: usize) -> bool {
    unsafe {
        let body = len / 8 * 8;
        if body > 0
            && wgpuBufferReadMappedRange(staging, offset as usize, dst as *mut c_void, body)
                != WGPUStatus_WGPUStatus_Success
        {
            return false;
        }
        let rest = len - body;
        if rest > 0 {
            let mut word = [0u8; 8];
            if wgpuBufferReadMappedRange(
                staging,
                offset as usize + body,
                word.as_mut_ptr() as *mut c_void,
                rest.next_multiple_of(4),
            ) != WGPUStatus_WGPUStatus_Success
            {
                return false;
            }
            core::ptr::copy_nonoverlapping(word.as_ptr(), dst.add(body), rest);
        }
        true
    }
}

/// One callback in: when the last comes, copy what was read back and signal.
unsafe fn arrived(p: *mut Pending) {
    unsafe {
        (*p).remaining -= 1;
        if (*p).remaining > 0 {
            return;
        }
        let p = Box::from_raw(p);
        for (staging, r) in &p.readbacks {
            // (straight from the mapped buffer to where it goes, row by row: no copy in the module's heap, which a
            // large read back would not fit)
            let all = (0..r.rows).all(|k| {
                read_mapped(
                    *staging,
                    k * r.src_pitch,
                    r.dst.add((k * r.dst_pitch) as usize),
                    r.row as usize,
                )
            });
            if !all {
                log("vulkan: a read back of GPU memory failed", true);
            }
            wgpuBufferUnmap(*staging);
            wgpuBufferDestroy(*staging);
            wgpuBufferRelease(*staging);
            if !r.pending.is_null() {
                *r.pending -= 1;
            }
        }
        for &(sync, value) in &p.signals {
            let _ = vk_sync_signal(p.device, sync, value);
        }
    }
}

unsafe extern "C" fn mapped(
    status: WGPUMapAsyncStatus,
    _message: WGPUStringView,
    p: *mut c_void,
    _: *mut c_void,
) {
    if status != WGPUMapAsyncStatus_WGPUMapAsyncStatus_Success {
        log(
            &alloc::format!("vulkan: mapping a read back failed ({status})"),
            true,
        );
    }
    unsafe { arrived(p as *mut Pending) }
}

unsafe extern "C" fn done(
    status: WGPUQueueWorkDoneStatus,
    _message: WGPUStringView,
    p: *mut c_void,
    _: *mut c_void,
) {
    if status != WGPUQueueWorkDoneStatus_WGPUQueueWorkDoneStatus_Success {
        log(
            &alloc::format!("vulkan: the GPU's work failed ({status})"),
            true,
        );
    }
    unsafe { arrived(p as *mut Pending) }
}

/// The queue's submission (Mesa's `driver_submit`): waits are kept by WebGPU's one queue's order.
pub unsafe extern "C" fn submit(queue: *mut vk_queue, s: *mut vk_queue_submit) -> VkResult {
    unsafe {
        let s = &*s;
        let mut pending = Box::new(Pending {
            device: (*queue).base.device,
            remaining: 1,
            readbacks: Vec::new(),
            signals: Vec::new(),
        });
        if s.command_buffer_count > 0 {
            for &cb in
                core::slice::from_raw_parts(s.command_buffers, s.command_buffer_count as usize)
            {
                replay(cb as *mut CommandBuffer, &mut pending);
            }
        }
        if s.signal_count > 0 {
            for sig in core::slice::from_raw_parts(s.signals, s.signal_count as usize) {
                pending.signals.push((sig.sync, sig.signal_value));
            }
        }
        pending.remaining += pending.readbacks.len() as u32;
        let p = Box::into_raw(pending);
        for (staging, r) in &(*p).readbacks {
            let info = WGPUBufferMapCallbackInfo {
                nextInChain: core::ptr::null_mut(),
                mode: WGPUCallbackMode_WGPUCallbackMode_AllowSpontaneous,
                callback: Some(mapped),
                userdata1: p as *mut c_void,
                userdata2: core::ptr::null_mut(),
            };
            wgpuBufferMapAsync(
                *staging,
                WGPUMapMode_Read,
                0,
                r.size.next_multiple_of(4) as usize,
                info,
            );
        }
        let info = WGPUQueueWorkDoneCallbackInfo {
            nextInChain: core::ptr::null_mut(),
            mode: WGPUCallbackMode_WGPUCallbackMode_AllowSpontaneous,
            callback: Some(done),
            userdata1: p as *mut c_void,
            userdata2: core::ptr::null_mut(),
        };
        wgpuQueueOnSubmittedWorkDone(webgpu::queue(), info);
        VkResult_VK_SUCCESS
    }
}
