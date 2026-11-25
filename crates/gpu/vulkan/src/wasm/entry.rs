//! The driver's entry points: `vkGetInstanceProcAddr` (the symbol vkr links to) and the tables of what the driver
//! implements, by level, which the runtime's dispatch tables are made from (the runtime's common entry points fill the
//! rest).

use core::ffi::c_char;

use tm_mesa_sys::*;

use super::{
    buffer, command, copy, descriptor, device, draw, image, instance, memory, physical, render,
    sampler, sync,
};

/// The instance's entry points (the global ones too: `vkCreateInstance` and the enumerations).
pub static INSTANCE: vk_instance_entrypoint_table = vk_instance_entrypoint_table {
    CreateInstance: Some(instance::create),
    DestroyInstance: Some(instance::destroy),
    EnumerateInstanceVersion: Some(instance::version),
    EnumerateInstanceExtensionProperties: Some(instance::extensions),
    GetInstanceProcAddr: Some(vkGetInstanceProcAddr),
    ..unsafe { core::mem::zeroed() }
};

/// The physical device's.
pub static PHYSICAL_DEVICE: vk_physical_device_entrypoint_table =
    vk_physical_device_entrypoint_table {
        GetPhysicalDeviceQueueFamilyProperties2: Some(physical::queue_families),
        GetPhysicalDeviceMemoryProperties2: Some(physical::memory),
        GetPhysicalDeviceFormatProperties2: Some(physical::format),
        GetPhysicalDeviceImageFormatProperties2: Some(physical::image_format),
        GetPhysicalDeviceSparseImageFormatProperties2: Some(physical::sparse_image_format),
        GetPhysicalDeviceExternalBufferProperties: Some(physical::external_buffer),
        GetPhysicalDeviceExternalSemaphoreProperties: Some(physical::external_semaphore),
        GetPhysicalDeviceExternalFenceProperties: Some(physical::external_fence),
        CreateDevice: Some(device::create),
        ..unsafe { core::mem::zeroed() }
    };

/// The device's.
pub static DEVICE: vk_device_entrypoint_table = vk_device_entrypoint_table {
    GetDeviceProcAddr: Some(device::proc_addr),
    DestroyDevice: Some(device::destroy),
    AllocateMemory: Some(memory::allocate),
    FreeMemory: Some(memory::free_memory),
    MapMemory2KHR: Some(memory::map),
    UnmapMemory2KHR: Some(memory::unmap),
    GetMemoryFdKHR: Some(memory::fd),
    WaitForFences: Some(sync::wait_for_fences),
    CreateBuffer: Some(buffer::create),
    DestroyBuffer: Some(buffer::destroy),
    GetBufferMemoryRequirements2: Some(buffer::memory_requirements),
    GetDeviceBufferMemoryRequirements: Some(buffer::device_memory_requirements),
    BindBufferMemory2: Some(buffer::bind),
    CreateImage: Some(image::create),
    DestroyImage: Some(image::destroy),
    GetImageMemoryRequirements2: Some(image::memory_requirements),
    GetDeviceImageMemoryRequirements: Some(image::device_memory_requirements),
    GetImageSparseMemoryRequirements2: Some(image::sparse_requirements),
    BindImageMemory2: Some(image::bind),
    GetImageSubresourceLayout: Some(image::subresource_layout),
    CreateImageView: Some(image::create_view),
    DestroyImageView: Some(image::destroy_view),
    CreateSampler: Some(sampler::create),
    DestroySampler: Some(sampler::destroy),
    BeginCommandBuffer: Some(command::begin),
    EndCommandBuffer: Some(command::end),
    CmdPipelineBarrier2: Some(command::barrier),
    CmdBeginRendering: Some(render::begin),
    CmdEndRendering: Some(render::end),
    CmdCopyBuffer2: Some(copy::copy_buffer),
    CmdCopyBufferToImage2: Some(copy::copy_buffer_to_image),
    CmdCopyImageToBuffer2: Some(copy::copy_image_to_buffer),
    CmdCopyImage2: Some(copy::copy_image),
    CmdFillBuffer: Some(copy::fill_buffer),
    CmdUpdateBuffer: Some(copy::update_buffer),
    CmdClearColorImage: Some(copy::clear_color_image),
    CmdClearDepthStencilImage: Some(copy::clear_depth_stencil_image),
    CreateDescriptorSetLayout: Some(descriptor::create_layout),
    GetDescriptorSetLayoutSupport: Some(descriptor::layout_support),
    CreateDescriptorPool: Some(descriptor::create_pool),
    DestroyDescriptorPool: Some(descriptor::destroy_pool),
    ResetDescriptorPool: Some(descriptor::reset_pool),
    AllocateDescriptorSets: Some(descriptor::allocate),
    FreeDescriptorSets: Some(descriptor::free),
    UpdateDescriptorSets: Some(descriptor::update),
    CmdBindDescriptorSets2: Some(draw::bind_sets),
    CmdBindDescriptorSets2KHR: Some(draw::bind_sets),
    CmdBindVertexBuffers2: Some(draw::bind_vertex_buffers),
    CmdBindIndexBuffer2: Some(draw::bind_index_buffer),
    CmdBindIndexBuffer2KHR: Some(draw::bind_index_buffer),
    CmdPushConstants2: Some(draw::push_constants),
    CmdPushConstants2KHR: Some(draw::push_constants),
    CmdDraw: Some(draw::draw),
    CmdDrawIndexed: Some(draw::draw_indexed),
    CmdDrawIndirect: Some(draw::draw_indirect),
    CmdDrawIndexedIndirect: Some(draw::draw_indexed_indirect),
    ..unsafe { core::mem::zeroed() }
};

/// Where an entry point is: the global and instance ones, and the others (as trampolines into the dispatch tables of
/// the object passed).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn vkGetInstanceProcAddr(
    instance: VkInstance,
    name: *const c_char,
) -> PFN_vkVoidFunction {
    unsafe { vk_instance_get_proc_addr(instance as *const vk_instance, &INSTANCE, name) }
}
