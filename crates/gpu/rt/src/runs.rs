//! The bookkeeping of a pool of pages (`pool`, wasm only): which runs of pages are free and which are taken, first fit,
//! free runs joined when one between them is given back. Places are u64 (the pool is in the guest's memory, up to 16
//! GiB). Built everywhere, so that it is tested.

extern crate alloc;

use alloc::collections::BTreeMap;

pub struct Runs {
    page: u64,
    /// where the pages are and where they end
    start: u64,
    end: u64,
    /// free runs: start, length
    free: BTreeMap<u64, u64>,
    /// runs taken: start, length
    taken: BTreeMap<u64, u64>,
}

impl Runs {
    /// The pages of `page` bytes whole inside the `size` bytes at `at`, all free.
    pub fn new(at: u64, size: u64, page: u64) -> Runs {
        let start = at.next_multiple_of(page);
        let end = (at + size) / page * page;
        let mut free = BTreeMap::new();
        if end > start {
            free.insert(start, end - start);
        }
        Runs {
            page,
            start,
            end,
            free,
            taken: BTreeMap::new(),
        }
    }

    /// The pages' bytes in all.
    pub fn size(&self) -> u64 {
        self.end.saturating_sub(self.start)
    }

    /// A run of `size` bytes (whole pages): where it starts, and its length. None: no free run is that long.
    pub fn take(&mut self, size: u64) -> Option<(u64, u64)> {
        let len = size.max(1).next_multiple_of(self.page);
        let (&at, &run) = self.free.iter().find(|(_, run)| **run >= len)?;
        self.free.remove(&at);
        if run > len {
            self.free.insert(at + len, run - len);
        }
        self.taken.insert(at, len);
        Some((at, len))
    }

    /// The length of the run taken at `at`, if one is.
    pub fn taken(&self, at: u64) -> Option<u64> {
        self.taken.get(&at).copied()
    }

    /// Give back the run taken at `at`. False: none was taken there.
    pub fn give(&mut self, at: u64) -> bool {
        let Some(len) = self.taken.remove(&at) else {
            return false;
        };
        // (joined with the free runs on either side)
        let (mut start, mut end) = (at, at + len);
        if let Some((&before, &run)) = self.free.range(..at).next_back()
            && before + run == at
        {
            self.free.remove(&before);
            start = before;
        }
        if let Some(run) = self.free.remove(&end) {
            end += run;
        }
        self.free.insert(start, end - start);
        true
    }

    /// The free runs, in order (for tests).
    pub fn free_runs(&self) -> impl Iterator<Item = (u64, u64)> + '_ {
        self.free.iter().map(|(&a, &l)| (a, l))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_pages_inside() {
        let r = Runs::new(100, 3 * 4096, 4096);
        assert_eq!(r.size(), 2 * 4096, "the pages whole inside, from 4096");
        assert_eq!(r.free_runs().collect::<Vec<_>>(), [(4096, 8192)]);
        assert_eq!(Runs::new(1, 4000, 4096).size(), 0);
    }

    #[test]
    fn taken_in_pages_first_fit() {
        let mut r = Runs::new(0, 10 * 4096, 4096);
        assert_eq!(r.take(1), Some((0, 4096)));
        assert_eq!(r.take(4097), Some((4096, 8192)));
        assert_eq!(r.take(0), Some((3 * 4096, 4096)), "at least a page");
        assert_eq!(r.taken(4096), Some(8192));
        assert_eq!(r.take(7 * 4096), None, "6 pages are left");
        assert_eq!(r.take(6 * 4096), Some((4 * 4096, 6 * 4096)));
        assert_eq!(r.take(1), None);
    }

    #[test]
    fn given_back_runs_join() {
        let mut r = Runs::new(0, 8 * 4096, 4096);
        let a = r.take(2 * 4096).unwrap().0;
        let b = r.take(2 * 4096).unwrap().0;
        let c = r.take(2 * 4096).unwrap().0;
        assert!(!r.give(a + 4096), "not a run's start");
        assert!(r.give(a));
        assert!(r.give(c));
        // (a, and c joined with the free run after it)
        assert_eq!(
            r.free_runs().collect::<Vec<_>>(),
            [(0, 8192), (4 * 4096, 4 * 4096)]
        );
        assert!(r.give(b));
        assert_eq!(
            r.free_runs().collect::<Vec<_>>(),
            [(0, 8 * 4096)],
            "all one run again"
        );
        assert!(!r.give(b), "given back once");
        assert_eq!(r.take(8 * 4096), Some((0, 8 * 4096)));
    }
}
