//! What the GPU worker calls (the module's exports): start, a turn, how long to wait, where the device's doorbell is.

use tm_gpu_link::{Local, Reader, Shared, VENUS_LINK_BASE, word};
use tm_gpu_rt::{Global, log};

use super::{caps, commands, fences, fibers, start};

/// The link (in this module's memory, where the device writes it).
fn link() -> Local {
    // SAFETY: the link's memory is below the module's static data (its GLOBAL_BASE), the device's
    unsafe { Local::new(VENUS_LINK_BASE as usize as *mut u8) }
}

/// Whether a fiber waits for the next turn (the worker comes back soon).
static BUSY: Global<bool> = Global::new(false);

/// Start the renderer: vkr, its capability set, the commands' fiber. Returns 0, or -1 (why is in the log; the link's
/// state tells the device).
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_venus_init() -> i32 {
    let l = link();
    if let Err(why) = start::start().and_then(|()| caps::fill(&l)) {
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
    VENUS_LINK_BASE as usize + 4 * word::DOORBELL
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
