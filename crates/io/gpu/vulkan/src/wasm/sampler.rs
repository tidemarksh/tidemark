//! Samplers: each a WebGPU sampler. WebGPU has no border colour (clamp to border clamps to the edge) and no mirror
//! once.

use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::webgpu;

#[repr(C)]
pub struct Sampler {
    pub vk: vk_sampler,
    pub gpu: WGPUSampler,
}

pub fn from(handle: VkSampler) -> *mut Sampler {
    handle as usize as *mut Sampler
}

fn address(m: VkSamplerAddressMode) -> WGPUAddressMode {
    match m {
        VkSamplerAddressMode_VK_SAMPLER_ADDRESS_MODE_REPEAT => {
            WGPUAddressMode_WGPUAddressMode_Repeat
        }
        VkSamplerAddressMode_VK_SAMPLER_ADDRESS_MODE_MIRRORED_REPEAT => {
            WGPUAddressMode_WGPUAddressMode_MirrorRepeat
        }
        _ => WGPUAddressMode_WGPUAddressMode_ClampToEdge,
    }
}

fn filter(f: VkFilter) -> WGPUFilterMode {
    if f == VkFilter_VK_FILTER_LINEAR {
        WGPUFilterMode_WGPUFilterMode_Linear
    } else {
        WGPUFilterMode_WGPUFilterMode_Nearest
    }
}

pub fn compare(op: VkCompareOp) -> WGPUCompareFunction {
    match op {
        VkCompareOp_VK_COMPARE_OP_NEVER => WGPUCompareFunction_WGPUCompareFunction_Never,
        VkCompareOp_VK_COMPARE_OP_LESS => WGPUCompareFunction_WGPUCompareFunction_Less,
        VkCompareOp_VK_COMPARE_OP_EQUAL => WGPUCompareFunction_WGPUCompareFunction_Equal,
        VkCompareOp_VK_COMPARE_OP_LESS_OR_EQUAL => {
            WGPUCompareFunction_WGPUCompareFunction_LessEqual
        }
        VkCompareOp_VK_COMPARE_OP_GREATER => WGPUCompareFunction_WGPUCompareFunction_Greater,
        VkCompareOp_VK_COMPARE_OP_NOT_EQUAL => WGPUCompareFunction_WGPUCompareFunction_NotEqual,
        VkCompareOp_VK_COMPARE_OP_GREATER_OR_EQUAL => {
            WGPUCompareFunction_WGPUCompareFunction_GreaterEqual
        }
        _ => WGPUCompareFunction_WGPUCompareFunction_Always,
    }
}

pub unsafe extern "C" fn create(
    device: VkDevice,
    info: *const VkSamplerCreateInfo,
    alloc: *const VkAllocationCallbacks,
    out: *mut VkSampler,
) -> VkResult {
    unsafe {
        let s = vk_sampler_create(device as *mut vk_device, info, alloc, size_of::<Sampler>())
            as *mut Sampler;
        if s.is_null() {
            return VkResult_VK_ERROR_OUT_OF_HOST_MEMORY;
        }
        let i = &*info;
        let (mag, min) = (filter(i.magFilter), filter(i.minFilter));
        let mip = if i.mipmapMode == VkSamplerMipmapMode_VK_SAMPLER_MIPMAP_MODE_LINEAR {
            WGPUMipmapFilterMode_WGPUMipmapFilterMode_Linear
        } else {
            WGPUMipmapFilterMode_WGPUMipmapFilterMode_Nearest
        };
        let linear = mag == WGPUFilterMode_WGPUFilterMode_Linear
            && min == WGPUFilterMode_WGPUFilterMode_Linear
            && mip == WGPUMipmapFilterMode_WGPUMipmapFilterMode_Linear;
        // (WebGPU: anisotropy only with every filter linear)
        let anisotropy = if i.anisotropyEnable != 0 && linear {
            i.maxAnisotropy.clamp(1.0, 16.0) as u16
        } else {
            1
        };
        let desc = WGPUSamplerDescriptor {
            nextInChain: core::ptr::null_mut(),
            label: webgpu::NO_LABEL,
            addressModeU: address(i.addressModeU),
            addressModeV: address(i.addressModeV),
            addressModeW: address(i.addressModeW),
            magFilter: mag,
            minFilter: min,
            mipmapFilter: mip,
            lodMinClamp: i.minLod.max(0.0),
            lodMaxClamp: i.maxLod.max(i.minLod.max(0.0)).min(32.0),
            compare: if i.compareEnable != 0 {
                compare(i.compareOp)
            } else {
                WGPUCompareFunction_WGPUCompareFunction_Undefined
            },
            maxAnisotropy: anisotropy,
        };
        (*s).gpu = wgpuDeviceCreateSampler(webgpu::device(), &desc);
        *out = s as usize as VkSampler;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn destroy(
    device: VkDevice,
    handle: VkSampler,
    alloc: *const VkAllocationCallbacks,
) {
    let s = from(handle);
    if s.is_null() {
        return;
    }
    unsafe {
        wgpuSamplerRelease((*s).gpu);
        vk_sampler_destroy(device as *mut vk_device, alloc, &mut (*s).vk);
    }
}
