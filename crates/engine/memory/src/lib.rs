//! Guest physical RAM, and the single port through which everything outside an execution engine touches it.
//!
//! Devices (DMA), the page-table walker and the boot code read and write guest RAM only through [`PhysMem`].
//! Every write made through the port is reported to the [`WriteObserver`], which is how an engine learns that guest
//! code it has translated may have changed. An engine's own paths reach the bytes by their offset in the store
//! ([`PhysMem::read_store`], [`PhysMem::write_store`]) and do their own bookkeeping; its translated code reads and
//! writes them in the guest's memory at [`PhysMem::store_at`].
//!
//! Where the bytes are: in the browser, in the guest's memory (memory 1 of the VM module, 64-bit), which Rust cannot
//! point into, so the port reaches them through a few functions on memory 1 (`guest.rs`); natively, in this
//! process's memory, through a pointer.
//!
//! The bytes are shared between vCPU threads without locks, as real RAM is: two guest processors racing on a
//! location is the guest's business. The port therefore copies with raw pointers (or memory 1's functions) and
//! never forms a Rust reference to guest bytes.

use std::sync::atomic::{AtomicBool, AtomicUsize, fence};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

#[cfg(target_family = "wasm")]
pub mod guest;

/// A run of guest-physical addresses backed by RAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    /// First guest-physical address.
    pub guest: u64,
    pub len: u64,
    /// Offset of the region's first byte in the backing store.
    pub offset: u64,
}

/// The access is not (entirely) inside RAM: the caller treats it as device memory or as a bus error.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotRam {
    pub addr: u64,
    pub len: u64,
}

/// Told about every write made through the port, and every change of its map.
pub trait WriteObserver: Send + Sync {
    fn written(&self, addr: u64, len: u64);
    /// The map changed. An engine that shares the port sees the change there; one that keeps a port of its own on
    /// the same memory (in another wasm module) makes the same change to it ([`PhysMem::change`]).
    fn map_changed(&self, _change: MapChange) {}
}

/// A change of the guest-physical map (see [`PhysMem::map`], [`PhysMem::unmap`], [`PhysMem::place`],
/// [`PhysMem::remove`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapChange {
    Map(Region),
    Unmap(u64),
    Place(Region),
    Remove(u64),
}

struct Backing {
    /// where the store's first byte is in this process (natively)
    #[cfg(not(target_family = "wasm"))]
    ptr: *mut u8,
    /// the offset of the store's first byte in the guest's memory, where translated code reads and writes it
    at: u64,
    len: u64,
    /// The bytes were allocated by `PhysMem::alloc` and are freed with the last clone.
    #[cfg(not(target_family = "wasm"))]
    owned: bool,
}

/// The store's bytes by their offset in it, `off..off + len` always inside (the callers check). Natively through the
/// pointer; in the browser through memory 1's functions.
impl Backing {
    #[cfg(not(target_family = "wasm"))]
    fn p(&self, off: u64) -> *mut u8 {
        // SAFETY (of the callers): `off` is inside the store
        unsafe { self.ptr.add(off as usize) }
    }
    /// Whether the byte at `off` is at a multiple of `n` where translated code sees it (and where atomics apply).
    fn aligned(&self, off: u64, n: u64) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            (self.p(off) as u64).is_multiple_of(n)
        }
        #[cfg(target_family = "wasm")]
        {
            (self.at + off).is_multiple_of(n)
        }
    }
    fn copy_out(&self, off: u64, out: &mut [u8]) {
        #[cfg(not(target_family = "wasm"))]
        // SAFETY: inside the store; `out` is a distinct host buffer
        unsafe {
            std::ptr::copy_nonoverlapping(self.p(off), out.as_mut_ptr(), out.len())
        };
        #[cfg(target_family = "wasm")]
        {
            let at = self.at + off;
            match out.len() {
                1 => out[0] = guest::tm_guest_get8(at) as u8,
                2 => out.copy_from_slice(&(guest::tm_guest_get16(at) as u16).to_le_bytes()),
                4 => out.copy_from_slice(&(guest::tm_guest_get32(at) as u32).to_le_bytes()),
                8 => out.copy_from_slice(&guest::tm_guest_get64(at).to_le_bytes()),
                n => guest::tm_guest_copy_out(out.as_mut_ptr(), at, n),
            }
        }
    }
    fn copy_in(&self, off: u64, data: &[u8]) {
        #[cfg(not(target_family = "wasm"))]
        // SAFETY: as in `copy_out`
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.p(off), data.len())
        };
        #[cfg(target_family = "wasm")]
        {
            let at = self.at + off;
            let word = |n: usize| {
                let mut b = [0u8; 8];
                b[..n].copy_from_slice(&data[..n]);
                u64::from_le_bytes(b)
            };
            match data.len() {
                1 => guest::tm_guest_put8(at, data[0] as u64),
                2 => guest::tm_guest_put16(at, word(2)),
                4 => guest::tm_guest_put32(at, word(4)),
                8 => guest::tm_guest_put64(at, word(8)),
                n => guest::tm_guest_copy_in(at, data.as_ptr(), n),
            }
        }
    }
    fn fill(&self, off: u64, byte: u8, len: u64) {
        #[cfg(not(target_family = "wasm"))]
        // SAFETY: as in `copy_out`
        unsafe {
            std::ptr::write_bytes(self.p(off), byte, len as usize)
        };
        #[cfg(target_family = "wasm")]
        guest::tm_guest_fill(self.at + off, byte as u32, len);
    }
    /// Atomic compare-and-exchange of the `size` (1, 2, 4, 8) bytes at `off`, which are aligned: whether they were
    /// `old` (little endian) and became `new`.
    fn cmpxchg(&self, off: u64, size: u32, old: u64, new: u64) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            use std::sync::atomic::{AtomicU8, AtomicU16, AtomicU32, Ordering::SeqCst};
            let p = self.p(off);
            // SAFETY: aligned and inside the store; guest RAM is only reached through raw pointers and atomics
            unsafe {
                match size {
                    1 => (*(p as *const AtomicU8))
                        .compare_exchange(old as u8, new as u8, SeqCst, SeqCst)
                        .is_ok(),
                    2 => (*(p as *const AtomicU16))
                        .compare_exchange(
                            (old as u16).to_le(),
                            (new as u16).to_le(),
                            SeqCst,
                            SeqCst,
                        )
                        .is_ok(),
                    4 => (*(p as *const AtomicU32))
                        .compare_exchange(
                            (old as u32).to_le(),
                            (new as u32).to_le(),
                            SeqCst,
                            SeqCst,
                        )
                        .is_ok(),
                    _ => (*(p as *const AtomicU64))
                        .compare_exchange(old.to_le(), new.to_le(), SeqCst, SeqCst)
                        .is_ok(),
                }
            }
        }
        #[cfg(target_family = "wasm")]
        {
            let at = self.at + off;
            let mask = if size == 8 {
                u64::MAX
            } else {
                (1u64 << (8 * size)) - 1
            };
            let found = match size {
                1 => guest::tm_guest_cmpxchg8(at, old & mask, new & mask),
                2 => guest::tm_guest_cmpxchg16(at, old & mask, new & mask),
                4 => guest::tm_guest_cmpxchg32(at, old & mask, new & mask),
                _ => guest::tm_guest_cmpxchg64(at, old, new),
            };
            found == old & mask
        }
    }
    /// Atomic load and store of the 8 aligned bytes at `off` (little endian).
    fn atomic_get64(&self, off: u64) -> u64 {
        #[cfg(not(target_family = "wasm"))]
        // SAFETY: as in `cmpxchg`
        unsafe {
            u64::from_le((*(self.p(off) as *const AtomicU64)).load(Ordering::SeqCst))
        }
        #[cfg(target_family = "wasm")]
        guest::tm_guest_atomic_get64(self.at + off)
    }
    fn atomic_put64(&self, off: u64, v: u64) {
        #[cfg(not(target_family = "wasm"))]
        // SAFETY: as in `cmpxchg`
        unsafe {
            (*(self.p(off) as *const AtomicU64)).store(v.to_le(), Ordering::SeqCst)
        };
        #[cfg(target_family = "wasm")]
        guest::tm_guest_atomic_put64(self.at + off, v);
    }
}

