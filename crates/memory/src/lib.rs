//! Guest physical RAM, and the single port through which everything outside an execution engine touches it.
//!
//! Devices (DMA), the page-table walker and the boot code read and write guest RAM only through [`PhysMem`].
//! Every write made through the port is reported to the [`WriteObserver`], which is how an engine learns that guest
//! code it has translated may have changed. An engine's own fast paths access the bytes directly
//! ([`PhysMem::host_ptr`]) and do their own bookkeeping.
//!
//! The bytes are shared between vCPU threads without locks, as real RAM is: two guest processors racing on a
//! location is the guest's business. The port therefore copies with raw pointers and never forms a Rust reference
//! to guest bytes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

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

/// Told about every write made through the port.
pub trait WriteObserver: Send + Sync {
    fn written(&self, addr: u64, len: u64);
}

struct Backing {
    ptr: *mut u8,
    len: u64,
    /// The bytes were allocated by `PhysMem::alloc` and are freed with the last clone.
    owned: bool,
}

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

struct Inner {
    backing: Backing,
    /// The guest-physical map. Fixed RAM is placed when the port is made; device memory backed by the store (a
    /// display's frame buffer behind a PCI BAR) is placed, moved and removed while the machine runs ([`PhysMem::map`]).
    regions: RwLock<Vec<Region>>,
    /// counts changes of the map: an engine that kept translations of guest-physical addresses to the store drops
    /// them when it sees this change
    generation: AtomicU64,
    /// counts regions placed and taken away by [`PhysMem::place`] and [`PhysMem::remove`] (a device's shared memory
    /// the guest maps and unmaps): an engine forgets what it remembered of pages (where they are, or that they are
    /// not RAM), and nothing else
    placements: AtomicU64,
    observer: Option<Arc<dyn WriteObserver>>,
}

/// The port to guest physical RAM. Cheap to clone; all clones see the same bytes.
#[derive(Clone)]
pub struct PhysMem {
    inner: Arc<Inner>,
}

impl PhysMem {
    /// RAM in freshly allocated, zeroed host memory.
    ///
    /// `regions` must be sorted by guest address, must not overlap in guest addresses, and must fit the backing
    /// store of `backing_len` bytes.
    pub fn alloc(
        backing_len: u64,
        regions: Vec<Region>,
        observer: Option<Arc<dyn WriteObserver>>,
    ) -> PhysMem {
        let ptr = Box::into_raw(vec![0u8; backing_len as usize].into_boxed_slice()) as *mut u8;
        Self::build(
            Backing {
                ptr,
                len: backing_len,
                owned: true,
            },
            regions,
            observer,
        )
    }

