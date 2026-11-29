//! The GPU against a driver that does what Linux's does: queues set up, then commands with their responses.

use super::*;
use tm_gpu_link::{Capset, Event, Fence, Local, Reader, Shared};
use tm_memory::Region;

struct Msis(Vec<u32>);
impl Msi for Msis {
    fn msi(&mut self, _: u32, data: u32) {
        self.0.push(data);
    }
}

const BAR: u64 = 0xc000_0000;
/// where the host visible region is placed
const WINDOW_BAR: u64 = 1 << 39;
const REQ: u64 = 0x3_0000;
const RESP: u64 = 0x4_0000;

fn descriptor(mem: &PhysMem, at: u64, addr: u64, len: u32, flags: u16, next: u16) {
    let mut b = [0u8; 16];
    b[..8].copy_from_slice(&addr.to_le_bytes());
    b[8..12].copy_from_slice(&len.to_le_bytes());
    b[12..14].copy_from_slice(&flags.to_le_bytes());
    b[14..16].copy_from_slice(&next.to_le_bytes());
    mem.write(at, &b).unwrap();
}

struct Driver {
    gpu: VirtioGpu,
    msis: Msis,
    /// the next available index of each queue
    avail: [u16; 2],
}

impl Driver {
    /// Features (EDID, version 1), the two queues, the configuration's MSI-X vector 2, DRIVER_OK.
    fn new(mem: &PhysMem) -> Driver {
        Driver::with(mem, false)
    }

    /// The same, with 3D (a VirGL GPU, the driver taking VIRGL).
    fn with(mem: &PhysMem, virgl: bool) -> Driver {
        Driver::make(mem, virgl, false)
    }

    /// The same, with 3D and the Vulkan renderer if `vulkan` (the driver taking blobs and context init too).
    /// With `vulkan`, the Vulkan renderer's pool is the store's [POOL_OFFSET, + POOL) (`vulkan_memory`).
    fn make(mem: &PhysMem, virgl: bool, vulkan: bool) -> Driver {
        let mut g = VirtioGpu::new(
            BAR,
            1280,
            800,
            virgl,
            vulkan.then(|| Venus {
                mem: mem.clone(),
                pool_offset: POOL_OFFSET,
                pool: POOL,
                window: WINDOW_BAR,
            }),
        );
        g.cfg_write(0x04, 2, 0x06);
        // MSI-X on (the capability's message control)
        g.cfg_write(0x86, 2, 0x8000);
        let mut msis = Msis(Vec::new());
        let mut wr = |g: &mut VirtioGpu, off: u64, size: u32, v: u64| {
            assert!(g.mmio_write(BAR + off, size, v, mem, &mut msis));
        };
        wr(&mut g, 0x14, 1, 1 | 2);
        wr(&mut g, 0x08, 4, 0);
        let taken = match (virgl, vulkan) {
            (false, _) => F_EDID,
            (true, false) => F_EDID | F_VIRGL,
            (true, true) => F_EDID | F_VIRGL | F_RESOURCE_UUID | F_RESOURCE_BLOB | F_CONTEXT_INIT,
        };
        wr(&mut g, 0x0c, 4, taken);
        wr(&mut g, 0x08, 4, 1);
        wr(&mut g, 0x0c, 4, 1);
        wr(&mut g, 0x14, 1, 1 | 2 | 8);
        wr(&mut g, 0x10, 2, 2);
        for (q, base) in [(0u64, 0x1_0000u64), (1, 0x2_0000)] {
            wr(&mut g, 0x16, 2, q);
            wr(&mut g, 0x18, 2, 8);
            for (off, a) in [(0x20, base), (0x28, base + 0x1000), (0x30, base + 0x2000)] {
                wr(&mut g, off, 4, a);
                wr(&mut g, off + 4, 4, 0);
            }
            wr(&mut g, 0x1c, 2, 1);
        }
        wr(&mut g, 0x14, 1, 1 | 2 | 8 | 4);
        // the table's entry 2 (the configuration's): data 0x42, unmasked
        wr(&mut g, 0x4000 + 32 + 8, 4, 0x42);
        wr(&mut g, 0x4000 + 32 + 12, 4, 0);
        Driver {
            gpu: g,
            msis,
            avail: [0, 0],
        }
    }

    /// One command on queue `q` (its request, then a response buffer): the response.
    fn command(&mut self, mem: &PhysMem, q: usize, req: &[u8]) -> Vec<u8> {
        let base = if q == 0 { 0x1_0000 } else { 0x2_0000 };
        // (two descriptors a command, eight in the table; the rings' entries go round by eight)
        let pair = (self.avail[q] % 4) as u64;
        let slot = (self.avail[q] % 8) as u64;
        let before = {
            let mut b = [0u8; 2];
            mem.read(base + 0x2002, &mut b).unwrap();
            u16::from_le_bytes(b)
        };
        mem.write(REQ, req).unwrap();
        mem.write(RESP, &[0xee; 2048]).unwrap();
        descriptor(
            mem,
            base + 32 * pair,
            REQ,
            req.len() as u32,
            1,
            (2 * pair + 1) as u16,
        );
        descriptor(mem, base + 32 * pair + 16, RESP, 2048, 2, 0);
        mem.write(base + 0x1004 + 2 * slot, &((2 * pair) as u16).to_le_bytes())
            .unwrap();
        self.avail[q] = self.avail[q].wrapping_add(1);
        mem.write(base + 0x1002, &self.avail[q].to_le_bytes())
            .unwrap();
        assert!(self.gpu.mmio_write(
            BAR + 0x3000 + 4 * q as u64,
            2,
            q as u64,
            mem,
            &mut self.msis
        ));
        // the answer: a used entry for this chain among those the device gave back now (none: held)
        let used_idx = |mem: &PhysMem| {
            let mut b = [0u8; 2];
            mem.read(base + 0x2002, &mut b).unwrap();
            u16::from_le_bytes(b)
        };
        let after = used_idx(mem);
        let mine = (before..after).find_map(|k| {
            let mut e = [0u8; 8];
            mem.read(base + 0x2004 + 8 * (k % 8) as u64, &mut e)
                .unwrap();
            let head = u32::from_le_bytes(e[..4].try_into().unwrap());
            (head == 2 * pair as u32)
                .then(|| u32::from_le_bytes(e[4..8].try_into().unwrap()) as usize)
        });
        let Some(n) = mine else {
            return Vec::new();
        };
        let mut out = vec![0u8; n];
        mem.read(RESP, &mut out).unwrap();
        out
    }
}

