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
        ("addv", 6684, 0xb3ab7a106267e2e5),
        ("bits", 2976, 0xb5e34d3038f86aa8),
        ("calls", 1483, 0xe1e7ab255623a8b4),
        ("classify", 1117, 0x9a6df6bde4df65f4),
        ("copy", 7873, 0xd219c4214d3c5903),
        ("dispatch", 6355, 0xd2688ebdf809f157),
        ("divide", 2909, 0x90e1ed46f98faf6d),
        ("helper", 1031, 0xf07ae1d469d484e4),
        ("poly", 3877, 0x6fa7052ecddba884),
        ("strlen_", 1094, 0x9160a11ad94cf058),
        ("sum", 3104, 0x191efe31905ad26b),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 6668, 0xef76d434aa6765dd),
        ("bits", 2975, 0x021562b20fc83093),
        ("calls", 1482, 0xd56debf7c2571417),
        ("classify", 1115, 0xb5bef19e3c937585),
        ("copy", 7848, 0x64e874d990e05b37),
        ("dispatch", 6343, 0x9a042c3e5c9c8217),
        ("divide", 2908, 0x3a4da86864372550),
        ("helper", 1030, 0xcfec7ee9c394bd75),
        ("poly", 3870, 0x8e17d8f0f997cd8f),
        ("strlen_", 1092, 0x6397c31a774eb3f3),
        ("sum", 3099, 0xca39eeecaf98cff2),
    ];

    fn translate(image: &Image, entry: u64, size: u64, guest64: bool) -> Vec<u8> {
        translate_at(image, entry, size, guest64, false)
    }

    /// `user`: as user code (the units with a stack plan).
    fn translate_at(image: &Image, entry: u64, size: u64, guest64: bool, user: bool) -> Vec<u8> {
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
        let mut u = unit::discover(entry, &[], &mut decode, &leaves(entry), &mut read32, &|_| true)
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
            user,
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

    /// As user code, with a 32-bit guest memory: the stack plan's code too
    const EXPECTED_USER: &[(&str, usize, u64)] = &[
        ("addv", 6847, 0x2aea4be314da55a8),
        ("bits", 3079, 0xf6483cdf9ff5c8eb),
        ("calls", 1586, 0xda9f635d17b4b2ea),
        ("classify", 1224, 0x157b751ff15e77c0),
        ("copy", 8004, 0x880dffc724fb7225),
        ("dispatch", 6786, 0xe8015d3e83fbfa24),
        ("divide", 3012, 0x97ad576d57055cb2),
        ("helper", 1134, 0x8442accec5775b0c),
        ("poly", 4030, 0x3997bc62fdc8f442),
        ("strlen_", 1201, 0xc73d2cfbff89de50),
        ("sum", 3249, 0xcb39538362b22110),
    ];

    #[test]
    fn user_translations_are_unchanged() {
        let image = Image::new(
            include_bytes!("fixtures/x86_64/fns.bin"),
            include_str!("fixtures/x86_64/fns.syms"),
        );
        let got: Vec<(String, usize, u64)> = image
            .functions
            .iter()
            .map(|(name, a, size)| {
                let w = translate_at(&image, *a, *size, false, true);
                validate(name, &w);
                (name.clone(), w.len(), fnv(&w))
            })
            .collect();
        check("x86_64 user units", &got, EXPECTED_USER);
    }
}

mod aarch64 {
    use super::*;
    use tm_cpu_aarch64::engine::{self as unit, lower as emit};

