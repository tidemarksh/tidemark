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
        ("addv", 6684, 0xf968a64f55d09c0d),
        ("bits", 2976, 0x73c8c33fca1c2e40),
        ("calls", 1483, 0x47baa3d7d8bf51bc),
        ("classify", 1117, 0xdbc15d280780f93c),
        ("copy", 7873, 0x2c22a1e65f539c6b),
        ("dispatch", 6355, 0xd8f189a36b64a34f),
        ("divide", 2909, 0xf78f9157deebb0c5),
        ("helper", 1031, 0xfbf8531d5d94206c),
        ("poly", 3877, 0x6c0daa8c9b94292c),
        ("strlen_", 1094, 0x3d69ce82654ede60),
        ("sum", 3104, 0xa271d1af528db663),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 6668, 0x79a4e95aafc63f75),
        ("bits", 2975, 0x0dd58f0e6943ba6b),
        ("calls", 1482, 0x34da4bcac363af0f),
        ("classify", 1115, 0x0fc1897305cca82d),
        ("copy", 7848, 0x499b94dd238711ff),
        ("dispatch", 6343, 0x893f6cd0b530675f),
        ("divide", 2908, 0x3c8442eebf1edb98),
        ("helper", 1030, 0xdc2cb32fabf10cfd),
        ("poly", 3870, 0x5d97f2e9c9069507),
        ("strlen_", 1092, 0x6b9881355fc7897b),
        ("sum", 3099, 0x1a64d003c5feaeca),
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
        ("addv", 6847, 0xb8bd8444d9ea1520),
        ("bits", 3079, 0x5756f60fb2a99683),
        ("calls", 1586, 0x1906dfc4899a87b2),
        ("classify", 1224, 0x92537f49ced15fe8),
        ("copy", 8004, 0x01cd4be76fc3159d),
        ("dispatch", 6786, 0x22301b300f2e2f8c),
        ("divide", 3012, 0xba1800678954db2a),
        ("helper", 1134, 0xc6793537e7a1f454),
        ("poly", 4030, 0x7dd49b6f505e891a),
        ("strlen_", 1201, 0x15045b16e4d20f38),
        ("sum", 3249, 0xe453e4d684957368),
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
        ("addv", 4478, 0xb17f09b69a6699f9),
        ("bits", 1751, 0x592de8fa4191ebd7),
        ("calls", 903, 0x2d65eca14638eac7),
        ("classify", 941, 0x0c0abd140c47fe65),
        ("copy", 4179, 0xe990621c4f233329),
        ("dispatch", 1277, 0xf11731585f711ceb),
        ("divide", 807, 0x8d46cf8cfe0199af),
        ("helper", 798, 0xfc508ab5f08b4322),
        ("poly", 1908, 0x0cb915a3f3a671bb),
        ("strlen_", 871, 0x04d02c343180784e),
        ("sum", 3767, 0xeaccf7c020c89879),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 4469, 0x88206db48d1b33ff),
        ("bits", 1751, 0x5e2a3f3cf46c7467),
        ("calls", 903, 0x1441c3a742b7c4b7),
        ("classify", 940, 0x2da22c9c057a9072),
        ("copy", 4171, 0xe4a8a4ff81faed14),
        ("dispatch", 1276, 0xeecfb8d2de495dd4),
        ("divide", 807, 0x9c8a1853bcab479f),
        ("helper", 798, 0x07294888696b3b52),
        ("poly", 1907, 0xa58c9d45461f6c28),
        ("strlen_", 870, 0xba4f884ce3e8c60d),
        ("sum", 3762, 0x875008589a90af1a),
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
        ("addv", 4505, 0x3be27bf6182c7984),
        ("bits", 1747, 0xa278dda9a2fb97d6),
        ("calls", 903, 0x9b716d6452c9f534),
        ("classify", 945, 0xe4377d4e46cd23be),
        ("copy", 4207, 0xea66f4a2d2bcb091),
        ("dispatch", 1281, 0xbf8c9205663eebc8),
        ("divide", 807, 0x60b3788ecff16b24),
        ("helper", 798, 0xca9583c10755b043),
        ("poly", 1908, 0x09b8c3a81c0f1dcb),
        ("strlen_", 875, 0x1c7acd5cdf5ccc79),
        ("sum", 3772, 0x7259235f4f637f31),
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
        ("frame", 2136, 0xc51beab6ab8a5f78),
    ];
}

mod riscv64 {
    use super::*;
    use tm_cpu_riscv64::engine::{RvCode, lower as emit};

    /// With a 32-bit guest memory: (name, wasm length, FNV-1a 64 of the wasm)
    const EXPECTED32: &[(&str, usize, u64)] = &[
        ("addv", 2486, 0xd15a0c3f0d334647),
        ("bits", 1709, 0xbe10cf3f9d32305d),
        ("calls", 1285, 0x7434d7ed8b0607e3),
        ("classify", 1291, 0x72ac04d8250c1d59),
        ("copy", 1689, 0x40aab846194c3150),
        ("dispatch", 2397, 0x93f4cc2555a1e3a2),
        ("divide", 1209, 0xa520e0aace6d7834),
        ("helper", 1180, 0xf24d114d2a9116d2),
        ("poly", 2181, 0x64f05a312d83835a),
        ("strlen_", 1343, 0x718c3082b176702d),
        ("sum", 1518, 0xd979ace0d46e358b),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 2479, 0xa23dc3be37b0e667),
        ("bits", 1705, 0x652ac2efd9d95f73),
        ("calls", 1280, 0x6a652265e98d4c48),
        ("classify", 1286, 0xdfe6675e4523c7e4),
        ("copy", 1683, 0xf4edc3661e091a7d),
        ("dispatch", 2390, 0x6ed814d675d3c21c),
        ("divide", 1205, 0x8db72a4f8f309ade),
        ("helper", 1175, 0xf9e42982c753098e),
        ("poly", 2176, 0xb2e7076b5c554605),
        ("strlen_", 1338, 0xe7a409d3f3dbb8dc),
        ("sum", 1513, 0xc9532e1ea13081c4),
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
        ("addv", 2684, 0x120d703d19652658),
        ("bits", 1895, 0x37b7fc55618ed17c),
        ("calls", 1475, 0xad27fc6709c0d4aa),
        ("classify", 1481, 0xf399cf49fc75b511),
        ("copy", 1883, 0xdc2b9fa1962b9130),
        ("dispatch", 2425, 0x2fb187b2b2fcd751),
        ("divide", 1395, 0x528ac9475c2795c3),
        ("helper", 1370, 0x2b78fc7c4ef879db),
        ("poly", 2371, 0x4606416f2e0c5fa6),
        ("strlen_", 1533, 0x33cf3c57f420af7e),
        ("sum", 1708, 0xea8f4ca79f4eb6d7),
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
    const EXPECTED_FRAME: &[(&str, usize, u64)] = &[("frame", 1191, 0x63c1c4bfbe714557)];
}