fn request(kind: u32, body: &[u32]) -> Vec<u8> {
    let mut r = vec![0u8; HEADER];
    r[0..4].copy_from_slice(&kind.to_le_bytes());
    for v in body {
        r.extend_from_slice(&v.to_le_bytes());
    }
    r
}

fn kind(resp: &[u8]) -> u32 {
    le32(resp, 0)
}

#[test]
fn the_display_and_its_edid() {
    let mem = PhysMem::flat(1 << 20);
    let mut d = Driver::new(&mem);
    // the configuration: no event, one scanout, no capset
    assert_eq!(d.gpu.mmio_read(BAR + 0x2000, 4), Some(0));
    assert_eq!(d.gpu.mmio_read(BAR + 0x2008, 4), Some(1));
    assert_eq!(d.gpu.mmio_read(BAR + 0x200c, 4), Some(0));
    let info = d.command(&mem, 0, &request(CMD_GET_DISPLAY_INFO, &[]));
    assert_eq!(kind(&info), RESP_OK_DISPLAY_INFO);
    assert_eq!(info.len(), HEADER + 24 * 16);
    assert_eq!(
        [le32(&info, 32), le32(&info, 36), le32(&info, 40)],
        [1280, 800, 1]
    );
    let edid = d.command(&mem, 0, &request(CMD_GET_EDID, &[0, 0]));
    assert_eq!(kind(&edid), RESP_OK_EDID);
    assert_eq!(le32(&edid, HEADER), 128);
    assert_eq!(
        &edid[HEADER + 8..HEADER + 16],
        &[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]
    );
    // the page's window changes: the driver hears it through the configuration's vector, and clears it
    d.gpu.set_preferred(1600, 900, &mut d.msis);
    assert_eq!(d.msis.0, [0x42], "the configuration's MSI-X vector");
    assert_eq!(d.gpu.mmio_read(BAR + 0x2000, 4), Some(EVENT_DISPLAY as u64));
    assert!(
        d.gpu
            .mmio_write(BAR + 0x2004, 4, EVENT_DISPLAY as u64, &mem, &mut d.msis)
    );
    assert_eq!(d.gpu.mmio_read(BAR + 0x2000, 4), Some(0));
    let info = d.command(&mem, 0, &request(CMD_GET_DISPLAY_INFO, &[]));
    assert_eq!([le32(&info, 32), le32(&info, 36)], [1600, 900]);
}

/// A 4 x 3 framebuffer in two pieces of guest memory, a 2 x 2 box of it moved in, shown on the scanout.
#[test]
fn a_framebuffer_reaches_the_screen() {
    let mem = PhysMem::flat(1 << 20);
    let mut d = Driver::new(&mem);
    assert_eq!(
        kind(&d.command(&mem, 0, &request(CMD_RESOURCE_CREATE_2D, &[7, 2, 4, 3]))),
        RESP_OK_NODATA
    );
    // the guest's image: pixel (x, y) is [x, y, 0x77, 0xff] (B G R X), 16 bytes a row, split after 20 bytes
    let mut image = Vec::new();
    for y in 0..3u8 {
        for x in 0..4u8 {
            image.extend_from_slice(&[x, y, 0x77, 0xff]);
        }
    }
    mem.write(0x5_0000, &image[..20]).unwrap();
    mem.write(0x6_0000, &image[20..]).unwrap();
    let mut attach = request(CMD_RESOURCE_ATTACH_BACKING, &[7, 2]);
    for (addr, len) in [(0x5_0000u64, 20u32), (0x6_0000, 28)] {
        attach.extend_from_slice(&addr.to_le_bytes());
        attach.extend_from_slice(&len.to_le_bytes());
        attach.extend_from_slice(&0u32.to_le_bytes());
    }
    assert_eq!(kind(&d.command(&mem, 0, &attach)), RESP_OK_NODATA);
    // the box at (1, 1), 2 x 2: it starts 16 + 4 bytes into the backing
    let mut t = request(CMD_TRANSFER_TO_HOST_2D, &[1, 1, 2, 2]);
    t.extend_from_slice(&20u64.to_le_bytes());
    t.extend_from_slice(&[7, 0, 0, 0, 0, 0, 0, 0]);
    // (with a fence: the response carries it back)
    t[4] = 1;
    t[8..16].copy_from_slice(&99u64.to_le_bytes());
    let r = d.command(&mem, 0, &t);
    assert_eq!(
        (kind(&r), le32(&r, 4), le64(&r, 8)),
        (RESP_OK_NODATA, FLAG_FENCE, 99)
    );
    assert_eq!(
        kind(&d.command(&mem, 0, &request(CMD_SET_SCANOUT, &[0, 0, 4, 3, 0, 7]))),
        RESP_OK_NODATA
    );
    let (w, h, stride, ptr) = d.gpu.screen().unwrap();
    assert_eq!((w, h, stride), (4, 3, 16));
    let shown = unsafe { std::slice::from_raw_parts(ptr, 48) };
    assert_eq!(
        &shown[16 + 4..16 + 12],
        &[1, 1, 0x77, 0xff, 2, 1, 0x77, 0xff]
    );
    assert_eq!(
        &shown[32 + 4..32 + 12],
        &[1, 2, 0x77, 0xff, 2, 2, 0x77, 0xff]
    );
    assert_eq!(&shown[0..4], &[0, 0, 0, 0], "outside the box: as created");
    // after a restore the pixels are made again from the backing (the whole image)
    d.gpu.resources.get_mut(&7).unwrap().pixels.clear();
    d.gpu.refill(&mem);
    let (_, _, _, ptr) = d.gpu.screen().unwrap();
    assert_eq!(unsafe { std::slice::from_raw_parts(ptr, 48) }, &image[..]);
    // gone: the scanout shows nothing
    assert_eq!(
        kind(&d.command(&mem, 0, &request(CMD_RESOURCE_UNREF, &[7, 0]))),
        RESP_OK_NODATA
    );
    assert!(d.gpu.screen().is_none());
}

