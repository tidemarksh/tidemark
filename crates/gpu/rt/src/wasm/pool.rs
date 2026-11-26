//! The pool the memory a renderer shares with the guest comes from (the Vulkan renderer's host visible memory, vkr's
//! rings): a range of the VM's memory in the store of guest memory, whose place and size the device writes into the
//! link. What the guest maps of it the device places at the guest's BAR as RAM: the guest reads and writes the same
//! bytes the renderer does, at the speed of RAM (design/memory-ja.md). Pages of 4 KiB, first fit (`Runs`), zeroed when
//! taken. Without a pool (a module run on its own), nothing is taken from here.

use crate::Global;
use crate::runs::Runs;

/// A page of the pool: what the guest maps is placed page by page.
pub const PAGE: usize = 4096;

static POOL: Global<Option<Runs>> = Global::new(None);

/// The pool is `size` bytes at `at` (its pages are those whole inside it).
pub fn init(at: usize, size: usize) {
    POOL.with(|p| *p = Some(Runs::new(at, size, PAGE)));
}

/// The pool's size in bytes (0: there is none).
pub fn size() -> usize {
    POOL.with(|p| p.as_ref().map_or(0, |r| r.size()))
}

/// `size` bytes (in whole pages, zeroed). None: there is no pool, or no run of that many pages is free.
pub fn take(size: usize) -> Option<usize> {
    let (at, len) = POOL.with(|p| p.as_mut()?.take(size))?;
    // SAFETY: the run is the pool's, in this module's memory, and now this caller's alone
    unsafe { core::ptr::write_bytes(at as *mut u8, 0, len) };
    Some(at)
}

/// The length of the run taken at `at` (in whole pages), if one is.
pub fn taken(at: usize) -> Option<usize> {
    POOL.with(|p| p.as_ref()?.taken(at))
}

/// Give back the run taken at `at`. False: none was taken there.
pub fn give(at: usize) -> bool {
    POOL.with(|p| p.as_mut().is_some_and(|r| r.give(at)))
}
