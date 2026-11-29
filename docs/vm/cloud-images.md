# Cloud images

A cloud image is a preinstalled disk that cloud-init sets up on first boot. **From a cloud image** uses the image
as the machine's disk, grows it to the size you pick, and attaches a cloud-init seed (NoCloud).

## Seed

You can write `user-data`, `meta-data`, `network-config` and `vendor-data` yourself. If you leave `user-data` or
`meta-data` empty, they are generated from the user name, password and SSH keys you enter, the same way Proxmox VE
does it.

## fw_cfg and SMBIOS

You can also pass:

- fw_cfg items, like QEMU's `-fw_cfg` (read by Ignition and systemd credentials)
- SMBIOS OEM strings, like QEMU's `-smbios type=11` (read by systemd credentials)
