//! The configuration window of a PCI Express host (ECAM): one 4 KiB page per bus, device and function.

/// (bus, device, function, register) of an offset in the window.
pub fn decode(off: u64) -> (u32, u32, u32, u32) {
    (
        (off >> 20) as u32,
        ((off >> 15) & 31) as u32,
        ((off >> 12) & 7) as u32,
        (off & 0xfff) as u32,
    )
}

/// The `size`-byte part at `reg` of a configuration dword.
pub fn part(dword: u32, reg: u32, size: u32) -> u32 {
    let v = dword >> ((reg & 3) * 8);
    if size >= 4 {
        v
    } else {
        v & ((1 << (8 * size)) - 1)
    }
}
