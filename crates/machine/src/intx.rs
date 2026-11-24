//! INTx without MSI: each device's pins wired to a machine's four interrupt lines, rotated by the device number (the
//! PCI bridge rule QEMU's machines follow): pin `p` (1..4, INTA..INTD) of device `d` is on line `(p - 1 + d) % 4`.

/// The line pin `pin` (1..4) of device `dev` is on.
pub fn line(dev: u8, pin: u32) -> usize {
    ((pin - 1 + dev as u32) % 4) as usize
}

/// The four lines, from the devices whose INTA is asserted.
pub fn lines(asserted: impl Iterator<Item = u8>) -> [bool; 4] {
    let mut l = [false; 4];
    for dev in asserted {
        l[line(dev, 1)] = true;
    }
    l
}
