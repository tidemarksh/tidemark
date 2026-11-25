//! Shaders (Mesa's shader objects): Mesa makes each pipeline's stages into NIR and gives them here together; the
//! compiler (`tm-gpu-wgsl`) writes each as WGSL, which becomes a WebGPU shader module. What WebGPU says of a module it
//! cannot compile goes to the log, with the WGSL.

extern crate alloc;

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use core::ffi::c_void;

use tm_gpu_rt::{Global, log};
use tm_gpu_wgsl::layout::{Layout, Set};
use tm_gpu_wgsl::{Base, Resource, Stage};
use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::command;
use super::descriptor::SetLayout;
use super::webgpu;

#[repr(C)]
pub struct Shader {
    pub vk: vk_shader,
    pub module: WGPUShaderModule,
    pub stage: Stage,
    pub resources: BTreeMap<(u32, u32), Resource>,
    pub vertex_inputs: Vec<(u32, Base)>,
    pub color_outputs: Vec<(u32, Base)>,
    pub layout: Layout,
}

static OPTIONS: Global<Option<nir_shader_compiler_options>> = Global::new(None);

unsafe extern "C" fn nir_options(
    _pdev: *mut vk_physical_device,
    _stage: mesa_shader_stage,
    _rs: *const vk_pipeline_robustness_state,
) -> *const nir_shader_compiler_options {
    OPTIONS.with(|o| o.get_or_insert_with(tm_gpu_wgsl::options) as *const _)
}

unsafe extern "C" fn spirv_options(
    _pdev: *mut vk_physical_device,
    _stage: mesa_shader_stage,
    _rs: *const vk_pipeline_robustness_state,
) -> spirv_to_nir_options {
    let mut o: spirv_to_nir_options = unsafe { core::mem::zeroed() };
    o.environment = nir_spirv_execution_environment_NIR_SPIRV_VULKAN;
    o.ubo_addr_format = nir_address_format_nir_address_format_32bit_index_offset;
    o.ssbo_addr_format = nir_address_format_nir_address_format_32bit_index_offset;
    o.phys_ssbo_addr_format = nir_address_format_nir_address_format_64bit_global;
    o.push_const_addr_format = nir_address_format_nir_address_format_32bit_offset;
    o.shared_addr_format = nir_address_format_nir_address_format_32bit_offset;
    o.task_payload_addr_format = nir_address_format_nir_address_format_32bit_offset;
    o.global_addr_format = nir_address_format_nir_address_format_64bit_global;
    o.temp_addr_format = nir_address_format_nir_address_format_32bit_offset;
    o.constant_addr_format = nir_address_format_nir_address_format_64bit_global;
    o.min_ubo_alignment = 256;
    o.min_ssbo_alignment = 256;
    o
}

/// (the compiler prepares NIR itself)
unsafe extern "C" fn preprocess(
    _pdev: *mut vk_physical_device,
    _nir: *mut nir_shader,
    _rs: *const vk_pipeline_robustness_state,
) {
}

/// (what is compiled does not depend on the graphics state)
unsafe extern "C" fn hash_state(
    _pdev: *mut vk_physical_device,
    _state: *const vk_graphics_pipeline_state,
    _features: *const vk_features,
    _stages: VkShaderStageFlags,
    out: *mut u8,
) {
    unsafe { core::ptr::write_bytes(out, 0, 32) };
}

unsafe extern "C" fn compiled(
    status: WGPUCompilationInfoRequestStatus,
    info: *const WGPUCompilationInfo,
    wgsl: *mut c_void,
    _: *mut c_void,
) {
    unsafe {
        let wgsl = Box::from_raw(wgsl as *mut String);
        if status != WGPUCompilationInfoRequestStatus_WGPUCompilationInfoRequestStatus_Success
            || info.is_null()
        {
            return;
        }
        let messages = core::slice::from_raw_parts((*info).messages, (*info).messageCount);
        let errors: Vec<String> = messages
            .iter()
            .filter(|m| m.type_ == WGPUCompilationMessageType_WGPUCompilationMessageType_Error)
            .map(|m| {
                let text =
                    core::slice::from_raw_parts(m.message.data as *const u8, m.message.length);
                alloc::format!(
                    "{}:{}: {}",
                    m.lineNum,
                    m.linePos,
                    core::str::from_utf8(text).unwrap_or("?")
                )
            })
            .collect();
        if !errors.is_empty() {
            log(
                &alloc::format!(
                    "vulkan: WebGPU could not compile a shader: {}\n{}",
                    errors.join("; "),
                    wgsl
                ),
                true,
            );
        }
    }
}

