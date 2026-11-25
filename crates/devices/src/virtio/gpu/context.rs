//! The virtio GPU's 3D mode (virtio 1.2, 5.7: VIRTIO_GPU_F_VIRGL, as QEMU's `virtio-gpu-gl`): once the guest's driver
//! takes the feature, every control command goes to the renderer in the machine tab's GPU worker, on the VM's own
//! memory. The device checks each command (its contexts and resources), and hands it over in order through the link
//! (`link`); a command is answered at once, except one with a fence, answered when the renderer's fence has passed,
//! and the capability sets, answered once the renderer has filled them. The device does not read what the guest
//! submits (the renderer's own protocol).
//!
//! The renderer reads and writes the resources' guest pages itself (their module addresses), as a real GPU's DMA does:
//! unlike the other devices it does not go through `PhysMem`, so an engine does not hear of those writes (read-backs
//! into buffers the guest's driver allocated, never into code it runs).

use std::collections::{BTreeSet, VecDeque};

use tm_gpu_link::op;
use tm_memory::PhysMem;

use super::link::Link;

/// A request taken from the control queue, not answered yet.
pub(super) struct Held {
    pub head: u16,
    pub chain: Vec<(u64, u32, bool)>,
    pub request: Vec<u8>,
}

/// What became of a held request.
pub(super) enum Outcome {
    /// answer it now
    Reply(Vec<u8>),
    /// answer it when this fence has passed
    Fenced(u32, Vec<u8>),
    /// it cannot go yet (no room in the ring, or the capability sets are not filled): it and those after it wait
    Wait,
}

/// The 3D mode's state.
pub(super) struct ThreeD {
    pub link: Link,
    /// requests taken, in order, not handled yet
    pub pending: VecDeque<Held>,
    /// requests handled, waiting for their fence
    pub fenced: VecDeque<(u32, Held, Vec<u8>)>,
    /// the renderer's contexts and resources (the guest's ids)
    pub contexts: BTreeSet<u32>,
    pub resources: BTreeSet<u32>,
    /// the scanout, if it shows one of the renderer's resources: the resource and the rectangle
    pub scanout: Option<(u32, super::Rect)>,
    /// a reset to tell the renderer, before anything else
    pub reset: bool,
}

impl ThreeD {
    pub fn new() -> ThreeD {
        ThreeD {
            link: Link::new(),
            pending: VecDeque::new(),
            fenced: VecDeque::new(),
            contexts: BTreeSet::new(),
            resources: BTreeSet::new(),
            scanout: None,
            reset: false,
        }
    }

