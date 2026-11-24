//! The SMBIOS tables of the machine (DMTF SMBIOS 3.x): what the operating system reads as the machine's identity
//! (the system's maker, product and UUID: Linux's DMI, cloud-init's identification, Windows), its processors and its
//! memory. Written from the DMTF specification (DSP0134).
//!
//! The firmware gets them through fw_cfg (`etc/smbios/smbios-anchor` and `etc/smbios/smbios-tables`, which EDK2's
//! OVMF installs, adding its own BIOS information); a kernel started directly finds them in memory, where Linux
//! looks for them (0xF0000 to 0xFFFFF).

/// What the tables describe.
#[derive(Clone, Debug)]
pub struct System {
    /// the machine's UUID, as written (RFC 4122 byte order)
    pub uuid: [u8; 16],
    pub cpus: usize,
    /// RAM below and above 4 GiB
    pub low: u64,
    pub high: u64,
    /// the processor: its speed (MHz), its ID (type 4's: x86's CPUID leaf 1 EAX and EDX), its family (type 4's
    /// code) and its version string
    pub mhz: u16,
    pub processor_id: u64,
    pub processor_family: u8,
    pub processor_version: &'static str,
    /// the OEM strings (type 11), as the user gave them (QEMU's `-smbios type=11`): systemd's credentials, for one
    pub oem_strings: Vec<String>,
}

pub const ANCHOR_FILE: &str = "etc/smbios/smbios-anchor";
pub const TABLES_FILE: &str = "etc/smbios/smbios-tables";
/// Where a kernel started directly finds them: the entry point, the structures after it.
pub const DIRECT_BASE: u64 = 0xf_0000;

const MAKER: &str = "Tidemark";

/// One structure: the formatted part (after its 4-byte header) and its strings.
struct Structure {
    kind: u8,
    handle: u16,
    data: Vec<u8>,
    strings: Vec<String>,
}

