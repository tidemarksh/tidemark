//! The fences: made after the commands they follow, passed when virglrenderer says so (it looks at its GL fences when
//! polled). The renderer's fences are mergeable: when several pass together it reports the last only, which stands for
//! every fence made before it. The last that passed goes to the link's FENCE_DONE for the device.

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::ffi::{c_int, c_void};
use core::sync::atomic::{AtomicU32, Ordering};

use tm_gpu_link::word;
use tm_virglrenderer_sys as v;

use crate::rt::Global;
use crate::stats::Stats;

/// The fences virglrenderer said passed, not yet taken (its callback fills it while it runs).
static PASSED: Global<Vec<u32>> = Global::new(Vec::new());

/// virglrenderer's callback: `fence` passed.
pub unsafe extern "C" fn passed(_cookie: *mut c_void, fence: u32) {
    PASSED.with(|p| p.push(fence));
}

/// The fences out, in the order made: their ids and when.
#[derive(Default)]
pub struct Fences {
    made: VecDeque<(u32, f64)>,
}

impl Fences {
    pub fn make(&mut self, id: u32, ctx: u32, time: f64) {
        unsafe { v::virgl_renderer_create_fence(id as c_int, ctx) };
        self.made.push_back((id, time));
    }

    /// Take the fences that passed: the last to the link, each one's wait to the timings.
    pub fn poll(&mut self, link: &[AtomicU32], time: f64, mut stats: Option<&mut Stats>) {
        unsafe { v::virgl_renderer_poll() };
        let passed = PASSED.with(core::mem::take);
        let Some(&last) = passed.last() else { return };
        link[word::FENCE_DONE].store(last, Ordering::Release);
        for id in passed {
            let Some(k) = self.made.iter().position(|&(f, _)| f == id) else {
                continue;
            };
            for (_, at) in self.made.drain(..=k) {
                if let Some(s) = stats.as_deref_mut() {
                    s.fence_passed(time - at);
                }
            }
        }
    }

    /// How many are out.
    pub fn out(&self) -> usize {
        self.made.len()
    }
}