#[test]
fn formats_errors_and_the_cursor() {
    let mem = PhysMem::flat(1 << 20);
    let mut d = Driver::new(&mem);
    // R8G8B8A8 is reordered to B G R A
    d.command(&mem, 0, &request(CMD_RESOURCE_CREATE_2D, &[1, 67, 1, 1]));
    mem.write(0x5_0000, &[0x10, 0x20, 0x30, 0x40]).unwrap();
    let mut attach = request(CMD_RESOURCE_ATTACH_BACKING, &[1, 1]);
    attach.extend_from_slice(&0x5_0000u64.to_le_bytes());
    attach.extend_from_slice(&[4, 0, 0, 0, 0, 0, 0, 0]);
    d.command(&mem, 0, &attach);
    let mut t = request(CMD_TRANSFER_TO_HOST_2D, &[0, 0, 1, 1]);
    t.extend_from_slice(&[0; 8]);
    t.extend_from_slice(&[1, 0, 0, 0, 0, 0, 0, 0]);
    d.command(&mem, 0, &t);
    assert_eq!(d.gpu.resources[&1].pixels, [0x30, 0x20, 0x10, 0x40]);
    // what is refused
    let e = |d: &mut Driver, r: Vec<u8>| kind(&d.command(&mem, 0, &r));
    assert_eq!(
        e(&mut d, request(CMD_RESOURCE_CREATE_2D, &[1, 2, 4, 4])),
        RESP_ERR_INVALID_RESOURCE_ID
    );
    assert_eq!(
        e(&mut d, request(CMD_RESOURCE_CREATE_2D, &[2, 99, 4, 4])),
        RESP_ERR_INVALID_PARAMETER
    );
    assert_eq!(
        e(
            &mut d,
            request(CMD_RESOURCE_CREATE_2D, &[3, 2, 20000, 20000])
        ),
        RESP_ERR_INVALID_PARAMETER
    );
    assert_eq!(
        e(&mut d, request(CMD_SET_SCANOUT, &[0, 0, 2, 2, 0, 1])),
        RESP_ERR_INVALID_PARAMETER
    );
    assert_eq!(
        e(&mut d, request(CMD_SET_SCANOUT, &[0, 0, 1, 1, 1, 1])),
        RESP_ERR_INVALID_SCANOUT_ID
    );
    assert_eq!(
        e(&mut d, request(CMD_RESOURCE_FLUSH, &[0, 0, 1, 1, 42, 0])),
        RESP_ERR_INVALID_RESOURCE_ID
    );
    assert_eq!(e(&mut d, request(0x0200, &[])), RESP_ERR_UNSPEC, "no 3D");
    // the cursor: a 64 x 64 resource, then UPDATE_CURSOR and MOVE_CURSOR on the cursor queue
    d.command(&mem, 0, &request(CMD_RESOURCE_CREATE_2D, &[9, 1, 64, 64]));
    let pos = |x: u32, y: u32| [0u32, x, y, 0];
    let mut u = request(CMD_UPDATE_CURSOR, &pos(100, 200));
    for v in [9u32, 3, 5, 0] {
        u.extend_from_slice(&v.to_le_bytes());
    }
    assert_eq!(kind(&d.command(&mem, 1, &u)), RESP_OK_NODATA);
    let (c, image) = d.gpu.cursor();
    let image = unsafe { std::slice::from_raw_parts(image, 64 * 64 * 4) };
    assert_eq!(
        (c.visible, c.x, c.y, c.hot_x, c.hot_y, image.len()),
        (true, 100, 200, 3, 5, 64 * 64 * 4)
    );
    let mut m = request(CMD_MOVE_CURSOR, &pos(7, 8));
    m.extend_from_slice(&[0; 16]);
    d.command(&mem, 1, &m);
    assert_eq!(
        (
            d.gpu.cursor().0.x,
            d.gpu.cursor().0.y,
            d.gpu.cursor().0.shape
        ),
        (7, 8, c.shape)
    );
}

