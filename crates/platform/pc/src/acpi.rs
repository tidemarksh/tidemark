//! ACPI tables of the minimal machine (design/machine-ja.md 4): RSDP, XSDT, FADT (hardware-reduced ACPI), MADT, and a
//! DSDT whose AML describes the PCI host bridge, COM1 and the RTC. The DSDT's AML comes from acpi_tables (rust-vmm).

use crate::apic::{IOAPIC_BASE, LAPIC_BASE};
use crate::pc::{ACPI_RESET, ACPI_RESET_VALUE, ACPI_SLEEP_CTL, ACPI_SLEEP_STS};
use acpi_tables::Aml;
use acpi_tables::aml::{self, AddressSpace, AddressSpaceCacheable};

/// physical address of the tables (a reserved area below 1 MiB)
pub const ACPI_BASE: u64 = 0xe_0000;
pub const ACPI_SIZE: u64 = 0x2_0000;

const OEM_ID: &[u8; 6] = b"TIDEMK";
const OEM_TABLE: &[u8; 8] = b"TIDEMARK";

fn checksum(b: &[u8]) -> u8 {
    0u8.wrapping_sub(b.iter().fold(0u8, |a, x| a.wrapping_add(*x)))
}

fn header(sig: &[u8; 4], len: usize, rev: u8) -> Vec<u8> {
    let mut h = Vec::with_capacity(len);
    h.extend_from_slice(sig);
    h.extend_from_slice(&(len as u32).to_le_bytes());
    h.push(rev);
    h.push(0);
    h.extend_from_slice(OEM_ID);
    h.extend_from_slice(OEM_TABLE);
    h.extend_from_slice(&1u32.to_le_bytes());
    h.extend_from_slice(b"TDMK");
    h.extend_from_slice(&1u32.to_le_bytes());
    h
}

fn finish(mut t: Vec<u8>) -> Vec<u8> {
    let n = t.len() as u32;
    t[4..8].copy_from_slice(&n.to_le_bytes());
    t[9] = 0;
    t[9] = checksum(&t);
    t
}

/// generic address structure of an 8-bit I/O port
fn gas_io(port: u16) -> [u8; 12] {
    let mut g = [0u8; 12];
    g[0] = 1; // system I/O
    g[1] = 8;
    g[3] = 1; // byte access
    g[4..12].copy_from_slice(&(port as u64).to_le_bytes());
    g
}

fn dsdt() -> Vec<u8> {
    let mut body = Vec::new();
    // PCI host bridge: bus 0, the I/O ranges around the configuration ports, the 32-bit MMIO window
    let bus = AddressSpace::<u16>::new_bus_number(0, 0xff);
    let io_lo = AddressSpace::<u16>::new_io(0, 0xcf7, None);
    let cfg = aml::IO::new(0xcf8, 0xcf8, 1, 8);
    let io_hi = AddressSpace::<u16>::new_io(0xd00, 0xffff, None);
    let mmio = AddressSpace::<u32>::new_memory(
        AddressSpaceCacheable::NotCacheable,
        true,
        0xc000_0000,
        0xfebf_ffff,
        None,
    );
    let pci_crs = aml::ResourceTemplate::new(vec![&bus, &io_lo, &cfg, &io_hi, &mmio]);
    let pci_hid = aml::EISAName::new("PNP0A08");
    let pci_cid = aml::EISAName::new("PNP0A03");
    let zero = 0u8;
    let n_hid = aml::Name::new("_HID".into(), &pci_hid);
    let n_cid = aml::Name::new("_CID".into(), &pci_cid);
    let n_seg = aml::Name::new("_SEG".into(), &zero);
    let n_bbn = aml::Name::new("_BBN".into(), &zero);
    let n_uid = aml::Name::new("_UID".into(), &zero);
    let n_crs = aml::Name::new("_CRS".into(), &pci_crs);
    let pci = aml::Device::new(
        "PCI0".into(),
        vec![&n_hid, &n_cid, &n_seg, &n_bbn, &n_uid, &n_crs],
    );
    // COM1: ports 0x3f8-0x3ff, edge-triggered IRQ 4
    let com_io = aml::IO::new(0x3f8, 0x3f8, 0, 8);
    let com_irq = aml::Interrupt::new(true, true, false, false, 4);
    let com_crs = aml::ResourceTemplate::new(vec![&com_io, &com_irq]);
    let com_hid = aml::EISAName::new("PNP0501");
    let one = 1u8;
    let c_hid = aml::Name::new("_HID".into(), &com_hid);
    let c_uid = aml::Name::new("_UID".into(), &one);
    let c_crs = aml::Name::new("_CRS".into(), &com_crs);
    let com = aml::Device::new("COM1".into(), vec![&c_hid, &c_uid, &c_crs]);
    // CMOS RTC: ports 0x70-0x71
    let rtc_io = aml::IO::new(0x70, 0x70, 1, 2);
    let rtc_crs = aml::ResourceTemplate::new(vec![&rtc_io]);
    let rtc_hid = aml::EISAName::new("PNP0B00");
    let r_hid = aml::Name::new("_HID".into(), &rtc_hid);
    let r_crs = aml::Name::new("_CRS".into(), &rtc_crs);
    let rtc = aml::Device::new("RTC_".into(), vec![&r_hid, &r_crs]);
    let sb = aml::Scope::new("\\_SB_".into(), vec![&pci, &com, &rtc]);
    sb.to_aml_bytes(&mut body);
    // S5 (soft off): sleep type 5 for the hardware-reduced sleep control register
    let five = 5u8;
    let s5_pkg = aml::Package::new(vec![&five, &zero]);
    let s5 = aml::Name::new("\\_S5_".into(), &s5_pkg);
    s5.to_aml_bytes(&mut body);
    let mut t = header(b"DSDT", 36 + body.len(), 2);
    t.extend_from_slice(&body);
    finish(t)
}

