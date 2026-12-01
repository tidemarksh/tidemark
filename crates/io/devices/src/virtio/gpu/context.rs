//! The virtio GPU's 3D mode (virtio 1.2, 5.7: VIRTIO_GPU_F_VIRGL, as QEMU's `virtio-gpu-gl`): once the guest's driver
//! takes the feature, every control command goes to a renderer in the machine tab's GPU worker. There are two: the
//! OpenGL renderer (VirGL), and the Vulkan renderer (Venus) when the machine offers it. A context belongs to the
//! renderer of the capability set it was created with (`context_init`), a resource to the renderer that made it. The
//! device checks each command (its contexts and resources) and hands it over in order through its renderer's link
//! (`link`). A command is answered at once, but for one with a fence, answered when its timeline has passed the fence
//! (a context's ring, with `VIRTIO_GPU_FLAG_INFO_RING_IDX`; else the device's one timeline, answered in order); a
//! blob's mapping, answered when the renderer has said where the blob is (`blob`); and the capability sets, answered
//! once the renderers have filled them. The device does not read what the guest submits (each renderer's own
//! protocol).
//!
//! The OpenGL renderer reads and writes the resources' guest pages itself (their module addresses), as a real GPU's
//! DMA does: unlike the other devices it does not go through `PhysMem`, so an engine does not hear of those writes
//! (read-backs into buffers the guest's driver allocated, never into code it runs).

use std::collections::{BTreeMap, VecDeque};

use tm_gpu_link::{Fence, event, op};
use tm_memory::PhysMem;

use super::blob::{Blobs, Pool};
use super::link::Link;
use super::replay::{Record, Replay};

/// A request taken from the control queue, not answered yet.
pub(super) struct Held {
    pub head: u16,
    pub chain: Vec<(u64, u32, bool)>,
    pub request: Vec<u8>,
}

/// What became of a request.
pub(super) enum Step {
    /// answer it now
    Reply(Held, Vec<u8>),
    /// it is held until it can be answered (a fence, a blob's mapping)
    Held,
    /// it cannot go yet (no room in the ring, or the capability sets are not filled): it and those after it wait
    Wait(Held),
}

/// What a request asks for.
enum Decision {
    Reply(Vec<u8>),
    Wait,
    /// its fence's timeline must pass it first
    Fenced {
        timeline: Timeline,
        renderer: Renderer,
        id: u64,
        reply: Vec<u8>,
    },
    /// the blob's place must be known first: the resource, its offset in the region
    Map(u32, u64),
}

/// A renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Renderer {
    Virgl,
    Venus,
}

/// The capability sets: their ids, by index, and whose they are (`VIRTIO_GPU_CAPSET_*`).
const VIRGL_CAPSETS: [u32; 2] = [1, 2];
const VENUS_CAPSET: u32 = 4;

/// A timeline fences pass on: a context's ring, or the device's one timeline (whose fences are answered in order).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Timeline {
    Device,
    Ring(u32, u8),
}

/// A held request waiting for its fence.
struct Fenced {
    timeline: Timeline,
    renderer: Renderer,
    id: u64,
    held: Held,
    reply: Vec<u8>,
}

/// A resource of a renderer's: whose it is, and a blob's size (0 for others). A Vulkan blob's place in the guest's memory
/// (None: not said yet; Some(None): it has none), and whether the OpenGL renderer was given it (a guest's OpenGL
/// context imported it).
#[derive(Clone, Copy)]
struct Owned {
    owner: Renderer,
    blob_size: u64,
    place: Option<Option<u64>>,
    shared: bool,
}

/// The 3D mode's state.
pub(super) struct ThreeD {
    pub virgl: Link,
    pub venus: Option<Link>,
    /// the host visible region's blobs (with the Vulkan renderer)
    pub blobs: Option<Blobs>,
    /// requests taken, in order, not handled yet
    pub pending: VecDeque<Held>,
    /// requests handled, waiting for their fence
    fenced: Vec<Fenced>,
    /// `RESOURCE_MAP_BLOB`s waiting for their renderer to say where the blob is: the resource, its offset in the
    /// region, the request
    mapping: Vec<(u32, u64, Held)>,
    /// the fences each timeline passed (the device's one timeline: each renderer's own)
    passed: BTreeMap<(Renderer, Timeline), u64>,
    contexts: BTreeMap<u32, Renderer>,
    resources: BTreeMap<u32, Owned>,
    /// the scanout, if it shows one of the renderer's resources: the resource and the rectangle
    pub scanout: Option<(u32, super::Rect)>,
    /// a reset to tell the renderers, before anything else
    reset: bool,
    /// a save of the OpenGL renderer's contents asked for: None until it is done, then whether it went and its bytes
    saving: Option<Option<(bool, u64)>>,
    /// after a restore, what makes the OpenGL renderer what it was, to send before anything else: the replayed
    /// records, then a load of the contents, then (once it is done) the scanout
    restoring: VecDeque<Record>,
    /// a load is out: nothing else goes until it is done
    loading: bool,
    /// what to send once the load is done
    after_load: Vec<Record>,
}

