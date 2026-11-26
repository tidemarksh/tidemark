//! What the GPU worker calls (the module's exports): start, a turn, how long to wait, where the device's doorbell is.

use tm_gpu_link::{Local, Reader, Shared, word};
use tm_gpu_rt::{Global, log};

use super::{caps, commands, fences, fibers, room, start};

/// Where the link is in the VM's memory (the device's), as the worker said.
static LINK: Global<usize> = Global::new(0);

/// The link.
fn link() -> Local {
    // SAFETY: the device's link, which lives as long as the device
    unsafe { Local::new(LINK.with(|l| *l) as *mut u8) }
}

/// Whether a fiber waits for the next turn (the worker comes back soon).
static BUSY: Global<bool> = Global::new(false);

/// Start the renderer on the link at `link` (in the VM's memory): its pool, vkr, its capability set, the commands'
/// fiber. Returns 0, or -1 (why is in the log; the link's state tells the device).
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_venus_init(at: usize) -> i32 {
    LINK.with(|l| *l = at);
    let l = link();
    // the pool the memory shared with the guest comes from, as the device says
    let w = |k: usize| l.load(k) as u64;
    let pool = w(word::POOL_AT) | w(word::POOL_AT + 1) << 32;
    let size = w(word::POOL_SIZE) | w(word::POOL_SIZE + 1) << 32;
    tm_gpu_rt::pool::init(pool as usize, size as usize);
    let started = room::room()
        .and_then(|()| {
            if size == 0 {
                Err("the device names no pool".into())
            } else {
                Ok(())
            }
        })
        .and_then(|()| start::start().map_err(Into::into))
        .and_then(|()| caps::fill(&l).map_err(Into::into));
    if let Err(why) = started {
        log(
            &alloc::format!("3D: the Vulkan renderer could not start: {why}"),
            true,
        );
        l.store(word::STATE, tm_gpu_link::FAILED);
        return -1;
    }
    commands::start(link());
    l.store(word::STATE, tm_gpu_link::READY);
    0
}

extern crate alloc;

/// The address of the link's doorbell, for the worker to wait on.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_venus_doorbell() -> usize {
    LINK.with(|l| *l) + 4 * word::DOORBELL
}

/// Run what can run: the commands (if the device put any into the ring) and vkr's threads; then tell the device what
/// passed.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_venus_turn() {
    let l = link();
    if Reader::new(&l).pending() {
        commands::ring();
    }
    let busy = fibers::run();
    BUSY.with(|b| *b = busy);
    fences::post(&l);
}

/// How long the worker may wait for the doorbell before the next turn, in ms: 1 while a fiber waits for the next turn,
/// else 100.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_venus_wait_ms() -> u32 {
    if Reader::new(&link()).pending() || BUSY.with(|b| *b) {
        1
    } else {
        100
    }
}

/// The renderer's state as a line (its fibers), for the worker's log with the machine tab's `venus-debug`: written at
/// `out` (up to `len` bytes); its length.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_venus_describe(out: *mut u8, len: usize) -> usize {
    let text = fibers::describe();
    let n = text.len().min(len);
    // SAFETY: the worker's buffer of `len` bytes, from the module's malloc
    unsafe { core::ptr::copy_nonoverlapping(text.as_ptr(), out, n) };
    n
}
