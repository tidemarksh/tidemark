//! The CPU models the machine offers: RISC-V's application profiles, as the device tree tells the guest (the
//! processor has every extension it implements whatever the model; the guest uses what the model says, as x86's
//! machine says its level through CPUID).

/// The models' names (`machine.json`).
pub const NAMES: &[&str] = &["RVA20"];
pub const DEFAULT: &str = "RVA20";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Model {
    /// RVA20U64 and RVA20S64: RV64GC, the counters, Sv39 (and Sv48, Sv57)
    Rva20,
}

impl Model {
    pub fn of_name(name: &str) -> Option<Model> {
        match name {
            "RVA20" => Some(Model::Rva20),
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
        }
    }
}
