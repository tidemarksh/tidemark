# Disks

Disks are stored in the browser as qcow2 images and only take the space the guest has written.

On the **Storage** page you can:

- import disk images (qcow2 or raw), ISOs and cloud images, from a file or a URL
- export a disk as qcow2 or raw
- grow a disk (the guest then grows its partition; cloud-init does this on boot)
- import a Linux kernel and initrd as boot files
