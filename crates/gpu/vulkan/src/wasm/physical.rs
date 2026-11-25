//! The physical device: the browser's WebGPU device, described to Vulkan from its limits. One queue family (graphics,
//! compute, transfer; one queue); one memory heap with a device-local type and a host-visible, coherent, cached one
//! (all of it is the module's memory until drawing copies it to WebGPU).

use tm_mesa_sys::*;
use tm_webgpu_sys as wgpu;

use super::instance::{API_VERSION, zalloc, zfree};
use super::{entry, sync};

#[repr(C)]
pub struct PhysicalDevice {
    pub vk: vk_physical_device,
}

/// The memory heap's size (the module's memory holds it).
const HEAP: u64 = 1 << 30;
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
        ext.__bindgen_anon_1.__bindgen_anon_1.KHR_external_memory_fd = true;
        let mut features: vk_features = core::mem::zeroed();
        // (WebGPU's accesses are always bounded)
        features.robustBufferAccess = true;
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
        m.memoryHeapCount = 1;
        m.memoryHeaps[0] = VkMemoryHeap {
            size: HEAP,
            flags: VkMemoryHeapFlagBits_VK_MEMORY_HEAP_DEVICE_LOCAL_BIT,
        };
        m.memoryTypeCount = 2;
        m.memoryTypes[0] = VkMemoryType {
            propertyFlags: DEVICE_LOCAL,
            heapIndex: 0,
        };
        m.memoryTypes[1] = VkMemoryType {
            propertyFlags: HOST,
            heapIndex: 0,
        };
    }
}

/// (formats come with drawing)
pub unsafe extern "C" fn format(
    _pdev: VkPhysicalDevice,
    _format: VkFormat,
    props: *mut VkFormatProperties2,
) {
    unsafe { (*props).formatProperties = core::mem::zeroed() };
}

pub unsafe extern "C" fn image_format(
    _pdev: VkPhysicalDevice,
    _info: *const VkPhysicalDeviceImageFormatInfo2,
    _props: *mut VkImageFormatProperties2,
) -> VkResult {
    VkResult_VK_ERROR_FORMAT_NOT_SUPPORTED
}

pub unsafe extern "C" fn sparse_image_format(
    _pdev: VkPhysicalDevice,
    _info: *const VkPhysicalDeviceSparseImageFormatInfo2,
    count: *mut u32,
    _props: *mut VkSparseImageFormatProperties2,
) {
    unsafe { *count = 0 };
}

/// Memory exports as an opaque fd (the module's memory descriptors); nothing else.
pub unsafe extern "C" fn external_buffer(
    _pdev: VkPhysicalDevice,
    info: *const VkPhysicalDeviceExternalBufferInfo,
    props: *mut VkExternalBufferProperties,
) {
    unsafe {
        let opaque =
            VkExternalMemoryHandleTypeFlagBits_VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
        let p = &mut (*props).externalMemoryProperties;
        *p = core::mem::zeroed();
        if (*info).handleType == opaque {
            p.externalMemoryFeatures =
                VkExternalMemoryFeatureFlagBits_VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT
                    | VkExternalMemoryFeatureFlagBits_VK_EXTERNAL_MEMORY_FEATURE_IMPORTABLE_BIT;
            p.exportFromImportedHandleTypes = opaque;
            p.compatibleHandleTypes = opaque;
        }
    }
}

pub unsafe extern "C" fn external_semaphore(
    _pdev: VkPhysicalDevice,
    _info: *const VkPhysicalDeviceExternalSemaphoreInfo,
    props: *mut VkExternalSemaphoreProperties,
) {
    unsafe {
        (*props).exportFromImportedHandleTypes = 0;
        (*props).compatibleHandleTypes = 0;
        (*props).externalSemaphoreFeatures = 0;
    }
}

pub unsafe extern "C" fn external_fence(
    _pdev: VkPhysicalDevice,
    _info: *const VkPhysicalDeviceExternalFenceInfo,
    props: *mut VkExternalFenceProperties,
) {
    unsafe {
        (*props).exportFromImportedHandleTypes = 0;
        (*props).compatibleHandleTypes = 0;
        (*props).externalFenceFeatures = 0;
    }
}
