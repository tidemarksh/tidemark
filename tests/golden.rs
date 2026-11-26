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
        ("addv", 7188, 0x6c333dcfb4f73aac),
        ("bits", 3151, 0xe65343f13b405bb2),
        ("calls", 1211, 0xf752e97237fbccd7),
        ("classify", 1206, 0x496f1e6c5bb84fed),
        ("copy", 9325, 0x0e7a6c9d152ee8bb),
        ("dispatch", 6312, 0x2e993c375e808822),
        ("divide", 3028, 0xb984e2d48cd533c3),
        ("helper", 881, 0x760e5ed8b82e70b4),
        ("poly", 3660, 0x61ad0d518338e620),
        ("strlen_", 1149, 0x916d146932b193c1),
        ("sum", 3455, 0x2fe847c661ac47b5),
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
        ("addv", 3361, 0x179bb534b0f06cd5),
        ("bits", 1544, 0x1bfcf17304d9bd6e),
        ("calls", 837, 0x668ca3bb9248ce00),
        ("classify", 928, 0x89e9a3f36f056cd4),
        ("copy", 3771, 0x132341e57eda7d33),
        ("dispatch", 1328, 0x78d3d3d64803e5fc),
        ("divide", 741, 0x1db7d5accc6956de),
        ("helper", 732, 0x2551c66b46935638),
        ("poly", 1593, 0x4807bae593482560),
        ("strlen_", 871, 0x217c2fadfb3bcc59),
        ("sum", 3172, 0x8e404d736d455e0c),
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
