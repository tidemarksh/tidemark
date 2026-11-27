//! The link's records turned into vkr's calls, in the commands' fiber (vkr waits there too, for a ring): contexts, the
//! guest's command streams, blobs (vkr makes each and gives a descriptor of the module's memory; mapping one tells the
//! device where it is), fences.

extern crate alloc;

use alloc::collections::BTreeMap;
use core::ffi::{c_char, c_void};

use tm_gpu_link::{Event, Local, Reader, Record, op};
use tm_gpu_rt::{Global, fds, log};
use tm_vkr_sys as vkr;

use super::{fences, fibers};

/// A blob vkr made: its context, its descriptor and size.
struct Blob {
    ctx: u32,
    fd: i32,
    size: u64,
}

struct Commands {
    link: Local,
    contexts: alloc::vec::Vec<u32>,
    blobs: BTreeMap<u32, Blob>,
}

static COMMANDS: Global<Option<Commands>> = Global::new(None);

/// What the commands' fiber waits on when the ring is empty (the turn wakes it).
static RING: u8 = 0;

fn ring_cond() -> usize {
    &RING as *const u8 as usize
}

/// The commands' fiber, over the link at `link`.
pub fn start(link: Local) {
    COMMANDS.with(|c| {
        *c = Some(Commands {
            link,
            contexts: alloc::vec::Vec::new(),
            blobs: BTreeMap::new(),
        })
    });
    fibers::spawn(main, core::ptr::null_mut());
}

/// The device put records into the ring: wake the commands' fiber.
pub fn ring() {
    fibers::wake(ring_cond());
}

/// The commands' fiber: run what the ring has, then wait for more.
unsafe extern "C" fn main(_: *mut c_void) -> *mut c_void {
    loop {
        // (the state is reached afresh after each record: the fiber may have switched inside one)
        let link: *const Local = COMMANDS.with(|c| &c.as_ref().unwrap().link as *const Local);
        Reader::new(unsafe { &*link }).take(run);
        fibers::wait_on(ring_cond(), None);
    }
}

fn run(rec: Record<'_>) {
    let a = |k: usize| rec.arg(k);
    let after = |words: usize| rec.bytes_after(words).as_ptr();
    match rec.op() {
        op::CTX_CREATE => {
            let ok = unsafe {
                vkr::vkr_renderer_create_context(a(0), a(1), a(2), after(3) as *const c_char)
            };
            if ok {
                COMMANDS.with(|c| c.as_mut().unwrap().contexts.push(a(0)));
            } else {
                log(
                    &alloc::format!("3D: vkr could not make context {}", a(0)),
                    true,
                );
            }
        }
        op::CTX_DESTROY => {
            unsafe { vkr::vkr_renderer_destroy_context(a(0)) };
            COMMANDS.with(|c| c.as_mut().unwrap().contexts.retain(|&x| x != a(0)));
        }
        op::SUBMIT => {
            if !unsafe { vkr::vkr_renderer_submit_cmd(a(0), after(2) as *mut c_void, a(1)) } {
                log(
                    &alloc::format!("3D: vkr refused a command stream of context {}", a(0)),
                    true,
                );
            }
        }
        op::RESOURCE_CREATE_BLOB => {
            let (res, ctx, flags) = (a(0), a(1), a(3));
            let (id, size) = (
                a(4) as u64 | (a(5) as u64) << 32,
                a(6) as u64 | (a(7) as u64) << 32,
            );
            let (mut fd_type, mut fd, mut map_info) = (0, -1, 0);
            let mut info: vkr::virgl_resource_vulkan_info = unsafe { core::mem::zeroed() };
            let ok = unsafe {
                vkr::vkr_renderer_create_resource(
                    ctx,
                    res,
                    id,
                    size,
                    flags,
                    &mut fd_type,
                    &mut fd,
                    &mut map_info,
                    &mut info,
                )
            };
            if ok {
                COMMANDS.with(|c| {
                    let c = c.as_mut().unwrap();
                    c.blobs.insert(res, Blob { ctx, fd, size });
                    // (where it is in the guest's memory: the OpenGL renderer reads it from there if the guest's
                    // OpenGL imports it; device-local memory has none)
                    let place = match fds::place(fd) {
                        Some((fds::Place::Guest(at), _)) => Some((at, size)),
                        _ => None,
                    };
                    let _ = tm_gpu_link::post(&c.link, Event::placed(res, place));
                });
            } else {
                log(
                    &alloc::format!("3D: vkr could not make blob {res} (id {id}, {size} bytes)"),
                    true,
                );
            }
        }
        op::MAP_BLOB => {
            let res = a(0);
            let place = COMMANDS.with(|c| {
                let b = c.as_ref().unwrap().blobs.get(&res)?;
                // (only memory in the guest's memory can be mapped by the guest: the pool's)
                match fds::place(b.fd) {
                    Some((fds::Place::Guest(at), _)) => Some((at, b.size)),
                    _ => None,
                }
            });
            COMMANDS.with(|c| {
                let link = &c.as_ref().unwrap().link;
                let _ = tm_gpu_link::post(link, Event::mapped(res, place));
            });
        }
        op::UNMAP_BLOB => {}
        op::RESOURCE_UNREF => {
            if let Some(b) = COMMANDS.with(|c| c.as_mut().unwrap().blobs.remove(&a(0))) {
                unsafe { vkr::vkr_renderer_destroy_resource(b.ctx, a(0)) };
                fds::close(b.fd);
            }
        }
        op::RESET => {
            let (contexts, blobs) = COMMANDS.with(|c| {
                let c = c.as_mut().unwrap();
                (
                    core::mem::take(&mut c.contexts),
                    core::mem::take(&mut c.blobs),
                )
            });
            for (res, b) in blobs {
                unsafe { vkr::vkr_renderer_destroy_resource(b.ctx, res) };
                fds::close(b.fd);
            }
            for ctx in contexts {
                unsafe { vkr::vkr_renderer_destroy_context(ctx) };
            }
        }
        _ => {}
    }
    // its fence: a ring's to vkr; the device's one timeline's passes now
    if let Some(f) = rec.fence() {
        match f.ring {
            Some(ring) => {
                if !unsafe { vkr::vkr_renderer_submit_fence(f.ctx, 0, ring as u64, f.id) } {
                    log(
                        &alloc::format!("3D: vkr refused fence {} of context {}", f.id, f.ctx),
                        true,
                    );
                }
            }
            None => fences::passed(f),
        }
    }
}