    /// With a 32-bit guest memory: (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED32: &[(&str, usize, u64)] = &[
        ("addv", 4478, 0xc2ca5bf75a9e38f1),
        ("bits", 1751, 0x1899819fced5276f),
        ("calls", 903, 0x16e2f6e566c5fecf),
        ("classify", 941, 0x970c9e488adbacfd),
        ("copy", 4179, 0xaf4af4b79588fda1),
        ("dispatch", 1277, 0x70809a753730ace3),
        ("divide", 807, 0x5383bdd0edbd9b87),
        ("helper", 798, 0xa381f8e7083694ba),
        ("poly", 1908, 0x1616698c0c2cade3),
        ("strlen_", 871, 0xfab181187ef84df6),
        ("sum", 3767, 0x4ca6569beb1f6221),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 4469, 0xb6b5769a770fcfe7),
        ("bits", 1751, 0x460c20071e27d75f),
        ("calls", 903, 0x7e3ae057ab19609f),
        ("classify", 940, 0x9093730d923d634a),
        ("copy", 4171, 0x3fda93e665d275cc),
        ("dispatch", 1276, 0xf5f22f8fb8658d4c),
        ("divide", 807, 0x86950a1e99dac697),
        ("helper", 798, 0x15acd5c9a800ac4a),
        ("poly", 1907, 0x1070e1eb96c98b30),
        ("strlen_", 870, 0x646cfa3bcb055df5),
        ("sum", 3762, 0xd73c7fbc34636922),
    ];

    fn translate(image: &Image, entry: u64, size: u64, guest64: bool) -> Vec<u8> {
        translate_at(image, entry, size, guest64, false)
    }

    /// `el0`: as a program's code (the units with a stack plan).
    fn translate_at(image: &Image, entry: u64, size: u64, guest64: bool, el0: bool) -> Vec<u8> {
        let mut decode = |va: u64| -> Option<u32> {
            image
                .at(va)?
                .get(..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let mut read32 = |va: u64| -> Option<u32> {
            image
                .at(va)?
                .get(..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let mut u = unit::discover(entry, &[], &mut decode, &leaves(entry), el0, &mut read32, &|_| true)
            .unwrap_or_else(|| panic!("nothing found at {entry:#x}"));
        assert!(
            u.hi <= entry + size + 16,
            "the unit stays near the function"
        );
        emit::settle_entries(&mut u, el0);
        let table = u
            .has_indirect_jump
            .then(|| emit::EntryTable::plan(&u.entries, u.lo));
        // (as the engine builds a unit: its function, in a module of its own)
        let f = emit::emit(
            &mut u,
            el0,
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

    /// As a program's code, with a 32-bit guest memory: the stack plan's code too
    const EXPECTED_USER: &[(&str, usize, u64)] = &[
        ("addv", 4505, 0x5ed7e5d6c67a9c3c),
        ("bits", 1747, 0x96810361b0a3dc3e),
        ("calls", 903, 0xe06af0583721e1fc),
        ("classify", 945, 0x8bb571213260d196),
        ("copy", 4207, 0x7f5878bea64fa019),
        ("dispatch", 1281, 0xeeb6be83525e1d20),
        ("divide", 807, 0xda73319e0427994c),
        ("helper", 798, 0xe5bb389824c051cb),
        ("poly", 1908, 0x7c455e61ecf54d53),
        ("strlen_", 875, 0x430aed90b832cd21),
        ("sum", 3772, 0xa6f2c535ad1646e9),
    ];

    #[test]
    fn user_translations_are_unchanged() {
        let image = Image::new(
            include_bytes!("fixtures/aarch64/fns.bin"),
            include_str!("fixtures/aarch64/fns.syms"),
        );
        let got: Vec<(String, usize, u64)> = image
            .functions
            .iter()
            .map(|(name, a, size)| {
                let w = translate_at(&image, *a, *size, false, true);
                validate(name, &w);
                (name.clone(), w.len(), fnv(&w))
            })
            .collect();
        check("aarch64 user units", &got, EXPECTED_USER);
    }

    /// A function with a stack frame, as compilers make one: the stack plan's window is the frame, and its accesses
    /// through SP are made directly.
    const FRAME: [u32; 11] = [
        0xa9be_7bfd, // stp x29, x30, [sp, #-32]!
        0x9100_03fd, // mov x29, sp
        0xf900_0be0, // str x0, [sp, #16]
        0xf940_0be1, // ldr x1, [sp, #16]
        0x9100_0420, // add x0, x1, #1
        0xb900_1be0, // str w0, [sp, #24]
        0xb940_1be2, // ldr w2, [sp, #24]
        0x8b02_0000, // add x0, x0, x2
        0xa8c2_7bfd, // ldp x29, x30, [sp], #32
        0xd65f_03c0, // ret
        0xd503_201f, // nop
    ];
    const FRAME_AT: u64 = 0x40_0000;

    #[test]
    fn a_stack_frame_has_a_plan() {
        let mut decode = |va: u64| -> Option<u32> {
            FRAME.get(va.checked_sub(FRAME_AT)? as usize / 4).copied()
        };
        let mut u = unit::discover(FRAME_AT, &[], &mut decode, &|_| false, true, &mut |_| None, &|_| true).unwrap();
        emit::settle_entries(&mut u, true);
        let set = tm_cpu_aarch64::engine::A64 { el0: true };
        let p = tm_engine::stack::plan(&set, &u, &|a, i| emit::stack_use(*i, a, true), 0)
            .expect("the frame has a plan");
        assert_eq!((p.lo, p.hi, p.below, p.above), (-32, 0, 32, 0));
        assert_eq!(p.offs[&(FRAME_AT + 8)], -32);
        assert_eq!(p.offs[&(FRAME_AT + 36)], 0);
        let w = {
            let table = None;
            let f = emit::emit(&mut u, true, SLOT, 0, table, &mut slot_for, false);
            emit::module(
                &[&f],
                tm_engine::wasm::Memories {
                    shared: true,
                    guest64: false,
                },
            )
        };
        validate("frame", &w);
        check("aarch64 stack frame", &[("frame".to_string(), w.len(), fnv(&w))], EXPECTED_FRAME);
    }
    const EXPECTED_FRAME: &[(&str, usize, u64)] = &[
        ("frame", 2136, 0xce22ec431d0ac820),
    ];
}

mod riscv64 {
    use super::*;
    use tm_cpu_riscv64::engine::{RvCode, lower as emit};

    /// With a 32-bit guest memory: (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED32: &[(&str, usize, u64)] = &[
        ("addv", 2143, 0x6b3eb5b78c12d91f),
        ("bits", 1726, 0xccfe0b4bf9de012e),
        ("calls", 1302, 0x6d57060ddfe0b9df),
        ("classify", 1308, 0x950f419d4c94a035),
        ("copy", 1706, 0xc2e408e766367e0b),
        ("dispatch", 2414, 0x9be71538c57a1e7a),
        ("divide", 1226, 0x5ea1faaca724f931),
        ("helper", 1197, 0xcad0aa94858a5878),
        ("poly", 1844, 0xc7ad9404149e92eb),
        ("strlen_", 1360, 0x8df2bc3ff956b3e9),
        ("sum", 1535, 0xd01663e7fa664209),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 2136, 0x7e8c9a639a2ea9c1),
        ("bits", 1722, 0xb08e7a06eadf01d0),
        ("calls", 1297, 0x995e385518fd4174),
        ("classify", 1303, 0x48c997a6d9b90c20),
        ("copy", 1700, 0x3f3e6a780ab7b554),
        ("dispatch", 2407, 0x4ba5665ad0e1894e),
        ("divide", 1222, 0xde65a6537702628b),
        ("helper", 1192, 0xad09407e7b1e9e48),
        ("poly", 1839, 0x5169ae7ceb116d63),
        ("strlen_", 1355, 0x1e3acb8aaca5acc8),
        ("sum", 1530, 0x85155a5fbfd25dd2),
    ];

    /// `user`: as a program's code (the units with a stack plan).
    fn translate_at(image: &Image, entry: u64, size: u64, guest64: bool, user: bool) -> Vec<u8> {
        // (a parcel as fetched: a compressed instruction's 16 bits, or the 32 of another)
        let mut decode = |va: u64| -> Option<u32> {
            let b = image.at(va)?;
            let lo = u16::from_le_bytes(b.get(..2)?.try_into().unwrap()) as u32;
            if lo & 3 != 3 {
                return Some(lo);
            }
            b.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let mut read32 = |va: u64| -> Option<u32> {
            image
                .at(va)?
                .get(..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let mut u = tm_engine::unit::discover(
            &RvCode,
            entry,
            &[],
            &mut decode,
            &leaves(entry),
            &mut read32,
            &|_| true,
        )
        .unwrap_or_else(|| panic!("nothing found at {entry:#x}"));
        assert!(
            u.hi <= entry + size + 16,
            "the unit stays near the function"
        );
        emit::settle_entries(&mut u);
        let table = u
            .has_indirect_jump
            .then(|| emit::EntryTable::plan(&u.entries, u.lo));
        // (as the engine builds a unit: its function, in a module of its own)
        let f = emit::emit(
            &mut u,
            user,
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

    fn image() -> Image {
        Image::new(
            include_bytes!("fixtures/riscv64/fns.bin"),
            include_str!("fixtures/riscv64/fns.syms"),
        )
    }

    #[test]
    fn translations_are_unchanged() {
        let image = image();
        for (guest64, expected, what) in [
            (false, EXPECTED32, "riscv64, 32-bit guest memory"),
            (true, EXPECTED64, "riscv64, 64-bit guest memory"),
        ] {
            let got: Vec<(String, usize, u64)> = image
                .functions
                .iter()
                .map(|(name, a, size)| {
                    let w = translate_at(&image, *a, *size, guest64, false);
                    validate(name, &w);
                    (name.clone(), w.len(), fnv(&w))
                })
                .collect();
            check(what, &got, expected);
        }
    }

    /// As a program's code, with a 32-bit guest memory: the stack plan's code too
    const EXPECTED_USER: &[(&str, usize, u64)] = &[
        ("addv", 2341, 0xcbac7a7f38ce1af1),
        ("bits", 1912, 0xa4e6b89952a0a47b),
        ("calls", 1492, 0xeb4b5cfd65721936),
        ("classify", 1498, 0xd5052e1d97f7ff85),
        ("copy", 1900, 0xaa6d43ad33b7ab47),
        ("dispatch", 2442, 0x7489b9dc59a88725),
        ("divide", 1412, 0xb05c0b211efd9b2a),
        ("helper", 1387, 0x9eabc986d658a32d),
        ("poly", 2034, 0x9bd57809839f6cc2),
        ("strlen_", 1550, 0x005493241a99aa4a),
        ("sum", 1725, 0x0ca6d7e6b13ce3a9),
    ];

    #[test]
    fn user_translations_are_unchanged() {
        let image = image();
        let got: Vec<(String, usize, u64)> = image
            .functions
            .iter()
            .map(|(name, a, size)| {
                let w = translate_at(&image, *a, *size, false, true);
                validate(name, &w);
                (name.clone(), w.len(), fnv(&w))
            })
            .collect();
        check("riscv64 user units", &got, EXPECTED_USER);
    }

    /// The switch of `dispatch` jumps through its table inside the unit: every case is an entry.
    #[test]
    fn a_switch_jumps_inside_its_unit() {
        let image = image();
        let (_, at, size) = image
            .functions
            .iter()
            .find(|f| f.0 == "dispatch")
            .cloned()
            .expect("dispatch");
        let mut decode = |va: u64| -> Option<u32> {
            let b = image.at(va)?;
            let lo = u16::from_le_bytes(b.get(..2)?.try_into().unwrap()) as u32;
            if lo & 3 != 3 {
                return Some(lo);
            }
            b.get(..4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let mut read32 = |va: u64| -> Option<u32> {
            image
                .at(va)?
                .get(..4)
                .map(|b| u32::from_le_bytes(b.try_into().unwrap()))
        };
        let u = tm_engine::unit::discover(
            &RvCode,
            at,
            &[],
            &mut decode,
            &leaves(at),
            &mut read32,
            &|_| true,
        )
        .unwrap();
        // (ten cases, some sharing their code)
        assert!(u.entries.len() >= 8, "{:x?}", u.entries);
        assert!(u.entries.iter().all(|e| *e >= at && *e < at + size));
    }

    /// A function with a stack frame, as compilers make one: the stack plan's window is the frame, and its accesses
    /// through sp are made directly.
    const FRAME: [u32; 8] = [
        0xfe01_0113, // addi sp, sp, -32
        0x0011_3c23, // sd ra, 24(sp)
        0x00a1_3423, // sd a0, 8(sp)
        0x0081_3583, // ld a1, 8(sp)
        0x0015_8513, // addi a0, a1, 1
        0x0181_3083, // ld ra, 24(sp)
        0x0201_0113, // addi sp, sp, 32
        0x0000_8067, // ret
    ];
    const FRAME_AT: u64 = 0x40_0000;

    #[test]
    fn a_stack_frame_has_a_plan() {
        let mut decode = |va: u64| -> Option<u32> {
            FRAME.get(va.checked_sub(FRAME_AT)? as usize / 4).copied()
        };
        let mut u = tm_engine::unit::discover(
            &RvCode,
            FRAME_AT,
            &[],
            &mut decode,
            &|_| false,
            &mut |_| None,
            &|_| true,
        )
        .unwrap();
        emit::settle_entries(&mut u);
        let p = tm_engine::stack::plan(&RvCode, &u, &|a, i| emit::stack_use(*i, a), 0)
            .expect("the frame has a plan");
        assert_eq!((p.lo, p.hi, p.below, p.above), (-32, 0, 32, 0));
        assert_eq!(p.offs[&(FRAME_AT + 4)], -32);
        assert_eq!(p.offs[&(FRAME_AT + 28)], 0);
        let w = {
            let f = emit::emit(&mut u, true, SLOT, 0, None, &mut slot_for, false);
            emit::module(
                &[&f],
                tm_engine::wasm::Memories {
                    shared: true,
                    guest64: false,
                },
            )
        };
        validate("frame", &w);
        check(
            "riscv64 stack frame",
            &[("frame".to_string(), w.len(), fnv(&w))],
            EXPECTED_FRAME,
        );
    }
    const EXPECTED_FRAME: &[(&str, usize, u64)] = &[("frame", 1208, 0x56b12d2bf1847768)];
}
