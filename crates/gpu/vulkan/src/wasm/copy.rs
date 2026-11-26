//! Copies, fills, updates and clears outside render passes. WebGPU wants a texture's rows 256 bytes apart in a buffer:
//! texels from host visible memory go by the queue instead (no such rule); texels into a buffer go through a buffer
//! with such rows, then the rows are repacked (on the processor when read back into host visible memory, by the GPU
//! row by row otherwise). WebGPU has no clear outside a render pass: clearing an image is a render pass that clears.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use tm_gpu_rt::log;
use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::buffer;
use super::command::{self, Op, Pass, Readback};
use super::image::{self, Image};
use super::render;
use super::webgpu;

pub unsafe extern "C" fn copy_buffer(handle: VkCommandBuffer, info: *const VkCopyBufferInfo2) {
    unsafe {
        let i = &*info;
        let (src, dst) = (buffer::from(i.srcBuffer), buffer::from(i.dstBuffer));
        let rec = command::recording(handle);
        rec.reads(src);
        for r in core::slice::from_raw_parts(i.pRegions, i.regionCount as usize) {
            if r.srcOffset % 4 != 0 || r.dstOffset % 4 != 0 || r.size % 4 != 0 {
                log(
                    "vulkan: a buffer copy not in multiples of 4 bytes is left out (WebGPU's rule)",
                    true,
                );
                continue;
            }
            rec.ops.push(Op::CopyBuffer {
                src: (*src).gpu,
                src_offset: r.srcOffset,
                dst: (*dst).gpu,
                dst_offset: r.dstOffset,
                size: r.size,
            });
            rec.writes(dst, r.dstOffset, r.size);
        }
    }
}

pub unsafe extern "C" fn fill_buffer(
    handle: VkCommandBuffer,
    dst: VkBuffer,
    offset: u64,
    size: u64,
    data: u32,
) {
    unsafe {
        let b = buffer::from(dst);
        let size = if size == VK_WHOLE_SIZE as u64 {
            ((*b).vk.size - offset) & !3
        } else {
            size
        };
        let rec = command::recording(handle);
        if data == 0 {
            rec.ops.push(Op::ClearBuffer {
                dst: (*b).gpu,
                offset,
                size,
            });
        } else {
            let bytes: Vec<u8> = data
                .to_le_bytes()
                .iter()
                .copied()
                .cycle()
                .take(size as usize)
                .collect();
            rec.ops.push(Op::WriteBuffer {
                dst: (*b).gpu,
                offset,
                data: bytes,
            });
        }
        rec.writes(b, offset, size);
    }
}

pub unsafe extern "C" fn update_buffer(
    handle: VkCommandBuffer,
    dst: VkBuffer,
    offset: u64,
    size: u64,
    data: *const core::ffi::c_void,
) {
    unsafe {
        let b = buffer::from(dst);
        let bytes = core::slice::from_raw_parts(data as *const u8, size as usize).to_vec();
        let rec = command::recording(handle);
        rec.ops.push(Op::WriteBuffer {
            dst: (*b).gpu,
            offset,
            data: bytes,
        });
        rec.writes(b, offset, size);
    }
}

/// Where a copy region is in an image.
unsafe fn texture_at(
    img: *mut Image,
    sub: &VkImageSubresourceLayers,
    offset: VkOffset3D,
) -> WGPUTexelCopyTextureInfo {
    unsafe {
        let three_d = (*img).vk.image_type == VkImageType_VK_IMAGE_TYPE_3D;
        WGPUTexelCopyTextureInfo {
            texture: (*img).texture,
            mipLevel: sub.mipLevel,
            origin: WGPUOrigin3D {
                x: offset.x as u32,
                y: offset.y as u32,
                z: if three_d {
                    offset.z as u32
                } else {
                    sub.baseArrayLayer
                },
            },
            aspect: image::aspect(sub.aspectMask, (*img).format),
        }
    }
}

unsafe fn extent_of(
    img: *mut Image,
    sub: &VkImageSubresourceLayers,
    e: VkExtent3D,
) -> WGPUExtent3D {
    let three_d = unsafe { (*img).vk.image_type } == VkImageType_VK_IMAGE_TYPE_3D;
    let layers = if sub.layerCount == u32::MAX {
        unsafe { (*img).vk.array_layers - sub.baseArrayLayer }
    } else {
        sub.layerCount
    };
    WGPUExtent3D {
        width: e.width,
        height: e.height,
        depthOrArrayLayers: if three_d { e.depth } else { layers },
    }
}

