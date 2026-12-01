//! The virtio GPU in 2D (virtio 1.2, 5.7), as QEMU's `virtio-gpu-pci`: one scanout, EDID, and a hardware cursor. The
//! guest's resources are images the device keeps (here, in the module's memory); the guest attaches pages of its
//! own memory to each as its backing, copies rectangles from them with TRANSFER_TO_HOST_2D, points the scanout at a
//! resource with SET_SCANOUT and says what changed with RESOURCE_FLUSH. The page shows the scanout's resource and the
//! cursor. The scanout's preferred size is the page's (display info and EDID); when it changes, the driver is told
//! through a configuration event.
//!
//! Every resource is kept as B, G, R, A bytes whatever the guest's format (the bytes are reordered as they are
//! copied in), so the page draws them as it draws the standard VGA's 32-bit modes. Resources' pixels are not part
//! of a saved state: a restored resource is filled again from its backing.

use std::collections::BTreeMap;

use super::{Event, Transport};
use crate::Msi;
use tm_memory::PhysMem;

const CONTROLQ: usize = 0;
const CURSORQ: usize = 1;

const F_VIRGL: u64 = 1 << 0;
const F_EDID: u64 = 1 << 1;
const F_RESOURCE_UUID: u64 = 1 << 2;
const F_RESOURCE_BLOB: u64 = 1 << 3;
const F_CONTEXT_INIT: u64 = 1 << 4;
/// The host visible region's id, and its size (address space only: a mapped blob is placed in it as RAM).
const SHM_HOST_VISIBLE: u8 = 1;
pub const WINDOW_SIZE: u64 = 1 << 30;
const EVENT_DISPLAY: u32 = 1;

const CMD_GET_DISPLAY_INFO: u32 = 0x0100;
const CMD_RESOURCE_CREATE_2D: u32 = 0x0101;
const CMD_RESOURCE_UNREF: u32 = 0x0102;
const CMD_SET_SCANOUT: u32 = 0x0103;
const CMD_RESOURCE_FLUSH: u32 = 0x0104;
const CMD_TRANSFER_TO_HOST_2D: u32 = 0x0105;
const CMD_RESOURCE_ATTACH_BACKING: u32 = 0x0106;
const CMD_RESOURCE_DETACH_BACKING: u32 = 0x0107;
const CMD_GET_CAPSET_INFO: u32 = 0x0108;
const CMD_GET_CAPSET: u32 = 0x0109;
const CMD_GET_EDID: u32 = 0x010a;
const CMD_RESOURCE_ASSIGN_UUID: u32 = 0x010b;
const CMD_RESOURCE_CREATE_BLOB: u32 = 0x010c;
const CMD_CTX_CREATE: u32 = 0x0200;
const CMD_CTX_DESTROY: u32 = 0x0201;
const CMD_CTX_ATTACH_RESOURCE: u32 = 0x0202;
const CMD_CTX_DETACH_RESOURCE: u32 = 0x0203;
const CMD_RESOURCE_CREATE_3D: u32 = 0x0204;
const CMD_TRANSFER_TO_HOST_3D: u32 = 0x0205;
const CMD_TRANSFER_FROM_HOST_3D: u32 = 0x0206;
const CMD_SUBMIT_3D: u32 = 0x0207;
const CMD_RESOURCE_MAP_BLOB: u32 = 0x0208;
const CMD_RESOURCE_UNMAP_BLOB: u32 = 0x0209;
const CMD_UPDATE_CURSOR: u32 = 0x0300;
const CMD_MOVE_CURSOR: u32 = 0x0301;

