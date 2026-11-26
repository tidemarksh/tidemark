//! Memory "file descriptors" inside one module: what a C library hands around as an fd to share memory (an anonymous
//! file, an exported Vulkan memory) is here a number for a place in the module's memory, as all of it is one address
//! space. A descriptor either owns its memory (made here, freed when it is closed) or names memory someone else owns.
//! A new descriptor's memory is the pool's (`pool`: what the guest maps of it is RAM to it), else the heap's.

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

struct Entry {
    addr: usize,
    size: usize,
    owned: bool,
}

struct Table {
    next: i32,
    entries: BTreeMap<i32, Entry>,
}

static TABLE: Global<Table> = Global::new(Table {
    next: BASE,
    entries: BTreeMap::new(),
});

fn add(addr: usize, size: usize, owned: bool) -> i32 {
    TABLE.with(|t| {
        let fd = t.next;
        t.next += 1;
        t.entries.insert(fd, Entry { addr, size, owned });
        fd
    })
}

/// A descriptor of `size` new bytes (zeroed, page-aligned), owned by it: from the pool if there is one. None: no
/// memory.
pub fn create(size: usize) -> Option<i32> {
    if crate::pool::size() > 0 {
        let at = crate::pool::take(size)?;
        return Some(add(at, size, true));
    }
    let rounded = size.max(1).next_multiple_of(PAGE);
    let p = unsafe { aligned_alloc(PAGE, rounded) } as *mut u8;
    if p.is_null() {
        return None;
    }
    unsafe { core::ptr::write_bytes(p, 0, rounded) };
    Some(add(p as usize, size, true))
}

/// A descriptor naming `size` bytes at `addr`, which its owner keeps.
pub fn name(addr: usize, size: usize) -> i32 {
    add(addr, size, false)
}

/// Another descriptor naming the same memory (it does not own it).
pub fn dup(fd: i32) -> Option<i32> {
    let (addr, size) = place(fd)?;
    Some(add(addr, size, false))
}

/// Where a descriptor's memory is, and its size.
pub fn place(fd: i32) -> Option<(usize, usize)> {
    TABLE.with(|t| t.entries.get(&fd).map(|e| (e.addr, e.size)))
}

/// Whether `addr` is the start of a descriptor's memory.
pub fn owns_address(addr: usize) -> bool {
    TABLE.with(|t| t.entries.values().any(|e| e.addr == addr))
}

/// Close a descriptor (its memory freed if it owns it). False: not one of these.
pub fn close(fd: i32) -> bool {
    match TABLE.with(|t| t.entries.remove(&fd)) {
        Some(e) => {
            if e.owned && !crate::pool::give(e.addr) {
                unsafe { free(e.addr as *mut c_void) };
            }
            true
        }
        None => false,
    }
}

/// Close every descriptor naming memory at `addr` (its owner frees it).
pub fn forget(addr: usize) {
    TABLE.with(|t| t.entries.retain(|_, e| e.owned || e.addr != addr));
}
