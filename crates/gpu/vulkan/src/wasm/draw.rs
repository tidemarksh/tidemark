//! Draws: what is bound (descriptor sets, vertex and index buffers) is kept with the recording; each draw makes its
//! render pipeline (`pipeline`) and bind groups and records them with the dynamic state (viewport, scissor, blend
//! constants, stencil reference) before it.

extern crate alloc;

use alloc::vec::Vec;

use tm_gpu_rt::log;
use tm_gpu_wgsl::Resource;
use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::buffer::{self, Buffer};
use super::command::{self, Op};
use super::descriptor::{DescriptorSet, Entry};
use super::pipeline::{self, Attachments};
use super::shader::Shader;
use super::webgpu;

/// What is bound, for the next draw.
pub struct Bound {
    pub vertex: *mut Shader,
    pub fragment: *mut Shader,
    /// each set and its dynamic offsets
    pub sets: [Option<(*mut DescriptorSet, Vec<u32>)>; 8],
    pub vertex_buffers: [(*mut Buffer, u64, u64); 32],
    pub index: Option<(*mut Buffer, u64, u64, VkIndexType)>,
    pub attachments: Option<Attachments>,
}

impl Default for Bound {
    fn default() -> Bound {
        Bound {
            vertex: core::ptr::null_mut(),
            fragment: core::ptr::null_mut(),
            sets: Default::default(),
            vertex_buffers: [(core::ptr::null_mut(), 0, 0); 32],
            index: None,
            attachments: None,
        }
    }
}

pub unsafe extern "C" fn bind_sets(handle: VkCommandBuffer, info: *const VkBindDescriptorSetsInfo) {
    unsafe {
        let i = &*info;
        if i.stageFlags & VkShaderStageFlagBits_VK_SHADER_STAGE_ALL_GRAPHICS == 0 {
            return;
        }
        let rec = command::recording(handle);
        let mut offsets = if i.dynamicOffsetCount > 0 {
            core::slice::from_raw_parts(i.pDynamicOffsets, i.dynamicOffsetCount as usize)
        } else {
            &[]
        };
        for k in 0..i.descriptorSetCount as usize {
            let s = *i.pDescriptorSets.add(k) as usize as *mut DescriptorSet;
            let at = i.firstSet as usize + k;
            if at >= rec.draw.sets.len() {
                continue;
            }
            if s.is_null() {
                rec.draw.sets[at] = None;
                continue;
            }
            let n = ((*(*s).layout).vk.dynamic_descriptor_count as usize).min(offsets.len());
            rec.draw.sets[at] = Some((s, offsets[..n].to_vec()));
            offsets = &offsets[n..];
        }
    }
}

pub unsafe extern "C" fn bind_vertex_buffers(
    handle: VkCommandBuffer,
    first: u32,
    count: u32,
    buffers: *const VkBuffer,
    offsets: *const VkDeviceSize,
    sizes: *const VkDeviceSize,
    strides: *const VkDeviceSize,
) {
    unsafe {
        let cb = command::from(handle);
        if !strides.is_null() {
            vk_cmd_set_vertex_binding_strides(&mut (*cb).vk, first, count, strides);
        }
        for k in 0..count as usize {
            let b = buffer::from(*buffers.add(k));
            let offset = *offsets.add(k);
            let size = if sizes.is_null() || *sizes.add(k) == VK_WHOLE_SIZE as u64 {
                if b.is_null() {
                    0
                } else {
                    (*b).vk.size.saturating_sub(offset)
                }
            } else {
                *sizes.add(k)
            };
            (*cb).rec.draw.vertex_buffers[first as usize + k] = (b, offset, size);
        }
    }
}

pub unsafe extern "C" fn bind_index_buffer(
    handle: VkCommandBuffer,
    buffer: VkBuffer,
    offset: VkDeviceSize,
    size: VkDeviceSize,
    ty: VkIndexType,
) {
    unsafe {
        let b = buffer::from(buffer);
        let size = if size == VK_WHOLE_SIZE as u64 && !b.is_null() {
            (*b).vk.size - offset
        } else {
            size
        };
        command::recording(handle).draw.index = (!b.is_null()).then_some((b, offset, size, ty));
    }
}