#[cfg(not(target_family = "wasm"))]
impl Drop for Backing {
    fn drop(&mut self) {
        if self.owned {
            // SAFETY: `ptr` and `len` come from `Box::into_raw` of a boxed slice in `PhysMem::alloc`.
            drop(unsafe {
                Box::from_raw(std::ptr::slice_from_raw_parts_mut(
                    self.ptr,
                    self.len as usize,
                ))
            });
        }
    }
}

// SAFETY: the bytes are guest RAM, accessed only by raw-pointer copies (see the module comment).
unsafe impl Send for Backing {}
unsafe impl Sync for Backing {}

/// A region a look found: its guest address, its length, its offset in the store.
type Found = (u64, u64, u64);

/// The most regions the map keeps where it is read without a lock ([`Table`]); with more, readers take the lock.
const TABLE_SLOTS: usize = 4096;

/// The map as [`PhysMem::locate`] reads it, without a lock: every processor looks there at every walk of its page
/// tables and every fill of its TLB, and a lock's word they all write made each look wait for the word's cache line
/// (Go at 16 processors in Chromium: 60% of a processor's time in the look). A change makes the sequence word odd,
/// writes the regions, and makes it even again; a reader whose two looks at the word differ looks again.
struct Table {
    seq: AtomicU64,
    len: AtomicUsize,
    /// the map has more regions than the slots: readers take the lock
    overflow: AtomicBool,
    slots: Box<[[AtomicU64; 3]]>,
}

impl Table {
    fn new(regions: &[Region]) -> Table {
        let t = Table {
            seq: AtomicU64::new(0),
            len: AtomicUsize::new(0),
            overflow: AtomicBool::new(false),
            slots: (0..TABLE_SLOTS).map(|_| Default::default()).collect(),
        };
        t.publish(regions);
        t
    }

    /// The regions now (called by the one who changed them, under the map's lock).
    fn publish(&self, regions: &[Region]) {
        let s = self.seq.load(Ordering::Relaxed);
        self.seq.store(s + 1, Ordering::Relaxed);
        fence(Ordering::Release);
        if regions.len() > self.slots.len() {
            self.overflow.store(true, Ordering::Relaxed);
        } else {
            for (slot, r) in self.slots.iter().zip(regions) {
                slot[0].store(r.guest, Ordering::Relaxed);
                slot[1].store(r.len, Ordering::Relaxed);
                slot[2].store(r.offset, Ordering::Relaxed);
            }
            self.len.store(regions.len(), Ordering::Relaxed);
            self.overflow.store(false, Ordering::Relaxed);
        }
        self.seq.store(s + 2, Ordering::Release);
    }

    /// The region that holds `addr`, or none, and the sequence word it was read at; `Err` if the map has more regions
    /// than the slots.
    fn find(&self, addr: u64) -> Result<(Option<Found>, u64), ()> {
        loop {
            let s = self.seq.load(Ordering::Acquire);
            if s & 1 == 0 {
                let overflow = self.overflow.load(Ordering::Relaxed);
                let n = self.len.load(Ordering::Relaxed).min(self.slots.len());
                let (mut lo, mut hi) = (0, n);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    if self.slots[mid][0].load(Ordering::Relaxed) <= addr {
                        lo = mid + 1;
                    } else {
                        hi = mid;
                    }
                }
                let found = (lo > 0).then(|| {
                    let r = &self.slots[lo - 1];
                    (
                        r[0].load(Ordering::Relaxed),
                        r[1].load(Ordering::Relaxed),
                        r[2].load(Ordering::Relaxed),
                    )
                });
                fence(Ordering::Acquire);
                if self.seq.load(Ordering::Relaxed) == s {
                    return if overflow { Err(()) } else { Ok((found, s)) };
                }
            }
            std::hint::spin_loop();
        }
    }
}

