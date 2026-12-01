//! The renderer's part of a saved machine: every resource's contents, which live in the browser's GPU and in no
//! state the machine keeps, written to the save's file (a machine's Suspend) and read back from it into the same
//! resources made again (its restore: the device replays what made them first). Each level of each resource is read
//! as virglrenderer reads one for the guest (its transfers), whole: a piece is the resource's id, the level, the
//! length, and the bytes, one layer or slice after another (rows packed, as the format's blocks are).
//!
//! The file is the GPU worker's (`library.js`): it opens it when the renderer asks (`wanted`), and the work waits
//! until it has (`given`); it closes it after.

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::{c_char, c_void};
use core::sync::atomic::{AtomicI32, AtomicU32, Ordering::SeqCst};

use tm_virglrenderer_sys as v;

/// The start of a format's description (`struct util_format_description`): what a block of it is.
#[repr(C)]
struct FormatHead {
    format: u32,
    name: *const c_char,
    short_name: *const c_char,
    /// width, height, depth (in pixels), bits
    block: [u32; 4],
}

unsafe extern "C" {
    /// virglrenderer's table of formats (its generated `u_format_table.c`)
    fn util_format_description(format: u32) -> *const FormatHead;
    /// (the GPU worker, `library.js`) append `len` bytes to the file; the bytes written, or -1
    fn tm_gpu_virgl_file_write(at: *const u8, len: u32) -> i32;
    /// read up to `len` bytes of the file at `offset`; the bytes read, or -1
    fn tm_gpu_virgl_file_read(at: *mut u8, len: u32, offset: f64) -> i32;
}

/// The file's first bytes.
const MAGIC: &[u8; 4] = b"TMG1";

/// A resource, as the device describes it in a save or a load.
#[derive(Clone, Copy, Debug)]
pub struct Described {
    id: u32,
    target: u32,
    format: u32,
    width: u32,
    height: u32,
    depth: u32,
    array_size: u32,
    last_level: u32,
    samples: u32,
}

impl Described {
    /// The resources a SAVE or LOAD record describes (its count, then nine words each).
    pub fn all(count: u32, bytes: &[u8]) -> Vec<Described> {
        let w: Vec<u32> = bytes
            .chunks_exact(4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        w.chunks_exact(9)
            .take(count as usize)
            .map(|d| Described {
                id: d[0],
                target: d[1],
                format: d[2],
                width: d[3],
                height: d[4],
                depth: d[5],
                array_size: d[6],
                last_level: d[7],
                samples: d[8],
            })
            .collect()
    }

    /// A level's box (its width, height, and its layers or slices) and its bytes: a row's, a layer's.
    fn level(&self, level: u32) -> Option<(v::virgl_box, u32, u32)> {
        // (pipe's targets: a buffer, 1D, 2D, 3D, cube, rectangle, 1D array, 2D array, cube array)
        let (buffer, one_d, three_d) = (
            self.target == 0,
            self.target == 1 || self.target == 6,
            self.target == 3,
        );
        let w = (self.width >> level).max(1);
        let h = if buffer || one_d {
            1
        } else {
            (self.height >> level).max(1)
        };
        let d = if three_d {
            (self.depth >> level).max(1)
        } else {
            self.array_size.max(1)
        };
        let (bw, bh, bits) = if buffer {
            (1, 1, 8)
        } else {
            // SAFETY: virglrenderer's table answers every format (a format it does not know: its "none" entry)
            let f = unsafe { &*util_format_description(self.format) };
            (f.block[0].max(1), f.block[1].max(1), f.block[3])
        };
        if bits == 0 || bits % 8 != 0 {
            return None;
        }
        let stride = w.div_ceil(bw) * (bits / 8);
        let layer = stride * h.div_ceil(bh);
        Some((
            v::virgl_box {
                x: 0,
                y: 0,
                z: 0,
                w,
                h,
                d,
            },
            stride,
            layer,
        ))
    }
}

/// What the renderer wants of the GPU worker: 0 nothing, 1 the file opened for writing (emptied), 2 for reading, 3
/// closed.
static WANTED: AtomicU32 = AtomicU32::new(0);
/// What the GPU worker did: 1 the file is open, -1 it could not be, 0 not yet (or closed).
static GIVEN: AtomicI32 = AtomicI32::new(0);

/// (exported) what the renderer wants of the GPU worker (see `WANTED`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_file_wanted() -> u32 {
    WANTED.load(SeqCst)
}

/// (exported) the GPU worker did what was wanted: 1 open, -1 could not, 0 closed.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_file_given(how: i32) {
    GIVEN.store(how, SeqCst);
    WANTED.store(0, SeqCst);
}

/// A save or a load asked for, waiting for its file.
pub enum Work {
    Save(Vec<Described>),
    Load(Vec<Described>),
}

