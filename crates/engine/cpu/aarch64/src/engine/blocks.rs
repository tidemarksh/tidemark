//! The interpreter of decoded blocks: code that is not translated (yet) runs block by block. A block (the instructions from an address up
//! to the first that may branch, or to the end of its page) is fetched once and kept, with its words, by physical
//! address and exception level; it is run again if the words are still those in memory. The stage goes from block
//! to block without the dispatcher, reporting the first and every sixteenth arrival at a block (so that a function
//! entered often gets translated), and stops at an entry of translated code.

use std::sync::atomic::Ordering;

use tm_engine::dispatch::{Key, TranslatingVcpu};
use tm_engine::layout::ctx;
use tm_engine_api::Exit;

use super::arm::Arm;
use crate::Platform;
use crate::arch::Activity;
use crate::step::{Step, execute};

/// The most instructions the stage runs before the dispatcher looks again (the interrupts are looked at then).
const MOST: u32 = 256;
/// The most instructions in a block.
const BLOCK_MOST: usize = 64;
/// Blocks kept (a table by address).
const BLOCKS: usize = 1 << 14;

/// A block: the instructions at physical address `pa`, run at exception level `el`.
#[derive(Clone, Default)]
struct Block {
    pa: u64,
    el: u8,
    /// the instructions' bytes, as fetched
    raw: Vec<u8>,
    /// the count of changes of the translated entries when this block was last found to be no entry
    checked: u32,
    /// arrivals at the block from the one before it
    arrivals: u32,
}

/// The blocks a vCPU keeps.
pub struct Blocks {
    table: Vec<Block>,
}

impl Default for Blocks {
    fn default() -> Blocks {
        Blocks {
            table: vec![
                Block {
                    pa: u64::MAX,
                    ..Block::default()
                };
                BLOCKS
            ],
        }
    }
}

fn slot(pa: u64, el: u8) -> usize {
    ((pa >> 2) as usize ^ (el as usize) << 12) & (BLOCKS - 1)
}

fn is_call(i: u32) -> bool {
    i & 0xfc00_0000 == 0x9400_0000 || i & 0xffff_fc1f == 0xd63f_0000
}

/// Whether the instruction ends a block: the group of branches, exception generation and system instructions, or
/// an undefined word.
fn ends_block(i: u32) -> bool {
    (i >> 26) & 0b111 == 0b101 || i == 0
}

