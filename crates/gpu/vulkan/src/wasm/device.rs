//! The device and its one queue. A submission runs nothing yet: its signals are signaled at once (drawing comes next).

use core::ffi::c_char;

use tm_mesa_sys::*;

use super::entry;
use super::instance::{zalloc, zfree};

#[repr(C)]
pub struct Device {
    pub vk: vk_device,
    pub queue: vk_queue,
}

pub unsafe extern "C" fn create(
    pdev: VkPhysicalDevice,
    info: *const VkDeviceCreateInfo,
    alloc: *const VkAllocationCallbacks,
    out: *mut VkDevice,
) -> VkResult {
    unsafe {
        let pdev = pdev as *mut vk_physical_device;
        let alloc = if alloc.is_null() {
            &(*(*pdev).instance).alloc as *const _
        } else {
            alloc
        };
        let dev = zalloc::<Device>();
        let mut dispatch: vk_device_dispatch_table = core::mem::zeroed();
        vk_device_dispatch_table_from_entrypoints(&mut dispatch, &entry::DEVICE, true);
        vk_device_dispatch_table_from_entrypoints(
            &mut dispatch,
            &vk_common_device_entrypoints,
            false,
        );
        let r = vk_device_init(&mut (*dev).vk, pdev, &dispatch, info, alloc);
        if r != VkResult_VK_SUCCESS {
            zfree(dev);
            return r;
        }
        // the one queue (family 0, index 0), if asked for
        let queues = core::slice::from_raw_parts(
            (*info).pQueueCreateInfos,
            (*info).queueCreateInfoCount as usize,
        );
        if let Some(q) = queues
            .iter()
            .find(|q| q.queueFamilyIndex == 0 && q.queueCount > 0)
        {
            let r = vk_queue_init(&mut (*dev).queue, &mut (*dev).vk, q, 0);
            if r != VkResult_VK_SUCCESS {
                vk_device_finish(&mut (*dev).vk);
                zfree(dev);
                return r;
            }
            (*dev).queue.driver_submit = Some(submit);
        }
        *out = dev as VkDevice;
        VkResult_VK_SUCCESS
    }
}

pub unsafe extern "C" fn destroy(device: VkDevice, _alloc: *const VkAllocationCallbacks) {
    if device.is_null() {
        return;
    }
    let dev = device as *mut Device;
    unsafe {
        if (*dev).queue.driver_submit.is_some() {
            vk_queue_finish(&mut (*dev).queue);
        }
        vk_device_finish(&mut (*dev).vk);
        zfree(dev);
    }
}

pub unsafe extern "C" fn proc_addr(device: VkDevice, name: *const c_char) -> PFN_vkVoidFunction {
    unsafe { vk_device_get_proc_addr(device as *const vk_device, name) }
}

/// A submission: nothing runs yet, so its signals are signaled now (what it waits for was signaled when submitted).
unsafe extern "C" fn submit(queue: *mut vk_queue, s: *mut vk_queue_submit) -> VkResult {
    unsafe {
        let device = (*queue).base.device;
        let signals = core::slice::from_raw_parts((*s).signals, (*s).signal_count as usize);
        for sig in signals {
            let r = vk_sync_signal(device, sig.sync, sig.signal_value);
            if r != VkResult_VK_SUCCESS {
                return r;
            }
        }
        VkResult_VK_SUCCESS
    }
}
