//! The wasm the engine makes for fixed functions, pinned for every instruction set: the functions of
//! tests/fixtures/fns.c, compiled once per instruction set (tests/fixtures/<instruction set>/), go through the
//! discovery of their units, the settling of entries and the emitter, and each module's bytes must hash as recorded.
//! Moving the engine's parts (design/separation-ja.md) must leave every byte unchanged.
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
    use tm_isa_x86_64::engine::{emit, rt, unit};
    use tm_isa_x86_64::sys::insn::is_sys_cached;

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
        let is_terminal = |i: &Instruction| is_sys_cached(i);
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
        emit::emit(
            &mut u,
            &is_terminal,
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

mod arm64 {
    use super::*;
    use tm_isa_arm64::engine::{emit, unit};

    /// (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED: &[(&str, usize, u64)] = &[
        ("addv", 3361, 0x971a4f04eabd53f3),
        ("bits", 1544, 0xe3908f6d24152c7e),
        ("calls", 837, 0x1769d3b65fd21f12),
        ("classify", 930, 0xce4dbfb5d44bed37),
        ("copy", 3775, 0xd78e9295a37e3fc4),
        ("dispatch", 1329, 0x617fa045e3e0fb81),
        ("divide", 741, 0x1756a88e94b44d52),
        ("helper", 732, 0x118e7e6b6b2ede4e),
        ("poly", 1593, 0xa65abbcf881b3130),
        ("strlen_", 873, 0xee3ed34fb0d40441),
        ("sum", 3174, 0xe854e00134a23448),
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
        emit::settle_entries(&mut u);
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
            include_bytes!("fixtures/arm64/fns.bin"),
            include_str!("fixtures/arm64/fns.syms"),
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
        check("arm64", &got, EXPECTED);
    }
}
