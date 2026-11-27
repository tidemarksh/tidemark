//! The ACPI tables of the q35 machine: FACS, DSDT, FADT, MADT, MCFG, HPET and the XSDT, and the RSDP that points at
//! them.
//!
//! They are made from the machine's state (the PCI Express window the firmware placed, the power management block,
//! the memory). The pointers between them are kept as fixups, so that the same tables serve both ways in:
//!
//! - through fw_cfg to the firmware ([`Tables::loader`]): the firmware allocates the files, adds the addresses and
//!   computes the checksums (the commands of `etc/table-loader`);
//! - straight into memory for a kernel started without firmware ([`Tables::place`]).

use acpi_tables::Aml;
use acpi_tables::aml::{self, AddressSpace, AddressSpaceCacheable};

use crate::apic::{IOAPIC_BASE, LAPIC_BASE};
use crate::fw_cfg::loader;
use crate::hpet::{HPET_BASE, HPET_SIZE};

const OEM_ID: &[u8; 6] = b"TIDEMK";
const OEM_TABLE: &[u8; 8] = b"TIDEMARK";

pub const TABLES_FILE: &str = "etc/acpi/tables";
pub const RSDP_FILE: &str = "etc/acpi/rsdp";
pub const LOADER_FILE: &str = "etc/table-loader";

/// What the tables describe.
#[derive(Clone, Debug)]
pub struct Machine {
    pub cpus: usize,
    pub ioapic_id: u8,
    /// the power management block's base port
    pub pm_base: u16,
    /// the PCI Express configuration window (256 buses)
    pub pciexbar: u64,
    /// RAM below 4 GiB ends here
    pub low_mem: u64,
    /// the end of RAM above 4 GiB (4 GiB when there is none)
    pub high_mem_end: u64,
    /// the processor's physical address width
    pub phys_bits: u32,
}

fn checksum(b: &[u8]) -> u8 {
    0u8.wrapping_sub(b.iter().fold(0u8, |a, &x| a.wrapping_add(x)))
}

fn header(sig: &[u8; 4], rev: u8) -> Vec<u8> {
    let mut h = vec![0u8; 36];
    h[0..4].copy_from_slice(sig);
    h[8] = rev;
    h[10..16].copy_from_slice(OEM_ID);
    h[16..24].copy_from_slice(OEM_TABLE);
    h[24..28].copy_from_slice(&1u32.to_le_bytes());
    h[28..32].copy_from_slice(b"TDMK");
    h[32..36].copy_from_slice(&1u32.to_le_bytes());
    h
}

/// Set the length field (the checksum is computed when the tables are placed).
fn finish(mut t: Vec<u8>) -> Vec<u8> {
    let n = t.len() as u32;
    t[4..8].copy_from_slice(&n.to_le_bytes());
    t
}

/// A generic address structure of `bytes` I/O ports.
fn gas_io(port: u16, bytes: u8) -> [u8; 12] {
    let mut g = [0u8; 12];
    g[0] = 1;
    g[1] = bytes * 8;
    g[3] = match bytes {
        1 => 1,
        2 => 2,
        _ => 3,
    };
    g[4..12].copy_from_slice(&(port as u64).to_le_bytes());
    g
}

/// The 32-bit PCI memory window, as EDK2's OVMF chooses it on q35 (`PlatformMemMapInitialization`): from the
/// largest power of two that fits between the top of low RAM and 4 GiB, below 4 GiB, up to the PCI Express window.
pub fn pci32_window(m: &Machine) -> (u64, u64) {
    let room = (1u64 << 32) - m.low_mem;
    let size = 1u64 << (63 - room.leading_zeros());
    ((1u64 << 32) - size, m.pciexbar)
}

