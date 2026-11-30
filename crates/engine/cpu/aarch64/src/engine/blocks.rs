//! AArch64's stage, on the shared frame ([`tm_engine::stage`]): a block (the instructions from an address up to the
//! first that may branch, or to the end of its page) is fetched once and kept, with its words, by physical address and
//! exception level; it is run again if the words are still those in memory. Its instructions are run one after
//! another while each goes on to the next: the common ones by their forms decoded with the block (`fast`, as x86-64's
//! stage does), with their loads and stores through the inline table of translations; the others by the reference.

use std::sync::atomic::Ordering;

use tm_engine::dispatch::TranslatingVcpu;
use tm_engine::layout::ctx;
use tm_engine::stage::{CodePage, Progress, Seen, Stage};
use tm_engine_api::Exit;

use super::arm::Arm;
use crate::Platform;
use crate::arch::Activity;
use crate::step::{Step, execute};

/// The most instructions in a block.
const BLOCK_MOST: usize = 64;
/// Blocks kept (a table by address).
const BLOCKS: usize = 1 << 14;

/// A block: the instructions at physical address `pa`, run at exception level `el`.
#[derive(Clone, Default)]
struct Block {
    pa: u64,
    el: u8,
    /// the instructions' bytes, as fetched, and their forms
    raw: Vec<u8>,
    ops: Vec<super::fast::Op>,
    /// what the stage's frame keeps of it
    seen: Seen,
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

impl Stage for Arm {
    type Step = Exit;
    const ROOM: u64 = 4;

