//! The CPU models the machine offers: RISC-V's application profiles, as the device tree tells the guest (the
//! processor has every extension it implements whatever the model; the guest uses what the model says, as x86's
//! machine says its level through CPUID).

/// The models' names (`machine.json`).
pub const NAMES: &[&str] = &["RVA20", "RVA23"];
/// (RVA23: Ubuntu's riscv64 programs are built for it, and do not run on RVA20; Debian's run on either, about 5%
/// slower on RVA23, design/riscv64-ja.md 9)
pub const DEFAULT: &str = "RVA23";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Model {
    /// RVA20U64 and RVA20S64: RV64GC, the counters, Sv39 (and Sv48, Sv57)
    Rva20,
    /// RVA23U64 and RVA23S64 (V at VLEN 128, B, Zicond, Zfa, Zcb, Sstc, Svpbmt, Supm and Ssnpm, ...), but the
    /// hypervisor (H, Sha) and the counters' overflow interrupt (Sscofpmf), which the processor does not have; with
    /// Zbc, Zfh, Zacas and Zabha, which it does
    Rva23,
}

impl Model {
    pub fn of_name(name: &str) -> Option<Model> {
        match name {
            "RVA20" => Some(Model::Rva20),
            "RVA23" => Some(Model::Rva23),
            _ => None,
        }
    }

    /// The extensions, as the device tree's `riscv,isa-extensions` names them.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Model::Rva20 => &[
                "i", "m", "a", "f", "d", "c", "zicntr", "zicsr", "zifencei", "zihpm", "ziccif",
                "ziccrse", "ziccamoa", "zicclsm", "zaamo", "zalrsc", "zca", "zcd", "zmmul",
                "svade", "ssccptr", "sstvecd", "sstvala",
            ],
            Model::Rva23 => &[
                "i",
                "m",
                "a",
                "f",
                "d",
                "c",
                "b",
                "v",
                "zic64b",
                "zicbom",
                "zicbop",
                "zicboz",
                "ziccamoa",
                "ziccif",
                "zicclsm",
                "ziccrse",
                "zicntr",
                "zicond",
                "zicsr",
                "zifencei",
                "zihintntl",
                "zihintpause",
                "zihpm",
                "zimop",
                "za64rs",
                "zaamo",
                "zabha",
                "zacas",
                "zalrsc",
                "zawrs",
                "zfa",
                "zfh",
                "zfhmin",
                "zca",
                "zcb",
                "zcd",
                "zcmop",
                "zba",
                "zbb",
                "zbc",
                "zbs",
                "zkt",
                "zmmul",
                "zvbb",
                "zve32f",
                "zve32x",
                "zve64d",
                "zve64f",
                "zve64x",
                "zvfhmin",
                "zvkb",
                "zvkt",
                "zvl128b",
                "zvl32b",
                "zvl64b",
                "ssccptr",
                "sscounterenw",
                "ssnpm",
                "sstc",
                "sstvala",
                "sstvecd",
                "ssu64xl",
                "supm",
                "svade",
                "svinval",
                "svnapot",
                "svpbmt",
            ],
        }
    }

    /// The same as the older `riscv,isa` string.
    pub fn isa_string(self) -> String {
        let e = self.extensions();
        let single: String = e.iter().filter(|x| x.len() == 1).copied().collect();
        let multi: Vec<&str> = e.iter().filter(|x| x.len() > 1).copied().collect();
        format!("rv64{single}_{}", multi.join("_"))
    }

    /// The S-mode timer is the processor's comparator (Sstc): the guest sets it without SBI.
    pub fn sstc(self) -> bool {
        match self {
            Model::Rva20 => false,
            Model::Rva23 => true,
        }
    }
}