/// Where a save of the OpenGL renderer's contents stands.
pub(super) enum Save {
    /// the renderer holds nothing of the guest's
    Nothing,
    /// not yet: requests are out, or the renderer has not finished
    NotYet,
    /// the contents are in the save's file (its bytes)
    Saved(u64),
    Failed(&'static str),
}

impl ThreeD {
    /// The 3D mode with the OpenGL renderer, and the Vulkan one if its pool is given (in `mem`'s store; the host
    /// visible region of `window` bytes).
    pub fn new(venus: Option<(PhysMem, Pool)>, window: u64) -> ThreeD {
        let link = venus.as_ref().map(|(_, pool)| {
            let l = Link::local();
            l.set_pool(pool.at, pool.size);
            l
        });
        ThreeD {
            virgl: Link::local(),
            venus: link,
            blobs: venus.map(|(mem, pool)| Blobs::new(mem, pool, window)),
            pending: VecDeque::new(),
            fenced: Vec::new(),
            mapping: Vec::new(),
            passed: BTreeMap::new(),
            contexts: BTreeMap::new(),
            resources: BTreeMap::new(),
            scanout: None,
            reset: false,
            saving: None,
            restoring: VecDeque::new(),
            loading: false,
            after_load: Vec::new(),
        }
    }

    /// The Vulkan renderer holds something of the guest's (its contexts or resources): not saved yet.
    fn venus_in_use(&self) -> bool {
        self.contexts.values().any(|&r| r == Renderer::Venus)
            || self.resources.values().any(|o| o.owner == Renderer::Venus)
    }

    /// Every request taken is answered.
    fn quiet(&self) -> bool {
        self.pending.is_empty() && self.fenced.is_empty() && self.mapping.is_empty()
    }

    /// A step of saving the OpenGL renderer's contents (the machine stopped): once every request is answered, the
    /// renderer is asked to write them; then its answer.
    pub fn save_step(&mut self, replay: &Replay) -> Save {
        if self.venus_in_use() {
            return Save::Failed(
                "the guest's Vulkan is in use, and its renderer's contents are not saved yet",
            );
        }
        if replay.is_empty() {
            return Save::Nothing;
        }
        match self.saving {
            Some(Some((ok, bytes))) => {
                self.saving = None;
                if ok {
                    Save::Saved(bytes)
                } else {
                    Save::Failed("the renderer could not write its contents")
                }
            }
            Some(None) => Save::NotYet,
            None => {
                if self.quiet() {
                    let (count, bytes) = replay.described();
                    if self.virgl.push(op::SAVE, None, &[count], &bytes) {
                        self.saving = Some(None);
                    }
                }
                Save::NotYet
            }
        }
    }

    /// After a restore: make the OpenGL renderer what it was (`records`, then a load of its contents, then the
    /// scanout), and know its contexts and resources again.
    pub fn restore(&mut self, replay: &Replay, records: Vec<Record>) {
        for ctx in replay.context_ids() {
            self.contexts.insert(ctx, Renderer::Virgl);
        }
        for id in replay.resource_ids() {
            self.resources.insert(
                id,
                Owned {
                    owner: Renderer::Virgl,
                    blob_size: 0,
                    place: Some(None),
                    shared: false,
                },
            );
        }
        self.restoring = records.into();
        let (count, bytes) = replay.described();
        self.restoring.push_back(Record {
            op: op::LOAD,
            words: vec![count],
            bytes,
        });
        self.after_load.clear();
        if let Some((id, [x, y, width, height])) = replay.scanout() {
            self.scanout = Some((
                id,
                super::Rect {
                    x,
                    y,
                    width,
                    height,
                },
            ));
            let rect = vec![id, x, y, width, height];
            self.after_load.push(Record {
                op: op::SCANOUT,
                words: rect.clone(),
                bytes: Vec::new(),
            });
            self.after_load.push(Record {
                op: op::FLUSH,
                words: rect,
                bytes: Vec::new(),
            });
        }
    }