fn dsdt(m: &Machine) -> Vec<u8> {
    let (w32_lo, w32_hi) = pci32_window(m);
    let w64_lo = m.high_mem_end.max(1 << 32).next_multiple_of(1 << 30);
    let w64_hi = (1u64 << m.phys_bits) - 1;
    let bus = AddressSpace::<u16>::new_bus_number(0, 0xff);
    let cfg = aml::IO::new(0xcf8, 0xcf8, 1, 8);
    let io_lo = AddressSpace::<u16>::new_io(0, 0xcf7, None);
    let io_hi = AddressSpace::<u16>::new_io(0xd00, 0xffff, None);
    let vga = AddressSpace::<u32>::new_memory(
        AddressSpaceCacheable::Cacheable,
        true,
        0xa_0000,
        0xb_ffff,
        None,
    );
    let mem32 = AddressSpace::<u32>::new_memory(
        AddressSpaceCacheable::NotCacheable,
        true,
        w32_lo as u32,
        (w32_hi - 1) as u32,
        None,
    );
    let mem32_hi = AddressSpace::<u32>::new_memory(
        AddressSpaceCacheable::NotCacheable,
        true,
        (m.pciexbar + (256 << 20)) as u32,
        0xfebf_ffff,
        None,
    );
    let mem64 = AddressSpace::<u64>::new_memory(
        AddressSpaceCacheable::NotCacheable,
        true,
        w64_lo,
        w64_hi,
        None,
    );
    let crs = aml::ResourceTemplate::new(vec![
        &bus, &cfg, &io_lo, &io_hi, &vga, &mem32, &mem32_hi, &mem64,
    ]);
    // PCI interrupts: device d, pin p (INTA..INTD) to I/O APIC pin 16 + (d + p) mod 4
    let mut prt_entries: Vec<Vec<u64>> = Vec::new();
    for d in 1..32u64 {
        for p in 0..4u64 {
            prt_entries.push(vec![(d << 16) | 0xffff, p, 0, 16 + (d + p) % 4]);
        }
    }
    let prt_items: Vec<Vec<Box<dyn Aml>>> = prt_entries
        .iter()
        .map(|e| e.iter().map(|&v| Box::new(v) as Box<dyn Aml>).collect())
        .collect();
    let prt_pkgs: Vec<aml::Package> = prt_items
        .iter()
        .map(|e| aml::Package::new(e.iter().map(|b| b.as_ref()).collect()))
        .collect();
    let prt = aml::Package::new(prt_pkgs.iter().map(|p| p as &dyn Aml).collect());
    let zero = 0u8;
    let pci_hid = aml::EISAName::new("PNP0A08");
    let pci_cid = aml::EISAName::new("PNP0A03");
    let n = |name: &str, v: &dyn Aml| aml::Name::new(name.into(), v);
    let pci_names = [
        n("_HID", &pci_hid),
        n("_CID", &pci_cid),
        n("_ADR", &zero),
        n("_SEG", &zero),
        n("_UID", &zero),
        n("_BBN", &zero),
        n("_CRS", &crs),
        n("_PRT", &prt),
    ];
    let pci = aml::Device::new(
        "PCI0".into(),
        pci_names.iter().map(|x| x as &dyn Aml).collect(),
    );

    let isa_device = |name: &str, hid: &str, res: Vec<&dyn Aml>| -> Vec<u8> {
        let hid = aml::EISAName::new(hid);
        let crs = aml::ResourceTemplate::new(res);
        let h = aml::Name::new("_HID".into(), &hid);
        let c = aml::Name::new("_CRS".into(), &crs);
        let mut out = Vec::new();
        aml::Device::new(name.into(), vec![&h, &c]).to_aml_bytes(&mut out);
        out
    };
    let rtc_io = aml::IO::new(0x70, 0x70, 1, 2);
    let rtc_irq = aml::Interrupt::new(true, true, false, false, 8);
    let kbd_io0 = aml::IO::new(0x60, 0x60, 1, 1);
    let kbd_io1 = aml::IO::new(0x64, 0x64, 1, 1);
    let kbd_irq = aml::Interrupt::new(true, true, false, false, 1);
    let mou_irq = aml::Interrupt::new(true, true, false, false, 12);
    let hpet_mem = aml::Memory32Fixed::new(false, HPET_BASE as u32, HPET_SIZE as u32);
    let com_io = aml::IO::new(0x3f8, 0x3f8, 0, 8);
    let com_irq = aml::Interrupt::new(true, true, false, false, 4);
    let mut devices = Vec::new();
    devices.extend(isa_device("RTC_", "PNP0B00", vec![&rtc_io, &rtc_irq]));
    devices.extend(isa_device(
        "KBD_",
        "PNP0303",
        vec![&kbd_io0, &kbd_io1, &kbd_irq],
    ));
    devices.extend(isa_device("MOU_", "PNP0F13", vec![&mou_irq]));
    devices.extend(isa_device("COM1", "PNP0501", vec![&com_io, &com_irq]));
    devices.extend(isa_device("HPET", "PNP0103", vec![&hpet_mem]));
    // fw_cfg, as QEMU describes it (docs/specs/fw_cfg.rst: ACPI ID QEMU0002): the guest's kernel finds it here and
    // shows its files (/sys/firmware/qemu_fw_cfg), where Ignition and systemd read what the user gave the machine
    let fwcf_hid: aml::AmlStr = "QEMU0002";
    let fwcf_sta: aml::Byte = 0x0b;
    let fwcf_io = aml::IO::new(0x510, 0x510, 1, 0x0c);
    let fwcf_crs = aml::ResourceTemplate::new(vec![&fwcf_io]);
    let fwcf_names = [
        aml::Name::new("_HID".into(), &fwcf_hid),
        aml::Name::new("_STA".into(), &fwcf_sta),
        aml::Name::new("_CRS".into(), &fwcf_crs),
    ];
    aml::Device::new(
        "FWCF".into(),
        fwcf_names.iter().map(|x| x as &dyn Aml).collect(),
    )
    .to_aml_bytes(&mut devices);
    struct Raw(Vec<u8>);
    impl Aml for Raw {
        fn to_aml_bytes(&self, sink: &mut dyn acpi_tables::AmlSink) {
            sink.vec(&self.0);
        }
    }
    let raw = Raw(devices);
    let sb = aml::Scope::new("\\_SB_".into(), vec![&pci, &raw]);
    let mut body = Vec::new();
    sb.to_aml_bytes(&mut body);
    // S5 (soft off): SLP_TYP of the ICH9
    let s5_typ = crate::chipset::SLP_TYP_S5 as u8;
    let s5 = aml::Package::new(vec![&s5_typ, &s5_typ, &zero, &zero]);
    aml::Name::new("\\_S5_".into(), &s5).to_aml_bytes(&mut body);
    let mut t = header(b"DSDT", 2);
    t.extend_from_slice(&body);
    finish(t)
}