/// (WebGPU has no push constants; Vulkan's are left out for now)
pub unsafe extern "C" fn push_constants(
    _handle: VkCommandBuffer,
    _info: *const VkPushConstantsInfo,
) {
    log("vulkan: push constants are left out (not done yet)", true);
}

fn index_format(ty: VkIndexType) -> Option<WGPUIndexFormat> {
    match ty {
        VkIndexType_VK_INDEX_TYPE_UINT16 => Some(WGPUIndexFormat_WGPUIndexFormat_Uint16),
        VkIndexType_VK_INDEX_TYPE_UINT32 => Some(WGPUIndexFormat_WGPUIndexFormat_Uint32),
        _ => None,
    }
}

/// Record what a draw needs before it; false if it cannot be drawn.
unsafe fn prepare(handle: VkCommandBuffer, indexed: bool) -> bool {
    unsafe {
        let cb = command::from(handle);
        let rec = &mut (*cb).rec;
        let state = &(*cb).vk.dynamic_graphics_state;
        let Some(att) = rec.draw.attachments.clone() else {
            log("vulkan: a draw outside a render pass is left out", true);
            return false;
        };
        let index = if indexed {
            let Some((ib, offset, size, ty)) = rec.draw.index else {
                log(
                    "vulkan: an indexed draw without an index buffer is left out",
                    true,
                );
                return false;
            };
            let Some(f) = index_format(ty) else {
                log("vulkan: 8-bit indices are left out (WebGPU has none)", true);
                return false;
            };
            rec.reads(ib);
            rec.ops.push(Op::SetIndexBuffer {
                buffer: (*ib).gpu,
                format: f,
                offset,
                size: size.next_multiple_of(4).min((*ib).gpu_size - offset),
            });
            f
        } else {
            WGPUIndexFormat_WGPUIndexFormat_Undefined
        };
        let Some(p) = pipeline::get(rec.draw.vertex, rec.draw.fragment, state, &att, index) else {
            return false;
        };
        rec.ops.push(Op::SetPipeline(p.pipeline));
        for (g, (bgl, slots)) in p.groups.iter().enumerate() {
            let Some((set, dynamic)) = rec.draw.sets.get(g).cloned().flatten() else {
                log(
                    "vulkan: a draw without a descriptor set its shaders use is left out",
                    true,
                );
                return false;
            };
            let mut entries = Vec::new();
            let mut offsets = Vec::new();
            for slot in slots {
                let mut e: WGPUBindGroupEntry = core::mem::zeroed();
                e.binding = slot.binding;
                let written = &(*set).entries;
                match written
                    .get(slot.binding as usize)
                    .copied()
                    .unwrap_or(Entry::Empty)
                {
                    Entry::Buffer {
                        buffer: b,
                        offset,
                        range,
                    } => {
                        let uniform = matches!(slot.resource, Resource::Uniform { .. });
                        e.buffer = (*b).gpu;
                        e.offset = offset;
                        e.size = if uniform {
                            range.min(65536)
                        } else {
                            range & !3
                        };
                        rec.reads(b);
                        if let Resource::Storage { read_only: false } = slot.resource {
                            rec.writes(b, offset, range);
                        }
                    }
                    Entry::View(v) => {
                        e.textureView = (*v).view;
                        rec.reads_image((*v).vk.image as *mut super::image::Image);
                    }
                    Entry::Sampler(s) => e.sampler = (*s).gpu,
                    Entry::Empty => {
                        log(
                            "vulkan: a draw with a descriptor not written is left out",
                            true,
                        );
                        return false;
                    }
                }
                if let Some(d) = slot.dynamic {
                    offsets.push(dynamic.get(d as usize).copied().unwrap_or(0));
                }
                entries.push(e);
            }
            let desc = WGPUBindGroupDescriptor {
                nextInChain: core::ptr::null_mut(),
                label: webgpu::NO_LABEL,
                layout: *bgl,
                entryCount: entries.len(),
                entries: entries.as_ptr(),
            };
            let group = wgpuDeviceCreateBindGroup(webgpu::device(), &desc);
            rec.bind_groups.push(group);
            rec.ops.push(Op::SetBindGroup {
                index: g as u32,
                group,
                offsets,
            });
        }
        for (slot, &vb) in p.vertex_slots.iter().enumerate() {
            let (b, offset, size) = rec.draw.vertex_buffers[vb as usize];
            if b.is_null() {
                log(
                    "vulkan: a draw without a vertex buffer its shader reads is left out",
                    true,
                );
                return false;
            }
            rec.reads(b);
            rec.ops.push(Op::SetVertexBuffer {
                slot: slot as u32,
                buffer: (*b).gpu,
                offset,
                size: size.min((*b).gpu_size - offset),
            });
        }
        // the dynamic state, inside the attachments (WebGPU's rule)
        let (w, h) = (att.width as f32, att.height as f32);
        let v = &state.vp.viewports[0];
        let (mut y, mut vh) = (v.y, v.height);
        if vh < 0.0 {
            y += vh;
            vh = -vh;
        }
        let x0 = v.x.clamp(0.0, w);
        let y0 = y.clamp(0.0, h);
        rec.ops.push(Op::SetViewport([
            x0,
            y0,
            (v.x + v.width).clamp(0.0, w) - x0,
            (y + vh).clamp(0.0, h) - y0,
            v.minDepth.clamp(0.0, 1.0),
            v.maxDepth.clamp(v.minDepth.clamp(0.0, 1.0), 1.0),
        ]));
        let s = &state.vp.scissors[0];
        let sx = (s.offset.x.max(0) as u32).min(att.width);
        let sy = (s.offset.y.max(0) as u32).min(att.height);
        rec.ops.push(Op::SetScissor([
            sx,
            sy,
            (s.extent.width).min(att.width - sx),
            (s.extent.height).min(att.height - sy),
        ]));
        let c = state.cb.blend_constants;
        rec.ops.push(Op::SetBlendConstant(WGPUColor {
            r: c[0] as f64,
            g: c[1] as f64,
            b: c[2] as f64,
            a: c[3] as f64,
        }));
        rec.ops.push(Op::SetStencilReference(
            state.ds.stencil.front.reference as u32,
        ));
        true
    }
}

