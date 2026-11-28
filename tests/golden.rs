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
    use tm_cpu_x86_64::engine::{emit, is_terminal, rt, unit};

    /// With a 32-bit guest memory: (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED32: &[(&str, usize, u64)] = &[
        ("addv", 7037, 0x60f29f9473be7cc1),
        ("bits", 3094, 0x74ff7af1c6c10949),
        ("calls", 1634, 0x09b8f31d19d05318),
        ("classify", 1220, 0xcc3ed37404230fb7),
        ("copy", 8276, 0x526273b5889a3ba3),
        ("dispatch", 6473, 0x1c70d8ee81cc2f0c),
        ("divide", 3078, 0xb67deb8f5f35b830),
        ("helper", 1134, 0xaaf88b194c436c88),
        ("poly", 3981, 0xa5a84d77f270770f),
        ("strlen_", 1188, 0x467050d7f0e60ec5),
        ("sum", 3193, 0xe45c48fa31bfedfe),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 7021, 0x500ffe2d563997e1),
        ("bits", 3093, 0xc5b1b2fcd6a2a2ba),
        ("calls", 1633, 0x0bfc3fde5ab66355),
        ("classify", 1218, 0xbca22303553ddfbc),
        ("copy", 8251, 0xab06fd6bbb6c2aeb),
        ("dispatch", 6461, 0xbd00cb1336c44ae8),
        ("divide", 3077, 0x0b44cf128cba8d37),
        ("helper", 1133, 0xbff625d8d5c45185),
        ("poly", 3974, 0xbc93c407a91e08de),
        ("strlen_", 1186, 0x7f45cb775243538a),
        ("sum", 3188, 0xeb7293ed06256987),
    ];

    fn translate(image: &Image, entry: u64, size: u64, guest64: bool) -> Vec<u8> {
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
        let mut u = unit::discover(
            entry,
            &[],
            &mut decode,
            &is_terminal,
            &leaves(entry),
            &mut read32,
            &|_| true,
        )
        .unwrap_or_else(|| panic!("nothing found at {entry:#x}"));
        assert!(
            u.hi <= entry + size + 16,
            "the unit stays near the function"
        );
        emit::settle_entries(&mut u, &is_terminal);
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
        // (as the engine builds a unit: its function's body, in a module of its own)
        let f = emit::emit(
            &mut u,
            &is_terminal,
            false,
            SLOT,
            0,
            table.map(|t| t.0),
            &[],
            &mut slot_for,
            &mut op_index,
            0,
            guest64,
        );
        emit::module(
            &[&f],
            tm_engine::wasm::Memories {
                shared: true,
                guest64,
            },
        )
    }

    #[test]
    fn translations_are_unchanged() {
        let image = Image::new(
            include_bytes!("fixtures/x86_64/fns.bin"),
            include_str!("fixtures/x86_64/fns.syms"),
        );
        for (guest64, expected, what) in [
            (false, EXPECTED32, "x86_64, 32-bit guest memory"),
            (true, EXPECTED64, "x86_64, 64-bit guest memory"),
        ] {
            let got: Vec<(String, usize, u64)> = image
                .functions
                .iter()
                .map(|(name, a, size)| {
                    let w = translate(&image, *a, *size, guest64);
                    validate(name, &w);
                    (name.clone(), w.len(), fnv(&w))
                })
                .collect();
            check(what, &got, expected);
        }
    }
}

mod aarch64 {
    use super::*;
    use tm_cpu_aarch64::engine::{self as unit, lower as emit};

    /// With a 32-bit guest memory: (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED32: &[(&str, usize, u64)] = &[
        ("addv", 3390, 0xebfaa3002fd8c738),
        ("bits", 1573, 0x37eae992579cd6b3),
        ("calls", 866, 0x0702b0ab00d73db7),
        ("classify", 961, 0x90bc2ecc6a9fc31f),
        ("copy", 3808, 0xf29eb38df5250818),
        ("dispatch", 1364, 0x6e2e61a03093f36d),
        ("divide", 770, 0xf7cf919944c84b51),
        ("helper", 761, 0x0217d9199a5365bb),
        ("poly", 1622, 0xfa9e1e8112b7591f),
        ("strlen_", 904, 0x7fef077912ec3607),
        ("sum", 3205, 0x3ac54402b8f0a449),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 3390, 0xff805f6caa318528),
        ("bits", 1573, 0xaab285c69938e183),
        ("calls", 866, 0xcd39fb5d14d21dc7),
        ("classify", 960, 0x7c4c6772f30641b5),
        ("copy", 3806, 0x3c675c8d78997b76),
        ("dispatch", 1363, 0xfebeccd31e39fcfb),
        ("divide", 770, 0x79f0156b219129e1),
        ("helper", 761, 0x21b30d846d586c8b),
        ("poly", 1622, 0x7dc163022a8f288f),
        ("strlen_", 903, 0x49a5526943a81c2d),
        ("sum", 3204, 0x46a1b79c7e5c9c0f),
    ];

    fn translate(image: &Image, entry: u64, size: u64, guest64: bool) -> Vec<u8> {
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
        // (as the engine builds a unit: its function, in a module of its own)
        let f = emit::emit(
            &mut u,
            false,
            SLOT,
            0,
            table.as_ref().map(|t| t.0),
            &mut slot_for,
            guest64,
        );
        emit::module(
            &[&f],
            tm_engine::wasm::Memories {
                shared: true,
                guest64,
            },
        )
    }

    #[test]
    fn translations_are_unchanged() {
        let image = Image::new(
            include_bytes!("fixtures/aarch64/fns.bin"),
            include_str!("fixtures/aarch64/fns.syms"),
        );
        for (guest64, expected, what) in [
            (false, EXPECTED32, "aarch64, 32-bit guest memory"),
            (true, EXPECTED64, "aarch64, 64-bit guest memory"),
        ] {
            let got: Vec<(String, usize, u64)> = image
                .functions
                .iter()
                .map(|(name, a, size)| {
                    let w = translate(&image, *a, *size, guest64);
                    validate(name, &w);
                    (name.clone(), w.len(), fnv(&w))
                })
                .collect();
            check(what, &got, expected);
        }
    }
}