const FADT_FIRMWARE_CTRL: usize = 36;
const FADT_DSDT: usize = 40;

fn fadt(m: &Machine) -> Vec<u8> {
    let mut t = header(b"FACP", 6);
    t.resize(276, 0);
    let pm = m.pm_base;
    t[46..48].copy_from_slice(&9u16.to_le_bytes()); // SCI on ISA line 9
    // (no SMI command port: the block is in ACPI mode from the start)
    t[56..60].copy_from_slice(&(pm as u32).to_le_bytes()); // PM1a event
    t[64..68].copy_from_slice(&(pm as u32 + 4).to_le_bytes()); // PM1a control
    t[76..80].copy_from_slice(&(pm as u32 + 8).to_le_bytes()); // PM timer
    t[80..84].copy_from_slice(&(pm as u32 + 0x20).to_le_bytes()); // GPE0
    t[88] = 4;
    t[89] = 2;
    t[91] = 4;
    t[92] = 16;
    t[96..98].copy_from_slice(&0x0fffu16.to_le_bytes()); // no C2
    t[98..100].copy_from_slice(&0x0fffu16.to_le_bytes()); // no C3
    t[108] = 0x32; // CMOS index of the century
    // IAPC_BOOT_ARCH: legacy devices, an 8042
    t[109..111].copy_from_slice(&0x0003u16.to_le_bytes());
    // flags: WBINVD, C1 supported, no fixed sleep button, RESET_REG_SUP (the power button is a fixed feature)
    let flags: u32 = 1 | (1 << 2) | (1 << 5) | (1 << 10);
    t[112..116].copy_from_slice(&flags.to_le_bytes());
    t[116..128].copy_from_slice(&gas_io(0xcf9, 1));
    t[128] = 0x06;
    t[131] = 5;
    t[148..160].copy_from_slice(&gas_io(pm, 4));
    t[172..184].copy_from_slice(&gas_io(pm + 4, 2));
    t[208..220].copy_from_slice(&gas_io(pm + 8, 4));
    t[220..232].copy_from_slice(&gas_io(pm + 0x20, 16));
    t[268..276].copy_from_slice(b"TIDEMARK");
    finish(t)
}

