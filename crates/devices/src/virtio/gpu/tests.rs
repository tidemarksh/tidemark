//! The GPU against a driver that does what Linux's does: queues set up, then commands with their responses.

use super::*;

struct Msis(Vec<u32>);
impl Msi for Msis {
    fn msi(&mut self, _: u32, data: u32) {
        self.0.push(data);
    }
}

const BAR: u64 = 0xc000_0000;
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
        let mut g = VirtioGpu::new(BAR, 1280, 800);
        g.cfg_write(0x04, 2, 0x06);
        // MSI-X on (the capability's message control)
        g.cfg_write(0x86, 2, 0x8000);
        let mut msis = Msis(Vec::new());
        let mut wr = |g: &mut VirtioGpu, off: u64, size: u32, v: u64| {
            assert!(g.mmio_write(BAR + off, size, v, mem, &mut msis));
        };
        wr(&mut g, 0x14, 1, 1 | 2);
        wr(&mut g, 0x08, 4, 0);
        wr(&mut g, 0x0c, 4, F_EDID);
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
        // the used ring's last entry: the bytes written
        let mut used = [0u8; 8];
        mem.read(base + 0x2004 + 8 * slot, &mut used).unwrap();
        let n = u32::from_le_bytes(used[4..8].try_into().unwrap()) as usize;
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
