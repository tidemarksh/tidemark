//! Images and their views: each image a WebGPU texture, made with it. An optimal image's memory holds nothing; a
//! linear one (by its DRM modifier: a swapchain's image, which the guest's window system reads) has its pixels in its
//! memory too. A view is a WebGPU view as Vulkan describes it, and, for rendering, a
//! view of one mip level and layer (WebGPU's attachments are those).

use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::buffer;
use super::chain;
use super::format::{self, Format};
use super::memory::Memory;
use super::webgpu;

#[repr(C)]
pub struct Image {
    pub vk: vk_image,
    pub texture: WGPUTexture,
    pub format: &'static Format,
    /// a linear image (by its DRM modifier): its pixels are in its memory too
    pub linear: Option<Linear>,
}

/// A linear image's pixels in memory: rows `pitch` bytes apart at `shadow` (once bound); sent to the texture before a
/// submission reads it, read back after one writes it (`pending`: read backs still to come).
pub struct Linear {
    pub pitch: u32,
    pub shadow: *mut u8,
    pub pending: u32,
}

/// A linear image's row pitch: its rows as WebGPU copies them (256 bytes apart at least).
fn pitch(width: u32, f: &Format) -> u32 {
    (width * f.bytes).next_multiple_of(256)
}

#[repr(C)]
pub struct ImageView {
    pub vk: vk_image_view,
    pub view: WGPUTextureView,
    /// one level and layer, for rendering (null if the image is not an attachment)
    pub attachment: WGPUTextureView,
}

pub fn from(handle: VkImage) -> *mut Image {
    handle as usize as *mut Image
}

pub fn view_from(handle: VkImageView) -> *mut ImageView {
    handle as usize as *mut ImageView
}

/// The WebGPU usages of an image of `format` with Vulkan's `usage` and `samples`.
pub fn usage(format: &Format, usage: u64, samples: u32) -> WGPUTextureUsage {
    let has = |bit: u32| usage & bit as u64 != 0;
    let mut u = WGPUTextureUsage_TextureBinding;
    if samples == 1 {
        if format.copy_src {
            u |= WGPUTextureUsage_CopySrc;
        }
        if format.copy_dst {
            u |= WGPUTextureUsage_CopyDst;
        }
        if has(VkImageUsageFlagBits_VK_IMAGE_USAGE_STORAGE_BIT) {
            u |= WGPUTextureUsage_StorageBinding;
        }
    }
    // (clears are render passes: every renderable image can be rendered to)
    if format.renderable {
        u |= WGPUTextureUsage_RenderAttachment;
    }
    u
}