fn madt(m: &Machine) -> Vec<u8> {
    let mut t = header(b"APIC", 5);
    t.extend_from_slice(&(LAPIC_BASE as u32).to_le_bytes());
    t.extend_from_slice(&1u32.to_le_bytes()); // PCAT_COMPAT: the 8259s are there
    for k in 0..m.cpus {
        t.extend_from_slice(&[0, 8, k as u8, k as u8, 1, 0, 0, 0]);
    }
    t.extend_from_slice(&[1, 12, m.ioapic_id, 0]);
    t.extend_from_slice(&(IOAPIC_BASE as u32).to_le_bytes());
    t.extend_from_slice(&0u32.to_le_bytes());
    // ISA line 0 (the 8254) is I/O APIC pin 2; line 9 (the SCI) is level-triggered, active high
    t.extend_from_slice(&[2, 10, 0, 0, 2, 0, 0, 0, 0, 0]);
    t.extend_from_slice(&[2, 10, 0, 9, 9, 0, 0, 0, 0x0d, 0]);
    // local APIC NMI: all processors, LINT1
    t.extend_from_slice(&[4, 6, 0xff, 0, 0, 1]);
    finish(t)
}

fn mcfg(m: &Machine) -> Vec<u8> {
    let mut t = header(b"MCFG", 1);
    t.extend_from_slice(&[0; 8]);
    t.extend_from_slice(&m.pciexbar.to_le_bytes());
    t.extend_from_slice(&0u16.to_le_bytes());
    t.extend_from_slice(&[0, 0xff, 0, 0, 0, 0]);
    finish(t)
}

fn hpet() -> Vec<u8> {
    let mut t = header(b"HPET", 1);
    // the event timer block's ID: GCAP_ID's low half (revision 1, 3 timers, 64-bit, legacy route capable, Intel)
    t.extend_from_slice(&(0x8086_a201u32).to_le_bytes());
    // its registers: a 64-bit memory address
    t.extend_from_slice(&[0, 64, 0, 0]);
    t.extend_from_slice(&HPET_BASE.to_le_bytes());
    t.push(0); // HPET number
    t.extend_from_slice(&0x80u16.to_le_bytes()); // the smallest periodic tick
    t.push(0); // no page protection
    finish(t)
}

fn facs() -> Vec<u8> {
    let mut t = vec![0u8; 64];
    t[0..4].copy_from_slice(b"FACS");
    t[4..8].copy_from_slice(&64u32.to_le_bytes());
    t[32] = 2;
    t
}

/// Which file a pointer is in, or points into.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum File {
    Tables,
    Rsdp,
}

/// A field of `size` bytes at `at` in `file` that is to hold the address of `target` plus its current value.
#[derive(Clone, Copy, Debug)]
struct Pointer {
    file: File,
    at: usize,
    size: u8,
    target: File,
}

/// A checksum byte at `result` over `start..start + len` in `file`.
#[derive(Clone, Copy, Debug)]
struct Checksum {
    file: File,
    result: usize,
    start: usize,
    len: usize,
}

pub struct Tables {
    pub tables: Vec<u8>,
    pub rsdp: Vec<u8>,
    pointers: Vec<Pointer>,
    checksums: Vec<Checksum>,
}

