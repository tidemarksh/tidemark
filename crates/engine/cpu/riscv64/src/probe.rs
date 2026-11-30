//! What an instruction does, found by running its meaning (`crate::sem`) on a backend that records instead of
//! computing: where control goes, which registers it reads and writes, whether it reaches memory. The translating
//! engine uses it to find a function's code and to plan which registers its blocks keep in wasm locals.

use crate::ops::{Amo, Bin, Cmp, Fence, Flow, Ops, Un, W};

/// Bits of the register masks: x1..x31 are bits 1..31.
pub const ALL: u64 = 0xffff_fffe;

/// Where control goes after an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Next,
    Branch(u64),
    CondBranch(u64),
    Call(u64),
    CallInd,
    Jump,
    Ret,
    /// run by the reference (system instructions, floating point, vectors)
    Other,
    Undefined,
}

#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub kind: Kind,
    /// registers read (before they are written)
    pub uses: u64,
    /// registers written
    pub defs: u64,
    /// the instruction reads or writes memory
    pub memory: bool,
    pub stores: bool,
    /// done by the reference, called from translated code: it reads and writes the registers in the context block
    /// (as a call does)
    pub syncs: bool,
}

impl Info {
    /// The translating engine leaves the instruction to the reference.
    pub fn terminal(&self) -> bool {
        matches!(self.kind, Kind::Other | Kind::Undefined)
    }
}

#[derive(Default)]
struct Probe {
    uses: u64,
    defs: u64,
    memory: bool,
    stores: bool,
}

impl Ops for Probe {
    type V = ();
    type B = ();

    fn c(&mut self, _v: u64) {}
    fn x(&mut self, r: u32) {
        // (a register written earlier by the same instruction is not read from before it)
        self.uses |= (1 << r) & !self.defs;
    }
    fn set_x(&mut self, r: u32, _v: ()) {
        self.defs |= 1 << r;
    }
    fn bin(&mut self, _op: Bin, _w: W, _a: (), _b: ()) {}
    fn un(&mut self, _op: Un, _w: W, _a: ()) {}
    fn sext(&mut self, _a: (), _bits: u32) {}
    fn cmp(&mut self, _op: Cmp, _a: (), _b: ()) {}
    fn select(&mut self, _c: (), _a: (), _b: ()) {}
    fn load(&mut self, _addr: (), _size: u32, _signed: bool) {
        self.memory = true;
    }
    fn store(&mut self, _addr: (), _size: u32, _v: ()) {
        self.memory = true;
        self.stores = true;
    }
    fn load_reserved(&mut self, _addr: (), _size: u32) {
        self.memory = true;
    }
    fn store_conditional(&mut self, _addr: (), _size: u32, _v: ()) {
        self.memory = true;
        self.stores = true;
    }
    fn amo(&mut self, _op: Amo, _addr: (), _size: u32, _v: ()) {
        self.memory = true;
        self.stores = true;
    }
    fn cas(&mut self, _addr: (), _size: u32, _expected: (), _new: ()) {
        self.memory = true;
        self.stores = true;
    }
    fn zero_block(&mut self, _addr: ()) {
        self.memory = true;
        self.stores = true;
    }
    fn manage_block(&mut self, _addr: ()) {
        self.memory = true;
    }
    fn fence(&mut self, _f: Fence) {}
}

/// What the instruction `i` (of `len` bytes, a compressed one given expanded) at `pc` does.
pub fn probe(i: u32, len: u32, pc: u64) -> Info {
    let mut p = Probe::default();
    let kind = match crate::sem::exec(&mut p, i, len, pc) {
        Flow::Next => Kind::Next,
        Flow::Branch(t) => Kind::Branch(t),
        Flow::CondBranch((), t) => Kind::CondBranch(t),
        Flow::Call(t) => Kind::Call(t),
        Flow::CallInd(()) => Kind::CallInd,
        Flow::Jump(()) => Kind::Jump,
        Flow::Ret(()) => Kind::Ret,
        Flow::Other => Kind::Other,
        Flow::Undefined => Kind::Undefined,
    };
    if matches!(kind, Kind::Other | Kind::Undefined) {
        return Info {
            kind,
            uses: 0,
            defs: 0,
            memory: false,
            stores: false,
            syncs: false,
        };
    }
    Info {
        kind,
        uses: p.uses,
        defs: p.defs,
        memory: p.memory,
        stores: p.stores,
        syncs: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_registers() {
        // add a0, a1, a2
        let i = probe(0x00c5_8533, 4, 0x1000);
        assert_eq!(i.kind, Kind::Next);
        assert_eq!((i.uses, i.defs), ((1 << 11) | (1 << 12), 1 << 10));
        // jal ra, +8: a call; jal zero, +8: a branch
        assert_eq!(probe(0x0080_00ef, 4, 0x1000).kind, Kind::Call(0x1008));
        assert_eq!(probe(0x0080_006f, 4, 0x1000).kind, Kind::Branch(0x1008));
        // ret (jalr zero, 0(ra)); jalr ra, 0(a0): an indirect call; jr a0: an indirect jump
        assert_eq!(probe(0x0000_8067, 4, 0x1000).kind, Kind::Ret);
        assert_eq!(probe(0x0005_00e7, 4, 0x1000).kind, Kind::CallInd);
        assert_eq!(probe(0x0005_0067, 4, 0x1000).kind, Kind::Jump);
        // c.jal is not RV64's; c.jalr a0 expands to jalr ra, 0(a0), whose link is 2 bytes on
        let i = crate::rvc::expand(0x9502).unwrap();
        assert_eq!(probe(i, 2, 0x1000).kind, Kind::CallInd);
        // beq a0, zero, +8
        let i = probe(0x0005_0463, 4, 0x1000);
        assert_eq!((i.kind, i.uses), (Kind::CondBranch(0x1008), 1 << 10));
        // ld a1, 8(a0): a load; sd a1, 8(a0): a store
        let i = probe(0x0085_3583, 4, 0x1000);
        assert!(i.memory && !i.stores);
        assert!(probe(0x00b5_3423, 4, 0x1000).stores);
        // csrr a0, sstatus; fadd.d: the reference's
        assert_eq!(probe(0x1000_2573, 4, 0x1000).kind, Kind::Other);
        assert_eq!(probe(0x02b5_7553, 4, 0x1000).kind, Kind::Other);
        // a write of x0 is no write
        assert_eq!(probe(0x00c5_8033, 4, 0x1000).defs, 0);
    }
}
