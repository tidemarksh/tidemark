//! Memory "file descriptors" inside one module: what a C library hands around as an fd to share memory (an anonymous
//! file, an exported Vulkan memory) is here a number for a place. A descriptor either owns its memory (made here,
//! freed when it is closed) or names memory someone else owns. A new descriptor's memory is the pool's (`pool`: in the
//! guest's memory, what the guest maps of it is RAM to it), else this module's heap's. Memory in the guest's memory is
//! not this module's to point into (design/memory-ja.md 0.2): mapped, it is a copy here (`shadow`), which only vkr's
//! replies use (its rings and streams reach the guest's bytes themselves: `third_party/virglrenderer/vkr-guest.patch`).

extern crate alloc;

use alloc::collections::BTreeMap;
use core::ffi::c_void;

use crate::Global;

/// Descriptors are numbered from here (far above the C library's own).
pub const BASE: i32 = 0x4000_0000;
const PAGE: usize = 65536;

unsafe extern "C" {
    fn aligned_alloc(align: usize, size: usize) -> *mut c_void;
    fn free(p: *mut c_void);
}

/// Where a descriptor's bytes are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// in this module's memory
    Local(usize),
    /// in the guest's memory (the pool)
    Guest(u64),
}

struct Entry {
    place: Place,
    size: usize,
    owned: bool,
}

struct Table {
    next: i32,
    entries: BTreeMap<i32, Entry>,
    /// the copies made of guest memory when it was mapped: where each is, its descriptor's place and its length
    shadows: BTreeMap<usize, (u64, usize)>,
}

static TABLE: Global<Table> = Global::new(Table {
    next: BASE,
    entries: BTreeMap::new(),
    shadows: BTreeMap::new(),
});

fn add(place: Place, size: usize, owned: bool) -> i32 {
    TABLE.with(|t| {
        let fd = t.next;
        t.next += 1;
        t.entries.insert(fd, Entry { place, size, owned });
        fd
    })
}

/// `size` zeroed bytes of this module's heap (page-aligned). Null: no memory.
fn heap(size: usize) -> *mut u8 {
    let rounded = size.max(1).next_multiple_of(PAGE);
    let p = unsafe { aligned_alloc(PAGE, rounded) } as *mut u8;
    if !p.is_null() {
        unsafe { core::ptr::write_bytes(p, 0, rounded) };
    }
    p
}

/// A descriptor of `size` new bytes (zeroed, page-aligned), owned by it: from the pool if there is one. None: no
/// memory.
pub fn create(size: usize) -> Option<i32> {
    if crate::pool::size() > 0 {
        let at = crate::pool::take(size as u64)?;
        return Some(add(Place::Guest(at), size, true));
    }
    let p = heap(size);
    (!p.is_null()).then(|| add(Place::Local(p as usize), size, true))
}

/// A descriptor naming `size` bytes at `place`, which its owner keeps.
pub fn name(place: Place, size: usize) -> i32 {
    add(place, size, false)
}

/// Another descriptor naming the same memory (it does not own it).
pub fn dup(fd: i32) -> Option<i32> {
    let (place, size) = place(fd)?;
    Some(add(place, size, false))
}

/// Where a descriptor's memory is, and its size.
pub fn place(fd: i32) -> Option<(Place, usize)> {
    TABLE.with(|t| t.entries.get(&fd).map(|e| (e.place, e.size)))
}

/// Close a descriptor (its memory freed if it owns it). False: not one of these.
pub fn close(fd: i32) -> bool {
    match TABLE.with(|t| t.entries.remove(&fd)) {
        Some(e) => {
            if e.owned {
                match e.place {
                    Place::Guest(at) => {
                        crate::pool::give(at);
                    }
                    Place::Local(p) => unsafe { free(p as *mut c_void) },
                }
            }
            true
        }
        None => false,
    }
}

/// Close every descriptor naming memory at `place` (its owner frees it).
pub fn forget(place: Place) {
    TABLE.with(|t| t.entries.retain(|_, e| e.owned || e.place != place));
}

/// The bytes of `fd` from `off` for `len`, as this module points to them: its own memory, or a copy of the guest's
/// (taken now; freed by [`unmap`]). None: not one of these, or outside it.
pub fn map(fd: i32, off: usize, len: usize) -> Option<*mut u8> {
    let (place, size) = place(fd)?;
    if off.checked_add(len)? > size.next_multiple_of(crate::pool::PAGE as usize) {
        return None;
    }
    match place {
        Place::Local(p) => Some((p + off) as *mut u8),
        Place::Guest(at) => {
            let copy = heap(len);
            if copy.is_null() {
                return None;
            }
            // SAFETY: `copy` is `len` bytes of this module's heap
            crate::guest::read(at + off as u64, unsafe {
                core::slice::from_raw_parts_mut(copy, len)
            });
            TABLE.with(|t| t.shadows.insert(copy as usize, (at + off as u64, len)));
            Some(copy)
        }
    }
}

/// Whether `addr` is what [`map`] gave (a copy is freed here; a descriptor's own memory stays until it is closed).
pub fn unmap(addr: usize) -> bool {
    if TABLE.with(|t| t.shadows.remove(&addr)).is_some() {
        unsafe { free(addr as *mut c_void) };
        return true;
    }
    TABLE.with(|t| t.entries.values().any(|e| e.place == Place::Local(addr)))
}

/// (for C: vkr's resources) where `fd`'s memory is in the guest's memory; 0 if it is this module's or not a descriptor.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_shm_guest(fd: i32) -> u64 {
    match place(fd) {
        Some((Place::Guest(at), _)) => at,
        _ => 0,
    }
}
