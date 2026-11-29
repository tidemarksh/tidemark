//! The x86-64 CPU the guest sees, as CPUID's own leaves say it: GenuineIntel family 6 model 0xFE (a model number
//! Linux 6.12 has in none of its per-model tables), an x86-64 level (`Level`) plus what the kernel uses, no speculation
//! bugs (IA32_ARCH_CAPABILITIES), its caches and address sizes. What the machine decides is the machine's: the topology
//! and the APIC IDs, the hypervisor signature, the clock frequencies (and a brand that names them).

fn s4(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// The x86-64 microarchitecture levels the model has (the psABI's x86-64-v1, -v2). A machine chooses one; CPUID says
/// its features.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Level {
    V1,
    #[default]
    V2,
}

impl Level {
    /// The level of a machine kind's CPU model name (`x86-64-v1`, `x86-64-v2`).
    pub fn of_name(name: &str) -> Option<Level> {
        match name {
            "x86-64-v1" => Some(Level::V1),
            "x86-64-v2" => Some(Level::V2),
            _ => None,
        }
    }
}

/// The CPU's answer to CPUID `leaf`, `sub` at `level`: for leaf 1, without the APIC ID, the logical processor count
/// and the hypervisor bit; zero for the leaves the machine answers.
pub fn cpuid(level: Level, leaf: u32, sub: u32) -> [u32; 4] {
    match leaf {
        0 => [0x16, s4(b"Genu"), s4(b"ntel"), s4(b"ineI")],
        1 => {
            // family 6, extended model 0xF, model 0xE: display model 0xFE, stepping 0
            let eax = (0xF << 16) | (6 << 8) | (0xE << 4);
            // CLFLUSH line size: 8 x 8 bytes
            let ebx = 8 << 8;
            // TSC_DEADLINE, RDRAND; x86-64-v2: SSE3, SSSE3, CMPXCHG16B, SSE4.1, SSE4.2, POPCNT
            let v2 = (1 << 0) | (1 << 9) | (1 << 13) | (1 << 19) | (1 << 20) | (1 << 23);
            let ecx = (1 << 24) | (1 << 30) | if level == Level::V2 { v2 } else { 0 };
            // FPU PSE TSC MSR PAE CX8 APIC SEP PGE CMOV PAT CLFSH MMX FXSR SSE SSE2 (MMX is part of the x86-64 baseline
            // glibc checks; the MMX instructions themselves are not in the semantics yet and raise #UD)
            let edx = (1 << 0)
                | (1 << 3)
                | (1 << 4)
                | (1 << 5)
                | (1 << 6)
                | (1 << 8)
                | (1 << 9)
                | (1 << 11)
                | (1 << 13)
                | (1 << 15)
                | (1 << 16)
                | (1 << 19)
                | (1 << 23)
                | (1 << 24)
                | (1 << 25)
                | (1 << 26);
            [eax, ebx, ecx, edx]
        }
        2 => [1, 0, 0, 0],
        4 => {
            // deterministic cache parameters: L1d 48 KiB 12-way, L1i 32 KiB 8-way, L2 2 MiB 16-way, L3 32 MiB 16-way
            let (ty, level, ways, sets): (u32, u32, u32, u32) = match sub {
                0 => (1, 1, 12, 64),
                1 => (2, 1, 8, 64),
                2 => (3, 2, 16, 2048),
                3 => (3, 3, 16, 32768),
                _ => return [0, 0, 0, 0],
            };
            [
                ty | (level << 5) | (1 << 8),
                63 | ((ways - 1) << 22),
                sets - 1,
                0,
            ]
        }
        7 if sub == 0 => {
            // EAX: highest subleaf 2. EBX: TSC_ADJUST. EDX: IBRS/IBPB (SPEC_CTRL), ARCH_CAPABILITIES
            [2, 1 << 1, 0, (1 << 26) | (1 << 29)]
        }
        // subleaf 2, EDX: BHI_CTRL. Linux 6.12.113 treats every CPU with Enhanced IBRS or the hypervisor bit as open to
        // branch history injection (BHI_NO no longer exempts); with BHI_CTRL it sets SPEC_CTRL.BHI_DIS_S once instead
        // of running a branch-history clearing loop at every system call entry
        7 if sub == 2 => [0, 0, 0, 1 << 4],
        0x8000_0000 => [0x8000_0008, 0, 0, 0],
        // LAHF/SAHF in 64-bit mode (x86-64-v2's, and every level's here); SYSCALL, NX, 1 GiB pages, RDTSCP, long mode
        0x8000_0001 => [
            0,
            0,
            1,
            (1 << 11) | (1 << 20) | (1 << 26) | (1 << 27) | (1 << 29),
        ],
        0x8000_0006 => [0, 0, (2048 << 16) | (0x8 << 12) | 64, 0],
        // invariant TSC
        0x8000_0007 => [0, 0, 0, 1 << 8],
        // physical address bits (the paging model's), 48 virtual
        0x8000_0008 => [(48 << 8) | crate::paging::PHYS_BITS as u32, 0, 0, 0],
        _ => [0, 0, 0, 0],
    }
}
