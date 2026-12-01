//! RISC-V's stage, on the shared frame ([`tm_engine::stage`]): a block (the instructions from an address up to the
//! first that may branch, or to the end of its page) is fetched once and kept, with its bytes, by physical address and
//! level; it is run again if the bytes are still those in memory. Its instructions are run one after another while
//! each goes on to the next: the common ones by their forms decoded with the block (`fast`), with their loads and
//! stores through the inline table of translations; the others by the reference.

use std::sync::atomic::Ordering;

use tm_engine::dispatch::TranslatingVcpu;
use tm_engine::layout::ctx;
use tm_engine::stage::{CodePage, Progress, Seen, Stage};
use tm_engine_api::Exit;

use super::rv::{Rv, is_call, may_branch};
use crate::Platform;
use crate::arch::{Activity, level};
use crate::step::{Step, execute};

/// The most instructions in a block.
const BLOCK_MOST: usize = 64;
/// Blocks kept (a table by address).
const BLOCKS: usize = 1 << 14;

/// A block: the instructions at physical address `pa`, run at level `level`.
#[derive(Clone, Default)]
struct Block {
    pa: u64,
    level: u8,
    /// the instructions' bytes, as fetched, and their forms (each with its length)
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

fn slot(pa: u64, l: u8) -> usize {
    ((pa >> 1) as usize ^ (l as usize) << 12) & (BLOCKS - 1)
}

/// The instruction at the start of `bytes` (2 or 4 of them), as fetched.
fn word(bytes: &[u8]) -> u32 {
    let lo = u16::from_le_bytes([bytes[0], bytes[1]]) as u32;
    if crate::rvc::length(lo as u16) == 2 {
        lo
    } else {
        lo | (u16::from_le_bytes([bytes[2], bytes[3]]) as u32) << 16
    }
}

impl Stage for Rv {
    type Step = Exit;
    /// (a 4-byte instruction may start 4 bytes before the page's end at the latest)
    const ROOM: u64 = 4;

    fn stage_at(v: &TranslatingVcpu<Rv>) -> Result<(u64, u8), bool> {
        if v.rt.st.activity != Activity::Running {
            return Err(true);
        }
        Ok((v.rt.st.pc, v.rt.st.level))
    }
    /// (the interrupts are looked at before the dispatcher's next turn)
    fn stage_yield(v: &mut TranslatingVcpu<Rv>) {
        v.own.look = true;
    }
    /// (a remote fence another processor made is seen before this one's next block)
    fn stage_turn(v: &mut TranslatingVcpu<Rv>) {
        if v.tlbi_catch_up() {
            super::rv::forget(v);
        }
    }
    fn pages(v: &mut TranslatingVcpu<Rv>) -> Option<&mut tm_engine::stage::Pages> {
        Some(&mut v.own.pages)
    }
    /// (the dispatcher's `key_at` takes the page the stage is running code from)
    fn on_page(v: &mut TranslatingVcpu<Rv>, page: CodePage) {
        v.own.page = page;
    }
    fn code_page(v: &mut TranslatingVcpu<Rv>, pc: u64, _l: u8) -> Option<u64> {
        if pc & 1 != 0 {
            return None;
        }
        let rt = &mut *v.rt;
        let pa = rt.ref_tlb.fetch_pa(&rt.st, &rt.core.mem, pc).ok()?;
        Some(pa & !0xfff)
    }
    fn block(v: &mut TranslatingVcpu<Rv>, pa: u64, _pc: u64, l: u8, at: u64) -> Option<usize> {
        let k = slot(pa, l);
        let b = &v.own.blocks.table[k];
        let valid = b.pa == pa && b.level == l && v.rt.core.mem.store_matches(at, &b.raw);
        if !valid {
            // the block, from memory: whole instructions inside the page
            let room = (4096 - (pa & 0xfff)) as usize;
            let mut bytes = vec![0u8; room.min(4 * BLOCK_MOST)];
            v.rt.core.mem.read_store(at, &mut bytes);
            let (mut end, mut ops) = (0, Vec::new());
            while end + 2 <= bytes.len() && ops.len() < BLOCK_MOST {
                let len =
                    crate::rvc::length(u16::from_le_bytes([bytes[end], bytes[end + 1]])) as usize;
                if end + len > bytes.len() {
                    break;
                }
                let w = word(&bytes[end..]);
                ops.push(super::fast::decode(w));
                end += len;
                if may_branch(w) || w == 0 {
                    break;
                }
            }
            if ops.is_empty() {
                return None;
            }
            bytes.truncate(end);
            v.own.blocks.table[k] = Block {
                pa,
                level: l,
                raw: bytes,
                ops,
                seen: Seen {
                    checked: u32::MAX,
                    arrivals: 0,
                },
            };
        }
        Some(k)
    }
    fn seen(v: &mut TranslatingVcpu<Rv>, slot: usize) -> &mut Seen {
        &mut v.own.blocks.table[slot].seen
    }
    /// The block's instructions, while each goes on to the next.
    #[inline(never)]
    fn run_block(
        v: &mut TranslatingVcpu<Rv>,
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
            tlb: v.rt.core.tlb_entry(v.rt.st.level == level::U, 0),
            mem: &v.rt.core.mem as *const tm_engine_api::PhysMem,
            store_at: v.rt.core.mem.store_at(),
        };
        let ((ran, step, last, went), _) = v.rt.with_memory(machine, |m, st| {
            let mut ran = 0u32;
            let mut last = 0u32;
            let mut at = 0usize;
            let mut step = Step::Done;
            for op in &ops {
                let w = word(&raw[at..]);
                let len = op.len as u64;
                let next = st.pc.wrapping_add(len);
                step = if op.k != super::fast::K::Ref
                    && super::fast::run(op, st, &mut inline) == super::fast::Out::Done
                {
                    Step::Done
                } else {
                    execute(st, m, w, len as u32, &mut fx)
                };
                ran += 1;
                at += len as usize;
                last = w;
                // SAFETY: the word is in the linear memory, which outlives every vCPU
                let asked = unsafe { &*attention }.load(Ordering::Relaxed) != 0;
                if !matches!(step, Step::Done) || !fx.is_empty() || st.pc != next || asked {
                    break;
                }
            }
            (ran, step, last, at)
        });
        v.own.blocks.table[k].raw = raw;
        v.own.blocks.table[k].ops = ops;
        p.n += ran;
        v.stats.interpreted += ran as u64;
        let taken = v.rt.st.pc != pc.wrapping_add(went as u64);
        p.call = taken && is_call(last);
        p.arrived = taken && may_branch(last);
        let had_effects = !fx.is_empty();
        if had_effects {
            super::rv::apply(v, &fx);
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
        if tag != va.wrapping_add(size as u64 - 1) & !0xfff || va & !0xfff != tag {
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
    v: &mut TranslatingVcpu<Rv>,
    machine: &mut (dyn Platform + '_),
    fresh: bool,
) -> (u32, bool, bool, Result<(), Exit>) {
    let (n, call, straight, stop) = tm_engine::stage::run(v, machine, fresh);
    (n, call, straight, stop.map_or(Ok(()), Err))
}