    /// RAM in memory the caller provides (the shared linear memory of the wasm build).
    ///
    /// # Safety
    /// `ptr..ptr + backing_len` must stay valid and must not be accessed through Rust references for as long as any
    /// clone of the returned port exists.
    pub unsafe fn from_raw(
        ptr: *mut u8,
        backing_len: u64,
        regions: Vec<Region>,
        observer: Option<Arc<dyn WriteObserver>>,
    ) -> PhysMem {
        Self::build(
            Backing {
                ptr,
                len: backing_len,
                owned: false,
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
                regions: RwLock::new(regions),
                generation: AtomicU64::new(0),
                placements: AtomicU64::new(0),
                observer,
            }),
        }
    }

    pub fn regions(&self) -> Vec<Region> {
        self.inner.regions.read().unwrap().clone()
    }

    /// Total bytes of RAM (the regions placed now).
    pub fn ram_bytes(&self) -> u64 {
        self.inner
            .regions
            .read()
            .unwrap()
            .iter()
            .map(|r| r.len)
            .sum()
    }

    /// Offset in the backing store of `addr..addr + len`, if that range lies inside one RAM region.
    pub fn locate(&self, addr: u64, len: u64) -> Option<u64> {
        let rs = self.inner.regions.read().unwrap();
        let i = rs.partition_point(|r| r.guest <= addr).checked_sub(1)?;
        let r = rs[i];
        let rel = addr - r.guest;
        (rel <= r.len && len <= r.len - rel).then_some(r.offset + rel)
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
            let mut rs = self.inner.regions.write().unwrap();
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
            old
        };
        self.inner.generation.fetch_add(1, Ordering::AcqRel);
        if let Some(obs) = &self.inner.observer {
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
            let mut rs = self.inner.regions.write().unwrap();
            rs.iter()
                .position(|r| r.offset == offset)
                .map(|i| rs.remove(i))
        };
        if let Some(o) = old {
            self.inner.generation.fetch_add(1, Ordering::AcqRel);
            if let Some(obs) = &self.inner.observer {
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
            let mut rs = self.inner.regions.write().unwrap();
            let end = region.guest + region.len;
            if rs
                .iter()
                .any(|r| r.guest < end && region.guest < r.guest + r.len)
            {
                return false;
            }
            let at = rs.partition_point(|r| r.guest < region.guest);
            rs.insert(at, region);
        }
        // (an engine may remember that these addresses were not RAM)
        self.inner.placements.fetch_add(1, Ordering::AcqRel);
        if let Some(obs) = &self.inner.observer {
            obs.written(region.guest, region.len);
        }
        true
    }

    /// Remove the region that starts at guest address `guest` (placed by [`PhysMem::place`]); its addresses are no
    /// longer RAM. False: no region starts there.
    pub fn remove(&self, guest: u64) -> bool {
        let old = {
            let mut rs = self.inner.regions.write().unwrap();
            rs.iter()
                .position(|r| r.guest == guest)
                .map(|i| rs.remove(i))
        };
        let Some(o) = old else {
            return false;
        };
        self.inner.placements.fetch_add(1, Ordering::AcqRel);
        if let Some(obs) = &self.inner.observer {
            obs.written(o.guest, o.len);
        }
        true
    }

    /// The backing store, for an engine's own fast paths. The engine is responsible for everything the port would
    /// have done (range checks, noticing writes to code).
    pub fn host_ptr(&self) -> *mut u8 {
        self.inner.backing.ptr
    }

    pub fn read(&self, addr: u64, out: &mut [u8]) -> Result<(), NotRam> {
        let len = out.len() as u64;
        let off = self.locate(addr, len).ok_or(NotRam { addr, len })?;
        // SAFETY: `locate` proved off..off+len inside the backing store; `out` is a distinct host buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                self.inner.backing.ptr.add(off as usize),
                out.as_mut_ptr(),
                out.len(),
            )
        };
        Ok(())
    }

    pub fn write(&self, addr: u64, data: &[u8]) -> Result<(), NotRam> {
        let len = data.len() as u64;
        let off = self.locate(addr, len).ok_or(NotRam { addr, len })?;
        // SAFETY: as in `read`.
        unsafe {
            std::ptr::copy_nonoverlapping(
                data.as_ptr(),
                self.inner.backing.ptr.add(off as usize),
                data.len(),
            )
        };
        if let Some(o) = &self.inner.observer {
            o.written(addr, len);
        }
        Ok(())
    }

    pub fn fill(&self, addr: u64, byte: u8, len: u64) -> Result<(), NotRam> {
        let off = self.locate(addr, len).ok_or(NotRam { addr, len })?;
        // SAFETY: as in `read`.
        unsafe {
            std::ptr::write_bytes(self.inner.backing.ptr.add(off as usize), byte, len as usize)
        };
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
        use std::sync::atomic::{
            AtomicBool, AtomicU64,
            Ordering::{Acquire, Relaxed, Release, SeqCst},
        };
        static LOCKS: [AtomicBool; 64] = [const { AtomicBool::new(false) }; 64];
        let off = self.locate(addr, 16).ok_or(NotRam { addr, len: 16 })?;
        // SAFETY: `locate` proved off..off+16 inside the backing store; guest RAM is only ever accessed through raw
        // pointers and atomics.
        let b = unsafe { self.inner.backing.ptr.add(off as usize) };
        let p = b as *const AtomicU64;
        // (the halves as 64-bit atomics where they are aligned, so that a 64-bit reader never sees half a store)
        let aligned = (b as usize) % 8 == 0;
        let lock = &LOCKS[(addr >> 4) as usize % LOCKS.len()];
        while lock
            .compare_exchange_weak(false, true, Acquire, Relaxed)
            .is_err()
        {
            std::hint::spin_loop();
        }
        let now = if aligned {
            let (lo, hi) = unsafe { ((*p).load(SeqCst), (*p.add(1)).load(SeqCst)) };
            u64::from_le(lo) as u128 | (u64::from_le(hi) as u128) << 64
        } else {
            let mut v = [0u8; 16];
            unsafe { std::ptr::copy_nonoverlapping(b, v.as_mut_ptr(), 16) };
            u128::from_le_bytes(v)
        };
        let done = now == old;
        if done {
            if aligned {
                unsafe {
                    (*p).store((new as u64).to_le(), SeqCst);
                    (*p.add(1)).store(((new >> 64) as u64).to_le(), SeqCst);
                }
            } else {
                unsafe { std::ptr::copy_nonoverlapping(new.to_le_bytes().as_ptr(), b, 16) };
            }
        }
        lock.store(false, Release);
        if done && let Some(o) = &self.inner.observer {
            o.written(addr, 16);
        }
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
        use std::sync::atomic::{
            AtomicBool, AtomicU8, AtomicU16, AtomicU32, AtomicU64, Ordering::SeqCst,
        };
        let off = self.locate(addr, size as u64).ok_or(NotRam {
            addr,
            len: size as u64,
        })?;
        // SAFETY: `locate` proved off..off+size inside the backing store; guest RAM is only ever accessed through
        // raw pointers and atomics.
        let p = unsafe { self.inner.backing.ptr.add(off as usize) };
        let done = if (p as usize) % size as usize == 0 {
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
        } else {
            static SPLIT: AtomicBool = AtomicBool::new(false);
            while SPLIT.swap(true, SeqCst) {
                std::hint::spin_loop();
            }
            let mut b = [0u8; 8];
            let n = size as usize;
            unsafe { std::ptr::copy_nonoverlapping(p, b.as_mut_ptr(), n) };
            let mask = if size == 8 {
                u64::MAX
            } else {
                (1u64 << (8 * size)) - 1
            };
            let same = u64::from_le_bytes(b) == old & mask;
            if same {
                unsafe { std::ptr::copy_nonoverlapping(new.to_le_bytes().as_ptr(), p, n) };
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
        // SAFETY: `locate` proved off..off+8 inside the backing store.
        let p = unsafe { self.inner.backing.ptr.add(off as usize) };
        let done = if (p as usize) & 7 == 0 {
            use std::sync::atomic::{AtomicU64, Ordering::SeqCst};
            // SAFETY: aligned and in bounds; guest RAM is only ever accessed through raw pointers and atomics.
            let a = unsafe { &*(p as *const AtomicU64) };
            a.compare_exchange(old.to_le(), new.to_le(), SeqCst, SeqCst)
                .is_ok()
        } else {
            let mut b = [0u8; 8];
            // SAFETY: as above.
            unsafe { std::ptr::copy_nonoverlapping(p, b.as_mut_ptr(), 8) };
            let same = u64::from_le_bytes(b) == old;
            if same {
                // SAFETY: as above.
                unsafe { std::ptr::copy_nonoverlapping(new.to_le_bytes().as_ptr(), p, 8) };
            }
            same
        };
        if done {
            if let Some(o) = &self.inner.observer {
                o.written(addr, 8);
            }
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
