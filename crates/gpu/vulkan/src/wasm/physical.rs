//! The physical device: the browser's WebGPU device, described to Vulkan from its limits. One queue family (graphics,
//! compute, transfer; one queue); one memory heap with a device-local type and a host-visible, coherent, cached one
//! (all of it is the module's memory until drawing copies it to WebGPU).

use tm_mesa_sys::*;
use tm_webgpu_sys as wgpu;

use super::format::{self, Kind};
use super::instance::{API_VERSION, zalloc, zfree};
use super::{chain, entry, memory, sync};

#[repr(C)]
pub struct PhysicalDevice {
    pub vk: vk_physical_device,
}

/// The host visible memory type's index.
pub const HOST_TYPE: u32 = 1;
/// The largest 2D texture (WebGPU's default limit).
const MAX_2D: u32 = 8192;

/// The device-local heap's size (what is bound to it lives in WebGPU only).
const HEAP: u64 = 1 << 30;

/// The host visible heap's size: the pool's (its memory is shared with the guest), or the device-local heap's without
/// one (the driver run on its own).
fn host_heap() -> u64 {
    match tm_gpu_rt::pool::size() {
        0 => HEAP,
        n => n as u64,
    }
}
/// The memory types: device-local; and host-visible, coherent, cached (device-local too: there is one memory).
const DEVICE_LOCAL: u32 = VkMemoryPropertyFlagBits_VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT;
const HOST: u32 = DEVICE_LOCAL
    | VkMemoryPropertyFlagBits_VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT
    | VkMemoryPropertyFlagBits_VK_MEMORY_PROPERTY_HOST_COHERENT_BIT
    | VkMemoryPropertyFlagBits_VK_MEMORY_PROPERTY_HOST_CACHED_BIT;

/// The syncs it has (the runtime's list, ending in null).
struct Types([*const vk_sync_type; 2]);
// SAFETY: pointers to a static, never written
unsafe impl Sync for Types {}
static SYNC_TYPES: Types = Types([&sync::TYPE, core::ptr::null()]);

/// The C string `s` into `out` (cut to fit, ending in 0).
fn name(out: &mut [core::ffi::c_char], s: &str) {
    let n = s.len().min(out.len() - 1);
    for (o, b) in out.iter_mut().zip(s.bytes().take(n)) {
        *o = b as core::ffi::c_char;
    }
    out[n] = 0;
}

