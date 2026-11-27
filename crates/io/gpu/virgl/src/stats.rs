//! The timings (the machine tab's `virgl-stats`): sums and counts over two seconds, then a line in the log.

extern crate alloc;

use alloc::format;
use alloc::string::String;

use crate::webgl::contexts;
use tm_gpu_rt::log;

#[derive(Default)]
pub struct Stats {
    since: f64,
    turns: u32,
    waited: f64,
    pub records: u32,
    submits: u32,
    submit_ms: f64,
    fences: u32,
    fence_ms: f64,
    fence_max_ms: f64,
    presents: u32,
    present_ms: f64,
    out_sum: u32,
    out_max: usize,
}

impl Stats {
    pub fn new(time: f64) -> Stats {
        Stats {
            since: time,
            ..Stats::default()
        }
    }
    pub fn submitted(&mut self, ms: f64) {
        self.submits += 1;
        self.submit_ms += ms;
    }
    pub fn fence_passed(&mut self, ms: f64) {
        self.fences += 1;
        self.fence_ms += ms;
        self.fence_max_ms = self.fence_max_ms.max(ms);
    }
    pub fn presented(&mut self, ms: f64) {
        self.presents += 1;
        self.present_ms += ms;
    }

    /// A turn ended, after `waited` ms of waiting, with `out` fences out: every two seconds, the line.
    pub fn turn(&mut self, time: f64, waited: f64, out: usize) {
        self.turns += 1;
        self.waited += waited;
        self.out_sum += out as u32;
        self.out_max = self.out_max.max(out);
        if time - self.since < 2000.0 {
            return;
        }
        let (switches, switch_ms, save_ms) = contexts::take_switch_stats();
        let avg = |sum: f64, n: u32| -> String {
            if n == 0 {
                "-".into()
            } else {
                format!("{:.2}", sum / n as f64)
            }
        };
        log(
            &format!(
                "3D stats (2 s): {} turns, waited {} ms a turn; {} records, {} submits {} ms each; {} fences passed {} ms \
                 after made (max {:.1}), {} out (max {}); {} presents {} ms each; {} context switches {} ms each \
                 (saving {})",
                self.turns,
                avg(self.waited, self.turns),
                self.records,
                self.submits,
                avg(self.submit_ms, self.submits),
                self.fences,
                avg(self.fence_ms, self.fences),
                self.fence_max_ms,
                avg(self.out_sum as f64, self.turns),
                self.out_max,
                self.presents,
                avg(self.present_ms, self.presents),
                switches,
                avg(switch_ms, switches),
                avg(save_ms, switches),
            ),
            false,
        );
        *self = Stats::new(time);
    }
}
