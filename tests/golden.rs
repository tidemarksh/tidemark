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
    use tm_isa_x86_64::engine::{emit, is_terminal, rt, unit};

    /// (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED: &[(&str, usize, u64)] = &[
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
        );
        emit::module(&[&f], true)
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
        ("addv", 3380, 0x0e5b5251a331bd34),
        ("bits", 1563, 0x5837b4119626e4bc),
        ("calls", 856, 0x093139692c85aabc),
        ("classify", 950, 0x52d58c548d096e1c),
        ("copy", 3796, 0x41f136a220717ecf),
        ("dispatch", 1353, 0x0624d40479369a38),
        ("divide", 760, 0x161aece4843c21e0),
        ("helper", 751, 0x949a333cf243076c),
        ("poly", 1612, 0x58d5a74fdd7948da),
        ("strlen_", 893, 0xf67be05637ef1a6c),
        ("sum", 3194, 0x5a920f010ca35226),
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
        // (as the engine builds a unit: its function, in a module of its own)
        let f = emit::emit(
            &mut u,
            false,
            SLOT,
            0,
            table.as_ref().map(|t| t.0),
            &mut slot_for,
        );
        emit::module(&[&f], true)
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