/// A WebGPU shader module of `wgsl` (what WebGPU says of it, if it fails, goes to the log).
fn module(wgsl: String) -> WGPUShaderModule {
    let source = WGPUShaderSourceWGSL {
        chain: WGPUChainedStruct {
            next: core::ptr::null_mut(),
            sType: WGPUSType_WGPUSType_ShaderSourceWGSL,
        },
        code: WGPUStringView {
            data: wgsl.as_ptr() as *const core::ffi::c_char,
            length: wgsl.len(),
        },
    };
    let desc = WGPUShaderModuleDescriptor {
        nextInChain: &source.chain as *const _ as *mut _,
        label: webgpu::NO_LABEL,
    };
    unsafe {
        let m = wgpuDeviceCreateShaderModule(webgpu::device(), &desc);
        let info = WGPUCompilationInfoCallbackInfo {
            nextInChain: core::ptr::null_mut(),
            mode: WGPUCallbackMode_WGPUCallbackMode_AllowSpontaneous,
            callback: Some(compiled),
            userdata1: Box::into_raw(Box::new(wgsl)) as *mut c_void,
            userdata2: core::ptr::null_mut(),
        };
        wgpuShaderModuleGetCompilationInfo(m, info);
        m
    }
}

/// The layout the shaders are compiled with.
unsafe fn layout_of(info: &vk_shader_compile_info) -> Layout {
    unsafe {
        let mut sets = Vec::new();
        for k in 0..info.set_layout_count as usize {
            let l = *info.set_layouts.add(k) as *mut SetLayout;
            sets.push(if l.is_null() {
                Set::default()
            } else {
                (*l).set.clone()
            });
        }
        let mut push = 0;
        for k in 0..info.push_constant_range_count as usize {
            let r = &*info.push_constant_ranges.add(k);
            push = push.max(r.offset + r.size);
        }
        Layout {
            sets,
            push_constants: push,
        }
    }
}

unsafe extern "C" fn compile(
    device: *mut vk_device,
    count: u32,
    infos: *mut vk_shader_compile_info,
    _state: *const vk_graphics_pipeline_state,
    _features: *const vk_features,
    alloc: *const VkAllocationCallbacks,
    out: *mut *mut vk_shader,
) -> VkResult {
    unsafe {
        let infos = core::slice::from_raw_parts_mut(infos, count as usize);
        let layout = layout_of(&infos[0]);
        let mut stages = Vec::new();
        let mut supported = true;
        for i in infos.iter() {
            match i.stage {
                mesa_shader_stage_MESA_SHADER_VERTEX => stages.push((Stage::Vertex, i.nir)),
                mesa_shader_stage_MESA_SHADER_FRAGMENT => stages.push((Stage::Fragment, i.nir)),
                _ => supported = false,
            }
        }
        let result = if supported {
            tm_gpu_wgsl::translate(&stages, &layout)
        } else {
            Err("a stage WebGPU does not have".into())
        };
        // (the NIR is ours to free)
        for i in infos.iter() {
            ralloc_free(i.nir as *mut c_void);
        }
        let translated = match result {
            Ok(t) => t,
            Err(why) => {
                log(
                    &alloc::format!("vulkan: a shader cannot be translated: {why}"),
                    true,
                );
                for k in 0..count as usize {
                    *out.add(k) = core::ptr::null_mut();
                }
                return VkResult_VK_ERROR_UNKNOWN;
            }
        };
        for (k, t) in translated.into_iter().enumerate() {
            let s = vk_shader_zalloc(device, &OPS, infos[k].stage, alloc, size_of::<Shader>())
                as *mut Shader;
            core::ptr::write(&mut (*s).stage, t.stage);
            core::ptr::write(&mut (*s).resources, t.resources);
            core::ptr::write(&mut (*s).vertex_inputs, t.vertex_inputs);
            core::ptr::write(&mut (*s).color_outputs, t.color_outputs);
            core::ptr::write(&mut (*s).layout, layout.clone());
            (*s).module = module(t.wgsl);
            *out.add(k) = &mut (*s).vk;
        }
        VkResult_VK_SUCCESS
    }
}

