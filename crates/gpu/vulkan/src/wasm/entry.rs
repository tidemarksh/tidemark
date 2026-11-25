//! The driver's entry points: `vkGetInstanceProcAddr` (the symbol vkr links to) and the tables of what the driver
//! implements, by level, which the runtime's dispatch tables are made from (the runtime's common entry points fill the
//! rest).

use core::ffi::c_char;

use tm_mesa_sys::*;

use super::{device, instance, memory, physical, sync};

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
