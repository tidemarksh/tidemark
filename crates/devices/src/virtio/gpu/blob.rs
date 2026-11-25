//! The host visible region (virtio 1.2, 5.7.2: shared memory region 1, `VIRTIO_GPU_SHM_ID_HOST_VISIBLE`), BAR 2: the
//! blobs the guest mapped into it with `RESOURCE_MAP_BLOB`, each at the offset the guest chose, are the Vulkan
//! renderer's memory where the renderer keeps them. A read or write of the region is one of a blob's: it goes to the
//! renderer's memory, through [`RendererMemory`] (the region is device memory to the guest's processors: each access
//! comes here, at most 8 bytes, aligned). Where no blob is mapped, a read gives 0 and a write is dropped.

use std::collections::BTreeMap;
use std::sync::Arc;

use super::link::RendererMemory;

/// A blob mapped into the region.
struct Mapping {
    len: u64,
    resource: u32,
    /// where the blob is in the renderer's memory
    addr: u32,
}

pub struct Window {
    memory: Arc<dyn RendererMemory>,
    /// the region's size
    size: u64,
    /// by offset
    maps: BTreeMap<u64, Mapping>,
}

impl Window {
    pub fn new(memory: Arc<dyn RendererMemory>, size: u64) -> Window {
        Window {
            memory,
            size,
            maps: BTreeMap::new(),
        }
    }

    /// Map `resource`'s `len` bytes, at `addr` of the renderer's memory, at `offset` of the region. False: it does not
    /// fit, or overlaps a blob mapped there.
    pub fn map(&mut self, offset: u64, len: u64, resource: u32, addr: u32) -> bool {
        let fits = len > 0
            && offset.checked_add(len).is_some_and(|end| end <= self.size)
            && addr as u64 + len <= 1 << 32;
        let before = self.maps.range(..offset + len.max(1)).next_back();
        let overlaps = before.is_some_and(|(&at, m)| at + m.len > offset);
        if !fits || overlaps {
            return false;
        }
        self.maps.insert(
            offset,
            Mapping {
                len,
                resource,
                addr,
            },
        );
        true
    }

    /// Unmap `resource`, wherever it is mapped.
    pub fn unmap(&mut self, resource: u32) {
        self.maps.retain(|_, m| m.resource != resource);
    }

    /// `resource` is mapped somewhere.
    pub fn mapped(&self, resource: u32) -> bool {
        self.maps.values().any(|m| m.resource == resource)
    }

    pub fn clear(&mut self) {
        self.maps.clear();
    }

    /// Where offset `off` of the region is in the renderer's memory, for `size` bytes.
    fn place(&self, off: u64, size: u32) -> Option<u32> {
        let (&at, m) = self.maps.range(..=off).next_back()?;
        (off + size as u64 <= at + m.len).then(|| m.addr + (off - at) as u32)
    }

    pub fn read(&self, off: u64, size: u32) -> u64 {
        let Some(addr) = self.place(off, size) else {
            return 0;
        };
        let mut b = [0u8; 8];
        self.memory.read(addr, &mut b[..size as usize]);
        u64::from_le_bytes(b)
    }

    pub fn write(&self, off: u64, size: u32, v: u64) {
        if let Some(addr) = self.place(off, size) {
            self.memory.write(addr, &v.to_le_bytes()[..size as usize]);
        }
    }
}
