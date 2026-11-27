//! The pool the memory a renderer shares with the guest comes from (the Vulkan renderer's host visible memory, vkr's
//! rings): a range of the guest's memory, in the store of guest memory, whose place and size the device writes into the
//! link. What the guest maps of it the device places at the guest's BAR as RAM: the guest reads and writes the same
//! bytes the renderer does, the guest at the speed of RAM, the renderer through `guest` (design/memory-ja.md 0.2).
//! Pages of 4 KiB, first fit (`Runs`), zeroed when taken. Places are u64 (in the guest's memory). Without a pool (a
//! module run on its own), nothing is taken from here.

use crate::Global;
use crate::runs::Runs;

/// A page of the pool: what the guest maps is placed page by page.
pub const PAGE: u64 = 4096;

static POOL: Global<Option<Runs>> = Global::new(None);

/// The pool is `size` bytes at `at` in the guest's memory (its pages are those whole inside it).
pub fn init(at: u64, size: u64) {
    POOL.with(|p| *p = Some(Runs::new(at, size, PAGE)));
}

/// The pool's size in bytes (0: there is none).
pub fn size() -> u64 {
    POOL.with(|p| p.as_ref().map_or(0, |r| r.size()))
}

/// `size` bytes (in whole pages, zeroed): where they are in the guest's memory. None: there is no pool, or no run of
/// that many pages is free.
pub fn take(size: u64) -> Option<u64> {
    let (at, len) = POOL.with(|p| p.as_mut()?.take(size))?;
    crate::guest::zero(at, len);
    Some(at)
}

/// The length of the run taken at `at` (in whole pages), if one is.
pub fn taken(at: u64) -> Option<u64> {
    POOL.with(|p| p.as_ref()?.taken(at))
}

/// Give back the run taken at `at`. False: none was taken there.
pub fn give(at: u64) -> bool {
    POOL.with(|p| p.as_mut().is_some_and(|r| r.give(at)))
}
