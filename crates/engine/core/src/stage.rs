//! The frame of the stage that runs code not translated (yet), for every instruction set. The stage goes from block
//! to block without the dispatcher: it finds the page of the code (through a few pages remembered, if the instruction
//! set keeps them), the block there (by the instruction set's table, trusted while its bytes are what they were),
//! reports the first and every sixteenth arrival at a block (so that a function entered often gets translated), and
//! stops at an entry of translated code, after `MOST` instructions, or when attention is asked for. What a block is
//! and how it runs is the instruction set's ([`Stage`]).

use std::sync::atomic::Ordering;

use crate::dispatch::{Arch, Key, Machine, TranslatingVcpu};

/// The most instructions the stage runs before the dispatcher looks again (the interrupts are looked at then).
pub const MOST: u32 = 256;
/// Pages of code remembered.
pub const PAGES: usize = 64;

/// Where a page of code is: its virtual page and the level code runs at there, its physical page, and where it is in
/// the store.
#[derive(Clone, Copy, Debug)]
pub struct CodePage {
    /// `u64::MAX`: not known
    pub va: u64,
    pub level: u8,
    pub pa: u64,
    pub store: u64,
}

impl CodePage {
    pub const NONE: CodePage = CodePage {
        va: u64::MAX,
        level: 0,
        pa: 0,
        store: 0,
    };
}

/// A few pages of code, by virtual page (forgotten whenever the translations may have changed).
pub struct Pages(Box<[CodePage; PAGES]>);

impl Default for Pages {
    fn default() -> Pages {
        Pages(Box::new([CodePage::NONE; PAGES]))
    }
}

impl Pages {
    pub fn forget(&mut self) {
        for p in self.0.iter_mut() {
            p.va = u64::MAX;
        }
    }
}

/// What the frame keeps of each block.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    /// the count of changes to the entries of translated units at which the block's address was last seen not to be
    /// one of them
    pub checked: u32,
    /// arrivals at the block from inside the stage
    pub arrivals: u32,
}

/// How far the stage has come: the instructions run, whether the last was a call, whether it transferred control
/// (the program counter is then the target of something).
#[derive(Clone, Copy, Debug, Default)]
pub struct Progress {
    pub n: u32,
    pub call: bool,
    pub arrived: bool,
}

impl Progress {
    /// The stage went straight on to where it stops (the program counter is the target of nothing).
    pub fn straight(&self) -> bool {
        self.n > 0 && !self.arrived
    }
}

/// An instruction set's stage: its blocks and how they run.
pub trait Stage: Arch {
    /// what the last step said when it stopped the stage (the dispatcher acts on it)
    type Step;
    /// the bytes from its start an instruction of a block may take, which must be in the page
    const ROOM: u64;

    /// The program counter and the level code runs at, if the stage may run code now; if not, whether the stage
    /// reports that it went straight on (false: the program counter may be the target of something).
    fn stage_at(v: &TranslatingVcpu<Self>) -> Result<(u64, u8), bool>;
    /// Each turn of the stage, before the program counter is looked at.
    fn stage_turn(_v: &mut TranslatingVcpu<Self>) {}
    /// The stage stops for the dispatcher to look again (after `MOST` instructions, or for attention).
    fn stage_yield(_v: &mut TranslatingVcpu<Self>) {}
    /// The pages of code the instruction set remembers (None: the page is found each time).
    fn pages(_v: &mut TranslatingVcpu<Self>) -> Option<&mut Pages> {
        None
    }
    /// The physical page code at `va` is fetched from at `level`.
    fn code_page(v: &mut TranslatingVcpu<Self>, va: u64, level: u8) -> Option<u64>;
    /// The page code runs from now.
    fn on_page(_v: &mut TranslatingVcpu<Self>, _page: CodePage) {}
    /// The block at physical `pa` (virtual `va`, at `level`; its bytes at `at` in the store), found valid or made: its
    /// slot. None: there is no instruction to make one of.
    fn block(v: &mut TranslatingVcpu<Self>, pa: u64, va: u64, level: u8, at: u64) -> Option<usize>;
    fn seen(v: &mut TranslatingVcpu<Self>, slot: usize) -> &mut Seen;
    /// Run the block in `slot`, from the page `page`, counting into `p`. Some: the stage stops (whether the program
    /// counter is the target of nothing, and what the last step said, if it stopped the stage).
    fn run_block(
        v: &mut TranslatingVcpu<Self>,
        machine: &mut Machine<'_, Self>,
        slot: usize,
        page: CodePage,
        p: &mut Progress,
    ) -> Option<(bool, Option<Self::Step>)>;
}

