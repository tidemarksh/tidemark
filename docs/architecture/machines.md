# Machines (the system product)

A machine runs a whole operating system: firmware, devices, interrupt controllers and timers around the engine's
processors.

## What every machine kind provides

`crates/system/machine` (`tm-machine`):

- `Machine`: the machine as the scheduler sees it: time, the interrupts raised for the processors, the devices'
  work to do, power.
- `Build`: how a machine kind builds itself from a configuration (`Config`: processors, RAM, disks, CD/DVD drives,
  network cards, the screen, the CPU model, the boot), with what it reaches of the world (`Host`: a clock, the
  console, randomness).
- `Info`: what a kind offers the app (firmware, screens, CPU models), written as `machine.json` beside the kind's
  module: the app reads it, so it has no code per instruction set or kind.
- `state`: the saved form of a machine (Suspend): one CBOR document with the machine's kind and the form's version,
  the same for every kind.
- `smbios`: the SMBIOS tables (the machine's identity: its UUID, the OEM strings a user gives).

## Running one

`crates/system/vmm` (`tm-vmm`): each processor on a thread of its own (`smp.rs`) against one machine of any kind,
and a thread that holds the machine's files and serves its disks (`files.rs`). The machine's clock is the host's,
less the time it spent paused (`time.rs`).

## Machine kinds

`crates/system/platform/<kind>`; a kind is named `<instruction set>-<QEMU's name of the machine>`, and is what
QEMU's machine of that name is, so that firmware and operating systems know it.

- **`x86_64-q35`**: a PC with QEMU's q35 chipset (Intel Q35 and ICH9): the memory controller hub and the LPC bridge,
  ACPI tables (`acpi.rs`), the 8259s, the 8254, the HPET, the local APICs and the I/O APIC, the keyboard controller
  with a PS/2 keyboard and mouse, the CMOS RTC, COM1, fw_cfg, PCI Express with AHCI, virtio and VGA devices. CPUID's
  machine part (topology, APIC IDs, frequencies) is `cpuid.rs`. A Linux kernel can be started directly by the 64-bit
  boot protocol (`boot.rs`).
- **`aarch64-virt`**: QEMU's `virt` board with the same address map: GICv3 without an ITS, the generic timer, PSCI
  through HVC, a PL011 UART, a PL031 RTC, the generic PCI Express host (ECAM), a device tree.

Each kind's state for Suspend (`state.rs`) is every device's registers and the machine's own latches.

## Firmware

UEFI from EDK2, built unmodified at the commit named in `third_party/edk2/<kind>.toml` (OVMF for the PC, ArmVirtQemu
for the board), by `nix develop .#firmware --command cargo xtask firmware`, with its license notices next to it.
Each machine keeps its own UEFI variables. Booting through BIOS is not implemented.

## In the browser

`crates/system/wasm` (`tm-wasm`) builds one wasm module per machine kind (a feature each): the machine behind the
module's `tm_*` exports (`entry.rs`), on its instruction set's engine, which is a module of its own on the same
guest memory (`engine.rs`). It also works on disk images outside a running machine (`image.rs`: make one, import,
grow, read out) and reaches the browser's storage (OPFS) through the files the page opened for it (`storage.rs`).
The page's side is `packages/runtime` ([web.md](web.md)).

## Adding a machine kind

1. `crates/system/platform/<kind>`: implement `Machine`, `Build`, `Files`, the processors' platform trait of the
   instruction set, and `Info`; use the shared devices of `crates/io/devices`.
2. A feature in `crates/system/wasm` and `tools/run`.
3. Its firmware's settings in `third_party/edk2/<kind>.toml`, if it boots through UEFI.
4. The browser tests and the native tests take the kind as one of `TM_BROWSER_MACHINES` and `TM_NATIVE_MACHINES`.