/// The properties, from WebGPU's limits.
fn properties() -> vk_properties {
    let mut l: wgpu::WGPULimits = unsafe { core::mem::zeroed() };
    unsafe { wgpu::wgpuDeviceGetLimits(wgpu::emscripten_webgpu_get_device(), &mut l) };
    let mut p: vk_properties = unsafe { core::mem::zeroed() };
    p.apiVersion = API_VERSION;
    p.driverVersion = 1;
    // (Mesa's vendor id, as Mesa's drivers without a vendor of their own have)
    p.vendorID = 0x10005;
    p.deviceType = VkPhysicalDeviceType_VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU;
    name(&mut p.deviceName, "Tidemark WebGPU");
    p.pipelineCacheUUID = *b"tidemark-webgpu1";
    p.deviceUUID = *b"tidemark-device1";
    p.driverUUID = *b"tidemark-driver1";
    name(&mut p.driverName, "Tidemark WebGPU");
    name(&mut p.driverInfo, "on the browser's WebGPU");
    let d2 = l.maxTextureDimension2D;
    p.maxImageDimension1D = l.maxTextureDimension1D;
    p.maxImageDimension2D = d2;
    p.maxImageDimension3D = l.maxTextureDimension3D;
    p.maxImageDimensionCube = d2;
    p.maxImageArrayLayers = l.maxTextureArrayLayers;
    p.maxTexelBufferElements = 65536;
    p.maxUniformBufferRange = l.maxUniformBufferBindingSize.min(u32::MAX as u64) as u32;
    p.maxStorageBufferRange = l.maxStorageBufferBindingSize.min(u32::MAX as u64) as u32;
    p.maxPushConstantsSize = 128;
    p.maxMemoryAllocationCount = 4096;
    p.maxSamplerAllocationCount = 4000;
    p.bufferImageGranularity = 1;
    p.maxBoundDescriptorSets = l.maxBindGroups;
    p.maxPerStageDescriptorSamplers = l.maxSamplersPerShaderStage;
    p.maxPerStageDescriptorUniformBuffers = l.maxUniformBuffersPerShaderStage;
    p.maxPerStageDescriptorStorageBuffers = l.maxStorageBuffersPerShaderStage;
    p.maxPerStageDescriptorSampledImages = l.maxSampledTexturesPerShaderStage;
    p.maxPerStageDescriptorStorageImages = l.maxStorageTexturesPerShaderStage;
    p.maxPerStageDescriptorInputAttachments = 4;
    p.maxPerStageResources = 128;
    p.maxDescriptorSetSamplers = l.maxSamplersPerShaderStage * 4;
    p.maxDescriptorSetUniformBuffers = l.maxUniformBuffersPerShaderStage * 4;
    p.maxDescriptorSetUniformBuffersDynamic = l.maxDynamicUniformBuffersPerPipelineLayout;
    p.maxDescriptorSetStorageBuffers = l.maxStorageBuffersPerShaderStage * 4;
    p.maxDescriptorSetStorageBuffersDynamic = l.maxDynamicStorageBuffersPerPipelineLayout;
    p.maxDescriptorSetSampledImages = l.maxSampledTexturesPerShaderStage * 4;
    p.maxDescriptorSetStorageImages = l.maxStorageTexturesPerShaderStage * 4;
    p.maxDescriptorSetInputAttachments = 4;
    p.maxVertexInputAttributes = l.maxVertexAttributes;
    p.maxVertexInputBindings = l.maxVertexBuffers;
    p.maxVertexInputAttributeOffset = 2047;
    p.maxVertexInputBindingStride = l.maxVertexBufferArrayStride;
    p.maxVertexOutputComponents = l.maxInterStageShaderVariables * 4;
    p.maxFragmentInputComponents = l.maxInterStageShaderVariables * 4;
    p.maxFragmentOutputAttachments = l.maxColorAttachments;
    p.maxFragmentCombinedOutputResources =
        l.maxColorAttachments + l.maxStorageBuffersPerShaderStage;
    p.maxComputeSharedMemorySize = l.maxComputeWorkgroupStorageSize;
    p.maxComputeWorkGroupCount = [l.maxComputeWorkgroupsPerDimension; 3];
    p.maxComputeWorkGroupInvocations = l.maxComputeInvocationsPerWorkgroup;
    p.maxComputeWorkGroupSize = [
        l.maxComputeWorkgroupSizeX,
        l.maxComputeWorkgroupSizeY,
        l.maxComputeWorkgroupSizeZ,
    ];
    p.subPixelPrecisionBits = 4;
    p.subTexelPrecisionBits = 4;
    p.mipmapPrecisionBits = 4;
    p.maxDrawIndexedIndexValue = u32::MAX;
    p.maxDrawIndirectCount = 1;
    p.maxSamplerLodBias = 2.0;
    p.maxSamplerAnisotropy = 16.0;
    p.maxViewports = 1;
    p.maxViewportDimensions = [d2, d2];
    p.viewportBoundsRange = [-2.0 * d2 as f32, 2.0 * d2 as f32 - 1.0];
    p.minMemoryMapAlignment = 64;
    p.minTexelBufferOffsetAlignment = 256;
    p.minUniformBufferOffsetAlignment = l.minUniformBufferOffsetAlignment as u64;
    p.minStorageBufferOffsetAlignment = l.minStorageBufferOffsetAlignment as u64;
    p.minTexelOffset = -8;
    p.maxTexelOffset = 7;
    p.minTexelGatherOffset = -8;
    p.maxTexelGatherOffset = 7;
    p.minInterpolationOffset = -0.5;
    p.maxInterpolationOffset = 0.4375;
    p.subPixelInterpolationOffsetBits = 4;
    p.maxFramebufferWidth = d2;
    p.maxFramebufferHeight = d2;
    p.maxFramebufferLayers = 1;
    let counts =
        VkSampleCountFlagBits_VK_SAMPLE_COUNT_1_BIT | VkSampleCountFlagBits_VK_SAMPLE_COUNT_4_BIT;
    p.framebufferColorSampleCounts = counts;
    p.framebufferDepthSampleCounts = counts;
    p.framebufferStencilSampleCounts = counts;
    p.framebufferNoAttachmentsSampleCounts = counts;
    p.maxColorAttachments = l.maxColorAttachments;
    p.sampledImageColorSampleCounts = counts;
    p.sampledImageIntegerSampleCounts = VkSampleCountFlagBits_VK_SAMPLE_COUNT_1_BIT;
    p.sampledImageDepthSampleCounts = counts;
    p.sampledImageStencilSampleCounts = counts;
    p.storageImageSampleCounts = VkSampleCountFlagBits_VK_SAMPLE_COUNT_1_BIT;
    p.maxSampleMaskWords = 1;
    p.timestampPeriod = 1.0;
    p.discreteQueuePriorities = 2;
    p.pointSizeRange = [1.0, 1.0];
    p.lineWidthRange = [1.0, 1.0];
    p.pointSizeGranularity = 0.0;
    p.lineWidthGranularity = 0.0;
    p.standardSampleLocations = 1;
    p.optimalBufferCopyOffsetAlignment = 256;
    p.optimalBufferCopyRowPitchAlignment = 256;
    p.nonCoherentAtomSize = 64;
    // Vulkan 1.1
    p.subgroupSize = 1;
    p.subgroupSupportedStages = VkShaderStageFlagBits_VK_SHADER_STAGE_COMPUTE_BIT;
    p.subgroupSupportedOperations = VkSubgroupFeatureFlagBits_VK_SUBGROUP_FEATURE_BASIC_BIT;
    p.pointClippingBehavior = VkPointClippingBehavior_VK_POINT_CLIPPING_BEHAVIOR_ALL_CLIP_PLANES;
    p.maxMultiviewViewCount = 1;
    p.maxMultiviewInstanceIndex = 0;
    p.maxPerSetDescriptors = 1024;
    p.maxMemoryAllocationSize = HEAP;
    p
}