/// Numbers the ports made, for [`LAST`].
static PORTS: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// The region this thread last found ([`PhysMem::locate`]): the port's number, the map's sequence word it was read
    /// at, and the region (guest address, length, offset in the store). While the word stays, the region holds: most
    /// looks are in the same region, and are answered with one load of the word.
    static LAST: std::cell::Cell<(u64, u64, u64, u64, u64)> = const { std::cell::Cell::new((0, 1, 0, 0, 0)) };
}

struct Inner {
    backing: Backing,
    /// this port's number (`PORTS`)
    id: u64,
    /// The guest-physical map. Fixed RAM is placed when the port is made; device memory backed by the store (a
    /// display's frame buffer behind a PCI BAR) is placed, moved and removed while the machine runs ([`PhysMem::map`]).
    /// Changed under the lock, and published to `table` by each change.
    regions: Mutex<Vec<Region>>,
    table: Table,
    /// counts changes of the map: an engine that kept translations of guest-physical addresses to the store drops
    /// them when it sees this change
    generation: AtomicU64,
    /// counts regions placed and taken away by [`PhysMem::place`] and [`PhysMem::remove`] (a device's shared memory
    /// the guest maps and unmaps): an engine forgets what it remembered of pages (where they are, or that they are
    /// not RAM), and nothing else
    placements: AtomicU64,
    observer: Option<Arc<dyn WriteObserver>>,
}

/// Read device registers at `pa` into `out`, in naturally aligned pieces of at most 8 bytes, each by `read(address,
/// size)` (what every instruction set does where an access reaches no RAM).
pub fn device_read(pa: u64, out: &mut [u8], mut read: impl FnMut(u64, u32) -> u64) {
    let mut k = 0;
    while k < out.len() {
        let a = pa + k as u64;
        let n = piece(a, out.len() - k);
        let v = read(a, n as u32);
        out[k..k + n].copy_from_slice(&v.to_le_bytes()[..n]);
        k += n;
    }
}

/// Write `data` to device registers at `pa`, in the pieces `device_read` reads in, each by `write(address, size,
/// value)`.
pub fn device_write(pa: u64, data: &[u8], mut write: impl FnMut(u64, u32, u64)) {
    let mut k = 0;
    while k < data.len() {
        let a = pa + k as u64;
        let n = piece(a, data.len() - k);
        let mut b = [0u8; 8];
        b[..n].copy_from_slice(&data[k..k + n]);
        write(a, n as u32, u64::from_le_bytes(b));
        k += n;
    }
}

/// The largest naturally aligned piece at `a`, of at most 8 bytes and of at most `left`.
fn piece(a: u64, left: usize) -> usize {
    [8usize, 4, 2, 1]
        .into_iter()
        .find(|n| a.is_multiple_of(*n as u64) && *n <= left)
        .unwrap()
}

/// How many of the `len` bytes at virtual address `va` are in its page (the rest are at the start of the next).
pub fn in_page(va: u64, len: u64) -> u64 {
    (4096 - (va & 0xfff)).min(len)
}

/// The port to guest physical RAM. Cheap to clone; all clones see the same bytes.
#[derive(Clone)]
pub struct PhysMem {
    inner: Arc<Inner>,
}

impl PhysMem {
    /// RAM in freshly allocated, zeroed host memory (natively: tests and tools without translated code).
    ///
    /// `regions` must be sorted by guest address, must not overlap in guest addresses, and must fit the backing
    /// store of `backing_len` bytes.
    #[cfg(not(target_family = "wasm"))]
    pub fn alloc(
        backing_len: u64,
        regions: Vec<Region>,
        observer: Option<Arc<dyn WriteObserver>>,
    ) -> PhysMem {
        let ptr = Box::into_raw(vec![0u8; backing_len as usize].into_boxed_slice()) as *mut u8;
        Self::build(
            Backing {
                ptr,
                at: 0,
                len: backing_len,
                owned: true,
            },
            regions,
            observer,
        )
    }

    /// RAM in memory the caller provides (natively: the guest's memory of the host of translated code), at `at` in
    /// the guest's memory as translated code sees it.
    ///
    /// # Safety
    /// `ptr..ptr + backing_len` must stay valid and must not be accessed through Rust references for as long as any
    /// clone of the returned port exists.
    #[cfg(not(target_family = "wasm"))]
    pub unsafe fn from_raw(
        ptr: *mut u8,
        at: u64,
        backing_len: u64,
        regions: Vec<Region>,
        observer: Option<Arc<dyn WriteObserver>>,
    ) -> PhysMem {
        Self::build(
            Backing {
                ptr,
                at,
                len: backing_len,
                owned: false,
            },
            regions,
            observer,
        )
    }

    /// RAM in new, zeroed pages of the guest's memory (the browser: memory 1 grows by them).
    #[cfg(target_family = "wasm")]
    pub fn alloc(
        backing_len: u64,
        regions: Vec<Region>,
        observer: Option<Arc<dyn WriteObserver>>,
    ) -> PhysMem {
        let pages = guest::tm_guest_grow(backing_len.div_ceil(1 << 16));
        assert_ne!(
            pages,
            u64::MAX,
            "the guest's memory cannot hold {backing_len} more bytes"
        );
        Self::in_guest_memory(pages << 16, backing_len, regions, observer)
    }

    /// RAM at `at` in the guest's memory (the browser: memory 1 of the VM module, which must hold
    /// `at..at + backing_len`, zeroed).
    #[cfg(target_family = "wasm")]
    pub fn in_guest_memory(
        at: u64,
        backing_len: u64,
        regions: Vec<Region>,
        observer: Option<Arc<dyn WriteObserver>>,
    ) -> PhysMem {
        Self::build(
            Backing {
                at,
                len: backing_len,
            },
            regions,
            observer,
        )
    }

    /// One region starting at guest-physical 0.
    pub fn flat(len: u64) -> PhysMem {
        Self::alloc(
            len,
            vec![Region {
                guest: 0,
                len,
                offset: 0,
            }],
            None,
        )
    }