fn fadt(dsdt_addr: u64) -> Vec<u8> {
    let mut t = header(b"FACP", 276, 6);
    t.resize(276, 0);
    t[40..44].copy_from_slice(&(dsdt_addr as u32).to_le_bytes());
    t[45] = 0; // preferred PM profile: unspecified
    t[108] = 0x32; // CMOS index of the century
    // IAPC_BOOT_ARCH: VGA not present (no legacy devices, no 8042, CMOS RTC present)
    t[109..111].copy_from_slice(&(1u16 << 2).to_le_bytes());
    // flags: WBINVD, PWR_BUTTON and SLP_BUTTON (no fixed buttons), RESET_REG_SUP, HW_REDUCED_ACPI
    let flags: u32 = 1 | (1 << 4) | (1 << 5) | (1 << 10) | (1 << 20);
    t[112..116].copy_from_slice(&flags.to_le_bytes());
    t[116..128].copy_from_slice(&gas_io(ACPI_RESET));
    t[128] = ACPI_RESET_VALUE;
    t[131] = 5; // FADT minor version
    t[140..148].copy_from_slice(&dsdt_addr.to_le_bytes());
    t[244..256].copy_from_slice(&gas_io(ACPI_SLEEP_CTL));
    t[256..268].copy_from_slice(&gas_io(ACPI_SLEEP_STS));
    t[268..276].copy_from_slice(b"TIDEMARK");
    finish(t)
}

/// (SMP) the ACPI multiprocessor wakeup mailbox (4 KiB, in the reserved firmware area): APs wait for it
pub const MAILBOX: u64 = 0xf_e000;

fn madt(n: usize) -> Vec<u8> {
    let mut t = header(b"APIC", 0, 5);
    t.extend_from_slice(&(LAPIC_BASE as u32).to_le_bytes());
    t.extend_from_slice(&0u32.to_le_bytes()); // no 8259 PICs
    // processor local APICs: UID k, APIC ID k, enabled
    for k in 0..n {
        t.extend_from_slice(&[0, 8, k as u8, k as u8, 1, 0, 0, 0]);
    }
    // multiprocessor wakeup (ACPI 6.4, type 16, version 0: no offlining): the APs start in 64-bit mode from the
    // mailbox (the CPU core models no real mode, so no INIT/SIPI)
    if n > 1 {
        t.extend_from_slice(&[16, 16, 0, 0, 0, 0, 0, 0]);
        t.extend_from_slice(&MAILBOX.to_le_bytes());
    }
    // I/O APIC: ID 1 at IOAPIC_BASE, GSI base 0
    t.extend_from_slice(&[1, 12, 1, 0]);
    t.extend_from_slice(&(IOAPIC_BASE as u32).to_le_bytes());
    t.extend_from_slice(&0u32.to_le_bytes());
    // local APIC NMI: all processors, LINT1
    t.extend_from_slice(&[4, 6, 0xff, 0, 0, 1]);
    finish(t)
}

/// The tables as one block to copy to ACPI_BASE, and the address of the RSDP.
pub fn tables() -> (Vec<u8>, u64) {
    tables_n(1)
}

/// the tables of a machine with `n` vCPUs
pub fn tables_n(n: usize) -> (Vec<u8>, u64) {
    let mut out = vec![0u8; 0x40];
    let place = |out: &mut Vec<u8>, t: Vec<u8>| -> u64 {
        while out.len() % 16 != 0 {
            out.push(0);
        }
        let a = ACPI_BASE + out.len() as u64;
        out.extend_from_slice(&t);
        a
    };
    let dsdt_addr = place(&mut out, dsdt());
    let fadt_addr = place(&mut out, fadt(dsdt_addr));
    let madt_addr = place(&mut out, madt(n));
    let mut xsdt = header(b"XSDT", 0, 1);
    xsdt.extend_from_slice(&fadt_addr.to_le_bytes());
    xsdt.extend_from_slice(&madt_addr.to_le_bytes());
    let xsdt_addr = place(&mut out, finish(xsdt));
    // RSDP (ACPI 2.0+): at the start of the block
    let mut r = [0u8; 36];
    r[..8].copy_from_slice(b"RSD PTR ");
    r[9..15].copy_from_slice(OEM_ID);
    r[15] = 2;
    r[20..24].copy_from_slice(&36u32.to_le_bytes());
    r[24..32].copy_from_slice(&xsdt_addr.to_le_bytes());
    r[8] = checksum(&r[..20]);
    r[32] = checksum(&r);
    out[..36].copy_from_slice(&r);
    assert!((out.len() as u64) <= ACPI_SIZE - 0x6000);
    (out, ACPI_BASE)
}