/// The runtime asks for the physical devices: there is one.
pub unsafe extern "C" fn enumerate(instance: *mut vk_instance) -> VkResult {
    unsafe {
        let pdev = zalloc::<PhysicalDevice>();
        let mut dispatch: vk_physical_device_dispatch_table = core::mem::zeroed();
        vk_physical_device_dispatch_table_from_entrypoints(
            &mut dispatch,
            &entry::PHYSICAL_DEVICE,
            true,
        );
        vk_physical_device_dispatch_table_from_entrypoints(
            &mut dispatch,
            &vk_common_physical_device_entrypoints,
            false,
        );
        let mut ext: vk_device_extension_table = core::mem::zeroed();
        let e = &mut ext.__bindgen_anon_1.__bindgen_anon_1;
        e.KHR_external_memory_fd = true;
        // (the guest's swapchains: its images go to its window system as dma-bufs, linear)
        e.EXT_external_memory_dma_buf = true;
        e.EXT_image_drm_format_modifier = true;
        e.EXT_queue_family_foreign = true;
        e.KHR_image_format_list = true;
        e.KHR_external_semaphore_fd = true;
        let mut features: vk_features = core::mem::zeroed();
        // (WebGPU's accesses are always bounded)
        features.robustBufferAccess = true;
        // (what WebGPU has without asking: anisotropic samplers, 32-bit indices, a blend for each attachment)
        features.samplerAnisotropy = true;
        features.fullDrawIndexUint32 = true;
        features.independentBlend = true;
        let props = properties();
        let r = vk_physical_device_init(
            &mut (*pdev).vk,
            instance,
            &ext,
            &features,
            &props,
            &dispatch,
        );
        if r != VkResult_VK_SUCCESS {
            zfree(pdev);
            return r;
        }
        (*pdev).vk.supported_sync_types = SYNC_TYPES.0.as_ptr();
        // (the runtime's list: list_addtail, which is inline in C)
        let list = &mut (*instance).physical_devices.list;
        let link = &mut (*pdev).vk.link;
        link.next = list;
        link.prev = list.prev;
        (*list.prev).next = link;
        list.prev = link;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn destroy(pdev: *mut vk_physical_device) {
    unsafe {
        vk_physical_device_finish(pdev);
        zfree(pdev as *mut PhysicalDevice);
    }
}

pub unsafe extern "C" fn queue_families(
    _pdev: VkPhysicalDevice,
    count: *mut u32,
    props: *mut VkQueueFamilyProperties2,
) {
    unsafe {
        if props.is_null() {
            *count = 1;
            return;
        }
        if *count == 0 {
            return;
        }
        *count = 1;
        let flags = VkQueueFlagBits_VK_QUEUE_GRAPHICS_BIT
            | VkQueueFlagBits_VK_QUEUE_COMPUTE_BIT
            | VkQueueFlagBits_VK_QUEUE_TRANSFER_BIT;
        (*props).queueFamilyProperties = VkQueueFamilyProperties {
            queueFlags: flags,
            queueCount: 1,
            timestampValidBits: 0,
            minImageTransferGranularity: VkExtent3D {
                width: 1,
                height: 1,
                depth: 1,
            },
        };
    }
}

pub unsafe extern "C" fn memory(
    _pdev: VkPhysicalDevice,
    props: *mut VkPhysicalDeviceMemoryProperties2,
) {
    unsafe {
        let m = &mut (*props).memoryProperties;
        *m = core::mem::zeroed();
        // (two heaps: device-local memory, in WebGPU; host visible memory, the pool's)
        m.memoryHeapCount = 2;
        m.memoryHeaps[0] = VkMemoryHeap {
            size: HEAP,
            flags: VkMemoryHeapFlagBits_VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
        };
        m.memoryHeaps[1] = VkMemoryHeap {
            size: host_heap(),
            flags: VkMemoryHeapFlagBits_VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
        };
        m.memoryTypeCount = 2;
        m.memoryTypes[0] = VkMemoryType {
            propertyFlags: DEVICE_LOCAL,
            heapIndex: 0,
        };
        m.memoryTypes[1] = VkMemoryType {
            propertyFlags: HOST,
            heapIndex: 1,
        };
    }
}

/// What a format can do, from what WebGPU allows of it (optimal tiling only; buffers: vertex input).
fn features(f: VkFormat) -> VkFormatProperties {
    let mut optimal = 0u32;
    if let Some(t) = format::texture(f) {
        optimal |= VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT;
        if t.filterable && t.is_color() {
            optimal |= VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR_BIT;
        }
        if t.renderable && t.is_color() {
            optimal |= VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT;
            if t.kind == Kind::Float {
                optimal |= VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BLEND_BIT;
            }
        }
        if !t.is_color() {
            optimal |= VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT;
        }
        if t.copy_src {
            optimal |= VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_TRANSFER_SRC_BIT;
        }
        if t.copy_dst {
            optimal |= VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_TRANSFER_DST_BIT;
        }
    }
    let buffer = if format::vertex(f).is_some() {
        VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_VERTEX_BUFFER_BIT
    } else {
        0
    };
    VkFormatProperties {
        linearTilingFeatures: 0,
        optimalTilingFeatures: optimal,
        bufferFeatures: buffer,
    }
}

/// The one DRM format modifier: linear.
pub const LINEAR: u64 = 0;

pub unsafe extern "C" fn format(
    _pdev: VkPhysicalDevice,
    f: VkFormat,
    props: *mut VkFormatProperties2,
) {
    unsafe {
        let p = features(f);
        (*props).formatProperties = p;
        // the modifiers: linear, for colour formats (what a swapchain's images are)
        if let Some(list) = chain::find(
            (*props).pNext,
            VkStructureType_VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
        ) {
            let list = list as *mut VkDrmFormatModifierPropertiesListEXT;
            let color = format::texture(f).is_some_and(|t| t.is_color());
            let count = if color { 1 } else { 0 };
            if !(*list).pDrmFormatModifierProperties.is_null()
                && (*list).drmFormatModifierCount >= count
                && color
            {
                *(*list).pDrmFormatModifierProperties = VkDrmFormatModifierPropertiesEXT {
                    drmFormatModifier: LINEAR,
                    drmFormatModifierPlaneCount: 1,
                    drmFormatModifierTilingFeatures: p.optimalTilingFeatures,
                };
            }
            (*list).drmFormatModifierCount = count;
        }
    }
}

pub unsafe extern "C" fn image_format(
    _pdev: VkPhysicalDevice,
    info: *const VkPhysicalDeviceImageFormatInfo2,
    props: *mut VkImageFormatProperties2,
) -> VkResult {
    unsafe {
        let i = &*info;
        let Some(t) = format::texture(i.format) else {
            return VkResult_VK_ERROR_FORMAT_NOT_SUPPORTED;
        };
        // optimal, or linear by its DRM modifier (colour, 2D, one level and layer: a swapchain's image)
        let modifier = i.tiling == VkImageTiling_VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT;
        if modifier {
            let linear = chain::find(i.pNext, VkStructureType_VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT)
                .is_some_and(|m| (*(m as *const VkPhysicalDeviceImageDrmFormatModifierInfoEXT)).drmFormatModifier == LINEAR);
            if !linear || !t.is_color() || i.type_ != VkImageType_VK_IMAGE_TYPE_2D {
                return VkResult_VK_ERROR_FORMAT_NOT_SUPPORTED;
            }
        } else if i.tiling != VkImageTiling_VK_IMAGE_TILING_OPTIMAL {
            return VkResult_VK_ERROR_FORMAT_NOT_SUPPORTED;
        }
        // as external memory
        if let Some(e) = chain::find(
            i.pNext,
            VkStructureType_VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
        ) {
            let ty = (*(e as *const VkPhysicalDeviceExternalImageFormatInfo)).handleType;
            if ty != 0 && ty & memory::EXTERNAL == 0 {
                return VkResult_VK_ERROR_FORMAT_NOT_SUPPORTED;
            }
            if let Some(out) = chain::find(
                (*props).pNext,
                VkStructureType_VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES,
            ) {
                (*(out as *mut VkExternalImageFormatProperties)).externalMemoryProperties =
                    external_memory(ty);
            }
        }
        let f = features(i.format).optimalTilingFeatures;
        let need = |usage: u32, feature: u32| i.usage & usage == 0 || f & feature != 0;
        let ok = need(
            VkImageUsageFlagBits_VK_IMAGE_USAGE_SAMPLED_BIT,
            VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT,
        ) && need(
            VkImageUsageFlagBits_VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT,
        ) && need(
            VkImageUsageFlagBits_VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT,
            VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_DEPTH_STENCIL_ATTACHMENT_BIT,
        ) && need(
            VkImageUsageFlagBits_VK_IMAGE_USAGE_TRANSFER_SRC_BIT,
            VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_TRANSFER_SRC_BIT,
        ) && need(
            VkImageUsageFlagBits_VK_IMAGE_USAGE_TRANSFER_DST_BIT,
            VkFormatFeatureFlagBits_VK_FORMAT_FEATURE_TRANSFER_DST_BIT,
        ) && i.usage & VkImageUsageFlagBits_VK_IMAGE_USAGE_STORAGE_BIT == 0;
        if !ok {
            return VkResult_VK_ERROR_FORMAT_NOT_SUPPORTED;
        }
        let max = MAX_2D;
        let (extent, layers) = match i.type_ {
            VkImageType_VK_IMAGE_TYPE_1D => (
                VkExtent3D {
                    width: max,
                    height: 1,
                    depth: 1,
                },
                256,
            ),
            VkImageType_VK_IMAGE_TYPE_3D => (
                VkExtent3D {
                    width: 2048,
                    height: 2048,
                    depth: 2048,
                },
                1,
            ),
            _ => (
                VkExtent3D {
                    width: max,
                    height: max,
                    depth: 1,
                },
                256,
            ),
        };
        let multisample =
            i.type_ == VkImageType_VK_IMAGE_TYPE_2D && t.renderable && i.flags == 0 && !modifier;
        (*props).imageFormatProperties = VkImageFormatProperties {
            maxExtent: extent,
            maxMipLevels: if modifier {
                1
            } else {
                32 - max.leading_zeros()
            },
            maxArrayLayers: if modifier { 1 } else { layers },
            sampleCounts: if multisample {
                VkSampleCountFlagBits_VK_SAMPLE_COUNT_1_BIT
                    | VkSampleCountFlagBits_VK_SAMPLE_COUNT_4_BIT
            } else {
                VkSampleCountFlagBits_VK_SAMPLE_COUNT_1_BIT
            },
            maxResourceSize: 1 << 30,
        };
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn sparse_image_format(
    _pdev: VkPhysicalDevice,
    _info: *const VkPhysicalDeviceSparseImageFormatInfo2,
    count: *mut u32,
    _props: *mut VkSparseImageFormatProperties2,
) {
    unsafe { *count = 0 };
}

/// Memory goes out and comes in as an opaque fd or a dma-buf (both the module's memory descriptors).
pub unsafe extern "C" fn external_buffer(
    _pdev: VkPhysicalDevice,
    info: *const VkPhysicalDeviceExternalBufferInfo,
    props: *mut VkExternalBufferProperties,
) {
    unsafe {
        let p = &mut (*props).externalMemoryProperties;
        *p = external_memory((*info).handleType);
    }
}

fn external_memory(handle_type: u32) -> VkExternalMemoryProperties {
    if handle_type & memory::EXTERNAL == 0 {
        return unsafe { core::mem::zeroed() };
    }
    VkExternalMemoryProperties {
        externalMemoryFeatures:
            VkExternalMemoryFeatureFlagBits_VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT
                | VkExternalMemoryFeatureFlagBits_VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT,
        exportFromImportedHandleTypes: memory::EXTERNAL,
        compatibleHandleTypes: memory::EXTERNAL,
    }
}