impl Structure {
    fn new(kind: u8, handle: u16) -> Structure {
        Structure {
            kind,
            handle,
            data: Vec::new(),
            strings: Vec::new(),
        }
    }
    fn u8(&mut self, v: u8) -> &mut Self {
        self.data.push(v);
        self
    }
    fn u16(&mut self, v: u16) -> &mut Self {
        self.data.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u32(&mut self, v: u32) -> &mut Self {
        self.data.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn u64(&mut self, v: u64) -> &mut Self {
        self.data.extend_from_slice(&v.to_le_bytes());
        self
    }
    fn bytes(&mut self, b: &[u8]) -> &mut Self {
        self.data.extend_from_slice(b);
        self
    }
    /// A string field: its number (0: none).
    fn str(&mut self, s: &str) -> &mut Self {
        if s.is_empty() {
            return self.u8(0);
        }
        self.strings.push(s.to_string());
        let n = self.strings.len() as u8;
        self.u8(n)
    }
    fn encode(&self, out: &mut Vec<u8>) {
        out.push(self.kind);
        out.push(4 + self.data.len() as u8);
        out.extend_from_slice(&self.handle.to_le_bytes());
        out.extend_from_slice(&self.data);
        if self.strings.is_empty() {
            out.extend_from_slice(&[0, 0]);
        } else {
            for s in &self.strings {
                out.extend_from_slice(s.as_bytes());
                out.push(0);
            }
            out.push(0);
        }
    }
}

/// The UUID as SMBIOS stores it: the first three fields little-endian (SMBIOS 2.6 and later).
fn smbios_uuid(u: &[u8; 16]) -> [u8; 16] {
    let mut b = *u;
    b[0..4].reverse();
    b[4..6].reverse();
    b[6..8].reverse();
    b
}

/// The structures, ending with the end-of-table structure.
pub fn tables(s: &System) -> Vec<u8> {
    let mut list = Vec::new();
    let version = env!("CARGO_PKG_VERSION");
    // type 1: the system
    let mut t1 = Structure::new(1, 0x100);
    t1.str(MAKER)
        .str("Tidemark VM")
        .str(version)
        .str("")
        .bytes(&smbios_uuid(&s.uuid));
    t1.u8(6).str("").str("Virtual Machine");
    list.push(t1);
    // type 3: the enclosure (other; safe; no security)
    let mut t3 = Structure::new(3, 0x300);
    t3.str(MAKER)
        .u8(0x01)
        .str(version)
        .str("")
        .str("")
        .u8(3)
        .u8(3)
        .u8(3)
        .u8(2)
        .u32(0);
    t3.u8(0).u8(0).u8(0).u8(0).str("");
    list.push(t3);
    // type 4: one processor package of `cpus` cores, one thread each
    let n = s.cpus.clamp(1, 255) as u16;
    let mut t4 = Structure::new(4, 0x400);
    t4.str("CPU 0")
        .u8(3)
        .u8(s.processor_family)
        .str(MAKER)
        .u64(s.processor_id);
    t4.str(s.processor_version)
        .u8(0)
        .u16(0)
        .u16(s.mhz)
        .u16(s.mhz)
        .u8(0x41)
        .u8(0x01);
    t4.u16(0xffff)
        .u16(0xffff)
        .u16(0xffff)
        .str("")
        .str("")
        .str("");
    t4.u8(n as u8).u8(n as u8).u8(n as u8);
    // characteristics: 64-bit capable, multi-core when it is
    t4.u16(0x04 | if n > 1 { 0x08 } else { 0 })
        .u16(0x01)
        .u16(n)
        .u16(n)
        .u16(n);
    list.push(t4);
    // type 16: the memory array (system memory, no error correction), one device
    let ram = s.low + s.high;
    let kib = ram >> 10;
    let mut t16 = Structure::new(16, 0x1000);
    t16.u8(0x01).u8(0x03).u8(0x03);
    if kib < 0x8000_0000 {
        t16.u32(kib as u32).u16(0xfffe).u16(1).u64(0);
    } else {
        t16.u32(0x8000_0000).u16(0xfffe).u16(1).u64(ram);
    }
    list.push(t16);
    // type 17: the memory device
    let mib = ram >> 20;
    let mut t17 = Structure::new(17, 0x1100);
    t17.u16(0x1000).u16(0xfffe).u16(64).u16(64);
    if mib < 0x7fff {
        t17.u16(mib as u16);
    } else {
        t17.u16(0x7fff);
    }
    t17.u8(0x09)
        .u8(0)
        .str("DIMM 0")
        .str("")
        .u8(0x07)
        .u16(0x0002)
        .u16(0)
        .str(MAKER)
        .str("")
        .str("")
        .str("");
    t17.u8(0)
        .u32(if mib < 0x7fff { 0 } else { mib as u32 })
        .u16(0)
        .u16(0)
        .u16(0)
        .u16(0);
    list.push(t17);
    // type 19: where the memory is mapped (below and above 4 GiB)
    let mut handle = 0x1300;
    for (start, len) in [(0u64, s.low), (1u64 << 32, s.high)] {
        if len == 0 {
            continue;
        }
        let mut t19 = Structure::new(19, handle);
        let (a, b) = (start >> 10, (start + len - 1) >> 10);
        if b < 0xffff_ffff {
            t19.u32(a as u32)
                .u32(b as u32)
                .u16(0x1000)
                .u8(1)
                .u64(0)
                .u64(0);
        } else {
            t19.u32(0xffff_ffff)
                .u32(0xffff_ffff)
                .u16(0x1000)
                .u8(1)
                .u64(start)
                .u64(start + len - 1);
        }
        list.push(t19);
        handle += 1;
    }
    // type 32: booted without errors
    let mut t32 = Structure::new(32, 0x2000);
    t32.bytes(&[0; 6]).u8(0);
    list.push(t32);
    // type 11: the OEM strings (a count, then the strings; empty strings cannot be stored and are left out)
    let oem: Vec<&String> = s
        .oem_strings
        .iter()
        .filter(|t| !t.is_empty())
        .take(255)
        .collect();
    if !oem.is_empty() {
        let mut t11 = Structure::new(11, 0xb00);
        t11.u8(oem.len() as u8);
        t11.strings = oem.iter().map(|t| t.replace('\0', "")).collect();
        list.push(t11);
    }
    list.push(Structure::new(127, 0x7f00));
    let mut out = Vec::new();
    for t in &list {
        t.encode(&mut out);
    }
    out
}

/// The machine's UUID from its id: the id itself when it is a UUID (`8-4-4-4-12` hex digits), else one made from it
/// (a version 8 UUID of a hash of the id: the same id gives the same UUID).
pub fn uuid_of(id: &str) -> [u8; 16] {
    let hex: String = id.chars().filter(|&c| c != '-').collect();
    if id.len() == 36 && hex.len() == 32 && hex.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut u = [0u8; 16];
        for (k, b) in u.iter_mut().enumerate() {
            *b = u8::from_str_radix(&hex[2 * k..2 * k + 2], 16).unwrap();
        }
        return u;
    }
    let fnv = |seed: u64| {
        id.bytes().fold(seed, |h, b| {
            (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3)
        })
    };
    let mut u = [0u8; 16];
    u[..8].copy_from_slice(&fnv(0xcbf2_9ce4_8422_2325).to_be_bytes());
    u[8..].copy_from_slice(&fnv(0x6c62_272e_07bb_0142).to_be_bytes());
    u[6] = (u[6] & 0x0f) | 0x80;
    u[8] = (u[8] & 0x3f) | 0x80;
    u
}

/// The SMBIOS 3.0 entry point for structures of `len` bytes at `address`.
pub fn anchor(len: usize, address: u64) -> Vec<u8> {
    let mut a = vec![0u8; 24];
    a[0..5].copy_from_slice(b"_SM3_");
    a[6] = 24;
    a[7] = 3;
    a[8] = 0;
    a[9] = 0;
    a[10] = 1;
    a[12..16].copy_from_slice(&(len as u32).to_le_bytes());
    a[16..24].copy_from_slice(&address.to_le_bytes());
    a[5] = 0u8.wrapping_sub(a.iter().fold(0u8, |s, &b| s.wrapping_add(b)));
    a
}

#[cfg(test)]
mod tests {
    use super::*;

