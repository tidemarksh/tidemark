//! The fences: made after the commands they follow, on their timelines (the device's one: virglrenderer's global
//! fences; a context's ring: its context fences), passed when virglrenderer says so (it looks at its GL fences when
//! polled). virglrenderer's fences are mergeable: when several of a timeline pass together it reports the last only,
//! which stands for every fence made before it. Each passed fence goes to the device as an event.

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ffi::{c_int, c_void};

use tm_gpu_link::{Event, Fence, Local};
use tm_virglrenderer_sys as v;

use crate::stats::Stats;
use tm_gpu_rt::Global;

/// The fences virglrenderer said passed, not yet taken (its callbacks fill it while it runs).
static PASSED: Global<Vec<Fence>> = Global::new(Vec::new());

/// virglrenderer's callback: a global fence passed (the device's one timeline).
pub unsafe extern "C" fn passed(_cookie: *mut c_void, fence: u32) {
    PASSED.with(|p| {
        p.push(Fence {
            id: fence as u64,
            ctx: 0,
            ring: None,
        })
    });
}

/// virglrenderer's callback: a context fence passed (a context's ring).
pub unsafe extern "C" fn context_passed(_cookie: *mut c_void, ctx: u32, ring: u32, fence: u64) {
    PASSED.with(|p| {
        p.push(Fence {
            id: fence,
            ctx,
            ring: Some(ring as u8),
        })
    });
}

/// The fences out, in the order made, and when; and the events not posted yet (the device's ring was full).
#[derive(Default)]
pub struct Fences {
    made: VecDeque<(Fence, f64)>,
    unposted: VecDeque<Event>,
}

/// Two fences on one timeline.
fn same_timeline(a: &Fence, b: &Fence) -> bool {
    a.ring == b.ring && (a.ring.is_none() || a.ctx == b.ctx)
}

impl Fences {
    pub fn make(&mut self, f: Fence, time: f64) {
        unsafe {
            match f.ring {
                // (virglrenderer's global fences are 32 bits)
                None => v::virgl_renderer_create_fence(f.id as u32 as c_int, f.ctx),
                Some(ring) => v::virgl_renderer_context_create_fence(f.ctx, 0, ring as u32, f.id),
            };
        }
        self.made.push_back((f, time));
    }

    /// Take the fences that passed: each to the device, each one's wait to the timings.
    pub fn poll(&mut self, link: &Local, time: f64, mut stats: Option<&mut Stats>) {
        unsafe { v::virgl_renderer_poll() };
        for f in PASSED.with(core::mem::take) {
            self.unposted.push_back(Event::fence(f));
            // the fences of its timeline made up to it passed with it
            let mut k = 0;
            while k < self.made.len() {
                let (g, at) = self.made[k];
                let id = if g.ring.is_none() {
                    g.id as u32 as u64
                } else {
                    g.id
                };
                if same_timeline(&g, &f) && id <= f.id {
                    self.made.remove(k);
                    if let Some(s) = stats.as_deref_mut() {
                        s.fence_passed(time - at);
                    }
                } else {
                    k += 1;
                }
            }
        }
        while let Some(&e) = self.unposted.front() {
            if !tm_gpu_link::post(link, e) {
                break;
            }
            self.unposted.pop_front();
        }
    }

    /// How many are out (or passed and not told yet).
    pub fn out(&self) -> usize {
        self.made.len() + self.unposted.len()
    }
}