const RESP_OK_NODATA: u32 = 0x1100;
const RESP_OK_DISPLAY_INFO: u32 = 0x1101;
const RESP_OK_CAPSET_INFO: u32 = 0x1102;
const RESP_OK_CAPSET: u32 = 0x1103;
const RESP_OK_EDID: u32 = 0x1104;
const RESP_OK_RESOURCE_UUID: u32 = 0x1105;
const RESP_OK_MAP_INFO: u32 = 0x1106;
const RESP_ERR_UNSPEC: u32 = 0x1200;
const RESP_ERR_OUT_OF_MEMORY: u32 = 0x1201;
const RESP_ERR_INVALID_SCANOUT_ID: u32 = 0x1202;
const RESP_ERR_INVALID_RESOURCE_ID: u32 = 0x1203;
const RESP_ERR_INVALID_CONTEXT_ID: u32 = 0x1204;
const RESP_ERR_INVALID_PARAMETER: u32 = 0x1205;

const FLAG_FENCE: u32 = 1;
const FLAG_INFO_RING_IDX: u32 = 1 << 1;
const BLOB_MEM_HOST3D: u32 = 2;
/// A mapped blob is cached memory to the guest (it is the renderer's ordinary memory).
const MAP_CACHE_CACHED: u8 = 1;
const HEADER: usize = 24;
const MAX_SCANOUTS: usize = 16;
/// The cursor's side, in pixels (the specification's).
pub const CURSOR_SIDE: u32 = 64;
/// The most bytes all resources' pixels may take, and the largest side of one.
const PIXELS_BUDGET: u64 = 128 << 20;
const MAX_SIDE: u32 = 16384;
/// The most backing entries one resource may have, and the longest request read.
const MAX_ENTRIES: u32 = 1 << 18;
const MAX_REQUEST: usize = 16 + 16 * MAX_ENTRIES as usize + HEADER;