/// Run code that is not translated, from the program counter on (`fresh`: it is known to be no entry of translated
/// code): the instructions run, whether the last was a call, whether it went straight on (the program counter is the
/// target of nothing), and what the last step said if it stopped the stage.
pub fn run<A: Stage>(
    v: &mut TranslatingVcpu<A>,
    machine: &mut Machine<'_, A>,
    mut fresh: bool,
) -> (u32, bool, bool, Option<A::Step>) {
    let mut p = Progress::default();
    loop {
        let (va, level) = match A::stage_at(v) {
            Ok(at) => at,
            Err(straight) => return (p.n, p.call, straight && p.straight(), None),
        };
        if p.n >= MOST || v.attention().load(Ordering::Relaxed) != 0 {
            A::stage_yield(v);
            return (p.n, p.call, p.straight(), None);
        }
        A::stage_turn(v);
        let page_va = va & !0xfff;
        let known = A::pages(v).and_then(|pages| {
            let pg = pages.0[(va >> 12) as usize & (PAGES - 1)];
            (pg.va == page_va && pg.level == level).then_some(pg)
        });
        let pg = match known {
            Some(pg) => pg,
            None => {
                let Some(pa) = A::code_page(v, va, level) else {
                    return (p.n, p.call, p.straight(), None);
                };
                let Some(store) = v.rt.mem.locate(pa, 4096) else {
                    return (p.n, p.call, p.straight(), None);
                };
                let pg = CodePage {
                    va: page_va,
                    level,
                    pa,
                    store,
                };
                if let Some(pages) = A::pages(v) {
                    pages.0[(va >> 12) as usize & (PAGES - 1)] = pg;
                }
                pg
            }
        };
        A::on_page(v, pg);
        let o = va & 0xfff;
        if o > 4096 - A::ROOM {
            // (the bytes may run into the next page: the general way)
            return (p.n, p.call, p.straight(), None);
        }
        let pa = pg.pa | o;
        // (code runs from here: a translation takes it in, `dispatch::Ran`)
        v.mark_ran(pa);
        // (the page is RAM, and a block lies inside its page)
        let Some(slot) = A::block(v, pa, va, level, pg.store + o) else {
            return (p.n, p.call, p.straight(), None);
        };
        let xl = v.xl_count;
        if p.arrived {
            // An arrival from inside the stage goes on without the dispatcher only at an address that is not an entry
            // of a translated unit (looked up once per change of the entries); the first and every sixteenth are
            // reported, so that the dispatcher's count of arrivals goes on (and it learns the targets of calls from
            // the first).
            if A::seen(v, slot).checked != xl {
                if v.entry_of.contains_key(&Key { pa, cpl: level }) {
                    return (p.n, p.call, false, None);
                }
                A::seen(v, slot).checked = xl;
            }
            let b = A::seen(v, slot);
            let first = b.arrivals == 0;
            b.arrivals = b.arrivals.wrapping_add(1);
            if first || b.arrivals & 15 == 0 {
                v.heat_weight = if first { 1 } else { 16 };
                return (p.n, p.call, false, None);
            }
        } else if fresh {
            A::seen(v, slot).checked = xl;
        }
        fresh = false;
        if let Some((straight, step)) = A::run_block(v, machine, slot, pg, &mut p) {
            return (p.n, p.call, straight, step);
        }
    }
}
