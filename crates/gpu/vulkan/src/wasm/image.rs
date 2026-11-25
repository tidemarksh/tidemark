//! Images and their views: each image a WebGPU texture, made with it (its memory holds nothing: optimal tiling only,
//! the format table offers no linear image). A view is a WebGPU view as Vulkan describes it, and, for rendering, a
//! view of one mip level and layer (WebGPU's attachments are those).

use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::buffer;
use super::format::{self, Format};
use super::webgpu;

#[repr(C)]
pub struct Image {
    pub vk: vk_image,
    pub texture: WGPUTexture,
    pub format: &'static Format,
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
        let v = &(*from((*info).image)).vk;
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
    unsafe { requirements_of(&*(*info).pCreateInfo, reqs) }
}

pub unsafe extern "C" fn sparse_requirements(
    _device: VkDevice,
    _info: *const VkImageSparseMemoryRequirementsInfo2,
    count: *mut u32,
    _reqs: *mut VkSparseImageMemoryRequirements2,
) {
    unsafe { *count = 0 };
}

/// (an image's memory holds nothing)
pub unsafe extern "C" fn bind(
    _device: VkDevice,
    _count: u32,
    _infos: *const VkBindImageMemoryInfo,
) -> VkResult {
    VkResult_VK_SUCCESS
}

/// (optimal tiling only: no layout to tell)
pub unsafe extern "C" fn subresource_layout(
    _device: VkDevice,
    _image: VkImage,
    _sub: *const VkImageSubresource,
    layout: *mut VkSubresourceLayout,
) {
    unsafe { *layout = core::mem::zeroed() };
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
