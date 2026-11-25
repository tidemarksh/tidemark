//! The fences: a context's ring's go to vkr, which retires each when the work before it is done (on its queue's
//! fiber); one of the device's one timeline passes when its command has run. Each passed fence goes to the device as an
//! event (kept while the device's event ring is full).

extern crate alloc;

use alloc::collections::VecDeque;

use tm_gpu_link::{Event, Fence, Local};
use tm_gpu_rt::Global;

static PASSED: Global<VecDeque<Event>> = Global::new(VecDeque::new());

/// vkr's callback: the fence of `ctx`'s ring `ring` retired.
pub unsafe extern "C" fn retired(ctx: u32, ring: u32, id: u64) {
    PASSED.with(|p| {
        p.push_back(Event::fence(Fence {
            id,
            ctx,
            ring: Some(ring as u8),
        }))
    });
}

/// A fence of the device's one timeline, passed now (its command ran).
pub fn passed(f: Fence) {
    PASSED.with(|p| p.push_back(Event::fence(f)));
}

/// Tell the device what passed.
pub fn post(link: &Local) {
    PASSED.with(|p| {
        while let Some(&e) = p.front() {
            if !tm_gpu_link::post(link, e) {
                break;
            }
            p.pop_front();
        }
    });
}