    fn build(
        backing: Backing,
        regions: Vec<Region>,
        observer: Option<Arc<dyn WriteObserver>>,
    ) -> PhysMem {
        let mut end = 0u64;
        for r in &regions {
            assert!(r.len > 0, "empty RAM region");
            assert!(r.guest >= end, "RAM regions must be sorted and disjoint");
            end = r.guest.checked_add(r.len).expect("RAM region wraps");
            assert!(
                r.offset
                    .checked_add(r.len)
                    .is_some_and(|e| e <= backing.len),
                "RAM region outside the backing store"
            );
        }
        PhysMem {
            inner: Arc::new(Inner {
                backing,
                id: PORTS.fetch_add(1, Ordering::Relaxed),
                table: Table::new(&regions),
                regions: Mutex::new(regions),
                generation: AtomicU64::new(0),
                placements: AtomicU64::new(0),
                observer,
            }),
        }
    }

    pub fn regions(&self) -> Vec<Region> {
        self.inner.regions.lock().unwrap().clone()
    }

    /// Total bytes of RAM (the regions placed now).
    pub fn ram_bytes(&self) -> u64 {
        self.inner
            .regions
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.len)
            .sum()
    }

    /// Offset in the backing store of `addr..addr + len`, if that range lies inside one RAM region.
    pub fn locate(&self, addr: u64, len: u64) -> Option<u64> {
        let inner = &*self.inner;
        let (id, seq, guest, rlen, offset) = LAST.get();
        if id == inner.id
            && seq == inner.table.seq.load(Ordering::Acquire)
            && addr >= guest
            && addr - guest < rlen
        {
            let rel = addr - guest;
            return (len <= rlen - rel).then_some(offset + rel);
        }
        let (guest, rlen, offset) = match inner.table.find(addr) {
            Ok((found, seq)) => {
                let (guest, rlen, offset) = found?;
                LAST.set((inner.id, seq, guest, rlen, offset));
                (guest, rlen, offset)
            }
            Err(()) => {
                let rs = self.inner.regions.lock().unwrap();
                let i = rs.partition_point(|r| r.guest <= addr).checked_sub(1)?;
                (rs[i].guest, rs[i].len, rs[i].offset)
            }
        };
        let rel = addr - guest;
        (rel <= rlen && len <= rlen - rel).then_some(offset + rel)
    }

    /// How many times the map changed. An engine that keeps translations of guest-physical addresses to the store
    /// (a TLB of host pointers) drops them when this differs from what it last saw.
    pub fn generation(&self) -> u64 {
        self.inner.generation.load(Ordering::Acquire)
    }

    /// How many times a region was placed or taken away by [`PhysMem::place`] and [`PhysMem::remove`]. An engine
    /// forgets what it remembered of pages when this differs from what it last saw: where a page is in the store, or
    /// that a page is not RAM. Nothing else it keeps can refer to those addresses (code there was reported written),
    /// so, unlike a change of [`PhysMem::generation`], its translations stay.
    pub fn placements(&self) -> u64 {
        self.inner.placements.load(Ordering::Acquire)
    }

    /// Place the store's bytes at `region.offset..` (a piece no other region holds) at `region.guest`, moving them
    /// there if they were placed elsewhere. False, and nothing changes, if the place overlaps another region or the
    /// piece is not in the store. What was at the old and the new addresses is reported written, so that an engine
    /// drops what it translated from there.
    pub fn map(&self, region: Region) -> bool {
        if region.len == 0
            || region.guest.checked_add(region.len).is_none()
            || region
                .offset
                .checked_add(region.len)
                .is_none_or(|e| e > self.inner.backing.len)
        {
            return false;
        }
        let old = {
            let mut rs = self.inner.regions.lock().unwrap();
            let old = rs
                .iter()
                .position(|r| r.offset == region.offset)
                .map(|i| rs.remove(i));
            let end = region.guest + region.len;
            if rs
                .iter()
                .any(|r| r.guest < end && region.guest < r.guest + r.len)
            {
                if let Some(o) = old {
                    let at = rs.partition_point(|r| r.guest < o.guest);
                    rs.insert(at, o);
                }
                return false;
            }
            let at = rs.partition_point(|r| r.guest < region.guest);
            rs.insert(at, region);
            self.inner.table.publish(&rs);
            old
        };
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(obs) = &self.inner.observer {
            obs.map_changed(MapChange::Map(region));
            if let Some(o) = old {
                obs.written(o.guest, o.len);
            }
            obs.written(region.guest, region.len);
        }
        true
    }

    /// Remove the region that holds the store's bytes at `offset` (placed by [`PhysMem::map`]); its addresses are
    /// no longer RAM.
    pub fn unmap(&self, offset: u64) {
        let old = {
            let mut rs = self.inner.regions.lock().unwrap();
            let old = rs
                .iter()
                .position(|r| r.offset == offset)
                .map(|i| rs.remove(i));
            self.inner.table.publish(&rs);
            old
        };
        if let Some(o) = old {
            self.inner.generation.fetch_add(1, Ordering::AcqRel);
            if let Some(obs) = &self.inner.observer {
                obs.map_changed(MapChange::Unmap(offset));
                obs.written(o.guest, o.len);
            }
        }
    }

    /// Place the store's bytes at `region.offset..` at `region.guest` as RAM, besides wherever else they are placed (a
    /// device's memory shared with the guest: the same bytes may be placed twice). False, and nothing changes, if the
    /// place overlaps another region or the piece is not in the store. The new addresses are reported written. (Not
    /// counted as a change of the map, but in [`PhysMem::placements`].)
    pub fn place(&self, region: Region) -> bool {
        if region.len == 0
            || region.guest.checked_add(region.len).is_none()
            || region
                .offset
                .checked_add(region.len)
                .is_none_or(|e| e > self.inner.backing.len)
        {
            return false;
        }
        {
            let mut rs = self.inner.regions.lock().unwrap();
            let end = region.guest + region.len;
            if rs
                .iter()
                .any(|r| r.guest < end && region.guest < r.guest + r.len)
            {
                return false;
            }
            let at = rs.partition_point(|r| r.guest < region.guest);
            rs.insert(at, region);
            self.inner.table.publish(&rs);
        }
        // (an engine may remember that these addresses were not RAM)
        self.inner.placements.fetch_add(1, Ordering::AcqRel);
        if let Some(obs) = &self.inner.observer {
            obs.map_changed(MapChange::Place(region));
            obs.written(region.guest, region.len);
        }
        true
    }

    /// Remove the region that starts at guest address `guest` (placed by [`PhysMem::place`]); its addresses are no
    /// longer RAM. False: no region starts there.
    pub fn remove(&self, guest: u64) -> bool {
        let old = {
            let mut rs = self.inner.regions.lock().unwrap();
            let old = rs
                .iter()
                .position(|r| r.guest == guest)
                .map(|i| rs.remove(i));
            self.inner.table.publish(&rs);
            old
        };
        let Some(o) = old else {
            return false;
        };
        self.inner.placements.fetch_add(1, Ordering::AcqRel);
        if let Some(obs) = &self.inner.observer {
            obs.map_changed(MapChange::Remove(guest));
            obs.written(o.guest, o.len);
        }
        true
    }

    /// Make a change another port on the same memory made (see [`WriteObserver::map_changed`]). False: it does not
    /// apply here (the ports' maps differ).
    pub fn change(&self, change: MapChange) -> bool {
        match change {
            MapChange::Map(r) => self.map(r),
            MapChange::Unmap(offset) => {
                self.unmap(offset);
                true
            }
            MapChange::Place(r) => self.place(r),
            MapChange::Remove(guest) => self.remove(guest),
        }
    }

    /// Someone wrote `addr..addr + len` other than through this port (through another port on the same memory):
    /// told as a write through it is.
    pub fn written_elsewhere(&self, addr: u64, len: u64) {
        if let Some(obs) = &self.inner.observer {
            obs.written(addr, len);
        }
    }

    /// Where the store's first byte is in the guest's memory: translated code reads and writes the byte at offset
    /// `off` of the store at `store_at() + off` there.
    pub fn store_at(&self) -> u64 {
        self.inner.backing.at
    }

    /// The store's length in bytes.
    pub fn store_len(&self) -> u64 {
        self.inner.backing.len
    }

    /// Bytes of the store by their offset in it, for an engine's own paths (which looked the page up already). The
    /// engine is responsible for everything the port would have done (range checks, noticing writes to code).
    /// `off..off + out.len()` must be inside the store (it panics otherwise).
    pub fn read_store(&self, off: u64, out: &mut [u8]) {
        self.check_store(off, out.len() as u64);
        self.inner.backing.copy_out(off, out);
    }

    /// As [`PhysMem::read_store`], writing; the observer is not told.
    pub fn write_store(&self, off: u64, data: &[u8]) {
        self.check_store(off, data.len() as u64);
        self.inner.backing.copy_in(off, data);
    }

    /// As [`PhysMem::read_store`], `size` bytes (1, 2, 4 or 8) at `off` as a little-endian value.
    #[inline]
    pub fn load_store(&self, off: u64, size: u32) -> u64 {
        self.check_store(off, size as u64);
        let mut b = [0u8; 8];
        self.inner.backing.copy_out(off, &mut b[..size as usize]);
        u64::from_le_bytes(b)
    }

    /// Whether the store's bytes at `off` are `expected` (compared where they are, without a copy).
    pub fn store_matches(&self, off: u64, expected: &[u8]) -> bool {
        self.check_store(off, expected.len() as u64);
        #[cfg(not(target_family = "wasm"))]
        {
            // SAFETY: inside the store (checked)
            unsafe {
                std::slice::from_raw_parts(self.inner.backing.p(off), expected.len()) == expected
            }
        }
        #[cfg(target_family = "wasm")]
        {
            let at = self.inner.backing.at + off;
            let mut k = 0;
            while k + 8 <= expected.len() {
                let want = u64::from_le_bytes(expected[k..k + 8].try_into().unwrap());
                if guest::tm_guest_get64(at + k as u64) != want {
                    return false;
                }
                k += 8;
            }
            expected[k..]
                .iter()
                .enumerate()
                .all(|(j, &b)| guest::tm_guest_get8(at + (k + j) as u64) as u8 == b)
        }
    }

    /// As [`PhysMem::write_store`], the low `size` bytes (1, 2, 4 or 8) of `v` at `off`.
    #[inline]
    pub fn put_store(&self, off: u64, size: u32, v: u64) {
        self.check_store(off, size as u64);
        self.inner
            .backing
            .copy_in(off, &v.to_le_bytes()[..size as usize]);
    }

    /// Whether the store's bytes at `off` are aligned to `n` (a power of two) where they are (an atomic access needs
    /// it).
    pub fn store_aligned(&self, off: u64, n: u64) -> bool {
        self.inner.backing.aligned(off, n)
    }

    /// As [`PhysMem::read_store`], a compare-and-exchange of `size` bytes (1, 2, 4 or 8; little-endian values) at an
    /// offset aligned to them ([`PhysMem::store_aligned`]): whether it exchanged. The observer is not told.
    pub fn compare_exchange_store(&self, off: u64, size: u32, old: u64, new: u64) -> bool {
        self.check_store(off, size as u64);
        self.inner.backing.cmpxchg(off, size, old, new)
    }

    fn check_store(&self, off: u64, len: u64) {
        assert!(
            off.checked_add(len)
                .is_some_and(|e| e <= self.inner.backing.len),
            "outside the store"
        );
    }

    pub fn read(&self, addr: u64, out: &mut [u8]) -> Result<(), NotRam> {
        let len = out.len() as u64;
        let off = self.locate(addr, len).ok_or(NotRam { addr, len })?;
        self.inner.backing.copy_out(off, out);
        Ok(())
    }

    pub fn write(&self, addr: u64, data: &[u8]) -> Result<(), NotRam> {
        let len = data.len() as u64;
        let off = self.locate(addr, len).ok_or(NotRam { addr, len })?;
        self.inner.backing.copy_in(off, data);
        if let Some(o) = &self.inner.observer {
            o.written(addr, len);
        }
        Ok(())
    }

    pub fn fill(&self, addr: u64, byte: u8, len: u64) -> Result<(), NotRam> {
        let off = self.locate(addr, len).ok_or(NotRam { addr, len })?;
        self.inner.backing.fill(off, byte, len);
        if let Some(o) = &self.inner.observer {
            o.written(addr, len);
        }
        Ok(())
    }

    /// Replace the `size` (1, 2, 4 or 8) bytes at `addr` by `new` if they are `old`, as one atomic step when the
    /// address is a multiple of `size`: what a LOCK-prefixed instruction of one processor needs while others read
    /// and write the same bytes. `Ok(false)`: the bytes were different. An address that is not aligned is compared
    /// and written under a lock that only other such accesses take.
    pub fn compare_exchange(
        &self,
        addr: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<bool, NotRam> {
        let done = self.compare_exchange_unobserved(addr, size, old, new)?;
        if done {
            if let Some(o) = &self.inner.observer {
                o.written(addr, size as u64);
            }
        }
        Ok(done)
    }

    /// The 16 bytes at `addr` (16-byte aligned) become `new` if they still are `old`: true if they did. Atomic with
    /// respect to every other 16-byte compare-and-swap of guest memory (the store of a 128-bit store exclusive or
    /// CMPXCHG16B), not to plain stores: wasm has no 16-byte atomics, so the 16 bytes are read, compared and written
    /// under a lock chosen by the address (from a small table shared by every processor's thread).
    pub fn compare_exchange_16(&self, addr: u64, old: u128, new: u128) -> Result<bool, NotRam> {
        let done = self.compare_exchange_16_unobserved(addr, old, new)?;
        if done && let Some(o) = &self.inner.observer {
            o.written(addr, 16);
        }
        Ok(done)
    }

    /// [`PhysMem::compare_exchange_16`] without telling the observer (for the engine that is the observer).
    pub fn compare_exchange_16_unobserved(
        &self,
        addr: u64,
        old: u128,
        new: u128,
    ) -> Result<bool, NotRam> {
        use std::sync::atomic::{
            AtomicBool,
            Ordering::{Acquire, Relaxed, Release},
        };
        static LOCKS: [AtomicBool; 64] = [const { AtomicBool::new(false) }; 64];
        let off = self.locate(addr, 16).ok_or(NotRam { addr, len: 16 })?;
        let b = &self.inner.backing;
        // (the halves as 64-bit atomics where they are aligned, so that a 64-bit reader never sees half a store)
        let aligned = b.aligned(off, 8);
        let lock = &LOCKS[(addr >> 4) as usize % LOCKS.len()];
        while lock
            .compare_exchange_weak(false, true, Acquire, Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        let now = if aligned {
            b.atomic_get64(off) as u128 | (b.atomic_get64(off + 8) as u128) << 64
        } else {
            let mut v = [0u8; 16];
            b.copy_out(off, &mut v);
            u128::from_le_bytes(v)
        };
        let done = now == old;
        if done {
            if aligned {
                b.atomic_put64(off, new as u64);
                b.atomic_put64(off + 8, (new >> 64) as u64);
            } else {
                b.copy_in(off, &new.to_le_bytes());
            }
        }
        lock.store(false, Release);
        Ok(done)
    }

    /// [`PhysMem::compare_exchange`] without telling the observer (for the engine that is the observer).
    pub fn compare_exchange_unobserved(
        &self,
        addr: u64,
        size: u32,
        old: u64,
        new: u64,
    ) -> Result<bool, NotRam> {
        use std::sync::atomic::{AtomicBool, Ordering::SeqCst};
        let off = self.locate(addr, size as u64).ok_or(NotRam {
            addr,
            len: size as u64,
        })?;
        let b = &self.inner.backing;
        let done = if b.aligned(off, size as u64) {
            b.cmpxchg(off, size, old, new)
        } else {
            static SPLIT: AtomicBool = AtomicBool::new(false);
            while SPLIT.swap(true, SeqCst) {
                std::hint::spin_loop();
            }
            let n = size as usize;
            let mut v = [0u8; 8];
            b.copy_out(off, &mut v[..n]);
            let mask = if size == 8 {
                u64::MAX
            } else {
                (1u64 << (8 * size)) - 1
            };
            let same = u64::from_le_bytes(v) == old & mask;
            if same {
                b.copy_in(off, &new.to_le_bytes()[..n]);
            }
            SPLIT.store(false, SeqCst);
            same
        };
        Ok(done)
    }

    /// Atomically replace the 8 bytes at `addr` with `new` if they equal `old` (little endian): how a processor
    /// sets the accessed and dirty bits of a paging-structure entry while other processors use it. `Ok(false)`:
    /// the bytes were different. An address that is not 8-byte aligned is compared and written without atomicity.
    pub fn compare_exchange_u64(&self, addr: u64, old: u64, new: u64) -> Result<bool, NotRam> {
        let off = self.locate(addr, 8).ok_or(NotRam { addr, len: 8 })?;
        let b = &self.inner.backing;
        let done = if b.aligned(off, 8) {
            b.cmpxchg(off, 8, old, new)
        } else {
            let mut v = [0u8; 8];
            b.copy_out(off, &mut v);
            let same = u64::from_le_bytes(v) == old;
            if same {
                b.copy_in(off, &new.to_le_bytes());
            }
            same
        };
        if done && let Some(o) = &self.inner.observer {
            o.written(addr, 8);
        }
        Ok(done)
    }

    pub fn read_u8(&self, addr: u64) -> Result<u8, NotRam> {
        let mut b = [0u8; 1];
        self.read(addr, &mut b).map(|_| b[0])
    }
    pub fn read_u16(&self, addr: u64) -> Result<u16, NotRam> {
        let mut b = [0u8; 2];
        self.read(addr, &mut b).map(|_| u16::from_le_bytes(b))
    }
    pub fn read_u32(&self, addr: u64) -> Result<u32, NotRam> {
        let mut b = [0u8; 4];
        self.read(addr, &mut b).map(|_| u32::from_le_bytes(b))
    }
    pub fn read_u64(&self, addr: u64) -> Result<u64, NotRam> {
        let mut b = [0u8; 8];
        self.read(addr, &mut b).map(|_| u64::from_le_bytes(b))
    }
    pub fn write_u8(&self, addr: u64, v: u8) -> Result<(), NotRam> {
        self.write(addr, &[v])
    }
    pub fn write_u16(&self, addr: u64, v: u16) -> Result<(), NotRam> {
        self.write(addr, &v.to_le_bytes())
    }
    pub fn write_u32(&self, addr: u64, v: u32) -> Result<(), NotRam> {
        self.write(addr, &v.to_le_bytes())
    }
    pub fn write_u64(&self, addr: u64, v: u64) -> Result<(), NotRam> {
        self.write(addr, &v.to_le_bytes())
    }
}

#[cfg(test)]
mod tests {
    /// Two processors' threads updating both halves of the same 16 bytes through 16-byte compare-and-swaps (Linux's
    /// cmpxchg_double): no update is lost.
    #[test]
    fn a_16_byte_compare_and_swap_is_atomic() {
        let mem = PhysMem::flat(4096);
        const N: u64 = 100_000;
        std::thread::scope(|s| {
            for _ in 0..2 {
                let mem = mem.clone();
                s.spawn(move || {
                    for _ in 0..N {
                        loop {
                            let mut b = [0u8; 16];
                            mem.read(0x100, &mut b).unwrap();
                            let old = u128::from_le_bytes(b);
                            let (lo, hi) = (old as u64, (old >> 64) as u64);
                            let new = (lo + 1) as u128 | ((hi + 1) as u128) << 64;
                            if mem.compare_exchange_16(0x100, old, new).unwrap() {
                                break;
                            }
                        }
                    }
                });
            }
        });
        let mut b = [0u8; 16];
        mem.read(0x100, &mut b).unwrap();
        let v = u128::from_le_bytes(b);
        assert_eq!((v as u64, (v >> 64) as u64), (2 * N, 2 * N));
    }

    struct Notes(Mutex<Vec<(u64, u64)>>);
    impl WriteObserver for Notes {
        fn written(&self, addr: u64, len: u64) {
            self.0.lock().unwrap().push((addr, len));
        }
    }

    /// A frame buffer behind a BAR: placed, moved, refused over RAM, removed; the engine hears of each.
    #[test]
    fn regions_move_while_the_machine_runs() {
        let notes = Arc::new(Notes(Mutex::new(Vec::new())));
        let mem = PhysMem::alloc(
            0x3000,
            vec![Region {
                guest: 0,
                len: 0x1000,
                offset: 0,
            }],
            Some(notes.clone()),
        );
        assert_eq!(mem.generation(), 0);
        assert!(mem.map(Region {
            guest: 0x8000,
            len: 0x2000,
            offset: 0x1000
        }));
        mem.write(0x8010, b"pixel").unwrap();
        assert!(mem.map(Region {
            guest: 0xa000,
            len: 0x2000,
            offset: 0x1000
        }));
        assert!(mem.read(0x8010, &mut [0u8; 5]).is_err());
        let mut b = [0u8; 5];
        mem.read(0xa010, &mut b).unwrap();
        assert_eq!(&b, b"pixel");
        assert!(
            !mem.map(Region {
                guest: 0x800,
                len: 0x2000,
                offset: 0x1000
            }),
            "over RAM"
        );
        assert!(mem.read(0xa010, &mut b).is_ok(), "unchanged");
        assert_eq!(mem.generation(), 2);
        mem.unmap(0x1000);
        assert!(mem.read(0xa010, &mut b).is_err());
        assert_eq!(mem.generation(), 3);
        let n = notes.0.lock().unwrap();
        assert!(n.contains(&(0x8000, 0x2000)) && n.contains(&(0xa000, 0x2000)));
    }

    /// A device's shared memory: the same store bytes placed at two guest addresses, each removed by its address.
    #[test]
    fn more_regions_than_the_lookup_table_holds() {
        let mem = PhysMem::alloc(
            1 << 20,
            vec![Region {
                guest: 0,
                len: 4096,
                offset: 0,
            }],
            None,
        );
        // (each placed page of the store at its own guest address, far above the RAM)
        let n = super::TABLE_SLOTS as u64 + 10;
        for k in 0..n {
            assert!(mem.place(Region {
                guest: 1 << 32 | k << 13,
                len: 4096,
                offset: 4096 * (1 + k % 200),
            }));
        }
        assert_eq!(mem.locate(1 << 32 | 7 << 13, 8), Some(4096 * 8));
        assert_eq!(mem.locate((1 << 32 | 7 << 13) + 4096, 8), None);
        // (back under the table's size: read without the lock again)
        for k in 0..20 {
            assert!(mem.remove(1 << 32 | k << 13));
        }
        assert_eq!(mem.locate(1 << 32 | 30 << 13, 8), Some(4096 * 31));
        assert_eq!(mem.locate(1 << 32 | 7 << 13, 8), None);
        assert_eq!(mem.locate(16, 8), Some(16));
    }

    #[test]
    fn lookups_while_the_map_changes() {
        let mem = PhysMem::alloc(
            1 << 20,
            vec![Region {
                guest: 0,
                len: 1 << 16,
                offset: 0,
            }],
            None,
        );
        let done = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                // a frame buffer moved back and forth while the RAM is looked up: the RAM is always found whole
                for k in 0..20_000u64 {
                    let at = if k % 2 == 0 { 1 << 30 } else { 2 << 30 };
                    assert!(mem.map(Region {
                        guest: at,
                        len: 1 << 16,
                        offset: 1 << 16,
                    }));
                }
                done.store(true, Ordering::SeqCst);
            });
            for _ in 0..2 {
                s.spawn(|| {
                    while !done.load(Ordering::SeqCst) {
                        assert_eq!(mem.locate(0x1000, 8), Some(0x1000));
                        let fb = mem.locate(1 << 30, 8).or(mem.locate(2 << 30, 8));
                        assert!(fb.is_none_or(|o| o == 1 << 16));
                    }
                });
            }
        });
    }

    #[test]
    fn the_same_bytes_placed_twice() {
        let notes = Arc::new(Notes(Mutex::new(Vec::new())));
        let ram = Region {
            guest: 0,
            len: 0x1000,
            offset: 0,
        };
        let mem = PhysMem::alloc(0x3000, vec![ram], Some(notes.clone()));
        let at = |guest| Region {
            guest,
            len: 0x1000,
            offset: 0x2000,
        };
        assert!(mem.place(at(0x10_0000)));
        assert!(mem.place(at(0x20_0000)));
        mem.write(0x10_0008, b"blob").unwrap();
        let mut b = [0u8; 4];
        mem.read(0x20_0008, &mut b).unwrap();
        assert_eq!(&b, b"blob");
        assert!(!mem.place(at(0x10_0800)), "over a placed region");
        assert!(
            !mem.place(Region {
                guest: 0x30_0000,
                len: 0x2000,
                offset: 0x2000
            }),
            "past the store"
        );
        // (placing and removing are counted on their own, not as changes of the map)
        assert_eq!((mem.generation(), mem.placements()), (0, 2));
        assert!(mem.remove(0x10_0000));
        assert!(!mem.remove(0x10_0000));
        assert!(mem.read(0x10_0008, &mut b).is_err());
        assert!(mem.read(0x20_0008, &mut b).is_ok(), "the other stays");
        assert_eq!((mem.generation(), mem.placements()), (0, 3));
        assert!(notes.0.lock().unwrap().contains(&(0x20_0000, 0x1000)));
    }

    use super::*;
    use std::sync::Mutex;

    #[test]
    fn round_trip_and_clones_share_bytes() {
        let m = PhysMem::flat(0x2000);
        let n = m.clone();
        m.write_u64(0x1ff8, 0x1122_3344_5566_7788).unwrap();
        assert_eq!(n.read_u64(0x1ff8).unwrap(), 0x1122_3344_5566_7788);
        assert_eq!(n.read_u8(0x1ff8).unwrap(), 0x88);
        assert_eq!(m.ram_bytes(), 0x2000);
    }

    #[test]
    fn access_outside_ram_is_refused_whole() {
        let m = PhysMem::flat(0x1000);
        assert_eq!(
            m.read_u64(0xffc),
            Err(NotRam {
                addr: 0xffc,
                len: 8
            })
        );
        assert_eq!(
            m.write_u8(0x1000, 1),
            Err(NotRam {
                addr: 0x1000,
                len: 1
            })
        );
        assert_eq!(
            m.read_u8(u64::MAX),
            Err(NotRam {
                addr: u64::MAX,
                len: 1
            })
        );
        // a refused write changes nothing
        assert_eq!(
            m.write(0xffe, &[1, 2, 3, 4]),
            Err(NotRam {
                addr: 0xffe,
                len: 4
            })
        );
        assert_eq!(m.read_u16(0xffe).unwrap(), 0);
        // the last byte and an empty access at the end are inside
        assert!(m.write_u8(0xfff, 7).is_ok());
        assert!(m.read(0x1000, &mut []).is_ok());
    }

    #[test]
    fn regions_with_a_hole() {
        // RAM below a device hole, and the rest remapped above 4 GiB, contiguous in the backing store
        let m = PhysMem::alloc(
            0x3000,
            vec![
                Region {
                    guest: 0,
                    len: 0x1000,
                    offset: 0,
                },
                Region {
                    guest: 0x1_0000_0000,
                    len: 0x2000,
                    offset: 0x1000,
                },
            ],
            None,
        );
        m.write_u32(0x1_0000_1ffc, 0xdead_beef).unwrap();
        assert_eq!(m.read_u32(0x1_0000_1ffc).unwrap(), 0xdead_beef);
        assert_eq!(m.locate(0x1_0000_0000, 1), Some(0x1000));
        assert!(m.read_u8(0x1000).is_err()); // the hole
        assert!(m.read_u8(0xffff_ffff).is_err());
        assert!(m.read_u16(0xfff).is_err()); // runs off the first region
        assert!(m.read_u8(0x1_0000_2000).is_err());
    }

    #[test]
    fn writes_are_reported_reads_are_not() {
        struct Log(Mutex<Vec<(u64, u64)>>);
        impl WriteObserver for Log {
            fn written(&self, addr: u64, len: u64) {
                self.0.lock().unwrap().push((addr, len));
            }
        }
        let log = Arc::new(Log(Mutex::new(Vec::new())));
        let m = PhysMem::alloc(
            0x1000,
            vec![Region {
                guest: 0,
                len: 0x1000,
                offset: 0,
            }],
            Some(log.clone()),
        );
        m.write_u16(0x10, 1).unwrap();
        m.fill(0x100, 0xff, 0x20).unwrap();
        let _ = m.read_u64(0x10);
        let _ = m.write_u8(0x1000, 0); // refused: not reported
        assert_eq!(*log.0.lock().unwrap(), vec![(0x10, 2), (0x100, 0x20)]);
        assert_eq!(m.read_u8(0x11f).unwrap(), 0xff);
    }

    #[test]
    fn compare_exchange() {
        let m = PhysMem::flat(0x1000);
        m.write_u64(0x100, 5).unwrap();
        assert_eq!(m.compare_exchange_u64(0x100, 4, 9), Ok(false));
        assert_eq!(m.read_u64(0x100).unwrap(), 5);
        assert_eq!(m.compare_exchange_u64(0x100, 5, 9), Ok(true));
        assert_eq!(m.read_u64(0x100).unwrap(), 9);
        // unaligned
        m.write_u64(0x203, 7).unwrap();
        assert_eq!(m.compare_exchange_u64(0x203, 7, 8), Ok(true));
        assert_eq!(m.read_u64(0x203).unwrap(), 8);
        assert!(m.compare_exchange_u64(0xffc, 0, 1).is_err());
    }

    #[test]
    #[should_panic(expected = "sorted and disjoint")]
    fn overlapping_regions_are_rejected() {
        PhysMem::alloc(
            0x2000,
            vec![
                Region {
                    guest: 0,
                    len: 0x1000,
                    offset: 0,
                },
                Region {
                    guest: 0x800,
                    len: 0x800,
                    offset: 0x1000,
                },
            ],
            None,
        );
    }
}
