# Disks and storage

The machines' disks are kept in the browser's storage (its origin-private file system), as qcow2 images: a disk
takes room only for what the guest wrote. The browser may ask before it lets the app keep much.

On the **Storage** page:

- **Import** a disk image (qcow2 or raw), an ISO, or a cloud image, from a file or from a URL (through the relay).
- **Export** a disk, as qcow2 or raw, to use it elsewhere (QEMU reads both).
- **Grow** a disk: it is made larger, never smaller; the guest grows its partition and file system itself
  (cloud-init does it on boot).
- Import **boot files** (a Linux kernel and an initial RAM disk) for a machine that starts a kernel directly.
