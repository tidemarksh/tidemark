//! Direct boot of a Linux bzImage by the 64-bit boot protocol: the machine plays the boot loader.

use crate::acpi::{ACPI_BASE, ACPI_SIZE};
use tm_isa_x86_64::arch::{ArchState, DescriptorTable, Segment, cr0, cr4, efer, gpr, seg};
use tm_isa_x86_64::sys::exc::{ATTR_CODE64_K, ATTR_DATA_K};
use tm_memory::PhysMem;

pub const BOOT_PARAMS: u64 = 0x7000;
pub const CMDLINE: u64 = 0x2_0000;
pub const GDT: u64 = 0x500;
pub const PML4: u64 = 0x1_0000;
pub const STACK: u64 = 0x6ff0;

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}
fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

pub struct BootInfo {
    pub load_addr: u64,
    pub entry: u64,
    pub initrd_addr: u64,
    pub protocol: u16,
}

/// Place the kernel, the initramfs, the command line, boot_params, the ACPI tables, a GDT and an identity map in
/// RAM (`ram` bytes from guest-physical 0), and return the state of the boot processor at the kernel's 64-bit entry.
/// (`cpus`: the number of processors the ACPI tables describe; the others than the first wait for the operating
/// system in the firmware, see [`ap_start`])
pub fn load_linux(
    mem: &PhysMem,
    ram: u64,
    cpus: usize,
    kernel: &[u8],
    initrd: &[u8],
    cmdline: &str,
) -> Result<(ArchState, BootInfo), String> {
    if kernel.len() < 0x1000 || u16_at(kernel, 0x1fe) != 0xaa55 || &kernel[0x202..0x206] != b"HdrS"
    {
        return Err("not a bzImage".into());
    }
    let version = u16_at(kernel, 0x206);
    if version < 0x020c {
        return Err(format!("boot protocol {:#x} too old", version));
    }
    let xload = u16_at(kernel, 0x236);
    if xload & 1 == 0 {
        return Err("the kernel has no 64-bit entry".into());
    }
    let setup_sects = if kernel[0x1f1] == 0 {
        4
    } else {
        kernel[0x1f1] as usize
    };
    let pm = (setup_sects + 1) * 512;
    let align = u32_at(kernel, 0x230) as u64;
    let init_size = u32_at(kernel, 0x260) as u64;
    let pref = u64_at(kernel, 0x258);
    let load = if pref != 0 && pref % align.max(1) == 0 {
        pref
    } else {
        0x100_0000
    };
    if load + init_size.max((kernel.len() - pm) as u64) > ram {
        return Err("not enough RAM for the kernel".into());
    }
    let wr = |a: u64, d: &[u8]| -> Result<(), String> {
        mem.write(a, d)
            .map_err(|_| format!("cannot place {} bytes at {:#x}", d.len(), a))
    };
    wr(load, &kernel[pm..])?;

    // initramfs at the top of RAM (4 KiB aligned), above the kernel's working area
    let initrd_addr = if initrd.is_empty() {
        0
    } else {
        (ram - initrd.len() as u64 - 0x10_0000) & !0xfff
    };
    if !initrd.is_empty() {
        if initrd_addr < load + init_size {
            return Err("not enough RAM for the initramfs".into());
        }
        wr(initrd_addr, initrd)?;
    }

    let mut cl = cmdline.as_bytes().to_vec();
    cl.push(0);
    if cl.len() > u32_at(kernel, 0x238) as usize + 1 {
        return Err("command line too long".into());
    }
    wr(CMDLINE, &cl)?;

    // boot_params: the setup header from the image, then the loader's fields
    let mut bp = vec![0u8; 4096];
    let hdr_end = 0x202 + kernel[0x201] as usize;
    bp[0x1f1..hdr_end].copy_from_slice(&kernel[0x1f1..hdr_end]);
    bp[0x210] = 0xff; // type_of_loader: undefined
    bp[0x228..0x22c].copy_from_slice(&(CMDLINE as u32).to_le_bytes());
    bp[0x218..0x21c].copy_from_slice(&(initrd_addr as u32).to_le_bytes());
    bp[0x21c..0x220].copy_from_slice(&(initrd.len() as u32).to_le_bytes());
    bp[0xc0..0xc4].copy_from_slice(&((initrd_addr >> 32) as u32).to_le_bytes());
    bp[0xc4..0xc8].copy_from_slice(&((initrd.len() as u64 >> 32) as u32).to_le_bytes());
    if version >= 0x020e {
        bp[0x70..0x78].copy_from_slice(&ACPI_BASE.to_le_bytes());
    }
    // e820: low RAM, the EBDA / BIOS area (ACPI tables), RAM from 1 MiB
    let e820: [(u64, u64, u32); 3] = [
        (0, 0x9_fc00, 1),
        (0x9_fc00, 0x10_0000 - 0x9_fc00, 2),
        (0x10_0000, ram - 0x10_0000, 1),
    ];
    debug_assert!(ACPI_BASE + ACPI_SIZE <= 0x10_0000);
    bp[0x1e8] = e820.len() as u8;
    for (k, &(a, s, t)) in e820.iter().enumerate() {
        let o = 0x2d0 + 20 * k;
        bp[o..o + 8].copy_from_slice(&a.to_le_bytes());
        bp[o + 8..o + 16].copy_from_slice(&s.to_le_bytes());
        bp[o + 16..o + 20].copy_from_slice(&t.to_le_bytes());
    }
    wr(BOOT_PARAMS, &bp)?;

    // the tables are one block at ACPI_BASE (boot_params points at the RSDP, its first table)
    let (tables, rsdp) = crate::acpi::tables_n(cpus);
    debug_assert_eq!(rsdp, ACPI_BASE);
    wr(ACPI_BASE, &tables)?;
    if cpus > 1 {
        ap_firmware(mem)?;
    }

    // GDT: null, null, 0x10 = 64-bit code, 0x18 = data
    let gdt: [u64; 4] = [0, 0, 0x00af_9a00_0000_ffff, 0x00cf_9200_0000_ffff];
    let mut gb = Vec::new();
    for d in gdt {
        gb.extend_from_slice(&d.to_le_bytes());
    }
    wr(GDT, &gb)?;

    // identity map of the low 4 GiB with 2 MiB pages: PML4 -> PDPT -> 4 page directories
    let pdpt = PML4 + 0x1000;
    let pd0 = PML4 + 0x2000;
    let mut t = vec![0u8; 0x6000];
    t[0..8].copy_from_slice(&(pdpt | 3).to_le_bytes());
    for k in 0..4u64 {
        let o = 0x1000 + 8 * k as usize;
        t[o..o + 8].copy_from_slice(&((pd0 + 0x1000 * k) | 3).to_le_bytes());
    }
    for e in 0..2048u64 {
        let o = 0x2000 + 8 * e as usize;
        t[o..o + 8].copy_from_slice(&((e << 21) | 0x83).to_le_bytes());
    }
    wr(PML4, &t)?;

    // the CPU in 64-bit mode, interrupts off
    let mut cpu = ArchState::default();
    let s = &mut cpu.sys;
    s.cr0 = cr0::PE | cr0::MP | cr0::ET | cr0::NE | cr0::WP | cr0::PG;
    s.cr4 = cr4::PAE;
    s.efer = efer::LME | efer::LMA;
    s.cr3 = PML4;
    s.gdtr = DescriptorTable {
        limit: (gdt.len() * 8 - 1) as u16,
        base: GDT,
    };
    s.idtr = DescriptorTable { limit: 0, base: 0 };
    cpu.seg[seg::CS] = Segment {
        selector: 0x10,
        attr: ATTR_CODE64_K,
        limit: 0xffff_ffff,
        base: 0,
    };
    for r in [seg::DS, seg::ES, seg::SS, seg::FS, seg::GS] {
        cpu.seg[r] = Segment {
            selector: 0x18,
            attr: ATTR_DATA_K,
            limit: 0xffff_ffff,
            base: 0,
        };
    }
    cpu.rflags = 2;
    cpu.gpr = [0; 16];
    cpu.gpr[gpr::RSI] = BOOT_PARAMS;
    cpu.gpr[gpr::RSP] = STACK;
    cpu.rip = load + 0x200;
    Ok((
        cpu,
        BootInfo {
            load_addr: load,
            entry: load + 0x200,
            initrd_addr,
            protocol: version,
        },
    ))
}