pub unsafe extern "C" fn copy_buffer_to_image(
    handle: VkCommandBuffer,
    info: *const VkCopyBufferToImageInfo2,
) {
    unsafe {
        let i = &*info;
        let (src, img) = (buffer::from(i.srcBuffer), image::from(i.dstImage));
        let f = (*img).format;
        let rec = command::recording(handle);
        rec.writes_image(img);
        for r in core::slice::from_raw_parts(i.pRegions, i.regionCount as usize) {
            let row_texels = if r.bufferRowLength == 0 {
                r.imageExtent.width
            } else {
                r.bufferRowLength
            };
            let rows = if r.bufferImageHeight == 0 {
                r.imageExtent.height
            } else {
                r.bufferImageHeight
            };
            let layout = WGPUTexelCopyBufferLayout {
                offset: r.bufferOffset,
                bytesPerRow: row_texels * f.bytes,
                rowsPerImage: rows,
            };
            let dst = texture_at(img, &r.imageSubresource, r.imageOffset);
            let size = extent_of(img, &r.imageSubresource, r.imageExtent);
            if !(*src).shadow.is_null() {
                // from host visible memory: by the queue, from where the texels are
                let len = layout.bytesPerRow as usize
                    * rows as usize
                    * (size.depthOrArrayLayers as usize - 1)
                    + layout.bytesPerRow as usize * (size.height as usize - 1)
                    + (size.width * f.bytes) as usize;
                rec.ops.push(Op::WriteTexture {
                    data: (*src).shadow.add(r.bufferOffset as usize),
                    len,
                    layout: WGPUTexelCopyBufferLayout {
                        offset: 0,
                        ..layout
                    },
                    dst,
                    size,
                });
            } else if layout.bytesPerRow.is_multiple_of(256) {
                rec.ops.push(Op::CopyBufferToTexture {
                    src: WGPUTexelCopyBufferInfo {
                        layout,
                        buffer: (*src).gpu,
                    },
                    dst,
                    size,
                });
            } else {
                log(
                    "vulkan: a copy into an image from device memory with rows not 256 bytes apart is left out",
                    true,
                );
            }
        }
    }
}

pub unsafe extern "C" fn copy_image_to_buffer(
    handle: VkCommandBuffer,
    info: *const VkCopyImageToBufferInfo2,
) {
    unsafe {
        let i = &*info;
        let (img, dst) = (image::from(i.srcImage), buffer::from(i.dstBuffer));
        let f = (*img).format;
        let rec = command::recording(handle);
        rec.reads_image(img);
        for r in core::slice::from_raw_parts(i.pRegions, i.regionCount as usize) {
            let src = texture_at(img, &r.imageSubresource, r.imageOffset);
            let size = extent_of(img, &r.imageSubresource, r.imageExtent);
            let row = (size.width * f.bytes) as u64;
            let pitch = row.next_multiple_of(256);
            let rows = size.height as u64 * size.depthOrArrayLayers as u64;
            let row_texels = if r.bufferRowLength == 0 {
                r.imageExtent.width
            } else {
                r.bufferRowLength
            };
            let image_rows = if r.bufferImageHeight == 0 {
                r.imageExtent.height
            } else {
                r.bufferImageHeight
            };
            let dst_pitch = (row_texels * f.bytes) as u64;
            // (layers or slices one after the other: rows of each image_rows apart in the destination)
            if size.depthOrArrayLayers > 1 && image_rows != size.height {
                log(
                    "vulkan: an image copy into a buffer with a different image height is left out",
                    true,
                );
                continue;
            }
            let temp = webgpu::buffer(pitch * rows, webgpu::COPY_DST | webgpu::COPY_SRC);
            rec.buffers.push(temp);
            rec.ops.push(Op::CopyTextureToBuffer {
                src,
                dst: WGPUTexelCopyBufferInfo {
                    layout: WGPUTexelCopyBufferLayout {
                        offset: 0,
                        bytesPerRow: pitch as u32,
                        rowsPerImage: size.height,
                    },
                    buffer: temp,
                },
                size,
            });
            if !(*dst).shadow.is_null() {
                rec.readbacks.push(Readback {
                    src: temp,
                    offset: 0,
                    size: pitch * rows,
                    dst: (*dst).shadow.add(r.bufferOffset as usize),
                    row,
                    rows,
                    src_pitch: pitch,
                    dst_pitch,
                    pending: &mut (*dst).pending,
                });
            } else if row.is_multiple_of(4)
                && dst_pitch.is_multiple_of(4)
                && r.bufferOffset.is_multiple_of(4)
            {
                for k in 0..rows {
                    rec.ops.push(Op::CopyBuffer {
                        src: temp,
                        src_offset: k * pitch,
                        dst: (*dst).gpu,
                        dst_offset: r.bufferOffset + k * dst_pitch,
                        size: row,
                    });
                }
            } else {
                log(
                    "vulkan: an image copy into device memory not in multiples of 4 bytes is left out",
                    true,
                );
            }
        }
    }
}

