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
    use tm_cpu_x86_64::engine::{emit, rt, unit};

    /// With a 32-bit guest memory: (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED32: &[(&str, usize, u64)] = &[
        ("addv", 7057, 0xaa32f9b5b4830d49),
        ("bits", 3114, 0xaa7cf3fd0b8491d8),
        ("calls", 1654, 0x6b2d857588d3f583),
        ("classify", 1240, 0x6c95b78ba8631ccb),
        ("copy", 8296, 0x58477d8b7ab84a5e),
        ("dispatch", 6493, 0x3d989847cd4f1716),
        ("divide", 3098, 0x21c7efa837ab9213),
        ("helper", 1154, 0xb0969c2e89d1f8e9),
        ("poly", 4001, 0xf5c23c5341ef083a),
        ("strlen_", 1208, 0x2a8453e17d04128f),
        ("sum", 3213, 0x3e843a747c8a0adf),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 7041, 0x0f5ddbd27cdf708f),
        ("bits", 3113, 0x2706db4aa5aec599),
        ("calls", 1653, 0x7143f46edae38d1c),
        ("classify", 1238, 0xb5be98ffc32207da),
        ("copy", 8271, 0x8d3218144a1ac738),
        ("dispatch", 6481, 0x5ab982768735cec2),
        ("divide", 3097, 0x64d25ed2170338ca),
        ("helper", 1153, 0x21c246b0e05dc26e),
        ("poly", 3994, 0xa4f61cea35f498f7),
        ("strlen_", 1206, 0xdef0f9d3724f566e),
        ("sum", 3208, 0xfa1443c5a112da0a),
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
        let mut u = unit::discover(entry, &[], &mut decode, &leaves(entry), &mut read32)
        .unwrap_or_else(|| panic!("nothing found at {entry:#x}"));
        assert!(
            u.hi <= entry + size + 16,
            "the unit stays near the function"
        );
        tm_engine::unit::settle_entries(&unit::X64, &mut u);
        let table = u
            .has_indirect_jump
            .then(|| tm_engine::shape::EntryTable::plan(&u.entries, u.lo));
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
        ("addv", 2959, 0x5b2b22876e06fcb9),
        ("bits", 1525, 0x1cf4075282074c2b),
        ("calls", 866, 0x4b36c83ea7b44f83),
        ("classify", 920, 0x0537f0c7a9c1221a),
        ("copy", 3157, 0x1bdb502353bb31a3),
        ("dispatch", 1315, 0x03d00da540790854),
        ("divide", 770, 0x839dc2bf5a5b6d67),
        ("helper", 761, 0x46df77615ada228e),
        ("poly", 1483, 0x9dcdf5829fb3ff01),
        ("strlen_", 879, 0xa94b5504cf168e61),
        ("sum", 2993, 0x5ca2792b10abf36a),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 2959, 0x527fe6e07d1868c9),
        ("bits", 1525, 0xa8301e6f9261057b),
        ("calls", 866, 0x92f9d941df328f33),
        ("classify", 919, 0x1708c3685fb587de),
        ("copy", 3155, 0x706f53c9baa99455),
        ("dispatch", 1314, 0x112bc20659e838cc),
        ("divide", 770, 0x5b262de02dd36017),
        ("helper", 761, 0xe0b2d435efa8bdbe),
        ("poly", 1483, 0xe1fe2292fbea98b1),
        ("strlen_", 878, 0xe2b031e0b5f34415),
        ("sum", 2992, 0x703f6fbd3e21ecc2),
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
