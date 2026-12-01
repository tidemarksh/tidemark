//! Where an operating system outside the processor keeps a program's registers, which it gives once, when the vCPU
//! is made (`tm_vcpu_make_user`): for each register of the instruction set's list (`user::reg`), its place in one of
//! the two blocks of the guest's memory a run is given. A run reads the registers there at its start and writes them
//! there at its end; the FPU's only when asked.

#[cfg(feature = "aarch64")]
use tm_cpu_aarch64::user;
#[cfg(feature = "riscv64")]
use tm_cpu_riscv64::user;
#[cfg(feature = "x86_64")]
use tm_cpu_x86_64::user;
use tm_memory::guest;

/// A place in the second block: this bit, and the offset there. (Without it, the offset in the first.)
pub(crate) const SECOND: u32 = 1 << 31;

pub(crate) struct Places {
    at: Vec<u32>,
    /// each register's but the FPU's: where it is in `bytes`, and its size (2, 4 or 8)
    slots: Vec<(usize, u32)>,
    /// the bytes of each block that hold the registers but the FPU's (from, to: empty if none)
    span: [(u32, u32); 2],
    /// those bytes, the first block's then the second's, from a run's start to its end
    bytes: Vec<u8>,
}

fn split(place: u32) -> (usize, u32) {
    if place & SECOND != 0 {
        (1, place & !SECOND)
    } else {
        (0, place)
    }
}

impl Places {
    pub(crate) fn new(at: Vec<u32>) -> Places {
        let mut span = [(u32::MAX, 0u32); 2];
        for (r, &place) in at.iter().enumerate().take(user::reg::FPU) {
            let (b, off) = split(place);
            span[b] = (span[b].0.min(off), span[b].1.max(off + user::SIZES[r]));
        }
        for s in &mut span {
            if s.0 > s.1 {
                *s = (0, 0);
            }
        }
        let first = (span[0].1 - span[0].0) as usize;
        let len = first + (span[1].1 - span[1].0) as usize;
        let slots: Vec<(usize, u32)> = (0..user::reg::FPU)
            .map(|r| {
                let (b, off) = split(at[r]);
                let i = (off - span[b].0) as usize + if b == 1 { first } else { 0 };
                assert!(
                    i + user::SIZES[r] as usize <= len,
                    "a register's place is inside its span"
                );
                (i, user::SIZES[r])
            })
            .collect();
        Places {
            at,
            slots,
            span,
            bytes: vec![0u8; len],
        }
    }

    /// The registers' bytes but the FPU's, from the blocks at `blocks`.
    pub(crate) fn read(&mut self, blocks: [u64; 2]) {
        let first = (self.span[0].1 - self.span[0].0) as usize;
        let (a, b) = self.bytes.split_at_mut(first);
        guest::tm_guest_copy_out(a.as_mut_ptr(), blocks[0] + self.span[0].0 as u64, a.len());
        guest::tm_guest_copy_out(b.as_mut_ptr(), blocks[1] + self.span[1].0 as u64, b.len());
    }

    /// And back (the bytes between the registers keep what they had).
    pub(crate) fn write(&self, blocks: [u64; 2]) {
        let first = (self.span[0].1 - self.span[0].0) as usize;
        let (a, b) = self.bytes.split_at(first);
        guest::tm_guest_copy_in(blocks[0] + self.span[0].0 as u64, a.as_ptr(), a.len());
        guest::tm_guest_copy_in(blocks[1] + self.span[1].0 as u64, b.as_ptr(), b.len());
    }

    // (2026-11-29) A register is read and written with one load or store of its size: through the table with a
    // copy of a length known only at run time (memory.copy) and the slices' checks, a system call's crossing took
    // about 270 ns more than with the blocks' fixed layout. The slots are checked once, in `new`.

    /// Register `r`'s value, from what `read` took (little-endian, its size's bytes).
    #[inline]
    pub(crate) fn get(&self, r: usize) -> u64 {
        assert!(r < user::reg::FPU);
        // SAFETY: there is a slot for each register but the FPU's, and `new` checked that it is inside `bytes`
        unsafe {
            let (i, n) = *self.slots.get_unchecked(r);
            let p = self.bytes.as_ptr().add(i);
            match n {
                8 => p.cast::<u64>().read_unaligned(),
                4 => p.cast::<u32>().read_unaligned() as u64,
                _ => p.cast::<u16>().read_unaligned() as u64,
            }
        }
    }

    /// Register `r`'s value, for `write` to give.
    #[inline]
    pub(crate) fn put(&mut self, r: usize, v: u64) {
        assert!(r < user::reg::FPU);
        // SAFETY: there is a slot for each register but the FPU's, and `new` checked that it is inside `bytes`
        unsafe {
            let (i, n) = *self.slots.get_unchecked(r);
            let p = self.bytes.as_mut_ptr().add(i);
            match n {
                8 => p.cast::<u64>().write_unaligned(v),
                4 => p.cast::<u32>().write_unaligned(v as u32),
                _ => p.cast::<u16>().write_unaligned(v as u16),
            }
        }
    }

    /// The FPU's registers' bytes, in their order, from the blocks.
    pub(crate) fn read_fpu(&self, blocks: [u64; 2]) -> Vec<u8> {
        let mut out = Vec::new();
        for r in user::reg::FPU..user::reg::COUNT {
            let (b, off) = split(self.at[r]);
            let n = user::SIZES[r] as usize;
            let at = out.len();
            out.resize(at + n, 0);
            guest::tm_guest_copy_out(out[at..].as_mut_ptr(), blocks[b] + off as u64, n);
        }
        out
    }

    /// The FPU's registers' bytes (in their order) into the blocks.
    pub(crate) fn write_fpu(&self, blocks: [u64; 2], bytes: &[u8]) {
        let mut at = 0;
        for r in user::reg::FPU..user::reg::COUNT {
            let (b, off) = split(self.at[r]);
            let n = user::SIZES[r] as usize;
            guest::tm_guest_copy_in(blocks[b] + off as u64, bytes[at..].as_ptr(), n);
            at += n;
        }
    }

    /// The FPU's registers' bytes: their sizes' sum.
    pub(crate) fn fpu_bytes() -> usize {
        user::SIZES[user::reg::FPU..].iter().sum::<u32>() as usize
    }
}
