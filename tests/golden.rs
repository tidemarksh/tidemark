//! The wasm the engine makes for fixed functions, pinned for every instruction set: the functions of
//! tests/fixtures/fns.c, compiled once per instruction set (tests/fixtures/<instruction set>/), go through the
//! discovery of their units, the settling of entries and the emitter, and each module's bytes must hash as recorded.
//! Moving the engine's parts between crates must leave every byte unchanged.
//!
//! When the emitter is changed on purpose, `TM_GOLDEN_PRINT=1 cargo test -p tm-tests --test golden -- --nocapture`
//! prints the new hashes.

use tm_tests::{Image, check, fnv, validate};

/// The unit's privilege level and table placement, as the dispatchers use them: kernel level, slot 7, table base 0,
/// shared memory; a direct jump far from the function, or before its entry, leaves it; any other function's slot is
/// 1000 plus its low 16 bits.
const SLOT: u32 = 7;
fn leaves(entry: u64) -> impl Fn(u64) -> bool {
    move |t: u64| t != entry && (t < entry || t - entry > 0x1_0000)
}
fn slot_for(t: u64) -> Option<(u32, u64)> {
    Some((1000 + (t & 0xffff) as u32, t))
}

mod x86_64 {
    use super::*;
    use iced_x86::{Decoder, DecoderOptions, Instruction};
    use tm_isa_x86_64::engine::{self as unit, lower as emit, rt};

    /// (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED: &[(&str, usize, u64)] = &[
        ("addv", 7236, 0xe8006b5824819a2d),
        ("bits", 3169, 0xe1c4e03cc67f18ad),
        ("calls", 1229, 0xd740522537547118),
        ("classify", 1226, 0x69b57f3b36e6334e),
        ("copy", 9391, 0xc5ec12623ca37a81),
        ("dispatch", 6351, 0xfbe4248212139cbb),
        ("divide", 3046, 0xb68ec654407373e6),
        ("helper", 899, 0xd7f8fb91d374b2cb),
        ("poly", 3690, 0x2e072846ed97531a),
        ("strlen_", 1169, 0x4467138363e0e390),
        ("sum", 3481, 0x1b98b4357e237f89),
    ];

    fn translate(image: &Image, entry: u64, size: u64) -> Vec<u8> {
        let mut decode = |va: u64| -> Option<Instruction> {
            let b = image.at(va)?;
            let i = Decoder::with_ip(64, &b[..b.len().min(15)], va, DecoderOptions::NONE).decode();
            (!i.is_invalid()).then_some(i)
        };
        let mut read32 = |va: u64| -> Option<u32> {
            image
                .at(va)?
                .get(..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let mut u = unit::discover(entry, &[], &mut decode, &leaves(entry), &mut read32)
            .unwrap_or_else(|| panic!("nothing found at {entry:#x}"));
        assert!(
            u.hi <= entry + size + 16,
            "the unit stays near the function"
        );
        emit::settle_entries(&mut u);
        let table = u
            .has_indirect_jump
            .then(|| emit::EntryTable::plan(&u.entries, u.lo));
        let mut ops: Vec<rt::Op> = Vec::new();
        let mut op_index = |op: rt::Op| match ops.iter().position(|o| *o == op) {
            Some(k) => k as u32,
            None => {
                ops.push(op);
                ops.len() as u32 - 1
            }
        };
        emit::emit(
            &mut u,
            false,
            SLOT,
            0,
            table.as_ref().map(|t| t.0),
            true,
            &mut slot_for,
            &mut op_index,
        )
        .wasm
    }

    #[test]
    fn translations_are_unchanged() {
        let image = Image::new(
            include_bytes!("fixtures/x86_64/fns.bin"),
            include_str!("fixtures/x86_64/fns.syms"),
        );
        let got: Vec<(String, usize, u64)> = image
            .functions
            .iter()
            .map(|(name, a, size)| {
                let w = translate(&image, *a, *size);
                validate(name, &w);
                (name.clone(), w.len(), fnv(&w))
            })
            .collect();
        check("x86_64", &got, EXPECTED);
    }
}

mod aarch64 {
    use super::*;
    use tm_isa_aarch64::engine::{self as unit, lower as emit};

    /// (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED: &[(&str, usize, u64)] = &[
        ("addv", 3377, 0x8c27b1bbe040fae1),
        ("bits", 1560, 0x387f8236bafa2c1c),
        ("calls", 853, 0xe05eb1631f34f13c),
        ("classify", 946, 0xf53b55e944933295),
        ("copy", 3791, 0xa994cdaa7a86d83e),
        ("dispatch", 1345, 0x0a59fdc617bdcf97),
        ("divide", 757, 0x70b1e104d3b9d730),
        ("helper", 748, 0xfa25a862b688f5c8),
        ("poly", 1609, 0x9d60ca7163ed299e),
        ("strlen_", 889, 0xd656473f1e25a37f),
        ("sum", 3190, 0xfdf657b138a7046e),
    ];

    fn translate(image: &Image, entry: u64, size: u64) -> Vec<u8> {
        let mut decode = |va: u64| -> Option<u32> {
            image
                .at(va)?
                .get(..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let mut u = unit::discover(entry, &[], &mut decode, &leaves(entry), false)
            .unwrap_or_else(|| panic!("nothing found at {entry:#x}"));
        assert!(
            u.hi <= entry + size + 16,
            "the unit stays near the function"
        );
        emit::settle_entries(&mut u, false);
        let table = u
            .has_indirect_jump
            .then(|| emit::EntryTable::plan(&u.entries, u.lo));
        emit::emit(
            &mut u,
            false,
            SLOT,
            0,
            table.as_ref().map(|t| t.0),
            true,
            &mut slot_for,
        )
    }

    #[test]
    fn translations_are_unchanged() {
        let image = Image::new(
            include_bytes!("fixtures/aarch64/fns.bin"),
            include_str!("fixtures/aarch64/fns.syms"),
        );
        let got: Vec<(String, usize, u64)> = image
            .functions
            .iter()
            .map(|(name, a, size)| {
                let w = translate(&image, *a, *size);
                validate(name, &w);
                (name.clone(), w.len(), fnv(&w))
            })
            .collect();
        check("aarch64", &got, EXPECTED);
    }
}