    /// Send what the restore still has to (false: it is not done, and nothing else may go yet).
    fn restore_step(&mut self) -> bool {
        while let Some(r) = self.restoring.front() {
            if !self.virgl.push(r.op, None, &r.words, &r.bytes) {
                return false;
            }
            if r.op == op::LOAD {
                self.loading = true;
            }
            self.restoring.pop_front();
            if self.loading {
                return false;
            }
        }
        if self.loading {
            return false;
        }
        while let Some(r) = self.after_load.first() {
            if !self.virgl.push(r.op, None, &r.words, &r.bytes) {
                return false;
            }
            self.after_load.remove(0);
        }
        true
    }

    fn link(&self, r: Renderer) -> Option<&Link> {
        match r {
            Renderer::Virgl => Some(&self.virgl),
            Renderer::Venus => self.venus.as_ref(),
        }
    }

    /// The capability sets offered, by index.
    pub fn capsets(&self) -> Vec<(Renderer, u32)> {
        let mut v: Vec<(Renderer, u32)> = VIRGL_CAPSETS
            .iter()
            .map(|&id| (Renderer::Virgl, id))
            .collect();
        if self.venus.is_some() {
            v.push((Renderer::Venus, VENUS_CAPSET));
        }
        v
    }

    /// The renderers have resource `id`.
    pub fn has_resource(&self, id: u32) -> bool {
        self.resources.contains_key(&id)
    }

    /// The renderers hold something of the guest's (contexts or resources).
    pub fn in_use(&self) -> bool {
        !self.contexts.is_empty() || !self.resources.is_empty()
    }

    /// The driver reset the device: what was taken is dropped, and the renderers are told to drop everything.
    pub fn reset(&mut self) {
        self.pending.clear();
        self.fenced.clear();
        self.mapping.clear();
        self.contexts.clear();
        self.resources.clear();
        if let Some(b) = self.blobs.as_mut() {
            b.clear();
        }
        self.scanout = None;
        self.reset = true;
        self.saving = None;
        self.restoring.clear();
        self.loading = false;
        self.after_load.clear();
    }

    /// The restore's records are all sent and its load done: the guest's requests may go.
    pub fn restored(&mut self) -> bool {
        self.restore_step()
    }

    /// Tell the renderers a pending reset. False: no room yet.
    pub fn send_reset(&mut self) -> bool {
        if self.reset {
            let venus = self
                .venus
                .as_ref()
                .is_none_or(|l| l.push(op::RESET, None, &[], &[]));
            if venus && self.virgl.push(op::RESET, None, &[], &[]) {
                self.reset = false;
            }
        }
        !self.reset
    }

    /// Read a cursor image back (best effort: without room, the cursor keeps its last image).
    pub fn cursor(&mut self, resource: u32) {
        let _ = self.virgl.push(op::CURSOR, None, &[resource], &[]);
    }

