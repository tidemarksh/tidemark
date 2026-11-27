//! CPUID as the machine answers it: the CPU's own leaves (`tm_cpu_x86_64::model`) with what the machine decides: the
//! topology (one package of n cores) and the APIC IDs, the TSC and crystal frequencies in leaves 0x15 and 0x16 (and
//! the brand that names the frequency), a hypervisor signature without paravirtual features.

/// TSC frequency (Hz) and the core crystal clock (Hz); the local APIC timer runs at the crystal clock
pub const TSC_HZ: u64 = 2_000_000_000;
pub const CRYSTAL_HZ: u64 = 25_000_000;

pub use tm_cpu_x86_64::sys::msr::ARCH_CAPABILITIES;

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
    let mut r = tm_cpu_x86_64::model::cpuid(leaf, sub);
    match leaf {
        1 => {
            // the APIC ID, one logical processor (more: `cpuid_n`), the hypervisor bit; the APIC as IA32_APIC_BASE.EN
            r[1] |= (apic_id << 24) | (1 << 16);
            r[2] |= 1 << 31;
            if !apic_enabled {
                r[3] &= !(1 << 9);
            }
        }
        0x15 => r = [1, (TSC_HZ / CRYSTAL_HZ) as u32, CRYSTAL_HZ as u32, 0],
        0x16 => {
            r = [
                (TSC_HZ / 1_000_000) as u32,
                (TSC_HZ / 1_000_000) as u32,
                100,
                0,
            ]
        }
        0x4000_0000 => r = [0x4000_0001, s4(b"Tide"), s4(b"mark"), s4(b"VMM\0")],
        0x8000_0002..=0x8000_0004 => {
            let brand = b"Tidemark Virtual CPU @ 2.00GHz\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";
            let o = ((leaf - 0x8000_0002) * 16) as usize;
            r = [
                s4(&brand[o..]),
                s4(&brand[o + 4..]),
                s4(&brand[o + 8..]),
                s4(&brand[o + 12..]),
            ];
        }
        _ => {}
    }
    r
}

/// physical address bits: the paging model's
pub use tm_cpu_x86_64::paging::PHYS_BITS;

#[cfg(test)]
mod tests {
    use super::*;

    /// Every leaf the guest can ask, for machines of 1 to 4 processors, pinned: the CPU the guest sees does not change
    /// unnoticed. (Print the value with `TM_CPUID_PRINT=1`.)
    #[test]
    fn the_cpu_the_guest_sees_is_pinned() {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let leaves = (0..0x20u32)
            .chain(0x4000_0000..0x4000_0004)
            .chain(0x8000_0000..0x8000_0010);
        for leaf in leaves {
            for sub in 0..5 {
                for n in 1..=4 {
                    for apic_id in 0..n {
                        for enabled in [false, true] {
                            for w in cpuid_n(leaf, sub, apic_id, enabled, n) {
                                for b in w.to_le_bytes() {
                                    h = (h ^ b as u64).wrapping_mul(0x100_0000_01b3);
                                }
                            }
                        }
                    }
                }
            }
        }
        if std::env::var_os("TM_CPUID_PRINT").is_some() {
            eprintln!("{h:#018x}");
        }
        assert_eq!(h, PINNED);
    }

    const PINNED: u64 = 0xb520_1c74_5305_995d;
}
