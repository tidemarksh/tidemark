# Machines

A machine runs a whole OS: firmware, devices, interrupt controllers and timers around the engine's processors.

## Common parts

`crates/system/machine`:

- `Machine`: what the scheduler needs (time, interrupts, device work, power).
- `Build`: builds a machine kind from a `Config` (processors, RAM, disks, drives, network cards, screen, CPU model,
  boot).
- `Info`: what a kind offers the app, written to `machine.json`.
- `state`: the Suspend format, one CBOR document for every kind.
- `smbios`: SMBIOS tables.

`crates/system/vmm` runs each processor on its own thread, plus a thread that serves the disks. The machine's clock
stops while it is paused.

## Kinds

Each kind matches the QEMU machine it is named after, so firmware and operating systems recognise it.

- `x86_64-q35`: a PC with the Q35 chipset: ACPI, 8259 PICs, 8254 PIT, HPET, local APICs and I/O APIC, PS/2
  keyboard and mouse, RTC, COM1, fw_cfg, PCI Express with AHCI, virtio and VGA. It can also boot a Linux kernel
  directly.
- `aarch64-virt`: QEMU's `virt` board: GICv3, generic timer, PSCI, PL011, PL031, PCI Express, a device tree.
- `riscv64-virt`: QEMU's `virt` board: PLIC, the time and `stimecmp`, SBI (answered by the machine), 16550,
  goldfish RTC, PCI Express, a device tree.

## Firmware

UEFI from EDK2, built unmodified from the commit in `third_party/edk2/<kind>.toml`. Each machine keeps its own UEFI
variables. BIOS boot is not implemented.

## In the browser

`crates/system/wasm` builds one module per kind. It runs on the engine's module and the same guest memory. It also
handles disk images when no machine runs (create, import, grow, export).

## Adding a machine kind

1. Create `crates/system/platform/<kind>` implementing `Machine`, `Build`, `Files`, `Info` and the processor's
   platform trait. Use the devices in `crates/io/devices`.
2. Add a feature in `crates/system/wasm` and `tools/run`.
3. Add `third_party/edk2/<kind>.toml` if it boots UEFI.