/// Run code that is not translated, from the PC on (`fresh`: the PC is known to be no entry of translated code):
/// the instructions run, whether the last was a call, whether it went straight on (the PC is the target of nothing),
/// and how it ended.
pub fn run(
    v: &mut TranslatingVcpu<Arm>,
    machine: &mut (dyn Platform + '_),
    mut fresh: bool,
) -> (u32, bool, bool, Result<(), Exit>) {
    let mut n = 0u32;
    let mut call = false;
    let mut arrived = false;
    loop {
        if v.rt.st.activity != Activity::Running {
            return (n, call, n > 0 && !arrived, Ok(()));
        }
        if n >= MOST || v.attention().load(Ordering::Relaxed) != 0 {
            // (the interrupts are looked at before the dispatcher's next turn)
            v.own.look = true;
            return (n, call, n > 0 && !arrived, Ok(()));
        }
        // (an invalidation another processor ran is seen before this one's next block)
        if v.tlbi_catch_up() {
            v.rt.forget_walks();
        }
        let (pc, el) = (v.rt.st.pc, v.rt.st.pstate.el);
        if pc & 3 != 0 {
            return (n, call, n > 0 && !arrived, Ok(()));
        }
        let rt = &mut *v.rt;
        let Ok(pa) = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, pc) else {
            return (n, call, n > 0 && !arrived, Ok(()));
        };
        let Some(page) = rt.core.mem.locate(pa & !0xfff, 4096) else {
            return (n, call, n > 0 && !arrived, Ok(()));
        };
        let at = page + (pa & 0xfff);
        let k = slot(pa, el);
        let b = &v.own.blocks.table[k];
        let valid = b.pa == pa && b.el == el && v.rt.core.mem.store_matches(at, &b.raw);
        if !valid {
            // the block, from memory
            let room = ((4096 - (pa & 0xfff)) / 4) as usize;
            let mut raw = vec![0u8; 4 * room.min(BLOCK_MOST)];
            v.rt.core.mem.read_store(at, &mut raw);
            let end = raw
                .chunks_exact(4)
                .position(|c| ends_block(u32::from_le_bytes(c.try_into().unwrap())))
                .map_or(raw.len(), |j| 4 * (j + 1));
            raw.truncate(end);
            v.own.blocks.table[k] = Block {
                pa,
                el,
                raw,
                checked: u32::MAX,
                arrivals: 0,
            };
        }
        let xl = v.xl_count;
        if arrived {
            // An arrival from inside the stage goes on without the dispatcher only at an address that is not an
            // entry of a translated unit (looked up once per change of the entries); the first and every sixteenth
            // are reported, so that the dispatcher's count of arrivals goes on.
            if v.own.blocks.table[k].checked != xl {
                if v.entry_of.contains_key(&Key { pa, cpl: el }) {
                    return (n, call, false, Ok(()));
                }
                v.own.blocks.table[k].checked = xl;
            }
            let b = &mut v.own.blocks.table[k];
            let first = b.arrivals == 0;
            b.arrivals = b.arrivals.wrapping_add(1);
            if first || b.arrivals & 15 == 0 {
                v.heat_weight = if first { 1 } else { 16 };
                return (n, call, false, Ok(()));
            }
        } else if fresh {
            v.own.blocks.table[k].checked = xl;
        }
        fresh = false;
        // the block's instructions, while each goes on to the next
        let raw = std::mem::take(&mut v.own.blocks.table[k].raw);
        let mut fx = std::mem::take(&mut v.rt.fx);
        let attention = v.rt.ctx32(ctx::ATTN) as *const std::sync::atomic::AtomicU32;
        let ((ran, step, last), _) = v.rt.with_memory(machine, |m, st| {
            let mut ran = 0u32;
            let mut last = 0u32;
            let mut step = Step::Done;
            for c in raw.chunks_exact(4) {
                let w = u32::from_le_bytes(c.try_into().unwrap());
                let next = st.pc.wrapping_add(4);
                step = execute(st, m, w, &mut fx);
                ran += 1;
                last = w;
                // SAFETY: the word is in the linear memory, which outlives every vCPU
                let asked = unsafe { &*attention }.load(Ordering::Relaxed) != 0;
                if !matches!(step, Step::Done) || !fx.is_empty() || st.pc != next || asked {
                    break;
                }
            }
            (ran, step, last)
        });
        v.own.blocks.table[k].raw = raw;
        n += ran;
        v.stats.interpreted += ran as u64;
        let taken = v.rt.st.pc != pc.wrapping_add(4 * ran as u64);
        call = taken && is_call(last);
        arrived = taken && ends_block(last);
        let had_effects = !fx.is_empty();
        if had_effects {
            super::arm::apply(v, &fx);
            fx.clear();
        }
        v.rt.fx = fx;
        match step {
            Step::Done => {}
            Step::Waiting | Step::Off => return (n, call, false, Err(Exit::Halted)),
            Step::Unsupported(what) => {
                return (
                    n,
                    call,
                    false,
                    Err(Exit::Unsupported {
                        pc: v.rt.st.pc,
                        what,
                    }),
                );
            }
        }
        // (an operating system outside the processor: an exception taken to EL1 is its)
        if machine.user_only()
            && let Some(e) = crate::user::stop(&mut v.rt.st)
        {
            return (n, call, false, Err(e));
        }
        if had_effects || v.rt.st.activity != Activity::Running {
            return (n, call, n > 0 && !arrived, Ok(()));
        }
    }
}
