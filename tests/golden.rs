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
        ("addv", 7220, 0xae0abe5d82eac29a),
        ("bits", 3217, 0x82ab9ee37c0ecf9b),
        ("calls", 1757, 0x4005cd531192fdf7),
        ("classify", 1347, 0x0d16dd5c334af79d),
        ("copy", 8411, 0xe0f1357cad742958),
        ("dispatch", 6924, 0x10c5fe09e83c3e0d),
        ("divide", 3201, 0xebc0caa07089c210),
        ("helper", 1257, 0x003e00d126065457),
        ("poly", 4154, 0x85dc1ff887c0cc58),
        ("strlen_", 1315, 0x7700d6b52384156f),
        ("sum", 3358, 0xa2b568a71fd42d76),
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
        ("addv", 4582, 0x7e0560f126272409),
        ("bits", 1751, 0x1899819fced5276f),
        ("calls", 903, 0x16e2f6e566c5fecf),
        ("classify", 957, 0x12acdba6697d5ade),
        ("copy", 4305, 0xde60f2c93d201b71),
        ("dispatch", 1352, 0x36af8e5635147998),
        ("divide", 807, 0x5383bdd0edbd9b87),
        ("helper", 798, 0xa381f8e7083694ba),
        ("poly", 1928, 0xe42bb37018d475a9),
        ("strlen_", 916, 0xceaf1e5d705adda5),
        ("sum", 3837, 0xee7a6e1330937aad),
    ];
    /// With a 64-bit guest memory
    const EXPECTED64: &[(&str, usize, u64)] = &[
        ("addv", 4573, 0xc6b9a1605da43368),
        ("bits", 1751, 0x460c20071e27d75f),
        ("calls", 903, 0x7e3ae057ab19609f),
        ("classify", 956, 0x1448aa4324acebbe),
        ("copy", 4297, 0xfa27eadc61d91c51),
        ("dispatch", 1351, 0xed538804ea1f1b90),
        ("divide", 807, 0x86950a1e99dac697),
        ("helper", 798, 0x15acd5c9a800ac4a),
        ("poly", 1927, 0xe7aa388433b76ba1),
        ("strlen_", 915, 0x41f37b1e07f835bd),
        ("sum", 3832, 0x773e3a534833e1a1),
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
        ("addv", 4609, 0x1a9c3cffbcbe1bb8),
        ("bits", 1747, 0x96810361b0a3dc3e),
        ("calls", 903, 0xe06af0583721e1fc),
        ("classify", 961, 0x0c3002d731f37127),
        ("copy", 4333, 0xb7b00dc30c68420d),
        ("dispatch", 1356, 0x5315d78836f86e93),
        ("divide", 807, 0xda73319e0427994c),
        ("helper", 798, 0xe5bb389824c051cb),
        ("poly", 1928, 0xbb3e8741ee7c7cd7),
        ("strlen_", 920, 0x6fc5bf97c9dc7842),
        ("sum", 3842, 0xbd1a5f04feb04584),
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
        ("frame", 2323, 0xdc04e279ae0523c0),
    ];
}