/// The firmware state of the processors that are started later, in the reserved area below 1 MiB (which the e820
/// map keeps the operating system out of): a flat GDT and an identity map of the low 1 GiB with 2 MiB pages.
pub const AP_GDT: u64 = 0xf_a000;
pub const AP_PML4: u64 = 0xf_b000;

fn ap_firmware(mem: &PhysMem) -> Result<(), String> {
    let wr = |a: u64, d: &[u8]| {
        mem.write(a, d)
            .map_err(|_| format!("cannot place {} bytes at {a:#x}", d.len()))
    };
    let gdt: [u64; 4] = [0, 0, 0x00af_9a00_0000_ffff, 0x00cf_9200_0000_ffff];
    let mut gb = Vec::new();
    for d in gdt {
        gb.extend_from_slice(&d.to_le_bytes());
    }
    wr(AP_GDT, &gb)?;
    let mut t = vec![0u8; 0x3000];
    t[0..8].copy_from_slice(&((AP_PML4 + 0x1000) | 3).to_le_bytes());
    t[0x1000..0x1008].copy_from_slice(&((AP_PML4 + 0x2000) | 3).to_le_bytes());
    for e in 0..512u64 {
        let o = 0x2000 + 8 * e as usize;
        t[o..o + 8].copy_from_slice(&((e << 21) | 0x83).to_le_bytes());
    }
    wr(AP_PML4, &t)?;
    wr(crate::acpi::MAILBOX, &[0u8; 4096])
}