unsafe extern "C" fn destroy(
    device: *mut vk_device,
    shader: *mut vk_shader,
    alloc: *const VkAllocationCallbacks,
) {
    unsafe {
        let s = shader as *mut Shader;
        super::pipeline::forget(s);
        wgpuShaderModuleRelease((*s).module);
        core::ptr::drop_in_place(&mut (*s).resources);
        core::ptr::drop_in_place(&mut (*s).vertex_inputs);
        core::ptr::drop_in_place(&mut (*s).color_outputs);
        core::ptr::drop_in_place(&mut (*s).layout);
        vk_shader_free(device, alloc, shader);
    }
}

/// (no binary to keep: the pipeline cache keeps nothing)
unsafe extern "C" fn serialize(
    _device: *mut vk_device,
    _shader: *const vk_shader,
    _blob: *mut blob,
) -> bool {
    false
}

unsafe extern "C" fn executables(
    _device: *mut vk_device,
    _shader: *const vk_shader,
    count: *mut u32,
    _props: *mut VkPipelineExecutablePropertiesKHR,
) -> VkResult {
    unsafe { *count = 0 };
    VkResult_VK_SUCCESS
}

unsafe extern "C" fn statistics(
    _d: *mut vk_device,
    _s: *const vk_shader,
    _i: u32,
    count: *mut u32,
    _st: *mut VkPipelineExecutableStatisticKHR,
) -> VkResult {
    unsafe { *count = 0 };
    VkResult_VK_SUCCESS
}

unsafe extern "C" fn representations(
    _d: *mut vk_device,
    _s: *const vk_shader,
    _i: u32,
    count: *mut u32,
    _r: *mut VkPipelineExecutableInternalRepresentationKHR,
) -> VkResult {
    unsafe { *count = 0 };
    VkResult_VK_SUCCESS
}

static OPS: vk_shader_ops = vk_shader_ops {
    destroy: Some(destroy),
    serialize: Some(serialize),
    get_executable_properties: Some(executables),
    get_executable_statistics: Some(statistics),
    get_executable_internal_representations: Some(representations),
};

unsafe extern "C" fn bind_shaders(
    cmd: *mut vk_command_buffer,
    count: u32,
    stages: *const mesa_shader_stage,
    shaders: *mut *mut vk_shader,
) {
    unsafe {
        let rec = &mut (*(cmd as *mut command::CommandBuffer)).rec;
        for k in 0..count as usize {
            let s = *shaders.add(k) as *mut Shader;
            match *stages.add(k) {
                mesa_shader_stage_MESA_SHADER_VERTEX => rec.draw.vertex = s,
                mesa_shader_stage_MESA_SHADER_FRAGMENT => rec.draw.fragment = s,
                _ => {}
            }
        }
    }
}

unsafe extern "C" fn set_dynamic_state(
    cmd: *mut vk_command_buffer,
    state: *const vk_dynamic_graphics_state,
) {
    unsafe { vk_cmd_set_dynamic_graphics_state(cmd, state) }
}

pub static DEVICE_OPS: vk_device_shader_ops = vk_device_shader_ops {
    get_nir_options: Some(nir_options),
    get_spirv_options: Some(spirv_options),
    preprocess_nir: Some(preprocess),
    hash_state: Some(hash_state),
    compile: Some(compile),
    cmd_bind_shaders: Some(bind_shaders),
    cmd_set_dynamic_graphics_state: Some(set_dynamic_state),
    ..unsafe { core::mem::zeroed() }
};
