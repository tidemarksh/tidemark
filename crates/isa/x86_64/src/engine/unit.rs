//! x86-64 as the search for a function's code sees it ([`tm_engine::unit`]): iced's flow control, the instructions
//! the reference runs, the padding of zeroed memory, the jump tables of `switch` statements.

use iced_x86::{FlowControl, Instruction};
use std::collections::BTreeMap;

pub use tm_engine::unit::{Flow, Insns, MAX_INSNS, Shape, shape};

use crate::sys::insn::is_sys_cached;

pub type Unit = tm_engine::unit::Unit<Instruction>;
pub type Block = tm_engine::unit::Block<Instruction>;

/// x86-64's instructions (64-bit code).
pub struct X86;

impl Insns for X86 {
    type Insn = Instruction;
    fn next(&self, _at: u64, i: &Instruction) -> u64 {
        i.next_ip()
    }
    fn flow(&self, _at: u64, i: &Instruction) -> Flow {
        if is_sys_cached(i) {
            return Flow::Reference {
                falls_through: i.flow_control() == FlowControl::Next,
            };
        }
        match i.flow_control() {
            FlowControl::Next => Flow::Next,
            FlowControl::Call => Flow::Call(Some(i.near_branch_target())),
            FlowControl::IndirectCall => Flow::Call(None),
            FlowControl::UnconditionalBranch => Flow::Branch(i.near_branch_target()),
            FlowControl::ConditionalBranch => Flow::CondBranch(i.near_branch_target()),
            FlowControl::IndirectBranch => Flow::Jump,
            _ => Flow::End,
        }
    }
    /// two zero bytes (`add [rax], al`)
    fn is_padding(&self, i: &Instruction) -> bool {
        i.len() == 2
            && i.mnemonic() == iced_x86::Mnemonic::Add
            && i.memory_base() == iced_x86::Register::RAX
            && i.memory_index() == iced_x86::Register::None
            && i.memory_displacement64() == 0
            && i.op1_register() == iced_x86::Register::AL
            && i.op0_kind() == iced_x86::OpKind::Memory
    }
    fn jump_table(
        &self,
        insns: &BTreeMap<u64, Instruction>,
        _at: u64,
        jump: &Instruction,
        entry: u64,
        read32: &mut dyn FnMut(u64) -> Option<u32>,
    ) -> Vec<u64> {
        jump_table(insns, jump, entry, read32)
    }
}

/// Follow the code reachable from `entry` and from `more` (see [`tm_engine::unit::discover`]).
pub fn discover(
    entry: u64,
    more: &[u64],
    decode: &mut dyn FnMut(u64) -> Option<Instruction>,
    leaves: &dyn Fn(u64) -> bool,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
) -> Option<Unit> {
    tm_engine::unit::discover(&X86, entry, more, decode, leaves, read32)
}

/// The successors of a block inside the unit (see [`tm_engine::unit::successors`]).
pub fn successors(u: &Unit, b: usize) -> Vec<usize> {
    tm_engine::unit::successors(&X86, u, b)
}

/// The targets of the jump table behind an indirect jump, when the code before the jump is one of the shapes
/// compilers give a `switch`:
///
/// ```text
/// lea B, [rip + T] ... movsxd R, dword [B + I*4] ; add R, B ; jmp R      (position-independent: T + entry)
/// jmp qword [T + I*8]                                                      (absolute entries)
/// ```
///
/// The number of entries is taken from the comparison that guards the jump (`cmp I, n` and `ja` / `jae` just
/// before); without one nothing is recovered. Entries must point into the function (at most 64 KiB after its
/// entry). A target that is not really one costs a block that is never run; a target that is missed is learned
/// when it is jumped to.
fn jump_table(
    insns: &BTreeMap<u64, Instruction>,
    jump: &Instruction,
    entry: u64,
    read32: &mut dyn FnMut(u64) -> Option<u32>,
) -> Vec<u64> {
    use iced_x86::{Mnemonic, OpKind, Register};
    const MOST: u64 = 1024;
    let plausible = |t: u64| t >= entry && t - entry < 0x1_0000;
    let mut targets = Vec::new();
    // the instructions just before the jump (in address order, contiguous)
    let mut back: Vec<&Instruction> = Vec::new();
    let mut at = jump.ip();
    for (&a, i) in insns.range(..jump.ip()).rev().take(16) {
        if i.next_ip() != at {
            break;
        }
        back.push(i);
        at = a;
    }
    // the guard: cmp I, n followed by ja (n + 1 entries) or jae (n entries)
    let mut entries = 0u64;
    for w in back.windows(2) {
        let (jcc, cmp) = (w[0], w[1]);
        if cmp.mnemonic() == Mnemonic::Cmp
            && cmp.op0_kind() == OpKind::Register
            && matches!(
                cmp.op1_kind(),
                OpKind::Immediate8
                    | OpKind::Immediate8to32
                    | OpKind::Immediate8to64
                    | OpKind::Immediate32
                    | OpKind::Immediate32to64
            )
        {
            let n = cmp.immediate(1);
            entries = match jcc.mnemonic() {
                Mnemonic::Ja => n + 1,
                Mnemonic::Jae => n,
                _ => 0,
            };
            if entries != 0 {
                break;
            }
        }
    }
    if entries == 0 || entries > MOST {
        return targets;
    }
    // absolute: jmp [T + I*8] (no base register)
    if jump.op0_kind() == OpKind::Memory {
        if jump.memory_base() == Register::None
            && jump.memory_index() != Register::None
            && jump.memory_index_scale() == 8
        {
            let table = jump.memory_displacement64();
            for k in 0..entries {
                let (Some(lo), Some(hi)) = (read32(table + 8 * k), read32(table + 8 * k + 4))
                else {
                    break;
                };
                let t = (hi as u64) << 32 | lo as u64;
                if !plausible(t) {
                    break;
                }
                targets.push(t);
            }
        }
        targets.sort_unstable();
        targets.dedup();
        return targets;
    }
    if jump.op0_kind() != OpKind::Register {
        return targets;
    }
    // position-independent
    let full = |r: Register| r.full_register();
    let target_reg = full(jump.op0_register());
    // add X, Y with X the jump's register: one of X, Y is the table's base, the other the loaded entry
    let Some(add) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Add
            && i.op0_kind() == OpKind::Register
            && i.op1_kind() == OpKind::Register
            && full(i.op0_register()) == target_reg
    }) else {
        return targets;
    };
    let pair = [full(add.op0_register()), full(add.op1_register())];
    // movsxd E, dword [B + I*4] with {E, B} the pair
    let Some(load) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Movsxd
            && i.op1_kind() == OpKind::Memory
            && i.memory_index_scale() == 4
            && i.memory_displacement64() == 0
            && {
                let (e, b) = (full(i.op0_register()), full(i.memory_base()));
                (e == pair[0] && b == pair[1])
                    || (e == pair[1] && b == pair[0])
                    || (e == b && pair.contains(&e))
            }
    }) else {
        return targets;
    };
    let base = full(load.memory_base());
    // lea B, [rip + T]
    let Some(lea) = back.iter().find(|i| {
        i.mnemonic() == Mnemonic::Lea
            && full(i.op0_register()) == base
            && i.is_ip_rel_memory_operand()
    }) else {
        return targets;
    };
    let table = lea.ip_rel_memory_address();
    for k in 0..entries {
        let Some(e) = read32(table + 4 * k) else {
            break;
        };
        let t = table.wrapping_add(e as i32 as i64 as u64);
        if !plausible(t) {
            break;
        }
        targets.push(t);
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}
