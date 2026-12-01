//! What every instruction set's emitter is made of: the function's code and branch hints, the open wasm blocks,
//! the temporaries, and the primitives written the same way whatever the instruction set (values on the stack,
//! temporaries, the context block, blocks, the TLB lookup). An instruction set's emitter holds a [`Base`] and adds
//! where its registers live and how one instruction becomes wasm.

use wasm_encoder::{BlockType, Encode, Instruction as W};

use crate::flow::{Frame, TB, TV};
use crate::wasm::{Sink, ga, ma};

/// The most bytes of code a unit's translation may come to (V8 compiles no function of more than 7,654,321 bytes;
/// a body of more than 7,000,000 is refused by the engine).
pub const OVER: usize = 7_500_000;

/// Where the instruction set put the locals the primitives use.
#[derive(Clone, Copy, Debug)]
pub struct Places {
    /// the i64 temporaries: the first, and how many
    pub t64: u32,
    pub n64: u32,
    /// the i32 temporaries
    pub t32: u32,
    pub n32: u32,
    /// the v128 temporaries
    pub tx: u32,
    pub nx: u32,
    /// the start of the vCPU's block in linear memory
    pub ctx: u32,
    /// where the unit's code is now, less where it was translated
    pub delta: u32,
}

/// Where an instruction set keeps the monitor of its load-exclusive or load-reserved in the context block, while
/// translated code runs: the address (u64), the value read (u64, zero-extended; `high`: the upper half of a pair's),
/// and its size in bytes (u32; 0: no monitor open).
#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub addr: u64,
    pub value: u64,
    pub high: u64,
    pub size: u64,
}

pub struct Base {
    pub code: Vec<u8>,
    /// branch hints: (offset in `code` of an `if`, 1 = likely taken, 0 = unlikely)
    pub hints: Vec<(u32, u8)>,
    /// The places in `code` of the bytes that name a local (one byte each: there are fewer than 128 locals), so
    /// that the locals can be numbered again once the function is done
    pub local_at: Vec<u32>,
    /// The code has grown past `OVER`: nothing more is written, and the translation is given up (the unit stays
    /// with the block interpreter). (2026-11-23: there was no bound while a unit was translated. In the Node workload
    /// the code of one unit grew until the VM's heap was used up, 22 s into the first run.)
    pub over: bool,
    pub frames: Vec<Frame>,
    /// The frames (by their place in `frames`) of shared exits that some exit branches to
    pub shared_used: Vec<usize>,
    /// the kinds of glue function the unit calls (an instruction set that has glue), and where in the code each call
    /// names its type (the byte of the type's index), with its kind: `call_glue`
    pub glue_types: Vec<u32>,
    pub glue_at: Vec<(u32, u32)>,
    /// for the log: the calls to other units the unit makes, and the places it leaves for the reference
    pub calls: u32,
    pub interp_exits: u32,
    /// the temporaries the instruction being translated has taken
    pub n64: u32,
    pub n32: u32,
    pub nx: u32,
    /// the instruction being translated does something this engine does not translate
    pub unsupported: bool,
    /// the address of the instruction being translated, as translated
    pub cur_ip: u64,
    /// the instruction being translated may store
    pub has_store: bool,
    pub places: Places,
    /// the guest's memory is 64-bit (otherwise its addresses are i32)
    pub guest64: bool,
    /// Where the vCPU's block is in linear memory, written into the code as a constant while the engine has one
    /// vCPU (such code is that vCPU's alone); 0 = through the local, the same code for every vCPU
    pub cbase: u64,
    /// Whether the code being emitted reaches the block through the constant (not in the first check of the
    /// prologue, which the threads that compile ahead run with a block of their own)
    pub konst: bool,
}

impl Sink for Base {
    fn e(&mut self, i: W) {
        Base::e(self, i);
    }
    fn at(&self) -> u32 {
        self.code.len() as u32
    }
    fn hint(&mut self, likely: u32) {
        self.hints.push((self.code.len() as u32, likely as u8));
    }
}

impl Base {
    pub fn new(places: Places, guest64: bool) -> Base {
        Base {
            code: Vec::new(),
            hints: Vec::new(),
            local_at: Vec::new(),
            over: false,
            frames: Vec::new(),
            shared_used: Vec::new(),
            glue_types: Vec::new(),
            glue_at: Vec::new(),
            calls: 0,
            interp_exits: 0,
            n64: 0,
            n32: 0,
            nx: 0,
            unsupported: false,
            cur_ip: 0,
            has_store: false,
            places,
            guest64,
            cbase: 0,
            konst: false,
        }
    }

    /// Take back the code from `mark` on (an instruction emitted again, or left to the reference), with what is noted
    /// at places in it: the locals named, the branch hints, the glue types named.
    pub fn take_back(&mut self, mark: usize) {
        self.code.truncate(mark);
        while self.local_at.last().is_some_and(|p| *p as usize >= mark) {
            self.local_at.pop();
        }
        self.hints.retain(|h| (h.0 as usize) < mark);
        self.glue_at.retain(|g| (g.0 as usize) < mark);
    }

