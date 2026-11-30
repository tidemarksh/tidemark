//! x86-64 as the search for a function's code sees it ([`tm_engine::unit`]): where the next instruction is, what an
//! instruction does to control flow, the zeroed memory after the code, and the jump tables of `switch` statements.

use iced_x86::{FlowControl, Instruction, Mnemonic, OpKind, Register};
use std::collections::BTreeMap;
use tm_engine::unit::{Flow, Insns};

use super::is_terminal;

/// A unit of x86-64 code.
pub type Unit = tm_engine::unit::Unit<Instruction>;

/// x86-64's instructions, for the search for a function's code.
pub struct X64;

impl Insns for X64 {
    type Insn = Instruction;
    fn next(&self, _at: u64, i: &Instruction) -> u64 {
        i.next_ip()
    }
    fn flow(&self, _at: u64, i: &Instruction) -> Flow {
        if is_terminal(i) {
            // run by the reference; if it falls through, the function goes on after it (a system call comes back
            // after itself, as a call does)
            return Flow::Reference {
                falls_through: i.flow_control() == FlowControl::Next
                    || i.mnemonic() == Mnemonic::Syscall,
            };
        }
        match i.flow_control() {
            FlowControl::Next => Flow::Next,
            FlowControl::Call => Flow::Call(
                matches!(
                    i.op0_kind(),
                    OpKind::NearBranch16 | OpKind::NearBranch32 | OpKind::NearBranch64
                )
                .then(|| i.near_branch_target()),
            ),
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
            && i.mnemonic() == Mnemonic::Add
            && i.memory_base() == Register::RAX
            && i.memory_index() == Register::None
            && i.memory_displacement64() == 0
            && i.op1_register() == Register::AL
            && i.op0_kind() == OpKind::Memory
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
    ran: &dyn Fn(u64) -> bool,
) -> Option<Unit> {
    tm_engine::unit::discover(&X64, entry, more, decode, leaves, read32, ran)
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
    // (a computed goto through a register: mov R, [T + I*8] ... jmp R, without a guard)
    if entries == 0 && jump.op0_kind() == OpKind::Register {
        let r = jump.op0_register().full_register();
        if let Some(ld) = back.iter().find(|i| {
            i.mnemonic() == Mnemonic::Mov
                && i.op0_kind() == OpKind::Register
                && i.op0_register().full_register() == r
                && i.op1_kind() == OpKind::Memory
                && i.memory_base() == Register::None
                && i.memory_index() != Register::None
                && i.memory_index_scale() == 8
        }) {
            let table = ld.memory_displacement64();
            for k in 0..256 {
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
            targets.sort_unstable();
            targets.dedup();
            return targets;
        }
    }
    // (no guard: the table of a computed goto, indexed by a byte: its entries are read while they point into the
    // function, at most 256)
    let mut unguarded = false;
    if entries == 0
        && jump.op0_kind() == OpKind::Memory
        && jump.memory_base() == Register::None
        && jump.memory_index() != Register::None
        && jump.memory_index_scale() == 8
    {
        entries = 256;
        unguarded = true;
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
                    // (entries of a computed goto that point to the function's cold part elsewhere are left out)
                    if unguarded {
                        continue;
                    }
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
