//! The translations an instruction set's reference remembers per page, for any instruction set: a direct-mapped
//! table by kind of access and page, forgotten all at once by a new generation (not a pass over the entries). The
//! instruction set numbers the kinds and walks its page tables on a miss.

use tm_engine_api::PhysMem;

/// (small enough to stay in the host's L2 cache: a larger one was slower)
const ENTRIES: usize = 512;

/// A place that is not in the backing store (not RAM).
pub const NOT_RAM: u64 = u64::MAX;

#[derive(Clone, Copy)]
struct Entry {
    /// the virtual page + 1 (0: empty)
    tag: u64,
    /// the table's generation when it was made: older ones are forgotten
    generation: u64,
    pa_page: u64,
    device: bool,
    /// where the page is in the backing store (`NOT_RAM`: not RAM)
    ram: u64,
    size: u64,
    global: bool,
}

const EMPTY: Entry = Entry {
    tag: 0,
    generation: 0,
    pa_page: 0,
    device: false,
    ram: NOT_RAM,
    size: 4096,
    global: false,
};

/// A translated address: physical, whether device memory, and the byte's place in the backing store; the bytes
/// the mapping maps, and whether it stays when the address space changes.
#[derive(Clone, Copy)]
pub struct Hit {
    pub pa: u64,
    pub device: bool,
    pub ram: u64,
    pub size: u64,
    pub global: bool,
}

/// What a walk found: the physical address, whether device memory, the bytes the mapping maps, whether global.
#[derive(Clone, Copy)]
pub struct Walked {
    pub pa: u64,
    pub device: bool,
    pub size: u64,
    pub global: bool,
}

pub struct Table {
    entries: Vec<Entry>,
    /// forgetting every entry is a new generation
    generation: u64,
}

impl Table {
    /// A table for `kinds` kinds of access.
    pub fn new(kinds: usize) -> Table {
        Table {
            entries: vec![EMPTY; ENTRIES * kinds],
            generation: 1,
        }
    }

    pub fn flush(&mut self) {
        self.generation += 1;
    }

    /// The generation the entries made now belong to (what is kept beside the table holds while it is the same).
    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// The translation of `va` for an access of this kind, remembered, or walked.
    #[inline]
    pub fn lookup<E>(
        &mut self,
        kind: usize,
        va: u64,
        mem: &PhysMem,
        walk: impl FnOnce() -> Result<Walked, E>,
    ) -> Result<Hit, E> {
        let i = kind * ENTRIES + ((va >> 12) as usize & (ENTRIES - 1));
        let e = self.entries[i];
        let page = va >> 12;
        let low = va & 0xfff;
        if e.tag == page + 1 && e.generation == self.generation {
            return Ok(Hit {
                pa: e.pa_page << 12 | low,
                device: e.device,
                ram: if e.ram == NOT_RAM {
                    NOT_RAM
                } else {
                    e.ram + low
                },
                size: e.size,
                global: e.global,
            });
        }
        let Walked {
            pa,
            device,
            size,
            global,
        } = walk()?;
        let pa_page = pa >> 12;
        let ram = mem.locate(pa_page << 12, 4096).unwrap_or(NOT_RAM);
        self.entries[i] = Entry {
            tag: page + 1,
            generation: self.generation,
            pa_page,
            device,
            ram,
            size,
            global,
        };
        Ok(Hit {
            pa,
            device,
            ram: if ram == NOT_RAM { NOT_RAM } else { ram + low },
            size,
            global,
        })
    }
}