/// The ACPI multiprocessor wakeup mailbox: if the operating system has asked processor `apic_id` to start, the
/// address it is to start at. The command is then acknowledged (cleared), as the firmware does.
pub fn ap_wakeup(mem: &PhysMem, apic_id: u32) -> Option<u64> {
    let mut b = [0u8; 16];
    mem.read(crate::acpi::MAILBOX, &mut b).ok()?;
    let (command, id, vector) = (u16_at(&b, 0), u32_at(&b, 4), u64_at(&b, 8));
    if command != 1 || id != apic_id {
        return None;
    }
    mem.write(crate::acpi::MAILBOX, &[0, 0]).ok()?;
    Some(vector)
}

/// The state in which a processor leaves the firmware for the operating system's wakeup vector: 64-bit mode,
/// identity-mapped, interrupts off.
pub fn ap_start(vector: u64) -> ArchState {
    let mut cpu = ArchState::default();
    let s = &mut cpu.sys;
    s.cr0 = cr0::PE | cr0::MP | cr0::ET | cr0::NE | cr0::WP | cr0::PG;
    s.cr4 = cr4::PAE;
    // NXE: Linux's 64-bit trampoline keeps the firmware's EFER and switches to its own page tables, whose entries
    // carry NX (reserved without NXE: a page fault at the first push)
    s.efer = efer::LME | efer::LMA | efer::NXE;
    s.cr3 = AP_PML4;
    s.gdtr = DescriptorTable {
        limit: 31,
        base: AP_GDT,
    };
    s.idtr = DescriptorTable { limit: 0, base: 0 };
    cpu.seg[seg::CS] = Segment {
        selector: 0x10,
        attr: ATTR_CODE64_K,
        limit: 0xffff_ffff,
        base: 0,
    };
    for r in [seg::DS, seg::ES, seg::SS, seg::FS, seg::GS] {
        cpu.seg[r] = Segment {
            selector: 0x18,
            attr: ATTR_DATA_K,
            limit: 0xffff_ffff,
            base: 0,
        };
    }
    cpu.rflags = 2;
    cpu.rip = vector;
    cpu
}
