//! The browser's WebGPU device as the driver uses it: the device the GPU worker gave the module, its queue, and small
//! helpers for WebGPU's C structures.

use tm_gpu_rt::Global;
use tm_webgpu_sys::*;

static DEVICE: Global<(WGPUDevice, WGPUQueue)> =
    Global::new((core::ptr::null_mut(), core::ptr::null_mut()));

fn handles() -> (WGPUDevice, WGPUQueue) {
    DEVICE.with(|d| {
        if d.0.is_null() {
            let device = unsafe { emscripten_webgpu_get_device() };
            *d = (device, unsafe { wgpuDeviceGetQueue(device) });
        }
        *d
    })
}

/// The WebGPU device.
pub fn device() -> WGPUDevice {
    handles().0
}

/// Its queue.
pub fn queue() -> WGPUQueue {
    handles().1
}

/// No label.
pub const NO_LABEL: WGPUStringView = WGPUStringView {
    data: core::ptr::null(),
    length: 0,
};

/// A buffer of `size` bytes (rounded up to 4) for `usage`; null if WebGPU refuses it.
pub fn buffer(size: u64, usage: WGPUBufferUsage) -> WGPUBuffer {
    let desc = WGPUBufferDescriptor {
        nextInChain: core::ptr::null_mut(),
        label: NO_LABEL,
        usage,
        size: size.max(4).next_multiple_of(4),
        mappedAtCreation: 0,
    };
    unsafe { wgpuDeviceCreateBuffer(device(), &desc) }
}

/// A command encoder.
pub fn encoder() -> WGPUCommandEncoder {
    let desc = WGPUCommandEncoderDescriptor {
        nextInChain: core::ptr::null_mut(),
        label: NO_LABEL,
    };
    unsafe { wgpuDeviceCreateCommandEncoder(device(), &desc) }
}

/// Finish `encoder` and submit what it recorded.
pub fn submit(encoder: WGPUCommandEncoder) {
    unsafe {
        let commands = wgpuCommandEncoderFinish(encoder, core::ptr::null());
        wgpuQueueSubmit(queue(), 1, &commands);
        wgpuCommandBufferRelease(commands);
        wgpuCommandEncoderRelease(encoder);
    }
}

pub const COPY_SRC: WGPUBufferUsage = WGPUBufferUsage_CopySrc;
pub const COPY_DST: WGPUBufferUsage = WGPUBufferUsage_CopyDst;
pub const MAP_READ: WGPUBufferUsage = WGPUBufferUsage_MapRead;