    /// Call the glue function of `kind`, whose index in the table is on the stack (with its arguments below): here
    /// its type is `first + kind` (`first`: the first glue type, after the unit's own and the imports'). A module
    /// declares only the kinds its units call, and renumbers these bytes (`wasm::units_module`).
    pub fn call_glue(&mut self, first: u32, kind: u32) {
        if !self.glue_types.contains(&kind) {
            self.glue_types.push(kind);
        }
        let t = first + kind;
        assert!(t < 128, "a glue type's index is one byte");
        self.e(W::CallIndirect {
            type_index: t,
            table_index: 0,
        });
        if !self.over {
            // (call_indirect: the opcode, the type's index, the table's)
            let at = self.code.len() as u32 - 2;
            debug_assert_eq!(self.code[at as usize] as u32, t);
            self.glue_at.push((at, kind));
        }
    }

    pub fn e(&mut self, i: W) {
        if self.code.len() > OVER {
            self.over = true;
            return;
        }
        let local = matches!(i, W::LocalGet(_) | W::LocalSet(_) | W::LocalTee(_));
        i.encode(&mut self.code);
        if local {
            self.local_at.push(self.code.len() as u32 - 1);
        }
    }
    /// A fresh i64 temporary (if there is none left, the instruction is not translated).
    pub fn t64(&mut self) -> u32 {
        let p = self.places;
        if self.n64 >= p.n64 {
            self.unsupported = true;
            return p.t64;
        }
        self.n64 += 1;
        p.t64 + self.n64 - 1
    }
    /// A fresh i32 temporary.
    pub fn t32(&mut self) -> u32 {
        let p = self.places;
        if self.n32 >= p.n32 {
            self.unsupported = true;
            return p.t32;
        }
        self.n32 += 1;
        p.t32 + self.n32 - 1
    }
    /// A fresh v128 temporary.
    pub fn tx(&mut self) -> u32 {
        let p = self.places;
        if self.nx >= p.nx {
            self.unsupported = true;
            return p.tx;
        }
        self.nx += 1;
        p.tx + self.nx - 1
    }
    pub fn push(&mut self, v: TV) {
        match v {
            TV::C(c) => self.e(W::I64Const(c as i64)),
            TV::L(l) => self.e(W::LocalGet(l)),
            TV::A(a) => {
                self.e(W::I64Const(a as i64));
                self.e(W::LocalGet(self.places.delta));
                self.e(W::I64Add);
            }
        }
    }
    pub fn push_b(&mut self, b: TB) {
        match b {
            TB::C(c) => self.e(W::I32Const(c as i32)),
            TB::L(l) => self.e(W::LocalGet(l)),
        }
    }
    /// pop an i64 into a fresh temporary
    pub fn set64(&mut self) -> TV {
        let t = self.t64();
        self.e(W::LocalSet(t));
        TV::L(t)
    }
    /// pop an i32 into a fresh temporary
    pub fn set32(&mut self) -> TB {
        let t = self.t32();
        self.e(W::LocalSet(t));
        TB::L(t)
    }
    pub fn ctx_addr(&mut self) {
        if self.konst {
            self.e(W::I32Const(self.cbase as i32));
        } else {
            self.e(W::LocalGet(self.places.ctx));
        }
    }
    /// Add the block's place to the i32 offset on the stack, unless it is a constant: then it is returned, to go into
    /// the offsets of the accesses through that value
    pub fn ctx_plus(&mut self) -> u64 {
        if self.konst {
            self.cbase
        } else {
            self.e(W::LocalGet(self.places.ctx));
            self.e(W::I32Add);
            0
        }
    }
    /// The block's place, if it is in the offsets of accesses through a value from `ctx_plus`
    pub fn cb(&self) -> u64 {
        if self.konst { self.cbase } else { 0 }
    }
    pub fn ctx_load64(&mut self, off: u64) {
        self.ctx_addr();
        self.e(W::I64Load(ma(off, 3)));
    }
    pub fn ctx_load32(&mut self, off: u64) {
        self.ctx_addr();
        self.e(W::I32Load(ma(off, 2)));
    }
    /// branch depth of the frame at index `k`
    pub fn depth_of(&self, k: usize) -> u32 {
        (self.frames.len() - 1 - k) as u32
    }
    pub fn open(&mut self, what: W<'static>, f: Frame) {
        self.e(what);
        self.frames.push(f);
    }
    /// An `if` whose condition is almost always true (`likely`) or almost never: the engine that compiles the code
    /// keeps the other arm out of the way, and keeps what only that arm needs out of the common path.
    pub fn open_if(&mut self, likely: bool) {
        self.hints.push((self.code.len() as u32, likely as u8));
        self.open(W::If(BlockType::Empty), Frame::Inner);
    }
    pub fn close(&mut self) {
        self.e(W::End);
        self.frames.pop();
    }
    /// The TLB entry for an access of `size` bytes at `addr` in the table at `table` (for writing or not): its
    /// address in a fresh i32 temporary, 0 when the access misses.
    pub fn tlb_hit(&mut self, addr: TV, size: u32, table: u64, write: bool) -> u32 {
        let e = self.t32();
        self.push(addr);
        crate::wasm::tlb_last_page(self, size);
        self.push(addr);
        let ctx = self.places.ctx;
        crate::wasm::tlb_slot(self, ctx, e, table, write);
        e
    }
    /// The offset in linear memory of `addr`, for the entry in local `e`.
    pub fn tlb_address(&mut self, addr: TV, e: u32, table: u64) {
        self.push(addr);
        let guest64 = self.guest64;
        crate::wasm::tlb_address(self, e, table, guest64);
    }

