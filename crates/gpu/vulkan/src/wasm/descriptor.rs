//! Descriptors: a set layout is Mesa's with its WebGPU numbering (`tm_gpu_wgsl::layout`); a set holds, for each WebGPU
//! binding of it, what is written there (a buffer range, a view, a sampler). Bind groups are made from sets when a
//! draw needs them (`draw`).

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use tm_gpu_wgsl::layout::{Binding, Kind, Part, Set};
use tm_mesa_sys::*;

use super::buffer::{self, Buffer};
use super::image::{ImageView, view_from};
use super::instance::{zalloc, zfree};
use super::sampler::{self, Sampler};

#[repr(C)]
pub struct SetLayout {
    pub vk: vk_descriptor_set_layout,
    pub set: Set,
    /// each binding's immutable samplers, if it has them
    pub immutable: Vec<(u32, Vec<*mut Sampler>)>,
}

#[derive(Clone, Copy)]
pub enum Entry {
    Empty,
    Buffer {
        buffer: *mut Buffer,
        offset: u64,
        range: u64,
    },
    View(*mut ImageView),
    Sampler(*mut Sampler),
}

#[repr(C)]
pub struct DescriptorSet {
    pub base: vk_object_base,
    pub layout: *mut SetLayout,
    /// by WebGPU binding
    pub entries: Vec<Entry>,
}

#[repr(C)]
pub struct Pool {
    pub base: vk_object_base,
    pub sets: Vec<*mut DescriptorSet>,
}

fn kind(t: VkDescriptorType) -> Option<Kind> {
    Some(match t {
        VkDescriptorType_VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER => Kind::UniformBuffer,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC => Kind::UniformBufferDynamic,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_STORAGE_BUFFER => Kind::StorageBuffer,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_STORAGE_BUFFER_DYNAMIC => Kind::StorageBufferDynamic,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER => Kind::CombinedImageSampler,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE => Kind::SampledImage,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_SAMPLER => Kind::Sampler,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_STORAGE_IMAGE => Kind::StorageImage,
        VkDescriptorType_VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT => Kind::InputAttachment,
        _ => return None,
    })
}

unsafe extern "C" fn destroy_layout(device: *mut vk_device, l: *mut vk_descriptor_set_layout) {
    unsafe {
        let l = l as *mut SetLayout;
        core::ptr::drop_in_place(&mut (*l).set);
        core::ptr::drop_in_place(&mut (*l).immutable);
        vk_object_free(device, core::ptr::null(), l as *mut core::ffi::c_void);
    }
}