    fn system() -> System {
        System {
            uuid: [
                0x12, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0, 1, 2, 3, 4, 5, 6, 7, 8,
            ],
            cpus: 4,
            low: 2 << 30,
            high: 6 << 30,
            mhz: 2000,
            processor_id: 0xf06e0 | 0x178bfbff << 32,
            processor_family: 0x01,
            processor_version: "Tidemark test",
            oem_strings: Vec::new(),
        }
    }

    /// Walk the structures as an operating system does: each header's length, then the strings up to a double NUL.
    fn walk(t: &[u8]) -> Vec<(u8, Vec<u8>, Vec<String>)> {
        let mut out = Vec::new();
        let mut at = 0;
        while at < t.len() {
            let (kind, len) = (t[at], t[at + 1] as usize);
            let data = t[at + 4..at + len].to_vec();
            let mut p = at + len;
            let mut strings = Vec::new();
            if t[p] == 0 && t[p + 1] == 0 {
                p += 2;
            } else {
                while t[p] != 0 {
                    let end = p + t[p..].iter().position(|&b| b == 0).unwrap();
                    strings.push(String::from_utf8(t[p..end].to_vec()).unwrap());
                    p = end + 1;
                }
                p += 1;
            }
            out.push((kind, data, strings));
            at = p;
            if kind == 127 {
                break;
            }
        }
        assert_eq!(at, t.len(), "ends with the end-of-table structure");
        out
    }

    #[test]
    fn structures_and_entry_point() {
        let t = tables(&system());
        let w = walk(&t);
        let kinds: Vec<u8> = w.iter().map(|s| s.0).collect();
        assert_eq!(kinds, [1, 3, 4, 16, 17, 19, 19, 32, 127]);
        // type 1: 27 bytes (SMBIOS 2.4 and later), the UUID with its first three fields little-endian
        assert_eq!(w[0].1.len() + 4, 0x1b);
        assert_eq!(&w[0].1[4..8], &[0x78, 0x56, 0x34, 0x12]);
        assert_eq!(w[0].2[0], "Tidemark");
        // type 4: 48 bytes (3.0), four cores
        assert_eq!(w[2].1.len() + 4, 0x30);
        assert_eq!(w[2].1[35 - 4], 4);
        // type 17: 40 bytes (2.8), 8 GiB in MiB
        assert_eq!(w[4].1.len() + 4, 0x28);
        assert_eq!(u16::from_le_bytes([w[4].1[8], w[4].1[9]]), 8192);
        let a = anchor(t.len(), 0xf_0020);
        assert_eq!(a.iter().fold(0u8, |s, &b| s.wrapping_add(b)), 0);
        assert_eq!(
            u32::from_le_bytes(a[12..16].try_into().unwrap()) as usize,
            t.len()
        );
    }

    /// The OEM strings, as QEMU's `-smbios type=11` gives them: a count, then the strings (systemd reads its
    /// credentials there).
    #[test]
    fn oem_strings() {
        let strings = vec![
            "io.systemd.credential:mycred=hello".to_string(),
            String::new(),
            "second".to_string(),
        ];
        let t = tables(&System {
            oem_strings: strings,
            ..system()
        });
        let w = walk(&t);
        let t11 = w.iter().find(|s| s.0 == 11).expect("a type 11 structure");
        assert_eq!(t11.1, vec![2]);
        assert_eq!(t11.2, ["io.systemd.credential:mycred=hello", "second"]);
        assert!(
            walk(&tables(&system())).iter().all(|s| s.0 != 11),
            "none without strings"
        );
    }

    #[test]
    fn uuids_from_ids() {
        let u = uuid_of("12345678-9abc-def0-0102-030405060708");
        assert_eq!(u, system().uuid);
        let v = uuid_of("vm-1");
        assert_eq!(v, uuid_of("vm-1"));
        assert_ne!(v, uuid_of("vm-2"));
        assert_eq!((v[6] >> 4, v[8] >> 6), (8, 2));
    }
}