/// For each of B, G, R, A, the byte of a pixel in the guest's format it comes from. None: a format the device does not
/// take.
fn order(format: u32) -> Option<[usize; 4]> {
    // (bytes in memory, first to last)
    Some(match format {
        1 | 2 => [0, 1, 2, 3],    // B8G8R8A8, B8G8R8X8: B G R A
        3 | 4 => [3, 2, 1, 0],    // A8R8G8B8, X8R8G8B8: A R G B
        67 | 134 => [2, 1, 0, 3], // R8G8B8A8, R8G8B8X8: R G B A
        68 | 121 => [1, 2, 3, 0], // X8B8G8R8, A8B8G8R8: A B G R
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    fn read(b: &[u8]) -> Rect {
        Rect {
            x: le32(b, 0),
            y: le32(b, 4),
            width: le32(b, 8),
            height: le32(b, 12),
        }
    }

    /// Within an image of `width` x `height` (no overflow).
    fn within(&self, width: u32, height: u32) -> bool {
        (self.x as u64 + self.width as u64) <= width as u64
            && (self.y as u64 + self.height as u64) <= height as u64
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Resource {
    format: u32,
    width: u32,
    height: u32,
    /// the guest's pages: (guest address, length), in order
    backing: Vec<(u64, u32)>,
    /// B, G, R, A, row after row (made again from the backing when restored)
    #[serde(skip)]
    pixels: Vec<u8>,
}

/// What the page shows of the cursor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Cursor {
    /// the guest set a cursor image (0: it hid it)
    pub visible: bool,
    pub x: u32,
    pub y: u32,
    pub hot_x: u32,
    pub hot_y: u32,
    /// moves whenever the image changes
    pub shape: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct VirtioGpu {
    t: Transport,
    events_read: u32,
    preferred: (u32, u32),
    resources: BTreeMap<u32, Resource>,
    /// the scanout: its resource and the rectangle of it shown
    scanout: Option<(u32, Rect)>,
    cursor: Cursor,
    /// the cursor's image, 64 x 64, B, G, R, A
    #[serde(with = "serde_bytes_vec")]
    cursor_image: Vec<u8>,
    /// bytes all resources' pixels take
    used: u64,
    /// the 3D mode (a VirGL GPU): what goes to the renderers in the GPU worker. It is not saved: a machine whose
    /// renderers hold anything is not suspended.
    #[serde(skip)]
    three_d: Option<Box<context::ThreeD>>,
    /// what the OpenGL renderer holds of the guest's, as the records that would make it again
    #[serde(default)]
    replay: replay::Replay,
}

/// Where saving the OpenGL renderer's contents stands (`VirtioGpu::save_step`).
pub enum GpuSave {
    /// it holds nothing of the guest's: the machine is saved as it is
    Nothing,
    /// not yet: ask again
    NotYet,
    /// its contents are in the save's file (their bytes)
    Saved(u64),
    /// it cannot be saved (why)
    Failed(&'static str),
}

/// The Vulkan renderer a GPU offers (Venus): guest memory's port, the pool in its store that the memory the renderer
/// shares with the guest comes from (`pool` bytes from offset `pool_offset`), and where the host
/// visible region is until the guest places it (in the machine's 64-bit PCI window).
pub struct Venus {
    pub mem: PhysMem,
    pub pool_offset: u64,
    pub pool: u64,
    pub window: u64,
}

/// (the cursor's image as one byte string)
mod serde_bytes_vec {
    use serde::{Deserializer, Serializer};
    pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_bytes(v)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let v: [u8; 4 * 64 * 64] = crate::state::bytes::deserialize(d)?;
        Ok(v.to_vec())
    }
}

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4)
        .map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn le64(b: &[u8], at: usize) -> u64 {
    b.get(at..at + 8)
        .map_or(0, |s| u64::from_le_bytes(s.try_into().unwrap()))
}

/// A response: the request's header with the type set (the fence copied when the request asked for one).
fn response(request: &[u8], kind: u32, payload: &[u8]) -> Vec<u8> {
    let mut r = vec![0u8; HEADER];
    r[0..4].copy_from_slice(&kind.to_le_bytes());
    let flags = le32(request, 4);
    if flags & FLAG_FENCE != 0 {
        r[4..8].copy_from_slice(&FLAG_FENCE.to_le_bytes());
        r[8..16].copy_from_slice(&le64(request, 8).to_le_bytes());
    }
    // ctx_id, ring_idx as given
    r[16..24].copy_from_slice(request.get(16..24).unwrap_or(&[0; 8]));
    r.extend_from_slice(payload);
    r
}

/// Copy `out.len()` bytes from offset `at` of a backing (pages in order) out of guest memory. False: the backing is
/// too short.
fn read_backing(mem: &PhysMem, backing: &[(u64, u32)], mut at: u64, out: &mut [u8]) -> bool {
    let mut done = 0usize;
    for &(addr, len) in backing {
        let len = len as u64;
        if at >= len {
            at -= len;
            continue;
        }
        let n = ((len - at) as usize).min(out.len() - done);
        if mem.read(addr + at, &mut out[done..done + n]).is_err() {
            return false;
        }
        done += n;
        at = 0;
        if done == out.len() {
            return true;
        }
    }
    done == out.len()
}

impl VirtioGpu {
    /// A GPU whose BAR is at `bar` until the guest moves it, preferring a screen of `width` x `height`; with `three_d`,
    /// it offers 3D (the guest's OpenGL, rendered by the GPU worker), and with `venus` also the guest's Vulkan (blobs,
    /// contexts of a capability set, and the host visible region).
    pub fn new(
        bar: u64,
        width: u32,
        height: u32,
        three_d: bool,
        venus: Option<Venus>,
    ) -> VirtioGpu {
        let venus = venus.filter(|_| three_d);
        let mut features = if three_d { F_EDID | F_VIRGL } else { F_EDID };
        if venus.is_some() {
            features |= F_RESOURCE_UUID | F_RESOURCE_BLOB | F_CONTEXT_INIT;
        }
        // device type 16, display controller (0x03, "other" 0x80): not VGA compatible, as virtio-gpu-pci
        let mut t = Transport::new(16, 0x03, 0x80, bar, features, 2, 3);
        if let Some(v) = &venus {
            t = t.with_shared_memory(SHM_HOST_VISIBLE, v.window, WINDOW_SIZE);
        }
        VirtioGpu {
            t,
            events_read: 0,
            preferred: (width, height),
            resources: BTreeMap::new(),
            scanout: None,
            cursor: Cursor::default(),
            cursor_image: vec![0; 4 * 64 * 64],
            used: 0,
            three_d: three_d.then(|| {
                let venus = venus.map(|v| {
                    // (the renderer finds the pool's bytes in the guest's memory: where the store is there, plus the
                    // offset)
                    let at = v.mem.store_at() + v.pool_offset;
                    let pool = blob::Pool {
                        offset: v.pool_offset,
                        size: v.pool,
                        at,
                    };
                    (v.mem, pool)
                });
                Box::new(context::ThreeD::new(venus, WINDOW_SIZE))
            }),
            replay: replay::Replay::default(),
        }
    }

    /// The driver took 3D: its commands go to the renderer.
    fn in_3d(&self) -> bool {
        self.three_d.is_some() && self.t.driver_features() & F_VIRGL != 0
    }

    /// Where the OpenGL renderer's link is (a VirGL GPU's, in the VM's memory), for the page to hand the GPU worker.
    pub fn link(&self) -> Option<*const u8> {
        self.three_d.as_ref().map(|v| v.virgl.base())
    }

    /// Where the Vulkan renderer's link is (in the VM's memory), if the GPU offers the guest's Vulkan.
    pub fn vulkan_link(&self) -> Option<*const u8> {
        self.three_d
            .as_ref()
            .and_then(|v| v.venus.as_ref())
            .map(|l| l.base())
    }

    /// The renderer holds something of the guest's (contexts or resources): the machine's state cannot be saved, as
    /// what the renderer keeps in the browser's GPU is not part of it.
    pub fn renderer_in_use(&self) -> bool {
        self.three_d.as_ref().is_some_and(|v| v.in_use())
    }

    /// The scanout shows one of the renderer's resources (the GPU worker draws it): the rectangle's size.
    pub fn screen_3d(&self) -> Option<(u32, u32)> {
        let v = self.three_d.as_ref()?;
        if !self.in_3d() {
            return None;
        }
        v.scanout.map(|(_, r)| (r.width, r.height))
    }

    /// Take a saved state (Suspend), keeping the link with the GPU worker (its memory is this device's): the OpenGL
    /// renderer, which starts empty, is made again what it held (the replayed records, then its contents loaded from
    /// the save's file) before the guest's requests go to it.
    pub fn restore(&mut self, mut saved: VirtioGpu, mem: &PhysMem) {
        saved.three_d = self.three_d.take();
        saved.refill(mem);
        *self = saved;
        if let Some(v) = self.three_d.as_mut()
            && !self.replay.is_empty()
        {
            let base = mem.store_at();
            // (a stream's record: its words before it)
            let largest = v.virgl.largest().saturating_sub(64);
            let records = self.replay.records(
                |addr, len| mem.locate(addr, len as u64).map(|at| base + at),
                largest,
            );
            v.restore(&self.replay, records);
        }
    }

    /// A step of saving what the OpenGL renderer holds of the guest's (the machine stopped, Suspend): its contents
    /// written to the save's file once every request is answered. The machine is saved once it says so.
    pub fn save_step(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) -> GpuSave {
        if self.three_d.is_none() {
            return GpuSave::Nothing;
        }
        self.pump(mem, lapic);
        let replay = &self.replay;
        match self.three_d.as_mut().unwrap().save_step(replay) {
            context::Save::Nothing => GpuSave::Nothing,
            context::Save::NotYet => GpuSave::NotYet,
            context::Save::Saved(bytes) => GpuSave::Saved(bytes),
            context::Save::Failed(why) => GpuSave::Failed(why),
        }
    }

    /// What the GPU worker has done: answer the requests whose fences passed, and hand it what waited.
    pub fn poll(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        if self.three_d.is_some() {
            self.pump(mem, lapic);
        }
    }

    /// Write a response into a request's chain and give the chain back to the driver.
    fn complete(
        &mut self,
        mem: &PhysMem,
        q: usize,
        head: u16,
        chain: &[(u64, u32, bool)],
        reply: &[u8],
    ) {
        let mut written = 0usize;
        for &(addr, len, write) in chain {
            if !write || written >= reply.len() {
                continue;
            }
            let n = (len as usize).min(reply.len() - written);
            let _ = mem.write(addr, &reply[written..written + n]);
            written += n;
        }
        self.t.push_used(mem, q, head, written as u32);
    }

    /// The 3D mode's requests: hand the renderers what can go, in order, and answer what is done.
    fn pump(&mut self, mem: &PhysMem, lapic: &mut dyn Msi) {
        let mut answered = false;
        let Some(mut v) = self.three_d.take() else {
            return;
        };
        if v.send_reset() && v.restored() {
            while let Some(held) = v.pending.pop_front() {
                // (the display's size and EDID are the device's own, as in 2D)
                if matches!(le32(&held.request, 0), CMD_GET_DISPLAY_INFO | CMD_GET_EDID) {
                    let reply = self.control(&held.request, mem);
                    self.complete(mem, CONTROLQ, held.head, &held.chain, &reply);
                    answered = true;
                    continue;
                }
                match v.handle(held, mem, &mut self.replay) {
                    context::Step::Reply(held, reply) => {
                        self.complete(mem, CONTROLQ, held.head, &held.chain, &reply);
                        answered = true;
                    }
                    context::Step::Held => {}
                    context::Step::Wait(held) => {
                        v.pending.push_front(held);
                        break;
                    }
                }
            }
        }
        for (held, reply) in v.collect() {
            self.complete(mem, CONTROLQ, held.head, &held.chain, &reply);
            answered = true;
        }
        self.three_d = Some(v);
        if answered && self.t.wants_interrupt(mem, CONTROLQ) {
            self.t.interrupt(CONTROLQ, lapic);
        }
    }

    pub fn cfg_read(&self, reg: u32) -> u32 {
        self.t.cfg_read(reg)
    }
    /// The INTA pin's level (see `Transport::intx`).
    pub fn intx(&self) -> bool {
        self.t.intx()
    }
    /// The queues as they stand (see `Transport::describe`).
    pub fn describe(&self, mem: &PhysMem) -> String {
        self.t.describe(mem)
    }
    pub fn cfg_write(&mut self, reg: u32, size: u32, v: u32) {
        self.t.cfg_write(reg, size, v);
        // (the guest may have moved the host visible region, or turned its decoding off or on: the mapped blobs follow)
        let base = self.t.shm_base();
        if let Some(b) = self.three_d.as_mut().and_then(|t| t.blobs.as_mut()) {
            b.moved(base);
        }
    }

    /// The configuration: events_read, events_clear, num_scanouts, num_capsets.
    fn devcfg(&self) -> [u8; 16] {
        let mut c = [0u8; 16];
        c[0..4].copy_from_slice(&self.events_read.to_le_bytes());
        c[8..12].copy_from_slice(&1u32.to_le_bytes());
        // the capability sets of a 3D GPU (VIRGL and VIRGL2, and VENUS with the Vulkan renderer)
        let capsets = self
            .three_d
            .as_ref()
            .map_or(0, |v| v.capsets().len() as u32);
        c[12..16].copy_from_slice(&capsets.to_le_bytes());
        c
    }

    pub fn mmio_read(&mut self, pa: u64, size: u32) -> Option<u64> {
        // (the host visible region where no blob is placed)
        if self.t.shm_offset(pa).is_some() {
            return Some(0);
        }
        let c = self.devcfg();
        self.t.mmio_read(pa, size, &c)
    }

    /// True if the access was the GPU's.
    pub fn mmio_write(
        &mut self,
        pa: u64,
        size: u32,
        v: u64,
        mem: &PhysMem,
        lapic: &mut dyn Msi,
    ) -> bool {
        if self.t.shm_offset(pa).is_some() {
            return true;
        }
        if let Some(off) = self.t.devcfg_offset(pa) {
            // events_clear: write 1 to clear
            if off == 4 {
                self.events_read &= !(v as u32);
            }
            let _ = size;
            return true;
        }
        match self.t.mmio_write(pa, size, v) {
            None => false,
            Some(Event::Notify(q)) => {
                self.serve(q as usize, mem, lapic);
                true
            }
            Some(Event::Reset) => {
                self.resources.clear();
                self.scanout = None;
                self.cursor = Cursor::default();
                self.used = 0;
                self.events_read = 0;
                if let Some(v) = self.three_d.as_mut() {
                    v.reset();
                }
                self.replay.clear();
                self.pump(mem, lapic);
                true
            }
            Some(Event::None) => true,
        }
    }

    /// The screen size the page would like: the driver is told when it changes.
    pub fn set_preferred(&mut self, width: u32, height: u32, lapic: &mut dyn Msi) {
        let size = (width.clamp(640, MAX_SIDE), height.clamp(480, MAX_SIDE));
        if size == self.preferred {
            return;
        }
        self.preferred = size;
        self.events_read |= EVENT_DISPLAY;
        self.t.config_changed(lapic);
    }

    /// What the scanout shows: its resource's size, bytes a line, and where its first shown pixel is (a host
    /// address; the pixels are B, G, R, A).
    pub fn screen(&self) -> Option<(u32, u32, u32, *const u8)> {
        let (id, r) = self.scanout?;
        let res = self.resources.get(&id)?;
        if res.pixels.is_empty() {
            return None;
        }
        let stride = res.width * 4;
        let at = r.y as usize * stride as usize + r.x as usize * 4;
        Some((r.width, r.height, stride, unsafe {
            res.pixels.as_ptr().add(at)
        }))
    }

    /// The cursor, and where its image is (64 x 64 B, G, R, A). In 3D mode the image is the one the GPU worker reads
    /// back, and its changes count too.
    pub fn cursor(&self) -> (Cursor, *const u8) {
        match self.three_d.as_ref() {
            Some(v) if self.in_3d() => {
                let mut c = self.cursor;
                c.shape = c.shape.wrapping_add(v.virgl.cursor_shape());
                (c, v.virgl.cursor_image())
            }
            _ => (self.cursor, self.cursor_image.as_ptr()),
        }
    }

    /// Run what the driver made available in queue `q`.
    fn serve(&mut self, q: usize, mem: &PhysMem, lapic: &mut dyn Msi) {
        if q != CONTROLQ && q != CURSORQ {
            return;
        }
        let mut any = false;
        let in_3d = self.in_3d();
        while let Some(head) = self.t.pop(mem, q) {
            let chain = self.t.chain(mem, q, head);
            let mut request = Vec::new();
            for &(addr, len, write) in &chain {
                if write || request.len() >= MAX_REQUEST {
                    continue;
                }
                let n = (len as usize).min(MAX_REQUEST - request.len());
                let start = request.len();
                request.resize(start + n, 0);
                let _ = mem.read(addr, &mut request[start..]);
            }
            if in_3d && q == CONTROLQ {
                // (in order, through the renderer: see pump)
                if let Some(v) = self.three_d.as_mut() {
                    v.pending.push_back(context::Held {
                        head,
                        chain,
                        request,
                    });
                }
                continue;
            }
            let reply = if q == CONTROLQ {
                self.control(&request, mem)
            } else {
                self.cursor_command(&request)
            };
            self.complete(mem, q, head, &chain, &reply);
            any = true;
        }
        if any && self.t.wants_interrupt(mem, q) {
            self.t.interrupt(q, lapic);
        }
        if in_3d && q == CONTROLQ {
            self.pump(mem, lapic);
        }
    }

    fn control(&mut self, req: &[u8], mem: &PhysMem) -> Vec<u8> {
        if req.len() < HEADER {
            return response(req, RESP_ERR_UNSPEC, &[]);
        }
        let body = &req[HEADER..];
        let ok = |payload: &[u8]| response(req, RESP_OK_NODATA, payload);
        let err = |kind: u32| response(req, kind, &[]);
        match le32(req, 0) {
            CMD_GET_DISPLAY_INFO => {
                let mut info = vec![0u8; 24 * MAX_SCANOUTS];
                let (w, h) = self.preferred;
                info[8..12].copy_from_slice(&w.to_le_bytes());
                info[12..16].copy_from_slice(&h.to_le_bytes());
                info[16..20].copy_from_slice(&1u32.to_le_bytes());
                response(req, RESP_OK_DISPLAY_INFO, &info)
            }
            CMD_GET_EDID => {
                if le32(body, 0) != 0 {
                    return err(RESP_ERR_INVALID_SCANOUT_ID);
                }
                let mut payload = vec![0u8; 8 + 1024];
                payload[0..4].copy_from_slice(&128u32.to_le_bytes());
                payload[8..136]
                    .copy_from_slice(&crate::vga::edid(self.preferred.0, self.preferred.1));
                response(req, RESP_OK_EDID, &payload)
            }
            CMD_RESOURCE_CREATE_2D => {
                let (id, format, width, height) =
                    (le32(body, 0), le32(body, 4), le32(body, 8), le32(body, 12));
                if id == 0 || self.resources.contains_key(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                if order(format).is_none()
                    || width == 0
                    || height == 0
                    || width > MAX_SIDE
                    || height > MAX_SIDE
                {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                let bytes = width as u64 * height as u64 * 4;
                if self.used + bytes > PIXELS_BUDGET {
                    return err(RESP_ERR_OUT_OF_MEMORY);
                }
                self.used += bytes;
                let pixels = vec![0u8; bytes as usize];
                self.resources.insert(
                    id,
                    Resource {
                        format,
                        width,
                        height,
                        backing: Vec::new(),
                        pixels,
                    },
                );
                ok(&[])
            }
            CMD_RESOURCE_UNREF => {
                let id = le32(body, 0);
                let Some(res) = self.resources.remove(&id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                self.used -= res.width as u64 * res.height as u64 * 4;
                if self.scanout.is_some_and(|(s, _)| s == id) {
                    self.scanout = None;
                }
                ok(&[])
            }
            CMD_SET_SCANOUT => {
                let (r, scanout, id) = (Rect::read(body), le32(body, 16), le32(body, 20));
                if scanout != 0 {
                    return err(RESP_ERR_INVALID_SCANOUT_ID);
                }
                if id == 0 {
                    self.scanout = None;
                    return ok(&[]);
                }
                let Some(res) = self.resources.get(&id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                if r.width == 0 || r.height == 0 || !r.within(res.width, res.height) {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                self.scanout = Some((id, r));
                ok(&[])
            }
            CMD_RESOURCE_FLUSH => {
                // (the page draws the scanout's resource at every frame)
                let id = le32(body, 16);
                if !self.resources.contains_key(&id) {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                }
                ok(&[])
            }
            CMD_TRANSFER_TO_HOST_2D => {
                let (r, offset, id) = (Rect::read(body), le64(body, 16), le32(body, 24));
                let Some(res) = self.resources.get_mut(&id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                if !r.within(res.width, res.height) {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                if !transfer(res, r, offset, mem) {
                    return err(RESP_ERR_UNSPEC);
                }
                ok(&[])
            }
            CMD_RESOURCE_ATTACH_BACKING => {
                let (id, n) = (le32(body, 0), le32(body, 4));
                let Some(res) = self.resources.get_mut(&id) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                if n > MAX_ENTRIES || body.len() < 8 + 16 * n as usize {
                    return err(RESP_ERR_INVALID_PARAMETER);
                }
                res.backing = (0..n as usize)
                    .map(|k| (le64(body, 8 + 16 * k), le32(body, 8 + 16 * k + 8)))
                    .collect();
                ok(&[])
            }
            CMD_RESOURCE_DETACH_BACKING => {
                let Some(res) = self.resources.get_mut(&le32(body, 0)) else {
                    return err(RESP_ERR_INVALID_RESOURCE_ID);
                };
                res.backing.clear();
                ok(&[])
            }
            // (no 3D, no capsets, no blobs)
            _ => err(RESP_ERR_UNSPEC),
        }
    }

    fn cursor_command(&mut self, req: &[u8]) -> Vec<u8> {
        if req.len() < HEADER + 32 {
            return response(req, RESP_ERR_UNSPEC, &[]);
        }
        let body = &req[HEADER..];
        let (x, y) = (le32(body, 4), le32(body, 8));
        match le32(req, 0) {
            CMD_UPDATE_CURSOR => {
                let id = le32(body, 16);
                self.cursor.x = x;
                self.cursor.y = y;
                self.cursor.hot_x = le32(body, 20);
                self.cursor.hot_y = le32(body, 24);
                let in_3d = self.in_3d();
                match self.resources.get(&id) {
                    // (one of the renderer's: the worker reads its image back)
                    _ if in_3d => {
                        let v = self.three_d.as_mut().unwrap();
                        self.cursor.visible = v.has_resource(id);
                        if self.cursor.visible {
                            v.cursor(id);
                        }
                    }
                    Some(res) if res.width == CURSOR_SIDE && res.height == CURSOR_SIDE => {
                        self.cursor_image.copy_from_slice(&res.pixels);
                        self.cursor.visible = true;
                    }
                    // (resource 0, or one not a cursor's size: no cursor)
                    _ => self.cursor.visible = false,
                }
                self.cursor.shape = self.cursor.shape.wrapping_add(1);
            }
            CMD_MOVE_CURSOR => {
                self.cursor.x = x;
                self.cursor.y = y;
            }
            _ => return response(req, RESP_ERR_UNSPEC, &[]),
        }
        response(req, RESP_OK_NODATA, &[])
    }

    /// After a restore: each resource's pixels made again from its backing (they are not saved).
    pub fn refill(&mut self, mem: &PhysMem) {
        for res in self.resources.values_mut() {
            res.pixels = vec![0u8; res.width as usize * res.height as usize * 4];
            if !res.backing.is_empty() {
                let whole = Rect {
                    x: 0,
                    y: 0,
                    width: res.width,
                    height: res.height,
                };
                transfer(res, whole, 0, mem);
            }
        }
    }
}

/// Copy rectangle `r` of a resource from its backing, row by row from `offset` (QEMU's reading: the backing holds
/// the image with the resource's own stride, `offset` where the rectangle's first row starts), reordering the bytes
/// to B, G, R, A. False: the backing does not hold it.
fn transfer(res: &mut Resource, r: Rect, offset: u64, mem: &PhysMem) -> bool {
    let Some(ord) = order(res.format) else {
        return false;
    };
    let stride = res.width as u64 * 4;
    let mut row = vec![0u8; r.width as usize * 4];
    for h in 0..r.height as u64 {
        if !read_backing(mem, &res.backing, offset + stride * h, &mut row) {
            return false;
        }
        let dst = ((r.y as u64 + h) * stride + r.x as u64 * 4) as usize;
        let out = &mut res.pixels[dst..dst + row.len()];
        if ord == [0, 1, 2, 3] {
            out.copy_from_slice(&row);
        } else {
            for (o, i) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(row.as_chunks::<4>().0)
            {
                // B G R A from the guest's order
                for (k, &from) in ord.iter().enumerate() {
                    o[k] = i[from];
                }
            }
        }
    }
    true
}

mod blob;
mod context;
mod link;
mod replay;

#[cfg(test)]
mod tests;
