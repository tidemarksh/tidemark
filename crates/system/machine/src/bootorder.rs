//! The firmware's boot order (the fw_cfg file `bootorder`) of a machine whose PCI devices are on a generic host.

use crate::BootKind;
use tm_devices::pci::{Bus, Function};

/// What the firmware tries to boot from, in the order given: the fw_cfg `bootorder`, as OpenFirmware paths as QEMU
/// writes them and EDK2's `QemuBootOrderLib` reads them (under `root`, the host's node, whose unit address is not
/// looked at; device `d` is function `d - 1`). `disks`: how many of the virtio disks are the guest's disks (those
/// after them, the cloud-init seed, are not booted from). A CD/DVD drive is LUN 0 of a virtio-scsi controller.
pub fn boot_order(kinds: &[BootKind], bus: &Bus, disks: usize, root: &str) -> Vec<u8> {
    let mut paths = Vec::new();
    for kind in kinds {
        match kind {
            BootKind::Disk => {
                for d in bus
                    .devs(|f| matches!(f, Function::Blk(_)))
                    .into_iter()
                    .take(disks)
                {
                    paths.push(format!("{root}/scsi@{d:x}/disk@0,0"));
                }
            }
            BootKind::Cdrom => {
                for d in bus.devs(|f| matches!(f, Function::Scsi(_))) {
                    paths.push(format!("{root}/scsi@{d:x}/channel@0/disk@0,0"));
                }
            }
            BootKind::Network => {
                for d in bus.devs(|f| matches!(f, Function::Net(_))) {
                    paths.push(format!("{root}/ethernet@{d:x}/ethernet-phy@0"));
                }
            }
        }
    }
    let mut out = paths.join("\n").into_bytes();
    out.push(0);
    out
}