/// The work's file is wanted, or given: the work, run once the file is open. None: not yet.
pub fn step(work: &Work) -> Option<Result<u64, String>> {
    match GIVEN.load(SeqCst) {
        0 => {
            if WANTED.load(SeqCst) == 0 {
                WANTED.store(if matches!(work, Work::Save(_)) { 1 } else { 2 }, SeqCst);
            }
            None
        }
        -1 => {
            GIVEN.store(0, SeqCst);
            Some(Err(String::from("the save's file could not be opened")))
        }
        _ => {
            let done = match work {
                Work::Save(d) => save(d),
                Work::Load(d) => load(d).map(|()| 0),
            };
            GIVEN.store(0, SeqCst);
            WANTED.store(3, SeqCst);
            Some(done)
        }
    }
}

fn write(bytes: &[u8]) -> Result<(), String> {
    // SAFETY: bytes of this module's memory
    let n = unsafe { tm_gpu_virgl_file_write(bytes.as_ptr(), bytes.len() as u32) };
    if n as usize == bytes.len() {
        Ok(())
    } else {
        Err(String::from("the save's file could not be written"))
    }
}

fn read(into: &mut [u8], offset: u64) -> Result<(), String> {
    // SAFETY: bytes of this module's memory
    let n = unsafe { tm_gpu_virgl_file_read(into.as_mut_ptr(), into.len() as u32, offset as f64) };
    if n as usize == into.len() {
        Ok(())
    } else {
        Err(String::from("the save's file ends early"))
    }
}

/// An iovec over `buf`.
fn iov(buf: &mut [u8]) -> v::iovec {
    v::iovec {
        iov_base: buf.as_mut_ptr() as *mut c_void,
        iov_len: buf.len(),
    }
}

/// Every resource's contents, level by level, to the file. Returns the bytes written.
fn save(resources: &[Described]) -> Result<u64, String> {
    write(MAGIC)?;
    let mut total = MAGIC.len() as u64;
    let mut skipped = 0;
    for r in resources {
        // (a multisampled resource's samples are not read back: it is made again, its contents undefined)
        if r.samples > 1 {
            skipped += 1;
            continue;
        }
        for level in 0..=r.last_level {
            let Some((mut bx, stride, layer)) = r.level(level) else {
                skipped += 1;
                break;
            };
            let size = layer as usize * bx.d as usize;
            let mut buf = vec![0u8; size];
            let mut vec = iov(&mut buf);
            // SAFETY: the resource exists (the device described it), and the iovec covers the level
            let read = unsafe {
                v::virgl_renderer_transfer_read_iov(
                    r.id, 0, level, stride, layer, &mut bx, 0, &mut vec, 1,
                )
            };
            if read != 0 {
                skipped += 1;
                continue;
            }
            let mut head = [0u8; 12];
            head[..4].copy_from_slice(&r.id.to_le_bytes());
            head[4..8].copy_from_slice(&level.to_le_bytes());
            head[8..].copy_from_slice(&(size as u32).to_le_bytes());
            write(&head)?;
            write(&buf)?;
            total += 12 + size as u64;
        }
    }
    if skipped > 0 {
        tm_gpu_rt::log(
            &format!("3D: saved: {skipped} resources' levels could not be read back"),
            false,
        );
    }
    Ok(total)
}

/// Every resource's contents read back from the file, into the resources of the same ids.
fn load(resources: &[Described]) -> Result<(), String> {
    let mut magic = [0u8; 4];
    read(&mut magic, 0)?;
    if &magic != MAGIC {
        return Err(String::from("the save's file is not a renderer's"));
    }
    let mut at = 4u64;
    let mut head = [0u8; 12];
    while read(&mut head, at).is_ok() {
        let id = u32::from_le_bytes(head[..4].try_into().unwrap());
        let level = u32::from_le_bytes(head[4..8].try_into().unwrap());
        let size = u32::from_le_bytes(head[8..].try_into().unwrap()) as usize;
        at += 12;
        let found = resources
            .iter()
            .find(|r| r.id == id)
            .and_then(|r| r.level(level).map(|l| (r, l)));
        if let Some((_, (mut bx, stride, layer))) = found
            && layer as usize * bx.d as usize == size
        {
            let mut buf = vec![0u8; size];
            read(&mut buf, at)?;
            let mut vec = iov(&mut buf);
            // SAFETY: the resource was made again before this load, and the iovec covers the level
            unsafe {
                v::virgl_renderer_transfer_write_iov(
                    id,
                    0,
                    level as i32,
                    stride,
                    layer,
                    &mut bx,
                    0,
                    &mut vec,
                    1,
                )
            };
        }
        at += size as u64;
    }
    Ok(())
}
