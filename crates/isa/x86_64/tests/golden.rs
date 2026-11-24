//! The wasm the x86 engine makes for fixed functions, pinned: the functions of tests/fixtures/x86fns.c (compiled
//! once, kept as an image at its link address) go through discovery, the settling of entries and the emitter, and
//! the bytes of each module must hash as recorded. Moving the engine's ISA-independent parts (design/arm64-ja.md,
//! A5) must leave the bytes x86 generates unchanged.
//!
//! When the emitter is changed on purpose, `TM_GOLDEN_PRINT=1 cargo test -p tm-isa-x86_64 --test golden -- --nocapture`
//! prints the new hashes.

use std::collections::HashMap;

use iced_x86::{Decoder, DecoderOptions, Instruction};
use tm_isa_x86_64::engine::{emit, rt, unit};
use tm_isa_x86_64::sys::insn::is_sys_cached;

const IMAGE: &[u8] = include_bytes!("fixtures/x86fns.bin");
const SYMS: &str = include_str!("fixtures/x86fns.syms");

/// (name, wasm length, FNV-1a 64 of the wasm)
const EXPECTED: &[(&str, usize, u64)] = &[
    ("addv", 7220, 0xa512aa8381041b71),
    ("bits", 3153, 0xb885fb81b8f64fd3),
    ("calls", 1213, 0xb0dd8de1b2d6f012),
    ("classify", 1210, 0x270e7a4aaacc4570),
    ("copy", 9375, 0x7ee54f4310d0139f),
    ("dispatch", 6335, 0xed3e2f04f5bdf359),
    ("divide", 3030, 0xfa738116409ec5d8),
    ("helper", 883, 0xd06baea52f742b69),
    ("poly", 3674, 0xf43b2da1f5892034),
    ("strlen_", 1153, 0x1537ac89223749f2),
    ("sum", 3465, 0xd9687a9ff035588f),
];

fn fnv(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Translate the function at `entry` as the engine does (privilege level 0, slot 7, table base 0, shared memory).
fn translate(base: u64, entry: u64, size: u64) -> Vec<u8> {
    let at = |va: u64| {
        va.checked_sub(base)
            .map(|o| o as usize)
            .filter(|o| *o < IMAGE.len())
    };
    let mut decode = |va: u64| -> Option<Instruction> {
        let o = at(va)?;
        let end = (o + 15).min(IMAGE.len());
        let i = Decoder::with_ip(64, &IMAGE[o..end], va, DecoderOptions::NONE).decode();
        (!i.is_invalid()).then_some(i)
    };
    let mut read32 = |va: u64| -> Option<u32> {
        let o = at(va)?;
        IMAGE
            .get(o..o + 4)
            .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    };
    let is_terminal = |i: &Instruction| is_sys_cached(i);
    // (as the dispatcher: a direct jump far from the function, or before its entry, leaves it)
    let leaves = |t: u64| t != entry && (t < entry || t - entry > 0x1_0000);
    let mut u = unit::discover(entry, &[], &mut decode, &is_terminal, &leaves, &mut read32)
        .unwrap_or_else(|| panic!("nothing found at {entry:#x}"));
    assert!(
        u.hi <= entry + size + 16,
        "the unit stays near the function"
    );
    emit::settle_entries(&mut u, &is_terminal);
    let table = u
        .has_indirect_jump
        .then(|| emit::EntryTable::plan(&u.entries, u.lo));
    let mut slot_for = |t: u64| Some((1000 + (t & 0xffff) as u32, t));
    let mut ops: Vec<rt::Op> = Vec::new();
    let mut op_index = |op: rt::Op| match ops.iter().position(|o| *o == op) {
        Some(k) => k as u32,
        None => {
            ops.push(op);
            ops.len() as u32 - 1
        }
    };
    let out = emit::emit(
        &mut u,
        &is_terminal,
        false,
        7,
        0,
        table.as_ref().map(|t| t.0),
        true,
        &mut slot_for,
        &mut op_index,
    );
    out.wasm
}

#[test]
fn x86_translations_are_unchanged() {
    let mut base = 0;
    let mut fns = Vec::new();
    for line in SYMS.lines() {
        let f: Vec<&str> = line.split_whitespace().collect();
        let n = |s: &str| u64::from_str_radix(s, 16).unwrap();
        match f.as_slice() {
            ["IMAGE", a] => base = n(a),
            [name, a, size] => fns.push((name.to_string(), n(a), n(size))),
            _ => panic!("a line of x86fns.syms: {line}"),
        }
    }
    let got: Vec<(String, usize, u64)> = fns
        .iter()
        .map(|(name, a, size)| {
            let w = translate(base, *a, *size);
            (name.clone(), w.len(), fnv(&w))
        })
        .collect();
    if std::env::var_os("TM_GOLDEN_PRINT").is_some() {
        for (name, len, h) in &got {
            println!("    (\"{name}\", {len}, {h:#018x}),");
        }
    }
    let expected: HashMap<&str, (usize, u64)> =
        EXPECTED.iter().map(|(n, l, h)| (*n, (*l, *h))).collect();
    assert_eq!(
        got.len(),
        expected.len(),
        "every function of the fixture is pinned"
    );
    for (name, len, h) in &got {
        assert_eq!(
            expected.get(name.as_str()),
            Some(&(*len, *h)),
            "the wasm of {name} changed"
        );
    }
}
