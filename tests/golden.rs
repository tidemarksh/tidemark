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
        ("addv", 6617, 0x3d5518a6c2b7fe33),
        ("bits", 3084, 0x2880d2d851ddb8a6),
        ("calls", 1624, 0xb64206efb441ef47),
        ("classify", 1210, 0x224e680151582e56),
        ("copy", 8266, 0xd706bfc802ee8e0c),
        ("dispatch", 6463, 0x8b045c440165d9b9),
        ("divide", 3068, 0x26be814b43696ca7),
        ("helper", 1124, 0xd30055789605ed2f),
        ("poly", 3571, 0x51ba5581129b34ec),
        ("strlen_", 1178, 0x4f005d0aa38f9936),
        ("sum", 3183, 0x4dfc9f843e31faf1),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 6601, 0x1b981b1726e20e02),
        ("bits", 3083, 0xf7677ca4d73625cf),
        ("calls", 1623, 0xd17362cccfcf0a10),
        ("classify", 1208, 0xf44615708bde9295),
        ("copy", 8241, 0x6e7aa9fc6418be52),
        ("dispatch", 6451, 0xdcbd40498d5bbbea),
        ("divide", 3067, 0x56046430a877f55e),
        ("helper", 1123, 0x37a3c5a7722edeec),
        ("poly", 3564, 0xb009d7be9ee90ad5),
        ("strlen_", 1176, 0x8af69586a60605f5),
        ("sum", 3178, 0xe3d647b3f63fa75d),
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
        ("addv", 3380, 0x3d3dd47c1b12b243),
        ("bits", 1563, 0x1f9475dc366fd5c1),
        ("calls", 856, 0x4862dac3a289d0df),
        ("classify", 951, 0xe3b7a68e8d5aa171),
        ("copy", 3798, 0xd1a01c2a9cd44e92),
        ("dispatch", 1354, 0x48f8a0bfef61138f),
        ("divide", 760, 0xeb66c94f69f3617f),
        ("helper", 751, 0xb421964696b8bb91),
        ("poly", 1612, 0x8cd666e94b634d05),
        ("strlen_", 894, 0x333ac168d8767937),
        ("sum", 3195, 0x727ef5c3de1e33a7),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 3380, 0x65532e8fba5d6573),
        ("bits", 1563, 0x2bdcc63fe4f7c0f1),
        ("calls", 856, 0xb179471368bfe88f),
        ("classify", 950, 0x89c38e6b86f3595f),
        ("copy", 3796, 0xb439fb2794937f70),
        ("dispatch", 1353, 0x6828767deb39f059),
        ("divide", 760, 0x7b3134e8783e606f),
        ("helper", 751, 0x82752bc6be3669c1),
        ("poly", 1612, 0xa3c3bf9a7e0218f5),
        ("strlen_", 893, 0x37b9f8b092dcb625),
        ("sum", 3194, 0x93a4ec1e7e30468d),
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