pub unsafe extern "C" fn create_layout(
    device: VkDevice,
    info: *const VkDescriptorSetLayoutCreateInfo,
    _alloc: *const VkAllocationCallbacks,
    out: *mut VkDescriptorSetLayout,
) -> VkResult {
    unsafe {
        let i = &*info;
        let mut bindings = Vec::new();
        let mut immutable = Vec::new();
        if i.bindingCount > 0 {
            for b in core::slice::from_raw_parts(i.pBindings, i.bindingCount as usize) {
                let Some(k) = kind(b.descriptorType) else {
                    return VkResult_VK_ERROR_FEATURE_NOT_PRESENT;
                };
                bindings.push(Binding {
                    binding: b.binding,
                    kind: k,
                    count: b.descriptorCount,
                });
                if !b.pImmutableSamplers.is_null()
                    && matches!(k, Kind::Sampler | Kind::CombinedImageSampler)
                {
                    let s = core::slice::from_raw_parts(
                        b.pImmutableSamplers,
                        b.descriptorCount as usize,
                    );
                    immutable.push((b.binding, s.iter().map(|&h| sampler::from(h)).collect()));
                }
            }
        }
        let l =
            vk_descriptor_set_layout_zalloc(device as *mut vk_device, size_of::<SetLayout>(), info)
                as *mut SetLayout;
        if l.is_null() {
            return VkResult_VK_ERROR_OUT_OF_HOST_MEMORY;
        }
        core::ptr::write(&mut (*l).set, Set::new(bindings));
        core::ptr::write(&mut (*l).immutable, immutable);
        (*l).vk.destroy = Some(destroy_layout);
        *out = l as usize as VkDescriptorSetLayout;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn layout_support(
    _device: VkDevice,
    _info: *const VkDescriptorSetLayoutCreateInfo,
    support: *mut VkDescriptorSetLayoutSupport,
) {
    unsafe { (*support).supported = 1 };
}

pub unsafe extern "C" fn create_pool(
    device: VkDevice,
    _info: *const VkDescriptorPoolCreateInfo,
    _alloc: *const VkAllocationCallbacks,
    out: *mut VkDescriptorPool,
) -> VkResult {
    unsafe {
        let p = zalloc::<Pool>();
        vk_object_base_init(
            device as *mut vk_device,
            &mut (*p).base,
            VkObjectType_VK_OBJECT_TYPE_DESCRIPTOR_POOL,
        );
        core::ptr::write(&mut (*p).sets, Vec::new());
        *out = p as usize as VkDescriptorPool;
        VkResult_VK_SUCCESS
    }
}

unsafe fn free_set(s: *mut DescriptorSet) {
    unsafe {
        core::ptr::drop_in_place(&mut (*s).entries);
        vk_object_base_finish(&mut (*s).base);
        zfree(s);
    }
}

pub unsafe extern "C" fn reset_pool(
    _device: VkDevice,
    pool: VkDescriptorPool,
    _flags: VkDescriptorPoolResetFlags,
) -> VkResult {
    unsafe {
        let p = pool as usize as *mut Pool;
        for s in (*p).sets.drain(..) {
            free_set(s);
        }
    }
    VkResult_VK_SUCCESS
}

pub unsafe extern "C" fn destroy_pool(
    device: VkDevice,
    pool: VkDescriptorPool,
    _alloc: *const VkAllocationCallbacks,
) {
    let p = pool as usize as *mut Pool;
    if p.is_null() {
        return;
    }
    unsafe {
        reset_pool(device, pool, 0);
        core::ptr::drop_in_place(&mut (*p).sets);
        vk_object_base_finish(&mut (*p).base);
        zfree(p);
    }
}

pub unsafe extern "C" fn allocate(
    device: VkDevice,
    info: *const VkDescriptorSetAllocateInfo,
    out: *mut VkDescriptorSet,
) -> VkResult {
    unsafe {
        let i = &*info;
        let p = i.descriptorPool as usize as *mut Pool;
        for k in 0..i.descriptorSetCount as usize {
            let l = *i.pSetLayouts.add(k) as usize as *mut SetLayout;
            let s = zalloc::<DescriptorSet>();
            vk_object_base_init(
                device as *mut vk_device,
                &mut (*s).base,
                VkObjectType_VK_OBJECT_TYPE_DESCRIPTOR_SET,
            );
            (*s).layout = l;
            core::ptr::write(
                &mut (*s).entries,
                vec![Entry::Empty; (*l).set.wgpu_count() as usize],
            );
            // immutable samplers are there from the start
            for (binding, samplers) in &(*l).immutable {
                for (e, &smp) in samplers.iter().enumerate() {
                    if let Some((w, _)) = (*l).set.wgpu(*binding, e as u32, Part::Sampler) {
                        (&mut (*s).entries)[w as usize] = Entry::Sampler(smp);
                    }
                }
            }
            (*p).sets.push(s);
            *out.add(k) = s as usize as VkDescriptorSet;
        }
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn free(
    _device: VkDevice,
    pool: VkDescriptorPool,
    count: u32,
    sets: *const VkDescriptorSet,
) -> VkResult {
    unsafe {
        let p = pool as usize as *mut Pool;
        for &h in core::slice::from_raw_parts(sets, count as usize) {
            let s = h as usize as *mut DescriptorSet;
            if s.is_null() {
                continue;
            }
            (*p).sets.retain(|&x| x != s);
            free_set(s);
        }
    }
    VkResult_VK_SUCCESS
}

/// The (binding, element) `k` descriptors after (binding, element) in `set` (Vulkan's writes go on into the next
/// bindings).
fn advance(set: &Set, mut binding: u32, mut element: u32, mut k: u32) -> Option<(u32, u32)> {
    loop {
        let b = set.bindings.iter().find(|b| b.binding == binding)?;
        if element + k < b.count {
            return Some((binding, element + k));
        }
        k -= b.count - element;
        element = 0;
        binding = set
            .bindings
            .iter()
            .map(|b| b.binding)
            .filter(|&n| n > binding)
            .min()?;
    }
}

pub unsafe extern "C" fn update(
    _device: VkDevice,
    write_count: u32,
    writes: *const VkWriteDescriptorSet,
    copy_count: u32,
    copies: *const VkCopyDescriptorSet,
) {
    unsafe {
        if write_count > 0 {
            for w in core::slice::from_raw_parts(writes, write_count as usize) {
                let s = w.dstSet as usize as *mut DescriptorSet;
                let set = &(*(*s).layout).set;
                for k in 0..w.descriptorCount {
                    let Some((binding, element)) = advance(set, w.dstBinding, w.dstArrayElement, k)
                    else {
                        break;
                    };
                    let put = |part: Part, e: Entry| {
                        if let Some((at, _)) = set.wgpu(binding, element, part) {
                            (&mut (*s).entries)[at as usize] = e;
                        }
                    };
                    match w.descriptorType {
                        VkDescriptorType_VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER
                        | VkDescriptorType_VK_DESCRIPTOR_TYPE_UNIFORM_BUFFER_DYNAMIC
                        | VkDescriptorType_VK_DESCRIPTOR_TYPE_STORAGE_BUFFER
                        | VkDescriptorType_VK_DESCRIPTOR_TYPE_STORAGE_BUFFER_DYNAMIC => {
                            let bi = &*w.pBufferInfo.add(k as usize);
                            let b = buffer::from(bi.buffer);
                            let range = if bi.range == VK_WHOLE_SIZE as u64 {
                                (*b).vk.size - bi.offset
                            } else {
                                bi.range
                            };
                            put(
                                Part::Texture,
                                Entry::Buffer {
                                    buffer: b,
                                    offset: bi.offset,
                                    range,
                                },
                            );
                        }
                        VkDescriptorType_VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER => {
                            let ii = &*w.pImageInfo.add(k as usize);
                            put(Part::Texture, Entry::View(view_from(ii.imageView)));
                            if !sampler::from(ii.sampler).is_null() {
                                put(Part::Sampler, Entry::Sampler(sampler::from(ii.sampler)));
                            }
                        }
                        VkDescriptorType_VK_DESCRIPTOR_TYPE_SAMPLED_IMAGE
                        | VkDescriptorType_VK_DESCRIPTOR_TYPE_STORAGE_IMAGE
                        | VkDescriptorType_VK_DESCRIPTOR_TYPE_INPUT_ATTACHMENT => {
                            let ii = &*w.pImageInfo.add(k as usize);
                            put(Part::Texture, Entry::View(view_from(ii.imageView)));
                        }
                        VkDescriptorType_VK_DESCRIPTOR_TYPE_SAMPLER => {
                            let ii = &*w.pImageInfo.add(k as usize);
                            put(Part::Texture, Entry::Sampler(sampler::from(ii.sampler)));
                        }
                        _ => {}
                    }
                }
            }
        }
        if copy_count > 0 {
            for c in core::slice::from_raw_parts(copies, copy_count as usize) {
                let (src, dst) = (
                    c.srcSet as usize as *mut DescriptorSet,
                    c.dstSet as usize as *mut DescriptorSet,
                );
                let (ss, ds) = (&(*(*src).layout).set, &(*(*dst).layout).set);
                for k in 0..c.descriptorCount {
                    let (Some((sb, se)), Some((db, de))) = (
                        advance(ss, c.srcBinding, c.srcArrayElement, k),
                        advance(ds, c.dstBinding, c.dstArrayElement, k),
                    ) else {
                        break;
                    };
                    for part in [Part::Texture, Part::Sampler] {
                        if let (Some((from, fb)), Some((to, _))) =
                            (ss.wgpu(sb, se, part), ds.wgpu(db, de, part))
                        {
                            if part == Part::Sampler && fb.kind != Kind::CombinedImageSampler {
                                continue;
                            }
                            (&mut (*dst).entries)[to as usize] = (&(*src).entries)[from as usize];
                        }
                    }
                }
            }
        }
    }
}