/// Make the tables of machine `m`. Their sizes depend only on the number of processors, so that the firmware can be
/// told the sizes before the tables are made again with the final state.
pub fn build(m: &Machine) -> Tables {
    let mut out = Vec::new();
    let mut pointers = Vec::new();
    let mut checksums = Vec::new();
    let mut place = |out: &mut Vec<u8>, t: Vec<u8>, align: usize, checked: bool| -> usize {
        out.resize(out.len().next_multiple_of(align), 0);
        let at = out.len();
        if checked {
            checksums.push(Checksum {
                file: File::Tables,
                result: at + 9,
                start: at,
                len: t.len(),
            });
        }
        out.extend_from_slice(&t);
        at
    };
    let facs_at = place(&mut out, facs(), 64, false);
    let dsdt_at = place(&mut out, dsdt(m), 16, true);
    let fadt_at = place(&mut out, fadt(m), 16, true);
    let madt_at = place(&mut out, madt(m), 16, true);
    let mcfg_at = place(&mut out, mcfg(m), 16, true);
    let hpet_at = place(&mut out, hpet(), 16, true);
    let mut xsdt = header(b"XSDT", 1);
    for at in [fadt_at, madt_at, mcfg_at, hpet_at] {
        xsdt.extend_from_slice(&(at as u64).to_le_bytes());
    }
    let xsdt_at = place(&mut out, finish(xsdt), 16, true);
    // the pointers inside the FADT and the XSDT, relative to the tables file; the FADT's are listed first, so that
    // a firmware that installs the tables in the order it finds them sees the FACS and the DSDT first
    out[fadt_at + FADT_FIRMWARE_CTRL..fadt_at + FADT_FIRMWARE_CTRL + 4]
        .copy_from_slice(&(facs_at as u32).to_le_bytes());
    out[fadt_at + FADT_DSDT..fadt_at + FADT_DSDT + 4]
        .copy_from_slice(&(dsdt_at as u32).to_le_bytes());
    let tables_ptr = |at: usize, size: u8| Pointer {
        file: File::Tables,
        at,
        size,
        target: File::Tables,
    };
    pointers.push(tables_ptr(fadt_at + FADT_FIRMWARE_CTRL, 4));
    pointers.push(tables_ptr(fadt_at + FADT_DSDT, 4));
    for k in 0..4 {
        pointers.push(tables_ptr(xsdt_at + 36 + 8 * k, 8));
    }
    // the RSDP (ACPI 2.0): the XSDT's address, both checksums
    let mut rsdp = vec![0u8; 36];
    rsdp[..8].copy_from_slice(b"RSD PTR ");
    rsdp[9..15].copy_from_slice(OEM_ID);
    rsdp[15] = 2;
    rsdp[20..24].copy_from_slice(&36u32.to_le_bytes());
    rsdp[24..32].copy_from_slice(&(xsdt_at as u64).to_le_bytes());
    pointers.push(Pointer {
        file: File::Rsdp,
        at: 24,
        size: 8,
        target: File::Tables,
    });
    checksums.push(Checksum {
        file: File::Rsdp,
        result: 8,
        start: 0,
        len: 20,
    });
    checksums.push(Checksum {
        file: File::Rsdp,
        result: 32,
        start: 0,
        len: 36,
    });
    Tables {
        tables: out,
        rsdp,
        pointers,
        checksums,
    }
}

impl Tables {
    /// The commands for the firmware's table loader (`etc/table-loader`).
    pub fn loader(&self) -> Vec<u8> {
        let name = |f: File| match f {
            File::Tables => TABLES_FILE,
            File::Rsdp => RSDP_FILE,
        };
        let mut l = Vec::new();
        loader::allocate(&mut l, RSDP_FILE, 16, loader::ZONE_FSEG);
        loader::allocate(&mut l, TABLES_FILE, 64, loader::ZONE_HIGH);
        for p in &self.pointers {
            loader::add_pointer(&mut l, name(p.file), name(p.target), p.at as u32, p.size);
        }
        for c in &self.checksums {
            loader::add_checksum(
                &mut l,
                name(c.file),
                c.result as u32,
                c.start as u32,
                c.len as u32,
            );
        }
        l
    }

