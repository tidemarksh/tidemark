//! What the tests share: the fixtures (tests/fixtures/<instruction set>/: the functions of fns.c compiled for each
//! instruction set, kept as an image at its link address, with each function's address and size).

/// A fixture image: its first address, its bytes, and its functions (name, address, size).
pub struct Image {
    pub base: u64,
    pub bytes: &'static [u8],
    pub functions: Vec<(String, u64, u64)>,
}

impl Image {
    /// Read `fns.syms` (an `IMAGE <address>` line, then `<name> <address> <size>` lines, hexadecimal).
    pub fn new(bytes: &'static [u8], syms: &str) -> Image {
        let mut base = 0;
        let mut functions = Vec::new();
        for line in syms.lines() {
            let f: Vec<&str> = line.split_whitespace().collect();
            let n = |s: &str| u64::from_str_radix(s, 16).unwrap();
            match f.as_slice() {
                ["IMAGE", a] => base = n(a),
                [name, a, size] => functions.push((name.to_string(), n(a), n(size))),
                _ => panic!("a line of fns.syms: {line}"),
            }
        }
        Image {
            base,
            bytes,
            functions,
        }
    }

    /// The bytes from guest address `va` on, if it is in the image.
    pub fn at(&self, va: u64) -> Option<&'static [u8]> {
        let o = va.checked_sub(self.base)? as usize;
        self.bytes.get(o..)
    }
}

/// FNV-1a 64: the hash the golden test pins a module by.
pub fn fnv(b: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &x in b {
        h ^= x as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Check that a module is valid wasm (with the features the browsers ship: threads, tail calls, SIMD), panicking
/// with why not.
pub fn validate(name: &str, wasm: &[u8]) {
    let features = wasmparser::WasmFeatures::default()
        | wasmparser::WasmFeatures::THREADS
        | wasmparser::WasmFeatures::TAIL_CALL
        | wasmparser::WasmFeatures::MEMORY64
        | wasmparser::WasmFeatures::MULTI_MEMORY;
    if let Err(e) = wasmparser::Validator::new_with_features(features).validate_all(wasm) {
        panic!("the module of {name} is not valid wasm: {e}");
    }
}

/// Compare what was made with what is pinned (name, wasm length, hash); `TM_GOLDEN_PRINT=1` prints what was made.
pub fn check(isa: &str, got: &[(String, usize, u64)], expected: &[(&str, usize, u64)]) {
    if std::env::var_os("TM_GOLDEN_PRINT").is_some() {
        println!("{isa}:");
        for (name, len, h) in got {
            println!("    (\"{name}\", {len}, {h:#018x}),");
        }
    }
    assert_eq!(
        got.len(),
        expected.len(),
        "every function of the {isa} fixture is pinned"
    );
    for (name, len, h) in got {
        let pinned = expected.iter().find(|e| e.0 == name).map(|e| (e.1, e.2));
        assert_eq!(pinned, Some((*len, *h)), "the {isa} wasm of {name} changed");
    }
}

/// An initramfs: a cpio archive in the "newc" form the kernel unpacks. Entries: (path, mode, contents); a mode with
/// the directory bit makes a directory.
pub fn cpio(entries: &[(&str, u32, &[u8])]) -> Vec<u8> {
    fn pad(out: &mut Vec<u8>) {
        while out.len() % 4 != 0 {
            out.push(0);
        }
    }
    let mut out = Vec::new();
    let mut put = |ino: u32, path: &str, mode: u32, data: &[u8]| {
        let fields = [
            ino,
            mode,
            0,
            0,
            1,
            0,
            data.len() as u32,
            0,
            0,
            0,
            0,
            path.len() as u32 + 1,
            0,
        ];
        out.extend_from_slice(b"070701");
        for f in fields {
            out.extend_from_slice(format!("{f:08x}").as_bytes());
        }
        out.extend_from_slice(path.as_bytes());
        out.push(0);
        pad(&mut out);
        out.extend_from_slice(data);
        pad(&mut out);
    };
    for (k, (path, mode, data)) in entries.iter().enumerate() {
        put(k as u32 + 1, path, *mode, data);
    }
    put(0, "TRAILER!!!", 0, &[]);
    out
}
