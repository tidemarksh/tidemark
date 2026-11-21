//! The CPU the guest sees: GenuineIntel family 6 model 0xFE (a model number Linux 6.12 has in
//! none of its per-model tables), x86-64-v1 plus what the kernel uses, no speculation bugs (IA32_ARCH_CAPABILITIES),
//! TSC and crystal frequencies in leaves 0x15 and 0x16, a hypervisor signature without paravirtual features.

/// TSC frequency (Hz) and the core crystal clock (Hz); the local APIC timer runs at the crystal clock
pub const TSC_HZ: u64 = 2_000_000_000;
pub const CRYSTAL_HZ: u64 = 25_000_000;

pub use tm_isa_x86_64::sys::msr::ARCH_CAPABILITIES;

fn s4(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// CPUID for vCPU `apic_id`; `apic_enabled` mirrors IA32_APIC_BASE.EN into leaf 1 EDX[9]
pub fn cpuid(leaf: u32, sub: u32, apic_id: u32, apic_enabled: bool) -> [u32; 4] {
    cpuid_n(leaf, sub, apic_id, apic_enabled, 1)
}

/// CPUID of a machine with `n` vCPUs: one package of `n` cores with one thread each (APIC IDs 0..n; leaf 1 EBX[23:16]
/// and HTT, leaf 4 EAX[31:26]); no leaf 0xB, so Linux takes the legacy topology from leaves 1 and 4
pub fn cpuid_n(leaf: u32, sub: u32, apic_id: u32, apic_enabled: bool, n: u32) -> [u32; 4] {
    let n = n.clamp(1, 64);
    let mut r = cpuid_one(leaf, sub, apic_id, apic_enabled);
    if n > 1 {
        match leaf {
            1 => {
                r[1] = (r[1] & !(0xff << 16)) | (n << 16);
                r[3] |= 1 << 28;
            }
            4 if r[0] != 0 => {
                // cores per package - 1 in bits 31:26; L3 shared by all cores (bits 25:14 = sharing - 1)
                r[0] |= (n - 1) << 26;
                if (r[0] >> 5) & 7 == 3 {
                    r[0] |= (n - 1) << 14;
                }
            }
            _ => {}
        }
    }
    r
}

fn cpuid_one(leaf: u32, sub: u32, apic_id: u32, apic_enabled: bool) -> [u32; 4] {
    match leaf {
        0 => [0x16, s4(b"Genu"), s4(b"ntel"), s4(b"ineI")],
        1 => {
            // family 6, extended model 0xF, model 0xE: display model 0xFE, stepping 0
            let eax = (0xF << 16) | (6 << 8) | (0xE << 4);
            let ebx = (apic_id << 24) | (1 << 16) | (8 << 8);
            // TSC_DEADLINE, RDRAND, hypervisor
            let ecx = (1 << 24) | (1 << 30) | (1 << 31);
            // FPU PSE TSC MSR PAE CX8 APIC SEP PGE CMOV PAT CLFSH MMX FXSR SSE SSE2 (MMX is part of the x86-64 baseline
            // glibc checks; the MMX instructions themselves are not in the semantics yet and raise #UD)
            let mut edx = (1 << 0)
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
            if !apic_enabled {
                edx &= !(1 << 9);
            }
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
        0x15 => [1, (TSC_HZ / CRYSTAL_HZ) as u32, CRYSTAL_HZ as u32, 0],
        0x16 => [
            (TSC_HZ / 1_000_000) as u32,
            (TSC_HZ / 1_000_000) as u32,
            100,
            0,
        ],
        0x4000_0000 => [0x4000_0001, s4(b"Tide"), s4(b"mark"), s4(b"VMM\0")],
        0x8000_0000 => [0x8000_0008, 0, 0, 0],
        // LAHF/SAHF in 64-bit mode; SYSCALL, NX, 1 GiB pages, RDTSCP, long mode
        0x8000_0001 => [
            0,
            0,
            1,
            (1 << 11) | (1 << 20) | (1 << 26) | (1 << 27) | (1 << 29),
        ],
        0x8000_0002..=0x8000_0004 => {
            let brand = b"Tidemark Virtual CPU @ 2.00GHz\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
            let o = ((leaf - 0x8000_0002) * 16) as usize;
            [
                s4(&brand[o..]),
                s4(&brand[o + 4..]),
                s4(&brand[o + 8..]),
                s4(&brand[o + 12..]),
            ]
        }
        0x8000_0006 => [0, 0, (2048 << 16) | (0x8 << 12) | 64, 0],
        // invariant TSC
        0x8000_0007 => [0, 0, 0, 1 << 8],
        // 40 physical, 48 virtual address bits
        0x8000_0008 => [(48 << 8) | 40, 0, 0, 0],
        _ => [0, 0, 0, 0],
    }
}

/// physical address bits: the paging model's
pub use tm_isa_x86_64::paging::PHYS_BITS;