    /// What the renderers said: the requests now answered (their fences passed, their blobs mapped), with their
    /// replies.
    pub fn collect(&mut self) -> Vec<(Held, Vec<u8>)> {
        use super::*;
        let mut events = Vec::new();
        self.virgl.events(|e| events.push((Renderer::Virgl, e)));
        if let Some(l) = &self.venus {
            l.events(|e| events.push((Renderer::Venus, e)));
        }
        let mut done = Vec::new();
        for (r, e) in events {
            if let Some(f) = e.as_fence() {
                let t = f
                    .ring
                    .map_or(Timeline::Device, |ring| Timeline::Ring(f.ctx, ring));
                self.passed.insert((r, t), f.id);
            } else if e.kind == event::SAVED && r == Renderer::Virgl {
                self.saving = Some(Some(e.as_done()));
            } else if e.kind == event::LOADED && r == Renderer::Virgl {
                self.loading = false;
            } else if e.kind == event::PLACED {
                let (resource, place) = e.as_place();
                if let Some(o) = self.resources.get_mut(&resource) {
                    o.place = Some(place.map(|(addr, _)| addr));
                }
            } else if e.kind == event::MAPPED {
                let (resource, place) = e.as_place();
                let Some(k) = self.mapping.iter().position(|m| m.0 == resource) else {
                    continue;
                };
                let (_, offset, held) = self.mapping.remove(k);
                let blob = self.resources.get(&resource).map_or(0, |r| r.blob_size);
                // (placed at the guest's BAR as RAM: its memory is in the pool, guest RAM's store)
                let mapped = place.is_some_and(|(addr, size)| {
                    size >= blob
                        && self
                            .blobs
                            .as_mut()
                            .is_some_and(|b| b.map(offset, blob, resource, addr))
                });
                let reply = if mapped {
                    response(
                        &held.request,
                        RESP_OK_MAP_INFO,
                        &[MAP_CACHE_CACHED, 0, 0, 0, 0, 0, 0, 0],
                    )
                } else {
                    response(&held.request, RESP_ERR_UNSPEC, &[])
                };
                done.push((held, reply));
            }
        }
        // a context's ring: each fence its timeline passed; the device's one timeline: in order
        let passed = |f: &Fenced| {
            self.passed
                .get(&(f.renderer, f.timeline))
                .is_some_and(|&p| match f.timeline {
                    // (the OpenGL renderer's fences are 32 bits, compared as a sequence)
                    Timeline::Device => (p as u32).wrapping_sub(f.id as u32) as i32 >= 0,
                    Timeline::Ring(..) => p >= f.id,
                })
        };
        let mut k = 0;
        let mut device_blocked = false;
        while k < self.fenced.len() {
            let f = &self.fenced[k];
            let go = match f.timeline {
                Timeline::Device if device_blocked => false,
                Timeline::Device => {
                    let p = passed(f);
                    device_blocked = !p;
                    p
                }
                Timeline::Ring(..) => passed(f),
            };
            if go {
                let f = self.fenced.remove(k);
                done.push((f.held, f.reply));
            } else {
                k += 1;
            }
        }
        done
    }

    /// Handle one control request in 3D mode (`replay` follows what the OpenGL renderer is given).
    pub fn handle(&mut self, held: Held, mem: &PhysMem, replay: &mut Replay) -> Step {
        match self.decide(&held.request, mem, replay) {
            Decision::Reply(reply) => Step::Reply(held, reply),
            Decision::Wait => Step::Wait(held),
            Decision::Fenced {
                timeline,
                renderer,
                id,
                reply,
            } => {
                self.fenced.push(Fenced {
                    timeline,
                    renderer,
                    id,
                    held,
                    reply,
                });
                Step::Held
            }
            Decision::Map(resource, offset) => {
                self.mapping.push((resource, offset, held));
                Step::Held
            }
        }
    }

