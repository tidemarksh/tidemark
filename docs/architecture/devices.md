# Devices

`crates/io/devices` (`tm-devices`): the devices both products use. A device reaches guest RAM only through the
engine's port (`PhysMem`), so that the engine hears of what it writes (it may be code); it raises interrupts
through `Msi` (message-signalled) or a machine's lines, and reaches the disks through the files thread.

## The bus

- `pci.rs`: a PCI bus's functions, whatever the machine kind: configuration space, BARs, interrupts, saving and
  restoring.
- `ecam.rs`: the configuration window of a PCI Express host (one 4 KiB page per bus, device and function).
- `intx.rs`: INTx without MSI: each device's pins wired to the machine's four lines, rotated by the device number.
- `fdt.rs`: a flattened device tree, for the machines that describe themselves with one (the Arm board, the light
  machines).

## Devices

| Device                          | Files                          | Used by                                                                 |
| ------------------------------- | ------------------------------ | ----------------------------------------------------------------------- |
| virtio block (virtio 1.2)       | `virtio/blk.rs`                | both products: disks                                                    |
| virtio network card             | `virtio/net.rs`                | both: frames to the network thread                                      |
| virtio SCSI with a CD/DVD drive | `virtio/scsi.rs`               | the Arm board, light machines                                           |
| virtio console                  | `virtio/console.rs`            | the page's terminal (`hvc0`), with its size                             |
| virtio input (keyboard, tablet) | `virtio/input.rs`              | the screen's input                                                      |
| virtio GPU, 2D and 3D           | `virtio/gpu.rs`, `virtio/gpu/` | the screen; 3D through the GPU worker ([gpu.md](gpu.md))                |
| AHCI with ATAPI CD/DVD drives   | `ahci.rs`, `mmc.rs`            | the PC                                                                  |
| QEMU's standard VGA             | `vga.rs`                       | the PC's first screen                                                   |
| 16550A UART, PL011 UART         | `ns16550.rs`, `pl011.rs`       | the serial console                                                      |
| CMOS RTC, PL031 RTC             | `mc146818.rs`, `pl031.rs`      | the time of day                                                         |
| PL061 GPIO                      | `pl061.rs`                     | the Arm board's power button                                            |
| CFI flash                       | `flash.rs`                     | the UEFI variables                                                      |
| fw_cfg                          | `fw_cfg.rs`                    | how a machine describes itself to the firmware; the user's fw_cfg items |
| a FAT12 volume                  | `fat.rs`                       | the cloud-init seed (NoCloud, `CIDATA`)                                 |

The virtio devices share one transport (`virtio/mod.rs`: the modern interface on PCI, MSI-X, split virtqueues).
`screen.rs` is what a machine's module tells its page of the screen: words the page's draw loop reads.

## Disks

Disks are kept in the browser's storage (OPFS) in the qcow2 format, version 3, as QEMU defines it (`qcow2/`):
they take room only for what was written, grow, and are checked against QEMU's tools when `QEMU_IMG` names
`qemu-img` (`cargo test -p tm-devices`). Images made elsewhere are imported (`qcow2/source.rs`: versions 2 and 3,
compressed clusters, any cluster size) and written anew; raw images are converted. A machine's disk requests are
served by the thread that holds its files, so a processor never waits on storage.