pub unsafe extern "C" fn copy_image(handle: VkCommandBuffer, info: *const VkCopyImageInfo2) {
    unsafe {
        let i = &*info;
        let (src, dst) = (image::from(i.srcImage), image::from(i.dstImage));
        let rec = command::recording(handle);
        rec.reads_image(src);
        rec.writes_image(dst);
        for r in core::slice::from_raw_parts(i.pRegions, i.regionCount as usize) {
            rec.ops.push(Op::CopyTexture {
                src: texture_at(src, &r.srcSubresource, r.srcOffset),
                dst: texture_at(dst, &r.dstSubresource, r.dstOffset),
                size: extent_of(src, &r.srcSubresource, r.extent),
            });
        }
    }
}

/// Each level and layer of `range` of `img`, as views for rendering (kept with the recording).
unsafe fn level_views(
    rec: &mut command::Recording,
    img: *mut Image,
    range: &VkImageSubresourceRange,
) -> Vec<WGPUTextureView> {
    unsafe {
        let v = &(*img).vk;
        let levels = if range.levelCount == u32::MAX {
            v.mip_levels - range.baseMipLevel
        } else {
            range.levelCount
        };
        let layers = if range.layerCount == u32::MAX {
            v.array_layers - range.baseArrayLayer
        } else {
            range.layerCount
        };
        let mut out = vec![];
        for level in range.baseMipLevel..range.baseMipLevel + levels {
            for layer in range.baseArrayLayer..range.baseArrayLayer + layers {
                let view = image::texture_view(
                    img,
                    WGPUTextureViewDimension_WGPUTextureViewDimension_2D,
                    WGPUTextureAspect_WGPUTextureAspect_All,
                    (level, 1),
                    (layer, 1),
                );
                rec.views.push(view);
                out.push(view);
            }
        }
        out
    }
}

pub unsafe extern "C" fn clear_color_image(
    handle: VkCommandBuffer,
    handle_image: VkImage,
    _layout: VkImageLayout,
    color: *const VkClearColorValue,
    count: u32,
    ranges: *const VkImageSubresourceRange,
) {
    unsafe {
        let img = image::from(handle_image);
        let f = (*img).format;
        if !f.renderable {
            log(
                "vulkan: clearing an image WebGPU cannot render to is left out",
                true,
            );
            return;
        }
        let rec = command::recording(handle);
        rec.writes_image(img);
        for range in core::slice::from_raw_parts(ranges, count as usize) {
            for view in level_views(rec, img, range) {
                let att = render::color_attachment(
                    view,
                    WGPULoadOp_WGPULoadOp_Clear,
                    WGPUStoreOp_WGPUStoreOp_Store,
                    render::color(&*color, f),
                );
                rec.ops.push(Op::Pass(Pass {
                    colors: vec![att],
                    depth: None,
                }));
                rec.ops.push(Op::EndPass);
            }
        }
    }
}

pub unsafe extern "C" fn clear_depth_stencil_image(
    handle: VkCommandBuffer,
    handle_image: VkImage,
    _layout: VkImageLayout,
    value: *const VkClearDepthStencilValue,
    count: u32,
    ranges: *const VkImageSubresourceRange,
) {
    unsafe {
        let img = image::from(handle_image);
        let f = (*img).format;
        let rec = command::recording(handle);
        for range in core::slice::from_raw_parts(ranges, count as usize) {
            let depth = range.aspectMask & VkImageAspectFlagBits_VK_IMAGE_ASPECT_DEPTH_BIT != 0;
            let stencil = range.aspectMask & VkImageAspectFlagBits_VK_IMAGE_ASPECT_STENCIL_BIT != 0;
            for view in level_views(rec, img, range) {
                let mut att = render::depth_attachment(view, f);
                if depth && f.has_depth() {
                    att.depthLoadOp = WGPULoadOp_WGPULoadOp_Clear;
                    att.depthClearValue = (*value).depth;
                }
                if stencil && f.has_stencil() {
                    att.stencilLoadOp = WGPULoadOp_WGPULoadOp_Clear;
                    att.stencilClearValue = (*value).stencil;
                }
                rec.ops.push(Op::Pass(Pass {
                    colors: vec![],
                    depth: Some(att),
                }));
                rec.ops.push(Op::EndPass);
            }
        }
    }
}