    /// The driver reset the device: what was taken is dropped, and the renderer is told to drop everything.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.fenced.clear();
        self.contexts.clear();
        self.resources.clear();
        self.scanout = None;
        self.reset = true;
    }

    /// Tell the renderer a pending reset. False: no room yet.
    pub fn send_reset(&mut self) -> bool {
        if self.reset && self.link.push(op::RESET, None, &[], &[]) {
            self.reset = false;
        }
        !self.reset
    }

    /// Read a cursor image back (best effort: without room, the cursor keeps its last image).
    pub fn cursor(&mut self, resource: u32) {
        let _ = self.link.push(op::CURSOR, None, &[resource], &[]);
    }

    /// Handle one control request in 3D mode.
    pub fn handle(&mut self, req: &[u8], mem: &PhysMem) -> Outcome {
        use super::*;
        if req.len() < HEADER {
            return Outcome::Reply(response(req, RESP_ERR_UNSPEC, &[]));
        }
        let body = &req[HEADER..];
        let ctx = le32(req, 16);
        // (a fence's id is the renderer's 32 bits, as QEMU gives it)
        let fence = (le32(req, 4) & FLAG_FENCE != 0).then(|| (le64(req, 8) as u32, ctx));
        let err = |kind: u32| Outcome::Reply(response(req, kind, &[]));
        // what goes to the renderer: (op, words, bytes)
        let send: (u32, Vec<u32>, &[u8]) = match le32(req, 0) {
            CMD_GET_CAPSET_INFO => {
                let index = le32(body, 0);
                if index > 1 {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                let Some((version, bytes)) = self.link.capset(index + 1) else {
                    return Outcome::Wait;
                };
                let mut p = Vec::with_capacity(16);
                for v in [index + 1, version, bytes.len() as u32, 0] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                return Outcome::Reply(response(req, RESP_OK_CAPSET_INFO, &p));
            }
            CMD_GET_CAPSET => {
                let (id, version) = (le32(body, 0), le32(body, 4));
                if !(1..=2).contains(&id) {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                let Some((max, bytes)) = self.link.capset(id) else {
                    return Outcome::Wait;
                };
                if version > max {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                return Outcome::Reply(response(req, RESP_OK_CAPSET, &bytes));
            }
            CMD_CTX_CREATE => {
                let nlen = le32(body, 0).min(64);
                let name = body.get(8..8 + nlen as usize).unwrap_or(&[]);
                if ctx == 0 || self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                (op::CTX_CREATE, vec![ctx, name.len() as u32], name)
            }
            CMD_CTX_DESTROY => {
                if !self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                (op::CTX_DESTROY, vec![ctx], &[])
            }
            c @ (CMD_CTX_ATTACH_RESOURCE | CMD_CTX_DETACH_RESOURCE) => {
                let id = le32(body, 0);
                if !self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                let o = if c == CMD_CTX_ATTACH_RESOURCE {
                    op::CTX_ATTACH
                } else {
                    op::CTX_DETACH
                };
                (o, vec![ctx, id], &[])
            }
            CMD_RESOURCE_CREATE_3D => {
                let w: Vec<u32> = (0..11).map(|k| le32(body, 4 * k)).collect();
                if w[0] == 0 || self.resources.contains(&w[0]) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::RESOURCE_CREATE, w, &[])
            }
            CMD_RESOURCE_CREATE_2D => {
                // (a 2D resource is a 2D texture the renderer keeps, as QEMU's virgl makes it: a render target, its
                // first row the image's top)
                let (id, format, width, height) =
                    (le32(body, 0), le32(body, 4), le32(body, 8), le32(body, 12));
                if id == 0 || self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                const PIPE_TEXTURE_2D: u32 = 2;
                const VIRGL_BIND_RENDER_TARGET: u32 = 1 << 1;
                const VIRGL_RESOURCE_Y_0_TOP: u32 = 1;
                (
                    op::RESOURCE_CREATE,
                    vec![
                        id,
                        PIPE_TEXTURE_2D,
                        format,
                        VIRGL_BIND_RENDER_TARGET,
                        width,
                        height,
                        1,
                        1,
                        0,
                        0,
                        VIRGL_RESOURCE_Y_0_TOP,
                    ],
                    &[],
                )
            }
            CMD_RESOURCE_UNREF => {
                let id = le32(body, 0);
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::RESOURCE_UNREF, vec![id], &[])
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                let (id, n) = (le32(body, 0), le32(body, 4));
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                if n > MAX_ENTRIES || body.len() < 8 + 16 * n as usize {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                // each entry as the module address of its pages (one RAM region each, in the module's 4 GiB)
                let base = mem.host_ptr() as usize as u64;
                let mut words = vec![id, n];
                for k in 0..n as usize {
                    let (addr, len) = (le64(body, 8 + 16 * k), le32(body, 16 + 16 * k));
                    let Some(at) = mem.locate(addr, len as u64) else {
                        return err(RESP_ERR_INVALID_PARAMETER);
                    };
                    let host = base + at;
                    if host + len as u64 > u32::MAX as u64 {
                        return err(RESP_ERR_INVALID_PARAMETER);
                    }
                    words.extend([host as u32, len]);
                }
                (op::ATTACH_BACKING, words, &[])
            }
            CMD_RESOURCE_DETACH_BACKING => {
                let id = le32(body, 0);
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::DETACH_BACKING, vec![id], &[])
            }
            c @ (CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D) => {
                // box (x, y, z, w, h, d), offset, resource, level, stride, layer stride
                let id = le32(body, 32);
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                let offset = le64(body, 24);
                let mut w = vec![id, ctx, le32(body, 36), le32(body, 40), le32(body, 44)];
                w.extend((0..6).map(|k| le32(body, 4 * k)));
                w.extend([offset as u32, (offset >> 32) as u32]);
                let o = if c == CMD_TRANSFER_TO_HOST_3D {
                    op::TRANSFER_TO_HOST
                } else {
                    op::TRANSFER_FROM_HOST
                };
                (o, w, &[])
            }
            CMD_TRANSFER_TO_HOST_2D => {
                let (r, offset, id) = (Rect::read(body), le64(body, 16), le32(body, 24));
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (
                    op::TRANSFER_TO_HOST,
                    vec![
                        id,
                        0,
                        0,
                        0,
                        0,
                        r.x,
                        r.y,
                        0,
                        r.width,
                        r.height,
                        1,
                        offset as u32,
                        (offset >> 32) as u32,
                    ],
                    &[],
                )
            }
            CMD_SUBMIT_3D => {
                let size = le32(body, 0) as usize;
                let Some(stream) = body.get(8..8 + size) else {
                    return err(RESP_ERR_INVALID_PARAMETER);
                };
                if !self.contexts.contains(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                if 16 + stream.len() > self.link.largest() {
                    return err(RESP_ERR_OUT_OF_MEMORY);
                }
                (op::SUBMIT, vec![ctx, size as u32], stream)
            }
            CMD_SET_SCANOUT => {
                let (r, scanout, id) = (Rect::read(body), le32(body, 16), le32(body, 20));
                if scanout != 0 {
                    return err(RESP_ERR_INVALID_SCANOUT_ID);
                }
                if id != 0 && !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::SCANOUT, vec![id, r.x, r.y, r.width, r.height], &[])
            }
            CMD_RESOURCE_FLUSH => {
                let (r, id) = (Rect::read(body), le32(body, 16));
                if !self.resources.contains(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (op::FLUSH, vec![id, r.x, r.y, r.width, r.height], &[])
            }
            _ => return err(RESP_ERR_UNSPEC),
        };
        let (o, words, bytes) = send;
        if !self.link.push(o, fence, &words, bytes) {
            return Outcome::Wait;
        }
        // what the device keeps track of, now that the command went
        match o {
            op::CTX_CREATE => {
                self.contexts.insert(ctx);
            }
            op::CTX_DESTROY => {
                self.contexts.remove(&ctx);
            }
            op::RESOURCE_CREATE => {
                self.resources.insert(words[0]);
            }
            op::RESOURCE_UNREF => {
                self.resources.remove(&words[0]);
                if self.scanout.is_some_and(|(s, _)| s == words[0]) {
                    self.scanout = None;
                }
            }
            op::SCANOUT => {
                self.scanout = (words[0] != 0).then(|| {
                    (
                        words[0],
                        Rect {
                            x: words[1],
                            y: words[2],
                            width: words[3],
                            height: words[4],
                        },
                    )
                });
            }
            _ => {}
        }
        let reply = response(req, RESP_OK_NODATA, &[]);
        match fence {
            Some((id, _)) => Outcome::Fenced(id, reply),
            None => Outcome::Reply(reply),
        }
    }
}
