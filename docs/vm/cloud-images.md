# Cloud images

A cloud image is a disk with an operating system already installed, made to be set up on its first boot by
cloud-init. **From a cloud image** makes the image a machine's disk (grown to the size chosen) and gives the
machine a cloud-init seed (the NoCloud data source: a small disk labelled `CIDATA`).

## The seed

Its four files are yours to write, and go as written: `user-data`, `meta-data`, `network-config`, `vendor-data`.
The `user-data` and `meta-data` you leave empty are made from the user you give in **Create VM**: a user name, a
password (kept only as a hash) and SSH keys, as Proxmox VE makes them.

## fw_cfg items and SMBIOS strings

A machine can also be given:

- **fw_cfg items** (`opt/...` names and their contents), as QEMU's `-fw_cfg`: Ignition (Fedora CoreOS, Flatcar)
  and systemd's credentials read them;
- **SMBIOS OEM strings** (type 11), as QEMU's `-smbios type=11`: systemd's credentials read them.
