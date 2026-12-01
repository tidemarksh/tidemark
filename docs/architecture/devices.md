# Devices

`crates/io/devices`, used by both kinds of machine. Devices access guest RAM only through `PhysMem`, so the engine sees
their writes.

## Bus

- `pci.rs`: PCI functions, configuration space, BARs, interrupts, saving.
- `ecam.rs`: the PCI Express configuration window.
- `intx.rs`: INTx lines without MSI.
- `fdt.rs`: device trees, for the Arm board and light machines.

## Devices

| Device              | Files                          | Used by                            |
| ------------------- | ------------------------------ | ---------------------------------- |
| virtio block        | `virtio/blk.rs`                | disks                              |
| virtio network      | `virtio/net.rs`                | network cards                      |
| virtio SCSI CD/DVD  | `virtio/scsi.rs`               | Arm board, light machines          |
| virtio console      | `virtio/console.rs`            | the terminal                       |
| virtio input        | `virtio/input.rs`              | keyboard, tablet                   |
| virtio GPU (2D, 3D) | `virtio/gpu.rs`, `virtio/gpu/` | the screen ([gpu.md](gpu.md))      |
| AHCI with CD/DVD    | `ahci.rs`, `mmc.rs`            | PC                                 |
| standard VGA        | `vga.rs`                       | PC                                 |
| 16550, PL011        | `ns16550.rs`, `pl011.rs`       | serial console                     |
| RTC, PL031          | `mc146818.rs`, `pl031.rs`      | time of day                        |
| PL061 GPIO          | `pl061.rs`                     | Arm power button                   |
| CFI flash           | `flash.rs`                     | UEFI variables                     |
| fw_cfg              | `fw_cfg.rs`                    | firmware configuration, user items |
| FAT12 volume        | `fat.rs`                       | cloud-init seed                    |

## Disks

Disks are qcow2 version 3 images (`qcow2/`) in the browser's storage. Imported images are converted. With
`QEMU_IMG` set, `cargo test -p tm-devices` checks images against `qemu-img`. Disk requests are served by the files
thread, so processors don't wait on storage.