    /// What request `req` asks for; what can go is handed to its renderer.
    fn decide(&mut self, req: &[u8], mem: &PhysMem, replay: &mut Replay) -> Decision {
        use super::*;
        if req.len() < HEADER {
            return Decision::Reply(response(req, RESP_ERR_UNSPEC, &[]));
        }
        let body = &req[HEADER..];
        let ctx = le32(req, 16);
        let flags = le32(req, 4);
        let fence = (flags & FLAG_FENCE != 0).then(|| Fence {
            id: le64(req, 8),
            ctx,
            ring: (flags & FLAG_INFO_RING_IDX != 0).then_some(req[20]),
        });
        let err = |kind: u32| Decision::Reply(response(req, kind, &[]));
        let owner = |id: u32| self.resources.get(&id).map(|r| r.owner);
        // (a backing's runs of pages as the guest gave them: where in its memory, how long)
        let mut backing: Vec<(u64, u32)> = Vec::new();
        // what goes to which renderer: (renderer, op, words, bytes)
        let send: (Renderer, u32, Vec<u32>, &[u8]) = match le32(req, 0) {
            CMD_GET_CAPSET_INFO => {
                let index = le32(body, 0) as usize;
                let Some(&(r, id)) = self.capsets().get(index) else {
                    return err(RESP_ERR_INVALID_PARAMETER);
                };
                let link = self.link(r).unwrap();
                let (version, size) = match link.capset(id) {
                    Some((version, bytes)) => (version, bytes.len() as u32),
                    // (a renderer that could not start offers its set empty)
                    None if link.state() == tm_gpu_link::FAILED => (0, 0),
                    None => return Decision::Wait,
                };
                let mut p = Vec::with_capacity(16);
                for v in [id, version, size, 0] {
                    p.extend_from_slice(&v.to_le_bytes());
                }
                return Decision::Reply(response(req, RESP_OK_CAPSET_INFO, &p));
            }
            CMD_GET_CAPSET => {
                let (id, version) = (le32(body, 0), le32(body, 4));
                let Some(&(r, _)) = self.capsets().iter().find(|c| c.1 == id) else {
                    return err(RESP_ERR_INVALID_PARAMETER);
                };
                let link = self.link(r).unwrap();
                let Some((max, bytes)) = link.capset(id) else {
                    if link.state() == tm_gpu_link::FAILED {
                        return err(RESP_ERR_UNSPEC);
                    }
                    return Decision::Wait;
                };
                if version > max {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                return Decision::Reply(response(req, RESP_OK_CAPSET, &bytes));
            }
            CMD_CTX_CREATE => {
                let nlen = le32(body, 0).min(64);
                let capset = le32(body, 4) & 0xff;
                let name = body.get(8..8 + nlen as usize).unwrap_or(&[]);
                if ctx == 0 || self.contexts.contains_key(&ctx) {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                }
                let r = match capset {
                    0..=2 => Renderer::Virgl,
                    VENUS_CAPSET
                        if self
                            .venus
                            .as_ref()
                            .is_some_and(|l| l.state() != tm_gpu_link::FAILED) =>
                    {
                        Renderer::Venus
                    }
                    _ => return err(RESP_ERR_INVALID_PARAMETER),
                };
                (
                    r,
                    op::CTX_CREATE,
                    vec![ctx, capset, name.len() as u32],
                    name,
                )
            }
            CMD_CTX_DESTROY => {
                let Some(&r) = self.contexts.get(&ctx) else {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                };
                (r, op::CTX_DESTROY, vec![ctx], &[])
            }
            c @ (CMD_CTX_ATTACH_RESOURCE | CMD_CTX_DETACH_RESOURCE) => {
                let id = le32(body, 0);
                let Some(&r) = self.contexts.get(&ctx) else {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                };
                let Some(&res) = self.resources.get(&id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                // The kernel attaches every resource a context's commands name. One of the other renderer's: a
                // Vulkan blob an OpenGL context imported (a swapchain's image its compositor shows) is given to the
                // OpenGL renderer first, which reads it where the Vulkan renderer keeps it (both are in the VM's
                // memory); others mean nothing to it.
                if res.owner != r {
                    let vulkan_blob =
                        res.owner == Renderer::Venus && r == Renderer::Virgl && res.blob_size > 0;
                    if !vulkan_blob {
                        return Decision::Reply(response(req, RESP_OK_NODATA, &[]));
                    }
                    if c == CMD_CTX_ATTACH_RESOURCE && !res.shared {
                        let addr = match res.place {
                            // (its renderer has not said where it is yet)
                            None => return Decision::Wait,
                            Some(None) => {
                                return Decision::Reply(response(req, RESP_OK_NODATA, &[]));
                            }
                            Some(Some(a)) => a,
                        };
                        let words = [
                            id,
                            addr as u32,
                            (addr >> 32) as u32,
                            res.blob_size as u32,
                            (res.blob_size >> 32) as u32,
                        ];
                        if !self.virgl.push(op::SHARE_BLOB, None, &words, &[]) {
                            return Decision::Wait;
                        }
                        self.resources.get_mut(&id).unwrap().shared = true;
                    } else if !res.shared {
                        return Decision::Reply(response(req, RESP_OK_NODATA, &[]));
                    }
                }
                let o = if c == CMD_CTX_ATTACH_RESOURCE {
                    op::CTX_ATTACH
                } else {
                    op::CTX_DETACH
                };
                (r, o, vec![ctx, id], &[])
            }
            CMD_RESOURCE_CREATE_3D => {
                let w: Vec<u32> = (0..11).map(|k| le32(body, 4 * k)).collect();
                if w[0] == 0 || self.resources.contains_key(&w[0]) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (Renderer::Virgl, op::RESOURCE_CREATE, w, &[])
            }
            CMD_RESOURCE_CREATE_2D => {
                // (a 2D resource is a 2D texture the renderer keeps, as QEMU's virgl makes it: a render target, its
                // first row the image's top)
                let (id, format, width, height) =
                    (le32(body, 0), le32(body, 4), le32(body, 8), le32(body, 12));
                if id == 0 || self.resources.contains_key(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                const PIPE_TEXTURE_2D: u32 = 2;
                const VIRGL_BIND_RENDER_TARGET: u32 = 1 << 1;
                const VIRGL_RESOURCE_Y_0_TOP: u32 = 1;
                (
                    Renderer::Virgl,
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
            CMD_RESOURCE_CREATE_BLOB => {
                // resource, blob memory, flags, entries, blob id, size
                let (id, blob_mem, blob_flags, entries) =
                    (le32(body, 0), le32(body, 4), le32(body, 8), le32(body, 12));
                let (blob_id, size) = (le64(body, 16), le64(body, 24));
                if id == 0 || self.resources.contains_key(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                let Some(&r) = self.contexts.get(&ctx) else {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                };
                // (blobs of the renderer's own memory only, so far: one backed by the guest's pages would be read
                // where the renderer cannot reach)
                if blob_mem != BLOB_MEM_HOST3D || entries != 0 || size == 0 {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                (
                    r,
                    op::RESOURCE_CREATE_BLOB,
                    vec![
                        id,
                        ctx,
                        blob_mem,
                        blob_flags,
                        blob_id as u32,
                        (blob_id >> 32) as u32,
                        size as u32,
                        (size >> 32) as u32,
                        0,
                    ],
                    &[],
                )
            }
            CMD_RESOURCE_MAP_BLOB => {
                let (id, offset) = (le32(body, 0), le64(body, 8));
                let Some(res) = self.resources.get(&id).copied() else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                let fits = self.blobs.as_ref().is_some_and(|b| !b.mapped(id));
                if res.blob_size == 0 || res.owner != Renderer::Venus || !fits || offset % 4096 != 0
                {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                if !self
                    .venus
                    .as_ref()
                    .unwrap()
                    .push(op::MAP_BLOB, None, &[id], &[])
                {
                    return Decision::Wait;
                }
                return Decision::Map(id, offset);
            }
            CMD_RESOURCE_UNMAP_BLOB => {
                let id = le32(body, 0);
                let Some(o) = owner(id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                if let Some(b) = self.blobs.as_mut() {
                    b.unmap(id);
                }
                (o, op::UNMAP_BLOB, vec![id], &[])
            }
            CMD_RESOURCE_ASSIGN_UUID => {
                let id = le32(body, 0);
                if owner(id).is_none() {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                // (the device's own: the resource's id, and this device's mark)
                let mut uuid = [0u8; 16];
                uuid[..4].copy_from_slice(&id.to_le_bytes());
                uuid[8..].copy_from_slice(b"tidemark");
                return Decision::Reply(response(req, RESP_OK_RESOURCE_UUID, &uuid));
            }
            CMD_RESOURCE_UNREF => {
                let id = le32(body, 0);
                let Some(&res) = self.resources.get(&id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                // (a Vulkan blob given to the OpenGL renderer: it lets it go too)
                if res.shared {
                    if !self.virgl.push(op::RESOURCE_UNREF, None, &[id], &[]) {
                        return Decision::Wait;
                    }
                    self.resources.get_mut(&id).unwrap().shared = false;
                }
                (res.owner, op::RESOURCE_UNREF, vec![id], &[])
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                let (id, n) = (le32(body, 0), le32(body, 4));
                if owner(id) != Some(Renderer::Virgl) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                if n > MAX_ENTRIES || body.len() < 8 + 16 * n as usize {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                // each entry as where its pages are in the guest's memory (one RAM region each: the renderer copies
                // from and to them there)
                let base = mem.store_at();
                let mut words = vec![id, n];
                for k in 0..n as usize {
                    let (addr, len) = (le64(body, 8 + 16 * k), le32(body, 16 + 16 * k));
                    let Some(at) = mem.locate(addr, len as u64) else {
                        return err(RESP_ERR_INVALID_PARAMETER);
                    };
                    let host = base + at;
                    words.extend([host as u32, (host >> 32) as u32, len]);
                    backing.push((addr, len));
                }
                (Renderer::Virgl, op::ATTACH_BACKING, words, &[])
            }
            CMD_RESOURCE_DETACH_BACKING => {
                let id = le32(body, 0);
                if owner(id) != Some(Renderer::Virgl) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (Renderer::Virgl, op::DETACH_BACKING, vec![id], &[])
            }
            c @ (CMD_TRANSFER_TO_HOST_3D | CMD_TRANSFER_FROM_HOST_3D) => {
                // box (x, y, z, w, h, d), offset, resource, level, stride, layer stride
                let id = le32(body, 32);
                let Some(o) = owner(id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                let offset = le64(body, 24);
                let mut w = vec![id, ctx, le32(body, 36), le32(body, 40), le32(body, 44)];
                w.extend((0..6).map(|k| le32(body, 4 * k)));
                w.extend([offset as u32, (offset >> 32) as u32]);
                let op = if c == CMD_TRANSFER_TO_HOST_3D {
                    op::TRANSFER_TO_HOST
                } else {
                    op::TRANSFER_FROM_HOST
                };
                (o, op, w, &[])
            }
            CMD_TRANSFER_TO_HOST_2D => {
                let (r, offset, id) = (Rect::read(body), le64(body, 16), le32(body, 24));
                if owner(id) != Some(Renderer::Virgl) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (
                    Renderer::Virgl,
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
                let Some(&r) = self.contexts.get(&ctx) else {
                    return err(RESP_ERR_INVALID_CONTEXT_ID);
                };
                if 16 + stream.len() > self.virgl.largest() {
                    return err(RESP_ERR_OUT_OF_MEMORY);
                }
                (r, op::SUBMIT, vec![ctx, size as u32], stream)
            }
            CMD_SET_SCANOUT => {
                let (r, scanout, id) = (Rect::read(body), le32(body, 16), le32(body, 20));
                if scanout != 0 {
                    return err(RESP_ERR_INVALID_SCANOUT_ID);
                }
                // (the OpenGL renderer's resources only, so far)
                if id != 0 && owner(id) != Some(Renderer::Virgl) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (
                    Renderer::Virgl,
                    op::SCANOUT,
                    vec![id, r.x, r.y, r.width, r.height],
                    &[],
                )
            }
            CMD_RESOURCE_FLUSH => {
                let (r, id) = (Rect::read(body), le32(body, 16));
                if owner(id) != Some(Renderer::Virgl) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                (
                    Renderer::Virgl,
                    op::FLUSH,
                    vec![id, r.x, r.y, r.width, r.height],
                    &[],
                )
            }
            _ => return err(RESP_ERR_UNSPEC),
        };
        let (r, o, words, bytes) = send;
        let Some(link) = self.link(r) else {
            return err(RESP_ERR_UNSPEC);
        };
        if !link.push(o, fence, &words, bytes) {
            return Decision::Wait;
        }
        // what the OpenGL renderer holds of the guest's, now that the command went
        if r == Renderer::Virgl {
            match o {
                op::CTX_CREATE => replay.context_created(ctx, words[1], bytes),
                op::CTX_DESTROY => replay.context_destroyed(ctx),
                op::CTX_ATTACH | op::CTX_DETACH => {
                    replay.attached(ctx, words[1], o == op::CTX_ATTACH)
                }
                op::RESOURCE_CREATE => replay.resource_created(&words),
                op::RESOURCE_UNREF => replay.resource_unreffed(words[0]),
                op::ATTACH_BACKING => replay.backing(words[0], Some(core::mem::take(&mut backing))),
                op::DETACH_BACKING => replay.backing(words[0], None),
                op::SUBMIT => replay.submitted(ctx, bytes),
                op::SCANOUT => replay.scanned(words[0], [words[1], words[2], words[3], words[4]]),
                _ => {}
            }
        }
        // what the device keeps track of, now that the command went
        match o {
            op::CTX_CREATE => {
                self.contexts.insert(ctx, r);
            }
            op::CTX_DESTROY => {
                self.contexts.remove(&ctx);
            }
            op::RESOURCE_CREATE => {
                self.resources.insert(
                    words[0],
                    Owned {
                        owner: r,
                        blob_size: 0,
                        place: Some(None),
                        shared: false,
                    },
                );
            }
            op::RESOURCE_CREATE_BLOB => {
                let size = words[6] as u64 | (words[7] as u64) << 32;
                self.resources.insert(
                    words[0],
                    Owned {
                        owner: r,
                        blob_size: size,
                        place: None,
                        shared: false,
                    },
                );
            }
            op::RESOURCE_UNREF => {
                self.resources.remove(&words[0]);
                if let Some(b) = self.blobs.as_mut() {
                    b.unmap(words[0]);
                }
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
            Some(f) => Decision::Fenced {
                timeline: f
                    .ring
                    .map_or(Timeline::Device, |ring| Timeline::Ring(ctx, ring)),
                renderer: r,
                id: f.id,
                reply,
            },
            None => Decision::Reply(reply),
        }
    }
}