pub unsafe extern "C" fn create(
    device: VkDevice,
    info: *const VkImageCreateInfo,
    alloc: *const VkAllocationCallbacks,
    out: *mut VkImage,
) -> VkResult {
    unsafe {
        let i = &*info;
        let Some(f) = format::texture(i.format) else {
            return VkResult_VK_ERROR_FORMAT_NOT_SUPPORTED;
        };
        let img = vk_image_create(device as *mut vk_device, info, alloc, size_of::<Image>())
            as *mut Image;
        if img.is_null() {
            return VkResult_VK_ERROR_OUT_OF_HOST_MEMORY;
        }
        let (dimension, depth) = match i.imageType {
            VkImageType_VK_IMAGE_TYPE_1D => {
                (WGPUTextureDimension_WGPUTextureDimension_1D, i.arrayLayers)
            }
            VkImageType_VK_IMAGE_TYPE_3D => {
                (WGPUTextureDimension_WGPUTextureDimension_3D, i.extent.depth)
            }
            _ => (WGPUTextureDimension_WGPUTextureDimension_2D, i.arrayLayers),
        };
        let desc = WGPUTextureDescriptor {
            nextInChain: core::ptr::null_mut(),
            label: webgpu::NO_LABEL,
            usage: usage(f, (*img).vk.usage, i.samples),
            dimension,
            size: WGPUExtent3D {
                width: i.extent.width,
                height: i.extent.height,
                depthOrArrayLayers: depth,
            },
            format: f.wgpu,
            mipLevelCount: i.mipLevels,
            sampleCount: i.samples,
            viewFormatCount: 0,
            viewFormats: core::ptr::null(),
        };
        (*img).texture = wgpuDeviceCreateTexture(webgpu::device(), &desc);
        (*img).format = f;
        let linear = if i.tiling == VkImageTiling_VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT {
            // its row pitch: the one given (an imported image's), else ours
            let explicit = chain::find(
                i.pNext,
                VkStructureType_VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_EXPLICIT_CREATE_INFO_EXT,
            )
            .map(|e| e as *const VkImageDrmFormatModifierExplicitCreateInfoEXT);
            let pitch = match explicit {
                Some(e) if (*e).drmFormatModifierPlaneCount > 0 => {
                    (*(*e).pPlaneLayouts).rowPitch as u32
                }
                _ => pitch(i.extent.width, f),
            };
            Some(Linear {
                pitch,
                shadow: core::ptr::null_mut(),
                pending: 0,
            })
        } else {
            None
        };
        core::ptr::write(&mut (*img).linear, linear);
        *out = img as usize as VkImage;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn destroy(
    device: VkDevice,
    handle: VkImage,
    alloc: *const VkAllocationCallbacks,
) {
    let img = from(handle);
    if img.is_null() {
        return;
    }
    unsafe {
        wgpuTextureDestroy((*img).texture);
        wgpuTextureRelease((*img).texture);
        core::ptr::drop_in_place(&mut (*img).linear);
        vk_image_destroy(device as *mut vk_device, alloc, &mut (*img).vk);
    }
}

/// The memory an image takes (as if its texels were packed: its memory holds nothing, it only counts).
unsafe fn requirements_of(info: &VkImageCreateInfo, reqs: *mut VkMemoryRequirements2) {
    let bytes = format::texture(info.format).map_or(4, |f| f.bytes) as u64;
    let mut size = 0u64;
    for level in 0..info.mipLevels {
        let w = (info.extent.width >> level).max(1) as u64;
        let h = (info.extent.height >> level).max(1) as u64;
        let d = (info.extent.depth >> level).max(1) as u64;
        size += w * h * d * bytes;
    }
    size *= info.arrayLayers as u64 * info.samples as u64;
    unsafe {
        buffer::requirements(size.next_multiple_of(4096), reqs);
        (*reqs).memoryRequirements.alignment = 4096;
    }
}

pub unsafe extern "C" fn memory_requirements(
    _device: VkDevice,
    info: *const VkImageMemoryRequirementsInfo2,
    reqs: *mut VkMemoryRequirements2,
) {
    unsafe {
        let img = from((*info).image);
        if let Some(l) = &(*img).linear {
            return linear_requirements(l.pitch, (*img).vk.extent.height, reqs);
        }
        let v = &(*img).vk;
        let ci = VkImageCreateInfo {
            imageType: v.image_type,
            format: v.format,
            extent: v.extent,
            mipLevels: v.mip_levels,
            arrayLayers: v.array_layers,
            samples: v.samples,
            ..core::mem::zeroed()
        };
        requirements_of(&ci, reqs);
    }
}

pub unsafe extern "C" fn device_memory_requirements(
    _device: VkDevice,
    info: *const VkDeviceImageMemoryRequirements,
    reqs: *mut VkMemoryRequirements2,
) {
    unsafe {
        let ci = &*(*info).pCreateInfo;
        match (
            ci.tiling == VkImageTiling_VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
            format::texture(ci.format),
        ) {
            (true, Some(f)) => {
                linear_requirements(pitch(ci.extent.width, f), ci.extent.height, reqs)
            }
            _ => requirements_of(ci, reqs),
        }
    }
}

/// A linear image's memory: its rows, in the host visible type (its window system maps it).
unsafe fn linear_requirements(pitch: u32, height: u32, reqs: *mut VkMemoryRequirements2) {
    unsafe {
        buffer::requirements(pitch as u64 * height as u64, reqs);
        (*reqs).memoryRequirements.alignment = 4096;
        (*reqs).memoryRequirements.memoryTypeBits = 1 << super::physical::HOST_TYPE;
    }
}

pub unsafe extern "C" fn sparse_requirements(
    _device: VkDevice,
    _info: *const VkImageSparseMemoryRequirementsInfo2,
    count: *mut u32,
    _reqs: *mut VkSparseImageMemoryRequirements2,
) {
    unsafe { *count = 0 };
}

/// (an optimal image's memory holds nothing; a linear one's holds its pixels)
pub unsafe extern "C" fn bind(
    _device: VkDevice,
    count: u32,
    infos: *const VkBindImageMemoryInfo,
) -> VkResult {
    unsafe {
        for i in core::slice::from_raw_parts(infos, count as usize) {
            let img = from(i.image);
            let m = i.memory as usize as *mut Memory;
            if let Some(l) = &mut (*img).linear {
                l.shadow = if super::memory::host_visible(m) {
                    (*m).data.add(i.memoryOffset as usize)
                } else {
                    core::ptr::null_mut()
                };
            }
        }
    }
    VkResult_VK_SUCCESS
}

pub unsafe extern "C" fn modifier_properties(
    _device: VkDevice,
    _image: VkImage,
    props: *mut VkImageDrmFormatModifierPropertiesEXT,
) -> VkResult {
    unsafe { (*props).drmFormatModifier = super::physical::LINEAR };
    VkResult_VK_SUCCESS
}

/// A linear image's rows in its memory (an optimal image has no layout to tell).
pub unsafe extern "C" fn subresource_layout(
    _device: VkDevice,
    image: VkImage,
    _sub: *const VkImageSubresource,
    layout: *mut VkSubresourceLayout,
) {
    unsafe {
        let img = from(image);
        *layout = core::mem::zeroed();
        if let Some(l) = &(*img).linear {
            let size = l.pitch as u64 * (*img).vk.extent.height as u64;
            *layout = VkSubresourceLayout {
                offset: 0,
                size,
                rowPitch: l.pitch as u64,
                arrayPitch: size,
                depthPitch: size,
            };
        }
    }
}

pub fn aspect(aspects: VkImageAspectFlags, format: &Format) -> WGPUTextureAspect {
    let depth = aspects & VkImageAspectFlagBits_VK_IMAGE_ASPECT_DEPTH_BIT != 0;
    let stencil = aspects & VkImageAspectFlagBits_VK_IMAGE_ASPECT_STENCIL_BIT != 0;
    if format.kind == format::Kind::DepthStencil && depth && !stencil {
        WGPUTextureAspect_WGPUTextureAspect_DepthOnly
    } else if format.kind == format::Kind::DepthStencil && stencil && !depth {
        WGPUTextureAspect_WGPUTextureAspect_StencilOnly
    } else {
        WGPUTextureAspect_WGPUTextureAspect_All
    }
}

/// A view of `img`.
pub unsafe fn texture_view(
    img: *mut Image,
    dimension: WGPUTextureViewDimension,
    aspect: WGPUTextureAspect,
    levels: (u32, u32),
    layers: (u32, u32),
) -> WGPUTextureView {
    let desc = WGPUTextureViewDescriptor {
        nextInChain: core::ptr::null_mut(),
        label: webgpu::NO_LABEL,
        format: unsafe { (*img).format.wgpu },
        dimension,
        baseMipLevel: levels.0,
        mipLevelCount: levels.1,
        baseArrayLayer: layers.0,
        arrayLayerCount: layers.1,
        aspect,
        usage: 0,
    };
    unsafe { wgpuTextureCreateView((*img).texture, &desc) }
}

pub unsafe extern "C" fn create_view(
    device: VkDevice,
    info: *const VkImageViewCreateInfo,
    alloc: *const VkAllocationCallbacks,
    out: *mut VkImageView,
) -> VkResult {
    unsafe {
        let v = vk_image_view_create(
            device as *mut vk_device,
            info,
            alloc,
            size_of::<ImageView>(),
        ) as *mut ImageView;
        if v.is_null() {
            return VkResult_VK_ERROR_OUT_OF_HOST_MEMORY;
        }
        let vk = &(*v).vk;
        let img = vk.image as *mut Image;
        let dimension = match vk.view_type {
            VkImageViewType_VK_IMAGE_VIEW_TYPE_1D => {
                WGPUTextureViewDimension_WGPUTextureViewDimension_1D
            }
            VkImageViewType_VK_IMAGE_VIEW_TYPE_2D_ARRAY => {
                WGPUTextureViewDimension_WGPUTextureViewDimension_2DArray
            }
            VkImageViewType_VK_IMAGE_VIEW_TYPE_CUBE => {
                WGPUTextureViewDimension_WGPUTextureViewDimension_Cube
            }
            VkImageViewType_VK_IMAGE_VIEW_TYPE_CUBE_ARRAY => {
                WGPUTextureViewDimension_WGPUTextureViewDimension_CubeArray
            }
            VkImageViewType_VK_IMAGE_VIEW_TYPE_3D => {
                WGPUTextureViewDimension_WGPUTextureViewDimension_3D
            }
            // (WebGPU has no 1D array: a 1D array image's view is 2D array of height 1 only if the texture is 2D)
            _ => WGPUTextureViewDimension_WGPUTextureViewDimension_2D,
        };
        let a = aspect(vk.aspects, (*img).format);
        (*v).view = texture_view(
            img,
            dimension,
            a,
            (vk.base_mip_level, vk.level_count),
            (vk.base_array_layer, vk.layer_count),
        );
        let attachment = VkImageUsageFlagBits_VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT
            | VkImageUsageFlagBits_VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT;
        (*v).attachment = if (*img).vk.usage & attachment as u64 != 0 && (*img).format.renderable {
            texture_view(
                img,
                WGPUTextureViewDimension_WGPUTextureViewDimension_2D,
                WGPUTextureAspect_WGPUTextureAspect_All,
                (vk.base_mip_level, 1),
                (vk.base_array_layer, 1),
            )
        } else {
            core::ptr::null_mut()
        };
        *out = v as usize as VkImageView;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn destroy_view(
    device: VkDevice,
    handle: VkImageView,
    alloc: *const VkAllocationCallbacks,
) {
    let v = view_from(handle);
    if v.is_null() {
        return;
    }
    unsafe {
        wgpuTextureViewRelease((*v).view);
        if !(*v).attachment.is_null() {
            wgpuTextureViewRelease((*v).attachment);
        }
        vk_image_view_destroy(device as *mut vk_device, alloc, &mut (*v).vk);
    }
}