pub unsafe extern "C" fn draw(
    handle: VkCommandBuffer,
    vertices: u32,
    instances: u32,
    first_vertex: u32,
    first_instance: u32,
) {
    unsafe {
        if prepare(handle, false) {
            command::recording(handle).ops.push(Op::Draw {
                vertices,
                instances,
                first_vertex,
                first_instance,
            });
        }
    }
}

pub unsafe extern "C" fn draw_indexed(
    handle: VkCommandBuffer,
    indices: u32,
    instances: u32,
    first_index: u32,
    base_vertex: i32,
    first_instance: u32,
) {
    unsafe {
        if prepare(handle, true) {
            command::recording(handle).ops.push(Op::DrawIndexed {
                indices,
                instances,
                first_index,
                base_vertex,
                first_instance,
            });
        }
    }
}

pub unsafe extern "C" fn draw_indirect(
    handle: VkCommandBuffer,
    buffer: VkBuffer,
    offset: VkDeviceSize,
    count: u32,
    stride: u32,
) {
    unsafe {
        let b = buffer::from(buffer);
        for k in 0..count as u64 {
            if prepare(handle, false) {
                let rec = command::recording(handle);
                rec.reads(b);
                rec.ops.push(Op::DrawIndirect {
                    buffer: (*b).gpu,
                    offset: offset + k * stride as u64,
                    indexed: false,
                });
            }
        }
    }
}

pub unsafe extern "C" fn draw_indexed_indirect(
    handle: VkCommandBuffer,
    buffer: VkBuffer,
    offset: VkDeviceSize,
    count: u32,
    stride: u32,
) {
    unsafe {
        let b = buffer::from(buffer);
        for k in 0..count as u64 {
            if prepare(handle, true) {
                let rec = command::recording(handle);
                rec.reads(b);
                rec.ops.push(Op::DrawIndirect {
                    buffer: (*b).gpu,
                    offset: offset + k * stride as u64,
                    indexed: true,
                });
            }
        }
    }
}