    /// The tables and the RSDP with absolute addresses, for the tables placed at `tables_at` and the RSDP at
    /// `rsdp_at`.
    pub fn place(mut self, tables_at: u64, rsdp_at: u64) -> (Vec<u8>, Vec<u8>) {
        for p in &self.pointers {
            let base = match p.target {
                File::Tables => tables_at,
                File::Rsdp => rsdp_at,
            };
            let buf = match p.file {
                File::Tables => &mut self.tables,
                File::Rsdp => &mut self.rsdp,
            };
            let n = p.size as usize;
            let mut b = [0u8; 8];
            b[..n].copy_from_slice(&buf[p.at..p.at + n]);
            let v = u64::from_le_bytes(b).wrapping_add(base);
            buf[p.at..p.at + n].copy_from_slice(&v.to_le_bytes()[..n]);
        }
        for c in &self.checksums {
            let buf = match c.file {
                File::Tables => &mut self.tables,
                File::Rsdp => &mut self.rsdp,
            };
            buf[c.result] = 0;
            buf[c.result] = checksum(&buf[c.start..c.start + c.len]);
        }
        (self.tables, self.rsdp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine() -> Machine {
        Machine {
            cpus: 2,
            ioapic_id: 1,
            pm_base: 0x600,
            pciexbar: 0xe000_0000,
            low_mem: 1 << 30,
            high_mem_end: 1 << 32,
            phys_bits: 40,
        }
    }

    #[test]
    fn placed_tables_are_consistent() {
        let t = build(&machine());
        let size = (t.tables.len(), t.rsdp.len());
        // the sizes do not depend on the PCI Express window or the memory
        let other = build(&Machine {
            pciexbar: 0xb000_0000,
            low_mem: 3 << 29,
            ..machine()
        });
        assert_eq!(size, (other.tables.len(), other.rsdp.len()));
        let loader = t.loader();
        assert_eq!(loader.len() % 128, 0);
        let (tables, rsdp) = t.place(0x7fe0_0000, 0xf_0000);
        assert_eq!(checksum(&rsdp[..20]), 0);
        assert_eq!(checksum(&rsdp), 0);
        let xsdt = u64::from_le_bytes(rsdp[24..32].try_into().unwrap()) - 0x7fe0_0000;
        let x = &tables[xsdt as usize..];
        assert_eq!(&x[..4], b"XSDT");
        let len = u32::from_le_bytes(x[4..8].try_into().unwrap()) as usize;
        assert_eq!(checksum(&x[..len]), 0);
        let mut sigs = Vec::new();
        for k in 0..(len - 36) / 8 {
            let at =
                u64::from_le_bytes(x[36 + 8 * k..44 + 8 * k].try_into().unwrap()) - 0x7fe0_0000;
            let t = &tables[at as usize..];
            let l = u32::from_le_bytes(t[4..8].try_into().unwrap()) as usize;
            assert_eq!(checksum(&t[..l]), 0, "{:?}", std::str::from_utf8(&t[..4]));
            sigs.push(std::str::from_utf8(&t[..4]).unwrap().to_string());
            if &t[..4] == b"FACP" {
                let dsdt = u32::from_le_bytes(t[40..44].try_into().unwrap()) as u64 - 0x7fe0_0000;
                assert_eq!(&tables[dsdt as usize..dsdt as usize + 4], b"DSDT");
                let facs = u32::from_le_bytes(t[36..40].try_into().unwrap()) as u64 - 0x7fe0_0000;
                assert_eq!(&tables[facs as usize..facs as usize + 4], b"FACS");
            }
        }
        assert_eq!(sigs, ["FACP", "APIC", "MCFG", "HPET"]);
    }

    /// fw_cfg is described as QEMU does: _HID "QEMU0002" (a string), the ports 0x510 to 0x51b.
    #[test]
    fn the_dsdt_describes_fw_cfg() {
        let d = dsdt(&machine());
        let at = d
            .windows(4)
            .position(|w| w == b"FWCF")
            .expect("the FWCF device");
        let after = &d[at..];
        let hid = after
            .windows(9)
            .position(|w| w == b"QEMU0002\0")
            .expect("its _HID");
        assert_eq!(after[hid - 1], 0x0d, "a string");
        // the IO descriptor: decode16, 0x510 to 0x510, alignment 1, 12 ports
        assert!(
            after
                .windows(8)
                .any(|w| w == [0x47, 0x01, 0x10, 0x05, 0x10, 0x05, 0x01, 0x0c])
        );
    }

    #[test]
    fn the_pci_window_follows_ovmf() {
        assert_eq!(pci32_window(&machine()), (0x8000_0000, 0xe000_0000));
        assert_eq!(
            pci32_window(&Machine {
                low_mem: 0x7000_0000,
                ..machine()
            }),
            (0x8000_0000, 0xe000_0000)
        );
    }
}