    /// A load-exclusive or load-reserved (AArch64's LDXR, RISC-V's LR) of `size` bytes (1, 2, 4 or 8) at `addr`
    /// through the table at `table`: where `addr` is aligned and the table has its page, an atomic load (sequentially
    /// consistent: at least what an acquire asks), its value zero-extended in the returned i64 local, and the monitor
    /// at `mon` set to it. The caller writes, after this, what the processor does otherwise (its runtime: it sets the
    /// local and the monitor), then closes the frame. (The monitor is in the context block while translated code
    /// runs: the instruction set copies it from and to its state with the registers.)
    pub fn load_reserved(&mut self, addr: TV, size: u32, table: u64, mon: Monitor) -> u32 {
        let v = self.t64();
        let e = self.tlb_hit(addr, size, table, false);
        self.aligned(addr, size);
        self.e(W::I32And);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        let m = ga(0, size.trailing_zeros());
        self.e(match size {
            1 => W::I64AtomicLoad8U(m),
            2 => W::I64AtomicLoad16U(m),
            4 => W::I64AtomicLoad32U(m),
            _ => W::I64AtomicLoad(m),
        });
        self.e(W::LocalSet(v));
        for (off, val) in [
            (mon.addr, addr),
            (mon.value, TV::L(v)),
            (mon.high, TV::C(0)),
        ] {
            self.ctx_addr();
            self.push(val);
            self.e(W::I64Store(ma(off, 3)));
        }
        self.ctx_addr();
        self.e(W::I32Const(size as i32));
        self.e(W::I32Store(ma(mon.size, 2)));
        self.e(W::Else);
        v
    }

    /// A store-exclusive or store-conditional (STXR, SC) of the low `size` bytes of `new` at `addr`: where the
    /// monitor at `mon` is of this address and size, `addr` is aligned and the table lets its page be written, an
    /// atomic compare-and-exchange of the value the monitor read for `new` (the store is made if the bytes are still
    /// that value, as the reference's monitor does), the monitor cleared; the returned i64 local 0 if it was made,
    /// 1 if not. The caller writes the rest as for [`Self::load_reserved`] (its runtime: a monitor of another address
    /// fails there without an access).
    pub fn store_conditional(
        &mut self,
        addr: TV,
        size: u32,
        new: TV,
        table: u64,
        mon: Monitor,
    ) -> u32 {
        let status = self.t64();
        let e = self.tlb_hit(addr, size, table, true);
        self.aligned(addr, size);
        self.e(W::I32And);
        self.ctx_load32(mon.size);
        self.e(W::I32Const(size as i32));
        self.e(W::I32Eq);
        self.e(W::I32And);
        self.ctx_load64(mon.addr);
        self.push(addr);
        self.e(W::I64Eq);
        self.e(W::I32And);
        self.open_if(true);
        self.tlb_address(addr, e, table);
        self.ctx_load64(mon.value);
        self.push(new);
        let m = ga(0, size.trailing_zeros());
        self.e(match size {
            1 => W::I64AtomicRmw8CmpxchgU(m),
            2 => W::I64AtomicRmw16CmpxchgU(m),
            4 => W::I64AtomicRmw32CmpxchgU(m),
            _ => W::I64AtomicRmwCmpxchg(m),
        });
        self.ctx_load64(mon.value);
        self.e(W::I64Ne);
        self.e(W::I64ExtendI32U);
        self.e(W::LocalSet(status));
        self.ctx_addr();
        self.e(W::I32Const(0));
        self.e(W::I32Store(ma(mon.size, 2)));
        self.e(W::Else);
        status
    }

    /// Whether `addr` is a multiple of `size` (a power of two): an i32 pushed.
    fn aligned(&mut self, addr: TV, size: u32) {
        self.push(addr);
        self.e(W::I64Const(size as i64 - 1));
        self.e(W::I64And);
        self.e(W::I64Eqz);
    }
}