    fn stage_at(v: &TranslatingVcpu<Arm>) -> Result<(u64, u8), bool> {
        if v.rt.st.activity != Activity::Running {
            return Err(true);
        }
        Ok((v.rt.st.pc, v.rt.st.pstate.el))
    }
    /// (the interrupts are looked at before the dispatcher's next turn)
    fn stage_yield(v: &mut TranslatingVcpu<Arm>) {
        v.own.look = true;
    }
    /// (an invalidation another processor ran is seen before this one's next block)
    fn stage_turn(v: &mut TranslatingVcpu<Arm>) {
        if v.tlbi_catch_up() {
            super::arm::forget(v);
        }
    }
    fn pages(v: &mut TranslatingVcpu<Arm>) -> Option<&mut tm_engine::stage::Pages> {
        Some(&mut v.own.pages)
    }
    /// (the dispatcher's `key_at` takes the page the stage is running code from)
    fn on_page(v: &mut TranslatingVcpu<Arm>, page: CodePage) {
        v.own.page = page;
    }
    fn code_page(v: &mut TranslatingVcpu<Arm>, pc: u64, _el: u8) -> Option<u64> {
        if pc & 3 != 0 {
            return None;
        }
        let rt = &mut *v.rt;
        let pa = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, pc).ok()?;
        Some(pa & !0xfff)
    }
    fn block(v: &mut TranslatingVcpu<Arm>, pa: u64, _pc: u64, el: u8, at: u64) -> Option<usize> {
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
            let ops = raw
                .chunks_exact(4)
                .map(|c| super::fast::decode(u32::from_le_bytes(c.try_into().unwrap())))
                .collect();
            v.own.blocks.table[k] = Block {
                pa,
                el,
                raw,
                ops,
                seen: Seen {
                    checked: u32::MAX,
                    arrivals: 0,
                },
            };
        }
        Some(k)
    }
    fn seen(v: &mut TranslatingVcpu<Arm>, slot: usize) -> &mut Seen {
        &mut v.own.blocks.table[slot].seen
    }
    /// The block's instructions, while each goes on to the next.
    #[inline(never)]
    fn run_block(
        v: &mut TranslatingVcpu<Arm>,
        machine: &mut (dyn Platform + '_),
        k: usize,
        _page: CodePage,
        p: &mut Progress,
    ) -> Option<(bool, Option<Exit>)> {
        let pc = v.rt.st.pc;
        let raw = std::mem::take(&mut v.own.blocks.table[k].raw);
        let ops = std::mem::take(&mut v.own.blocks.table[k].ops);
        let mut fx = std::mem::take(&mut v.rt.fx);
        let attention = v.rt.ctx32(ctx::ATTN) as *const std::sync::atomic::AtomicU32;
        // (the inline table of translations of the level's accesses, as translated code has it)
        let mut inline = Inline {
            tlb: v.rt.core.tlb_entry(v.rt.st.pstate.el == 0, 0),
            mem: &v.rt.core.mem as *const tm_engine_api::PhysMem,
            store_at: v.rt.core.mem.store_at(),
        };
        let ((ran, step, last), _) = v.rt.with_memory(machine, |m, st| {
            let mut ran = 0u32;
            let mut last = 0u32;
            let mut step = Step::Done;
            for (c, op) in raw.chunks_exact(4).zip(&ops) {
                let w = u32::from_le_bytes(c.try_into().unwrap());
                let next = st.pc.wrapping_add(4);
                step = if op.k != super::fast::K::Ref
                    && super::fast::run(op, st, &mut inline) == super::fast::Out::Done
                {
                    Step::Done
                } else {
                    execute(st, m, w, &mut fx)
                };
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
        v.own.blocks.table[k].ops = ops;
        p.n += ran;
        v.stats.interpreted += ran as u64;
        let taken = v.rt.st.pc != pc.wrapping_add(4 * ran as u64);
        p.call = taken && is_call(last);
        p.arrived = taken && ends_block(last);
        let had_effects = !fx.is_empty();
        if had_effects {
            super::arm::apply(v, &fx);
            fx.clear();
        }
        v.rt.fx = fx;
        match step {
            Step::Done => {}
            Step::User(e) => return Some((false, Some(crate::user::stop(&e)))),
            Step::Waiting | Step::Off => return Some((false, Some(Exit::Halted))),
            Step::Unsupported(what) => {
                return Some((
                    false,
                    Some(Exit::Unsupported {
                        pc: v.rt.st.pc,
                        what,
                    }),
                ));
            }
        }
        if had_effects || v.rt.st.activity != Activity::Running {
            return Some((p.straight(), None));
        }
        None
    }
}

/// The guest's memory as the stage's forms reach it: through the inline table of translations (an entry says the
/// page may be read or written directly, and where it is; the last byte's page must be the entry's, so an access
/// that crosses a page is the reference's).
struct Inline {
    tlb: *mut tm_engine::layout::TlbEntry,
    mem: *const tm_engine_api::PhysMem,
    store_at: u64,
}

impl super::fast::Mem for Inline {
    fn place(&mut self, va: u64, size: u32, write: bool) -> Option<u64> {
        let k = (va >> 12) as usize & (tm_engine::layout::TLB_SIZE - 1);
        // SAFETY: the table is the vCPU's, in the linear memory, of `TLB_SIZE` entries
        let e = unsafe { &*self.tlb.add(k) };
        let tag = if write { e.write } else { e.read };
        if tag != va.wrapping_add(size as u64 - 1) & !0xfff {
            return None;
        }
        Some(va.wrapping_add(e.delta).wrapping_sub(self.store_at))
    }
    fn load(&mut self, at: u64, size: u32) -> u64 {
        // SAFETY: the vCPU's memory outlives the run of a block
        unsafe { &*self.mem }.load_store(at, size)
    }
    fn store(&mut self, at: u64, size: u32, v: u64) {
        // SAFETY: as in `load`
        unsafe { &*self.mem }.put_store(at, size, v)
    }
}

/// Run code that is not translated, from the PC on (`fresh`: the PC is known to be no entry of translated code):
/// the instructions run, whether the last was a call, whether it went straight on (the PC is the target of nothing),
/// and how it ended.
pub fn run(
    v: &mut TranslatingVcpu<Arm>,
    machine: &mut (dyn Platform + '_),
    fresh: bool,
) -> (u32, bool, bool, Result<(), Exit>) {
    let (n, call, straight, stop) = tm_engine::stage::run(v, machine, fresh);
    (n, call, straight, stop.map_or(Ok(()), Err))
}
