//! Syncs (fences, semaphores) on the processor: a value, binary or a timeline, set when the work before it is done.
//! Waiting never blocks the thread (the browser's work finishes between the worker's turns): a wait that is not met
//! says VK_TIMEOUT. vkWaitForFences, called by vkr's threads (fibers of the renderer's one thread), first lets the others
//! run once (`tm_gpu_yield`), so that a caller that waits again does not keep the thread.

use tm_mesa_sys::*;

#[repr(C)]
pub struct Sync {
    pub vk: vk_sync,
    pub value: u64,
}

unsafe extern "C" {
    /// let the renderer's other fibers run (the renderer's entry has it)
    fn tm_gpu_yield();
}

fn value(sync: *mut vk_sync) -> u64 {
    unsafe { (*(sync as *mut Sync)).value }
}

unsafe extern "C" fn init(_device: *mut vk_device, sync: *mut vk_sync, initial: u64) -> VkResult {
    unsafe { (*(sync as *mut Sync)).value = initial };
    VkResult_VK_SUCCESS
}

unsafe extern "C" fn finish(_device: *mut vk_device, _sync: *mut vk_sync) {}

unsafe extern "C" fn signal(_device: *mut vk_device, sync: *mut vk_sync, v: u64) -> VkResult {
    unsafe {
        let binary = (*sync).flags & vk_sync_flags_VK_SYNC_IS_TIMELINE == 0;
        (*(sync as *mut Sync)).value = if binary { 1 } else { v };
    }
    VkResult_VK_SUCCESS
}

unsafe extern "C" fn get_value(
    _device: *mut vk_device,
    sync: *mut vk_sync,
    out: *mut u64,
) -> VkResult {
    unsafe { *out = value(sync) };
    VkResult_VK_SUCCESS
}

unsafe extern "C" fn reset(_device: *mut vk_device, sync: *mut vk_sync) -> VkResult {
    unsafe { (*(sync as *mut Sync)).value = 0 };
    VkResult_VK_SUCCESS
}

/// Whether a wait is met (binary: signaled; timeline: reached its value).
fn met(sync: *mut vk_sync, wait_value: u64) -> bool {
    let binary = unsafe { (*sync).flags } & vk_sync_flags_VK_SYNC_IS_TIMELINE == 0;
    if binary {
        value(sync) != 0
    } else {
        value(sync) >= wait_value
    }
}

unsafe extern "C" fn wait_many(
    _device: *mut vk_device,
    count: u32,
    waits: *const vk_sync_wait,
    flags: vk_sync_wait_flags,
    _abs_timeout_ns: u64,
) -> VkResult {
    let waits = unsafe { core::slice::from_raw_parts(waits, count as usize) };
    // a signal is pending once submitted, and submission happens at once here
    if flags & vk_sync_wait_flags_VK_SYNC_WAIT_PENDING != 0 {
        return VkResult_VK_SUCCESS;
    }
    let any = flags & vk_sync_wait_flags_VK_SYNC_WAIT_ANY != 0;
    let ok = if any {
        waits.iter().any(|w| met(w.sync, w.wait_value))
    } else {
        waits.iter().all(|w| met(w.sync, w.wait_value))
    };
    if ok {
        VkResult_VK_SUCCESS
    } else {
        VkResult_VK_TIMEOUT
    }
}

/// A sync file comes in signaled (vkr has none to pass: the guest's are signaled before they come).
unsafe extern "C" fn import_sync_file(
    _device: *mut vk_device,
    sync: *mut vk_sync,
    _fd: i32,
) -> VkResult {
    unsafe { (*(sync as *mut Sync)).value = 1 };
    VkResult_VK_SUCCESS
}

/// A sync file goes out as -1 (signaled): what waits on it is ordered by the one queue anyway.
unsafe extern "C" fn export_sync_file(
    _device: *mut vk_device,
    _sync: *mut vk_sync,
    fd: *mut i32,
) -> VkResult {
    unsafe { *fd = -1 };
    VkResult_VK_SUCCESS
}

pub static TYPE: vk_sync_type = vk_sync_type {
    size: core::mem::size_of::<Sync>(),
    // (binary only: claiming timelines makes Mesa submit from threads and wait for them; timeline semaphores are not
    // offered)
    features: vk_sync_features_VK_SYNC_FEATURE_BINARY
        | vk_sync_features_VK_SYNC_FEATURE_GPU_WAIT
        | vk_sync_features_VK_SYNC_FEATURE_CPU_WAIT
        | vk_sync_features_VK_SYNC_FEATURE_CPU_RESET
        | vk_sync_features_VK_SYNC_FEATURE_CPU_SIGNAL
        | vk_sync_features_VK_SYNC_FEATURE_WAIT_ANY,
    init: Some(init),
    finish: Some(finish),
    signal: Some(signal),
    get_value: Some(get_value),
    reset: Some(reset),
    wait_many: Some(wait_many),
    import_sync_file: Some(import_sync_file),
    export_sync_file: Some(export_sync_file),
    ..unsafe { core::mem::zeroed() }
};

/// A fence's sync now (its temporary payload, if any).
fn fence_sync(handle: VkFence) -> *mut vk_sync {
    let f = handle as usize as *mut vk_fence;
    unsafe {
        if (*f).temporary.is_null() {
            &mut (*f).permanent
        } else {
            (*f).temporary
        }
    }
}

/// Whether the fences are signaled (all, or any).
fn signaled(fences: &[VkFence], all: bool) -> bool {
    let one = |f: &VkFence| met(fence_sync(*f), 1);
    if all {
        fences.iter().all(one)
    } else {
        fences.iter().any(one)
    }
}

pub unsafe extern "C" fn wait_for_fences(
    _device: VkDevice,
    count: u32,
    fences: *const VkFence,
    wait_all: VkBool32,
    _timeout: u64,
) -> VkResult {
    let fences = unsafe { core::slice::from_raw_parts(fences, count as usize) };
    if signaled(fences, wait_all != 0) {
        return VkResult_VK_SUCCESS;
    }
    unsafe { tm_gpu_yield() };
    if signaled(fences, wait_all != 0) {
        VkResult_VK_SUCCESS
    } else {
        VkResult_VK_TIMEOUT
    }
}
