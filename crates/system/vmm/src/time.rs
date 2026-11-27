//! The machine's clock: the host's, less the time the machine spent paused; while paused, it stands still.

use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

use tm_machine::Clock;

pub(crate) struct PausableTime {
    host: Clock,
    /// while paused: the time it stands at (0: running)
    frozen: AtomicU64,
    /// how far behind the host's clock it is (the time spent paused)
    behind: AtomicU64,
    /// the latest time given: no thread is given an earlier one
    last: AtomicU64,
}

impl PausableTime {
    pub(crate) fn new(host: Clock) -> PausableTime {
        PausableTime {
            host,
            frozen: AtomicU64::new(0),
            behind: AtomicU64::new(0),
            last: AtomicU64::new(0),
        }
    }

    pub(crate) fn now(&self) -> u64 {
        let frozen = self.frozen.load(SeqCst);
        let t = if frozen != 0 {
            frozen
        } else {
            (self.host)() - self.behind.load(SeqCst)
        };
        self.last.fetch_max(t, SeqCst).max(t)
    }

    pub(crate) fn freeze(&self) {
        let t = self.now();
        self.frozen.store(t.max(1), SeqCst);
    }

    pub(crate) fn thaw(&self) {
        let frozen = self.frozen.load(SeqCst);
        if frozen == 0 {
            return;
        }
        // (the new distance first: until `frozen` is cleared, readers still see the time it stands at)
        self.behind.store((self.host)() - frozen, SeqCst);
        self.frozen.store(0, SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// While paused the machine's clock stands still; resumed, it goes on from there, behind the host's by the pause.
    #[test]
    fn the_clock_stands_still_while_paused() {
        let host_ns = Arc::new(AtomicU64::new(1_000));
        let h = host_ns.clone();
        let time = PausableTime::new(Arc::new(move || h.load(SeqCst)));
        assert_eq!(time.now(), 1_000);
        host_ns.store(1_500, SeqCst);
        time.freeze();
        host_ns.store(9_000, SeqCst);
        assert_eq!(time.now(), 1_500, "paused: the time stands");
        time.thaw();
        assert_eq!(time.now(), 1_500, "resumed where it stood");
        host_ns.store(9_250, SeqCst);
        assert_eq!(time.now(), 1_750, "then goes on with the host's clock");
        // a second pause adds to the first
        time.freeze();
        host_ns.store(20_000, SeqCst);
        time.thaw();
        host_ns.store(20_100, SeqCst);
        assert_eq!(time.now(), 1_850);
    }
}
