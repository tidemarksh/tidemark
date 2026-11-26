//! Rendering (Vulkan's dynamic rendering: Mesa turns render passes into it): a WebGPU render pass on the attachments'
//! views. WebGPU loads, clears and stores whole attachments (Vulkan: the render area).

extern crate alloc;

use alloc::vec::Vec;

use tm_mesa_sys::*;
use tm_webgpu_sys::*;

use super::command::{self, Op, Pass};
use super::format::{Format, Kind};
use super::image::{ImageView, view_from};

pub fn load(op: VkAttachmentLoadOp) -> WGPULoadOp {
    if op == VkAttachmentLoadOp_VK_ATTACHMENT_LOAD_OP_LOAD
        || op == VkAttachmentLoadOp_VK_ATTACHMENT_LOAD_OP_NONE
    {
        WGPULoadOp_WGPULoadOp_Load
    } else {
        // (don't care: cleared, which costs nothing more on WebGPU)
        WGPULoadOp_WGPULoadOp_Clear
    }
}

pub fn store(op: VkAttachmentStoreOp) -> WGPUStoreOp {
    if op == VkAttachmentStoreOp_VK_ATTACHMENT_STORE_OP_DONT_CARE {
        WGPUStoreOp_WGPUStoreOp_Discard
    } else {
        WGPUStoreOp_WGPUStoreOp_Store
    }
}

/// A Vulkan clear colour as WebGPU's (the format says which member of the union it is).
pub fn color(v: &VkClearColorValue, format: &Format) -> WGPUColor {
    unsafe {
        let c: [f64; 4] = match format.kind {
            Kind::Uint => v.uint32.map(|x| x as f64),
            Kind::Sint => v.int32.map(|x| x as f64),
            _ => v.float32.map(|x| x as f64),
        };
        WGPUColor {
            r: c[0],
            g: c[1],
            b: c[2],
            a: c[3],
        }
    }
}

pub fn color_attachment(
    view: WGPUTextureView,
    load: WGPULoadOp,
    store: WGPUStoreOp,
    clear: WGPUColor,
) -> WGPURenderPassColorAttachment {
    WGPURenderPassColorAttachment {
        nextInChain: core::ptr::null_mut(),
        view,
        depthSlice: u32::MAX,
        resolveTarget: core::ptr::null_mut(),
        loadOp: load,
        storeOp: store,
        clearValue: clear,
    }
}

pub fn depth_attachment(
    view: WGPUTextureView,
    format: &Format,
) -> WGPURenderPassDepthStencilAttachment {
    let (depth, stencil) = (format.has_depth(), format.has_stencil());
    let undefined = (
        WGPULoadOp_WGPULoadOp_Undefined,
        WGPUStoreOp_WGPUStoreOp_Undefined,
    );
    let keep = (WGPULoadOp_WGPULoadOp_Load, WGPUStoreOp_WGPUStoreOp_Store);
    let (dl, ds) = if depth { keep } else { undefined };
    let (sl, ss) = if stencil { keep } else { undefined };
    WGPURenderPassDepthStencilAttachment {
        nextInChain: core::ptr::null_mut(),
        view,
        depthLoadOp: dl,
        depthStoreOp: ds,
        depthClearValue: 0.0,
        depthReadOnly: 0,
        stencilLoadOp: sl,
        stencilStoreOp: ss,
        stencilClearValue: 0,
        stencilReadOnly: 0,
    }
}

pub unsafe extern "C" fn begin(handle: VkCommandBuffer, info: *const VkRenderingInfo) {
    unsafe {
        let i = &*info;
        let mut colors = Vec::new();
        if i.colorAttachmentCount > 0 {
            for a in
                core::slice::from_raw_parts(i.pColorAttachments, i.colorAttachmentCount as usize)
            {
                let v = view_from(a.imageView);
                if v.is_null() {
                    // (an unused attachment: WebGPU's pass has none there)
                    colors.push(color_attachment(
                        core::ptr::null_mut(),
                        0,
                        0,
                        WGPUColor {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        },
                    ));
                    continue;
                }
                let f = (*((*v).vk.image as *mut super::image::Image)).format;
                let mut c = color_attachment(
                    (*v).attachment,
                    load(a.loadOp),
                    store(a.storeOp),
                    color(&a.clearValue.color, f),
                );
                let r = view_from(a.resolveImageView);
                if a.resolveMode != 0 && !r.is_null() {
                    c.resolveTarget = (*r).attachment;
                }
                colors.push(c);
            }
        }
        // depth and stencil: one view (Vulkan allows two, of the same image)
        let d = if !i.pDepthAttachment.is_null()
            && !view_from((*i.pDepthAttachment).imageView).is_null()
        {
            Some(&*i.pDepthAttachment)
        } else {
            None
        };
        let s = if !i.pStencilAttachment.is_null()
            && !view_from((*i.pStencilAttachment).imageView).is_null()
        {
            Some(&*i.pStencilAttachment)
        } else {
            None
        };
        let depth = d.or(s).map(|a| {
            let v: *mut ImageView = view_from(a.imageView);
            let f = (*((*v).vk.image as *mut super::image::Image)).format;
            let mut att = depth_attachment((*v).attachment, f);
            if let (Some(d), true) = (d, f.has_depth()) {
                att.depthLoadOp = load(d.loadOp);
                att.depthStoreOp = store(d.storeOp);
                att.depthClearValue = d.clearValue.depthStencil.depth;
            }
            if let (Some(s), true) = (s, f.has_stencil()) {
                att.stencilLoadOp = load(s.loadOp);
                att.stencilStoreOp = store(s.storeOp);
                att.stencilClearValue = s.clearValue.depthStencil.stencil;
            }
            att
        });
        // what the draws' pipelines are made for
        let mut formats = Vec::new();
        let (mut samples, mut width, mut height) = (1, 0, 0);
        let mut size_of = |v: *mut ImageView| {
            let img = (*v).vk.image as *mut super::image::Image;
            samples = (*img).vk.samples;
            width = ((*img).vk.extent.width >> (*v).vk.base_mip_level).max(1);
            height = ((*img).vk.extent.height >> (*v).vk.base_mip_level).max(1);
            (*img).format
        };
        if i.colorAttachmentCount > 0 {
            for a in
                core::slice::from_raw_parts(i.pColorAttachments, i.colorAttachmentCount as usize)
            {
                let v = view_from(a.imageView);
                formats.push(if v.is_null() { None } else { Some(size_of(v)) });
            }
        }
        let depth_format = d.or(s).map(|a| size_of(view_from(a.imageView)));
        let rec = command::recording(handle);
        // linear colour attachments: loaded from their memory, read back after
        if i.colorAttachmentCount > 0 {
            for a in
                core::slice::from_raw_parts(i.pColorAttachments, i.colorAttachmentCount as usize)
            {
                let v = view_from(a.imageView);
                if v.is_null() {
                    continue;
                }
                let img = (*v).vk.image as *mut super::image::Image;
                if load(a.loadOp) == WGPULoadOp_WGPULoadOp_Load {
                    rec.reads_image(img);
                }
                rec.writes_image(img);
            }
        }
        rec.ops.push(Op::Pass(Pass { colors, depth }));
        rec.in_pass = true;
        rec.draw.attachments = Some(super::pipeline::Attachments {
            colors: formats,
            depth: depth_format,
            samples,
            width,
            height,
        });
    }
}

pub unsafe extern "C" fn end(handle: VkCommandBuffer) {
    let rec = command::recording(handle);
    rec.ops.push(Op::EndPass);
    rec.in_pass = false;
    rec.draw.attachments = None;
}
