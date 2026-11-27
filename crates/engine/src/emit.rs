//! What every instruction set's emitter is made of: the function's code and branch hints, the open wasm blocks,
//! the temporaries, and the primitives written the same way whatever the instruction set (values on the stack,
//! temporaries, the context block, blocks, the TLB lookup). An instruction set's emitter holds a [`Base`] and adds
//! where its registers live and how one instruction becomes wasm.

use wasm_encoder::{BlockType, Encode, Instruction as W};

use crate::flow::{Frame, TB, TV};
use crate::wasm::{Sink, ma};

/// Where the instruction set put the locals the primitives use.
#[derive(Clone, Copy, Debug)]
pub struct Places {
    /// the i64 temporaries: the first, and how many
    pub t64: u32,
    pub n64: u32,
    /// the i32 temporaries
    pub t32: u32,
    pub n32: u32,
    /// the start of the vCPU's block in linear memory
    pub ctx: u32,
    /// where the unit's code is now, less where it was translated
    pub delta: u32,
}

pub struct Base {
    pub code: Vec<u8>,
    /// branch hints: (offset in `code` of an `if`, 1 = likely taken, 0 = unlikely)
    pub hints: Vec<(u32, u8)>,
    pub frames: Vec<Frame>,
    /// the temporaries the instruction being translated has taken
    pub n64: u32,
    pub n32: u32,
    /// the instruction being translated does something this engine does not translate
    pub unsupported: bool,
    /// the address of the instruction being translated, as translated
    pub cur_ip: u64,
    /// the instruction being translated may store
    pub has_store: bool,
    pub places: Places,
    /// the guest's memory is 64-bit (otherwise its addresses are i32)
    pub guest64: bool,
}

impl Sink for Base {
    fn e(&mut self, i: W) {
        i.encode(&mut self.code);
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
            frames: Vec::new(),
            n64: 0,
            n32: 0,
            unsupported: false,
            cur_ip: 0,
            has_store: false,
            places,
            guest64,
        }
    }

    pub fn e(&mut self, i: W) {
        i.encode(&mut self.code);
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
        self.e(W::LocalGet(self.places.ctx));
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
    /// An `if` whose condition is almost always true (`likely`) or almost never.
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
}
