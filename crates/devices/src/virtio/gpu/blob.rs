//! The host visible region (virtio 1.2, 5.7.2: shared memory region 1, `VIRTIO_GPU_SHM_ID_HOST_VISIBLE`), BAR 2: the
//! blobs the guest mapped into it with `RESOURCE_MAP_BLOB`, each at the offset the guest chose. A blob's memory is in the
//! pool the Vulkan renderer takes its shared memory from, which is part of the store guest RAM lives in (the VM's
//! memory: design/memory-ja.md). Each mapped blob is placed in the guest's physical address space as RAM
//! ([`PhysMem::place`]), where the BAR is now: the guest's processors read and write it as they do their RAM, the
//! renderer as its own memory, the same bytes. When the guest moves the BAR, or turns its memory decoding off and on,
//! the blobs are placed again. Where no blob is mapped, the region is still device memory: a read gives 0 and a write
//! is dropped.

use std::collections::BTreeMap;

use tm_memory::{PhysMem, Region};

/// A blob mapped into the region.
struct Mapping {
    len: u64,
    resource: u32,
    /// where its bytes are in the store
    store: u64,
    /// it is placed in the guest's address space now (it may not be: the region was put over something else)
    placed: bool,
}

/// The pool in the store, and where it is in the guest's memory (what the renderer's places are: design/memory-ja.md
/// 0.2).
#[derive(Clone, Copy)]
pub struct Pool {
    /// its offset in the store, and its size
    pub offset: u64,
    pub size: u64,
    /// its place in the guest's memory
    pub at: u64,
}

pub struct Blobs {
    mem: PhysMem,
    pool: Pool,
    /// the region's size
    size: u64,
    /// by offset in the region
    maps: BTreeMap<u64, Mapping>,
    /// where the region is in the guest's physical address space now (None: not decoded), as the mapped blobs are
    /// placed
    base: Option<u64>,
}

impl Blobs {
    /// The region of `size` bytes, its blobs' memory in `pool` of `mem`'s store; not decoded yet.
    pub fn new(mem: PhysMem, pool: Pool, size: u64) -> Blobs {
        Blobs {
            mem,
            pool,
            size,
            maps: BTreeMap::new(),
            base: None,
        }
    }

    fn place(&self, base: u64, offset: u64, m: &Mapping) -> bool {
        self.mem.place(Region {
            guest: base + offset,
            len: m.len,
            offset: m.store,
        })
    }

    /// Map `resource`'s `len` bytes, at `addr` of the guest's memory, at `offset` of the region. False: it does not fit
    /// the region, overlaps a blob mapped there, or is not in the pool.
    pub fn map(&mut self, offset: u64, len: u64, resource: u32, addr: u64) -> bool {
        let fits = len > 0
            && len.is_multiple_of(4096)
            && offset.is_multiple_of(4096)
            && offset.checked_add(len).is_some_and(|end| end <= self.size);
        let in_pool = addr >= self.pool.at
            && addr
                .checked_add(len)
                .is_some_and(|end| end <= self.pool.at + self.pool.size);
        let before = self.maps.range(..offset + len.max(1)).next_back();
        let overlaps = before.is_some_and(|(&at, m)| at + m.len > offset);
        if !fits || !in_pool || overlaps {
            return false;
        }
        let mut m = Mapping {
            len,
            resource,
            store: self.pool.offset + (addr - self.pool.at),
            placed: false,
        };
        if let Some(base) = self.base {
            if !self.place(base, offset, &m) {
                return false;
            }
            m.placed = true;
        }
        self.maps.insert(offset, m);
        true
    }

    /// Take a mapping out of the guest's address space, if it is placed there.
    fn unplace(mem: &PhysMem, base: Option<u64>, at: u64, m: &mut Mapping) {
        if let Some(base) = base
            && m.placed
        {
            mem.remove(base + at);
        }
        m.placed = false;
    }

    /// Unmap `resource`, wherever it is mapped.
    pub fn unmap(&mut self, resource: u32) {
        let gone: Vec<u64> = self
            .maps
            .iter()
            .filter(|(_, m)| m.resource == resource)
            .map(|(&at, _)| at)
            .collect();
        for at in gone {
            if let Some(mut m) = self.maps.remove(&at) {
                Self::unplace(&self.mem, self.base, at, &mut m);
            }
        }
    }

    /// `resource` is mapped somewhere.
    pub fn mapped(&self, resource: u32) -> bool {
        self.maps.values().any(|m| m.resource == resource)
    }

    pub fn clear(&mut self) {
        for (&at, m) in self.maps.iter_mut() {
            Self::unplace(&self.mem, self.base, at, m);
        }
        self.maps.clear();
    }

    /// The region is now at `base` of the guest's physical address space (None: not decoded): the mapped blobs go
    /// there.
    pub fn moved(&mut self, base: Option<u64>) {
        if base == self.base {
            return;
        }
        for (&at, m) in self.maps.iter_mut() {
            Self::unplace(&self.mem, self.base, at, m);
        }
        self.base = base;
        if let Some(new) = base {
            // (one that cannot be placed there, over something else of the guest's, stays unreachable until the
            // region moves again)
            let mem = &self.mem;
            for (&at, m) in self.maps.iter_mut() {
                m.placed = mem.place(Region {
                    guest: new + at,
                    len: m.len,
                    offset: m.store,
                });
            }
        }
    }
}