/// What an untrusted guest may send: rectangles past a resource, offsets past the backing, a backing that is not
/// memory, sides that overflow, entries beyond the request. Each is refused, and nothing outside is touched.
#[test]
fn a_hostile_guest_is_refused() {
    let mem = PhysMem::flat(1 << 20);
    let mut d = Driver::new(&mem);
    let e = |d: &mut Driver, r: Vec<u8>| kind(&d.command(&mem, 0, &r));
    assert_eq!(
        e(&mut d, request(CMD_RESOURCE_CREATE_2D, &[5, 1, 8, 8])),
        RESP_OK_NODATA
    );
    // a rectangle whose x + width overflows 32 bits
    let mut t = request(CMD_TRANSFER_TO_HOST_2D, &[u32::MAX, 0, 2, 2]);
    t.extend_from_slice(&[0; 8]);
    t.extend_from_slice(&[5, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(e(&mut d, t), RESP_ERR_INVALID_PARAMETER);
    // no backing yet, then a backing too short for the box, then one outside guest memory
    let transfer = |d: &mut Driver, offset: u64| {
        let mut t = request(CMD_TRANSFER_TO_HOST_2D, &[0, 0, 8, 8]);
        t.extend_from_slice(&offset.to_le_bytes());
        t.extend_from_slice(&[5, 0, 0, 0, 0, 0, 0, 0]);
        kind(&d.command(&mem, 0, &t))
    };
    assert_eq!(transfer(&mut d, 0), RESP_ERR_UNSPEC);
    let attach = |d: &mut Driver, addr: u64, len: u32| {
        let mut a = request(CMD_RESOURCE_ATTACH_BACKING, &[5, 1]);
        a.extend_from_slice(&addr.to_le_bytes());
        a.extend_from_slice(&len.to_le_bytes());
        a.extend_from_slice(&0u32.to_le_bytes());
        kind(&d.command(&mem, 0, &a))
    };
    assert_eq!(attach(&mut d, 0x5_0000, 100), RESP_OK_NODATA);
    assert_eq!(transfer(&mut d, 0), RESP_ERR_UNSPEC);
    assert_eq!(attach(&mut d, 0x5_0000, 256), RESP_OK_NODATA);
    assert_eq!(transfer(&mut d, u64::MAX - 8), RESP_ERR_UNSPEC);
    assert_eq!(attach(&mut d, 1 << 40, 256), RESP_OK_NODATA);
    assert_eq!(transfer(&mut d, 0), RESP_ERR_UNSPEC);
    // more entries than the request holds
    assert_eq!(
        e(&mut d, request(CMD_RESOURCE_ATTACH_BACKING, &[5, 1000])),
        RESP_ERR_INVALID_PARAMETER
    );
    // a cursor of another size hides the cursor rather than reading past its image
    let mut u = request(CMD_UPDATE_CURSOR, &[0, 1, 1, 0]);
    for v in [5u32, 0, 0, 0] {
        u.extend_from_slice(&v.to_le_bytes());
    }
    assert_eq!(kind(&d.command(&mem, 1, &u)), RESP_OK_NODATA);
    assert!(!d.gpu.cursor().0.visible);
    // too much at once: the budget
    let r = e(
        &mut d,
        request(CMD_RESOURCE_CREATE_2D, &[6, 1, 16384, 16384]),
    );
    assert_eq!(r, RESP_ERR_OUT_OF_MEMORY);
    // a request too short for its header
    assert_eq!(kind(&d.command(&mem, 0, &[1, 1, 0, 0])), RESP_ERR_UNSPEC);
}

/// The Vulkan renderer's pool in the tests' store: 1 MiB after 1 MiB of RAM.
const POOL_OFFSET: u64 = 1 << 20;
const POOL: u64 = 1 << 20;

/// Guest memory for a GPU offering Vulkan: RAM at 0, and the pool after it in the store (not RAM until a blob of it
/// is mapped).
fn vulkan_memory() -> PhysMem {
    PhysMem::alloc(
        POOL_OFFSET + POOL,
        vec![Region {
            guest: 0,
            len: POOL_OFFSET,
            offset: 0,
        }],
        None,
    )
}

/// The Vulkan renderer's side of its link, and where the pool is in the guest's memory (its places).
fn vulkan_link(d: &Driver) -> (&Local, u64) {
    let link = d
        .gpu
        .three_d
        .as_ref()
        .unwrap()
        .venus
        .as_ref()
        .unwrap()
        .test_local();
    let w = |k| link.load(k) as u64;
    let at = w(tm_gpu_link::word::POOL_AT) | w(tm_gpu_link::word::POOL_AT + 1) << 32;
    (link, at)
}

/// The bytes the device wrote for the command in used-ring slot `k` of the control queue (0: not answered).
fn used_len(mem: &PhysMem, k: u64) -> u32 {
    let mut used = [0u8; 8];
    mem.read(0x1_2004 + 8 * (k % 8), &mut used).unwrap();
    u32::from_le_bytes(used[4..8].try_into().unwrap())
}

/// The control queue's used ring: how many chains the device gave back, and the heads of those after `from`.
fn used_since(mem: &PhysMem, from: u16) -> (u16, Vec<u16>) {
    let mut idx = [0u8; 2];
    mem.read(0x1_2002, &mut idx).unwrap();
    let idx = u16::from_le_bytes(idx);
    let heads = (from..idx)
        .map(|k| {
            let mut e = [0u8; 4];
            mem.read(0x1_2004 + 8 * (k % 8) as u64, &mut e).unwrap();
            u32::from_le_bytes(e) as u16
        })
        .collect();
    (idx, heads)
}

/// The descriptor head the test driver gives its `n`th request on a queue (two descriptors each, four pairs).
fn head_of(n: u16) -> u16 {
    2 * (n % 4)
}

/// The records a renderer has in its ring: (op, fence, words).
fn records(link: &Local) -> Vec<(u32, Option<Fence>, Vec<u32>)> {
    let mut v = Vec::new();
    Reader::new(link).take(|r| v.push((r.op(), r.fence(), (0..12).map(|k| r.arg(k)).collect())));
    v
}

/// A context-creating request: context `ctx` of capability set `capset`, named `name`.
fn ctx_create(ctx: u32, capset: u32, name: &[u8]) -> Vec<u8> {
    let mut r = request(CMD_CTX_CREATE, &[name.len() as u32, capset]);
    r[16..20].copy_from_slice(&ctx.to_le_bytes());
    r.extend_from_slice(name);
    r.resize(HEADER + 8 + 64, 0);
    r
}

/// `r` with a fence `id` (on `ring` of its context, if given), for context `ctx`.
fn fenced(mut r: Vec<u8>, ctx: u32, id: u64, ring: Option<u8>) -> Vec<u8> {
    r[16..20].copy_from_slice(&ctx.to_le_bytes());
    let flags = FLAG_FENCE | ring.map_or(0, |_| FLAG_INFO_RING_IDX);
    r[4..8].copy_from_slice(&flags.to_le_bytes());
    r[8..16].copy_from_slice(&id.to_le_bytes());
    r[20] = ring.unwrap_or(0);
    r
}

/// The 3D mode against an OpenGL renderer played by the test: the capability sets wait for the renderer, commands go
/// into the ring in order, and a fenced command is answered once its fence has passed.
#[test]
fn three_d_commands_go_to_the_renderer_in_order() {
    let mem = PhysMem::flat(1 << 20);
    let mut d = Driver::with(&mem, true);
    assert_eq!(
        d.gpu.mmio_read(BAR + 0x200c, 4),
        Some(2),
        "two capability sets"
    );
    // the display's size and EDID: the device's own, in 3D as in 2D
    let info = d.command(&mem, 0, &request(CMD_GET_DISPLAY_INFO, &[]));
    assert_eq!((kind(&info), le32(&info, 32)), (RESP_OK_DISPLAY_INFO, 1280));
    assert_eq!(
        kind(&d.command(&mem, 0, &request(CMD_GET_EDID, &[0, 0]))),
        RESP_OK_EDID
    );
    // asked before the renderer filled them: no answer yet
    assert!(
        d.command(&mem, 0, &request(CMD_GET_CAPSET_INFO, &[1, 0]))
            .is_empty(),
        "held"
    );
    {
        let link = d.gpu.three_d.as_ref().unwrap().virgl.test_local();
        let sets = [
            Capset {
                id: 1,
                version: 1,
                bytes: &[1; 8],
            },
            Capset {
                id: 2,
                version: 2,
                bytes: &[6, 0x10, 0, 0, 7, 0x10, 0, 0, 0, 0, 0, 0],
            },
        ];
        assert!(tm_gpu_link::fill_capsets(link, &sets));
        link.store(tm_gpu_link::word::STATE, tm_gpu_link::READY);
    }
    d.gpu.poll(&mem, &mut d.msis);
    // the held answer: capset 2 (VIRGL2), version 2, 12 bytes
    assert_eq!(used_len(&mem, 2), (HEADER + 16) as u32);
    let mut got = vec![0u8; HEADER + 16];
    mem.read(RESP, &mut got).unwrap();
    assert_eq!(
        (kind(&got), le32(&got, 24), le32(&got, 28), le32(&got, 32)),
        (RESP_OK_CAPSET_INFO, 2, 2, 12)
    );
    let set = d.command(&mem, 0, &request(CMD_GET_CAPSET, &[2, 2]));
    assert_eq!(kind(&set), RESP_OK_CAPSET);
    assert_eq!(&set[HEADER..HEADER + 8], &[6, 0x10, 0, 0, 7, 0x10, 0, 0]);
    // a context (ctx 5, named "glx", made as before context init), then a fenced submit
    assert_eq!(
        kind(&d.command(&mem, 0, &ctx_create(5, 0, b"glx"))),
        RESP_OK_NODATA
    );
    let submit = fenced(
        request(CMD_SUBMIT_3D, &[8, 0, 0xaabb_ccdd, 0x1122_3344]),
        5,
        7,
        None,
    );
    assert!(
        d.command(&mem, 0, &submit).is_empty(),
        "held until fence 7 passes"
    );
    let link = d.gpu.three_d.as_ref().unwrap().virgl.test_local();
    let got = records(link);
    assert_eq!((got[0].0, got[0].1), (tm_gpu_link::op::CTX_CREATE, None));
    assert_eq!(&got[0].2[..3], &[5, 0, 3]);
    let f = Fence {
        id: 7,
        ctx: 5,
        ring: None,
    };
    assert_eq!((got[1].0, got[1].1), (tm_gpu_link::op::SUBMIT, Some(f)));
    assert_eq!(&got[1].2[..4], &[5, 8, 0xaabb_ccdd, 0x1122_3344]);
    d.gpu.poll(&mem, &mut d.msis);
    assert_eq!(used_len(&mem, 5), 0, "not answered before its fence");
    let link = d.gpu.three_d.as_ref().unwrap().virgl.test_local();
    assert!(tm_gpu_link::post(link, Event::fence(f)));
    d.gpu.poll(&mem, &mut d.msis);
    assert_eq!(used_len(&mem, 5), HEADER as u32, "answered once it passed");
    // its context and the renderer's use stop Suspend; unknown contexts are refused
    assert!(d.gpu.renderer_in_use());
    let mut bad = request(CMD_SUBMIT_3D, &[0, 0]);
    bad[16] = 9;
    assert_eq!(kind(&d.command(&mem, 0, &bad)), RESP_ERR_INVALID_CONTEXT_ID);
}

/// A GPU offering Vulkan has the features, a third capability set, and the host visible region: BAR 2 (64-bit,
/// prefetchable, 1 GiB, sized and placed as PCI does it) and its capability after MSI-X's.
#[test]
fn a_vulkan_gpu_has_the_host_visible_region() {
    let mem = vulkan_memory();
    let mut d = Driver::make(&mem, true, true);
    assert_eq!(
        d.gpu.mmio_read(BAR + 0x200c, 4),
        Some(3),
        "three capability sets"
    );
    // the features offered (the low word)
    assert!(d.gpu.mmio_write(BAR, 4, 0, &mem, &mut d.msis));
    let offered = d.gpu.mmio_read(BAR + 0x04, 4).unwrap();
    assert_eq!(
        offered,
        F_EDID | F_VIRGL | F_RESOURCE_UUID | F_RESOURCE_BLOB | F_CONTEXT_INIT
    );
    // the capability: after MSI-X's, BAR 2, region 1, offset 0, 1 GiB
    assert_eq!(d.gpu.cfg_read(0x84) >> 8 & 0xff, 0x90);
    let cap: Vec<u32> = (0..6).map(|k| d.gpu.cfg_read(0x90 + 4 * k)).collect();
    assert_eq!(cap[0] & 0xffff_ff00, 0x0818_0000, "length 24, type 8, last");
    assert_eq!(cap[1] & 0xffff, 0x0102, "BAR 2, region 1");
    assert_eq!((cap[2], cap[3], cap[4], cap[5]), (0, 1 << 30, 0, 0));
    // BAR 2: 64-bit prefetchable; sizing reads back the size; placing it moves the region
    assert_eq!(d.gpu.cfg_read(0x18), (WINDOW_BAR as u32) | 0xc);
    assert_eq!(d.gpu.cfg_read(0x1c), (WINDOW_BAR >> 32) as u32);
    d.gpu.cfg_write(0x18, 4, 0xffff_ffff);
    d.gpu.cfg_write(0x1c, 4, 0xffff_ffff);
    assert_eq!(d.gpu.cfg_read(0x18), !((1u32 << 30) - 1) | 0xc);
    assert_eq!(d.gpu.cfg_read(0x1c), 0xffff_ffff);
    d.gpu.cfg_write(0x18, 4, 0x4000_0000);
    d.gpu.cfg_write(0x1c, 4, 0x10);
    assert_eq!(d.gpu.t.shm_offset(0x10_4000_0010), Some(0x10));
    assert_eq!(d.gpu.t.shm_offset(WINDOW_BAR), None);
    // an OpenGL-only GPU has none of it
    let plain = Driver::with(&mem, true);
    assert_eq!(plain.gpu.cfg_read(0x84) >> 8 & 0xff, 0);
    assert_eq!(plain.gpu.cfg_read(0x18), 0);
}

/// The Vulkan renderer played by the test: it is told where its pool is; its capability set waits for it, a context of
/// its set goes to it, a blob is made, mapped once the renderer says where it is, and placed at the region as RAM (the
/// guest's accesses are the renderer's bytes; it follows the BAR and the decoding); fences pass by ring, out of order
/// between rings and in order on the device's one timeline.
#[test]
fn vulkan_contexts_blobs_and_rings() {
    let mem = vulkan_memory();
    let mut d = Driver::make(&mem, true, true);
    let (vlink, pool_at) = vulkan_link(&d);
    // SAFETY: the link lives as long as the device, which the test keeps
    let vlink: &Local = unsafe { &*(vlink as *const Local) };
    assert_eq!(pool_at, mem.store_at() + POOL_OFFSET, "the pool's place");
    let w = |k| vlink.load(k) as u64;
    assert_eq!(
        w(tm_gpu_link::word::POOL_SIZE) | w(tm_gpu_link::word::POOL_SIZE + 1) << 32,
        POOL
    );
    // the VENUS set (index 2) waits for the Vulkan renderer
    assert!(
        d.command(&mem, 0, &request(CMD_GET_CAPSET_INFO, &[2, 0]))
            .is_empty()
    );
    let sets = [Capset {
        id: 4,
        version: 0,
        bytes: &[0x56; 160],
    }];
    assert!(tm_gpu_link::fill_capsets(vlink, &sets));
    vlink.store(tm_gpu_link::word::STATE, tm_gpu_link::READY);
    d.gpu.poll(&mem, &mut d.msis);
    let mut got = vec![0u8; HEADER + 16];
    mem.read(RESP, &mut got).unwrap();
    assert_eq!(
        (kind(&got), le32(&got, 24), le32(&got, 32)),
        (RESP_OK_CAPSET_INFO, 4, 160)
    );
    // a context of set 4 goes to the Vulkan renderer; a blob of its memory (resource 3, 64 KiB) too
    assert_eq!(
        kind(&d.command(&mem, 0, &ctx_create(2, 4, b"vk"))),
        RESP_OK_NODATA
    );
    let mut blob = request(
        CMD_RESOURCE_CREATE_BLOB,
        &[3, BLOB_MEM_HOST3D, 1, 0, 9, 0, 0x1_0000, 0],
    );
    blob[16] = 2;
    assert_eq!(kind(&d.command(&mem, 0, &blob)), RESP_OK_NODATA);
    // mapped at 0x2_0000 of the region: held until the renderer says where the blob is
    let map = request(CMD_RESOURCE_MAP_BLOB, &[3, 0, 0x2_0000, 0]);
    assert!(d.command(&mem, 0, &map).is_empty());
    let got = records(vlink);
    let ops: Vec<u32> = got.iter().map(|r| r.0).collect();
    use tm_gpu_link::op;
    assert_eq!(
        ops,
        [op::CTX_CREATE, op::RESOURCE_CREATE_BLOB, op::MAP_BLOB]
    );
    assert_eq!(
        &got[0].2[..3],
        &[2, 4, 2],
        "ctx 2, set 4, a name of 2 bytes"
    );
    assert_eq!(
        &got[1].2[..9],
        &[3, 2, BLOB_MEM_HOST3D, 1, 9, 0, 0x1_0000, 0, 0]
    );
    assert_eq!(got[2].2[0], 3);
    // (the blob is 0x4_0000 into the pool)
    assert!(tm_gpu_link::post(
        vlink,
        Event::mapped(3, Some((pool_at + 0x4_0000, 0x1_0000)))
    ));
    d.gpu.poll(&mem, &mut d.msis);
    let mut reply = vec![0u8; HEADER + 8];
    mem.read(RESP, &mut reply).unwrap();
    assert_eq!(
        (kind(&reply), reply[HEADER]),
        (RESP_OK_MAP_INFO, MAP_CACHE_CACHED)
    );
    // the blob is RAM at the region: the guest's writes are the renderer's bytes, and the other way round
    let at = WINDOW_BAR + 0x2_0000;
    // (the renderer finds the blob in the guest's memory, where it said it is: the store's bytes there)
    let renderer = |off: u64| pool_at + 0x4_0000 + off - mem.store_at();
    mem.write_u64(at + 8, 0x1122_3344_5566_7788).unwrap();
    let mut b = [0u8; 8];
    mem.read_store(renderer(8), &mut b);
    assert_eq!(u64::from_le_bytes(b), 0x1122_3344_5566_7788);
    mem.write_store(renderer(0xfffc), &0xcafe_f00du32.to_le_bytes());
    assert_eq!(mem.read_u32(at + 0xfffc).unwrap(), 0xcafe_f00d);
    // around it the region is still the device's: nothing there
    assert!(mem.read_u32(at + 0x1_0000).is_err());
    assert_eq!(d.gpu.mmio_read(at + 0x1_0000, 4), Some(0), "past the blob");
    assert!(
        d.gpu.mmio_write(at - 8, 8, 1, &mem, &mut d.msis),
        "before it: the region's, dropped"
    );
    // the guest moves BAR 2: the blob goes with it; with memory decoding off it is nowhere, and back when it is on
    d.gpu.cfg_write(0x18, 4, 0x4000_000c);
    d.gpu.cfg_write(0x1c, 4, 0x10);
    let moved = 0x10_4000_0000 + 0x2_0000;
    assert!(mem.read_u32(at + 0xfffc).is_err());
    assert_eq!(mem.read_u32(moved + 0xfffc).unwrap(), 0xcafe_f00d);
    d.gpu.cfg_write(0x04, 2, 0x04);
    assert!(mem.read_u32(moved + 0xfffc).is_err());
    d.gpu.cfg_write(0x04, 2, 0x06);
    assert_eq!(mem.read_u64(moved + 8).unwrap(), 0x1122_3344_5566_7788);
    d.gpu.cfg_write(0x18, 4, WINDOW_BAR as u32 | 0xc);
    d.gpu.cfg_write(0x1c, 4, (WINDOW_BAR >> 32) as u32);
    assert_eq!(mem.read_u32(at + 0xfffc).unwrap(), 0xcafe_f00d);
    // a UUID of the device's own
    let uuid = d.command(&mem, 0, &request(CMD_RESOURCE_ASSIGN_UUID, &[3, 0]));
    assert_eq!(
        (kind(&uuid), &uuid[HEADER + 8..HEADER + 16]),
        (RESP_OK_RESOURCE_UUID, &b"tidemark"[..])
    );
    // two submits on rings 0 and 1 (requests 5 and 6): ring 1's fence passes first, and only its submit is answered
    let s0 = fenced(request(CMD_SUBMIT_3D, &[0, 0]), 2, 10, Some(0));
    let s1 = fenced(request(CMD_SUBMIT_3D, &[0, 0]), 2, 11, Some(1));
    assert!(d.command(&mem, 0, &s0).is_empty());
    assert!(d.command(&mem, 0, &s1).is_empty());
    let (seen, _) = used_since(&mem, 0);
    let f = |id, ring| Fence {
        id,
        ctx: 2,
        ring: Some(ring),
    };
    assert!(tm_gpu_link::post(vlink, Event::fence(f(11, 1))));
    d.gpu.poll(&mem, &mut d.msis);
    let (seen, heads) = used_since(&mem, seen);
    assert_eq!(heads, [head_of(6)]);
    assert!(tm_gpu_link::post(vlink, Event::fence(f(10, 0))));
    d.gpu.poll(&mem, &mut d.msis);
    let (_, heads) = used_since(&mem, seen);
    assert_eq!(heads, [head_of(5)]);
    // the device's one timeline answers in order: 21 (the OpenGL renderer's, request 9) waits for 20 (the Vulkan
    // one's, request 8)
    assert_eq!(
        kind(&d.command(&mem, 0, &ctx_create(8, 2, b"gl"))),
        RESP_OK_NODATA
    );
    let a = fenced(request(CMD_SUBMIT_3D, &[0, 0]), 2, 20, None);
    let b = fenced(request(CMD_SUBMIT_3D, &[0, 0]), 8, 21, None);
    assert!(d.command(&mem, 0, &a).is_empty());
    assert!(d.command(&mem, 0, &b).is_empty());
    let (seen, _) = used_since(&mem, 0);
    let device = |id, ctx| Fence {
        id,
        ctx,
        ring: None,
    };
    let vl = d.gpu.three_d.as_ref().unwrap().virgl.test_local();
    assert!(tm_gpu_link::post(vl, Event::fence(device(21, 8))));
    d.gpu.poll(&mem, &mut d.msis);
    let (seen, heads) = used_since(&mem, seen);
    assert!(heads.is_empty(), "21 waits for 20");
    assert!(tm_gpu_link::post(vlink, Event::fence(device(20, 2))));
    d.gpu.poll(&mem, &mut d.msis);
    let (_, heads) = used_since(&mem, seen);
    assert_eq!(heads, [head_of(8), head_of(9)]);
    // unmapped, the region no longer reaches the blob; its resources stop Suspend
    assert_eq!(
        kind(&d.command(&mem, 0, &request(CMD_RESOURCE_UNMAP_BLOB, &[3, 0]))),
        RESP_OK_NODATA
    );
    assert!(mem.read_u32(at + 0xfffc).is_err());
    assert_eq!(d.gpu.mmio_read(at + 0xfffc, 4), Some(0));
    assert!(d.gpu.renderer_in_use());
    // a blob whose place is not in the pool is refused
    let mut other = request(
        CMD_RESOURCE_CREATE_BLOB,
        &[4, BLOB_MEM_HOST3D, 1, 0, 10, 0, 0x1_0000, 0],
    );
    other[16] = 2;
    assert_eq!(kind(&d.command(&mem, 0, &other)), RESP_OK_NODATA);
    assert!(
        d.command(
            &mem,
            0,
            &request(CMD_RESOURCE_MAP_BLOB, &[4, 0, 0x8_0000, 0])
        )
        .is_empty()
    );
    assert!(tm_gpu_link::post(
        vlink,
        Event::mapped(4, Some((mem.store_at(), 0x1_0000)))
    ));
    d.gpu.poll(&mem, &mut d.msis);
    let mut reply = vec![0u8; HEADER];
    mem.read(RESP, &mut reply).unwrap();
    assert_eq!(kind(&reply), RESP_ERR_UNSPEC, "guest RAM is not the pool");
    assert!(mem.read_u32(WINDOW_BAR + 0x8_0000).is_err());
    // a context of a set no renderer has is refused
    assert_eq!(
        kind(&d.command(&mem, 0, &ctx_create(4, 7, b""))),
        RESP_ERR_INVALID_PARAMETER
    );
}

/// A Vulkan renderer that could not start offers its set empty, and takes no contexts.
#[test]
fn a_failed_vulkan_renderer_offers_nothing() {
    let mem = vulkan_memory();
    let mut d = Driver::make(&mem, true, true);
    vulkan_link(&d)
        .0
        .store(tm_gpu_link::word::STATE, tm_gpu_link::FAILED);
    let info = d.command(&mem, 0, &request(CMD_GET_CAPSET_INFO, &[2, 0]));
    assert_eq!(
        (
            kind(&info),
            le32(&info, 24),
            le32(&info, 28),
            le32(&info, 32)
        ),
        (RESP_OK_CAPSET_INFO, 4, 0, 0)
    );
    assert_eq!(
        kind(&d.command(&mem, 0, &ctx_create(2, 4, b""))),
        RESP_ERR_INVALID_PARAMETER
    );
}

/// A GPU's state goes through the products' saved state (CBOR, as ciborium writes and reads it) and back: its cursor's
/// image (16 KiB) is longer than the reader's scratch buffer, which only an owned byte buffer is read past.
#[test]
fn the_state_goes_through_cbor_and_back() {
    let mut gpu = VirtioGpu::new(BAR, 1280, 800, false, None);
    gpu.cursor_image[4 * 64 * 64 - 1] = 7;
    let mut saved = Vec::new();
    ciborium::into_writer(&gpu, &mut saved).unwrap();
    let back: VirtioGpu = ciborium::from_reader(&saved[..]).unwrap();
    assert_eq!(back.cursor_image[4 * 64 * 64 - 1], 7);
    assert_eq!(back.preferred, (1280, 800));
}
