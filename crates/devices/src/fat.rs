//! A FAT12 volume made in memory, with a label and a few files in its root directory, under long (VFAT) names: the
//! cloud-init "NoCloud" seed (`design/cloudimage-ja.md` 3.4) is one, labelled `CIDATA`, holding `meta-data`,
//! `user-data` and, if the user wrote them, `network-config` and `vendor-data`. It is 1 MiB, or as large as its files
//! need (larger clusters, up to about 127 MiB). Written from Microsoft's FAT specification (FAT: General Overview of On-Disk Format, 1.03). The whole
//! disk is the volume (no partition table), as cloud-init's seed volumes usually are.

const SECTOR: usize = 512;
/// The smallest volume: 1 MiB.
const MIN_SECTORS: usize = 2048;
/// FAT12 holds up to 4084 clusters; clusters grow (up to 64 sectors, 32 KiB) for larger files, so a volume holds up to
/// about 127 MiB.
const MAX_CLUSTERS: usize = 4084;
const MAX_SECTORS_PER_CLUSTER: usize = 64;
const RESERVED: usize = 1;
const FATS: usize = 2;
const ROOT_ENTRIES: usize = 64;
const ATTR_VOLUME_ID: u8 = 0x08;
const ATTR_ARCHIVE: u8 = 0x20;
const ATTR_LONG_NAME: u8 = 0x0f;

/// The sectors of one FAT for `clusters` clusters (1.5 bytes each, and the two reserved entries).
fn fat_sectors(clusters: usize) -> usize {
    ((clusters + 2) * 3).div_ceil(2).div_ceil(SECTOR)
}

/// The volume's shape for files of these sizes: (sectors per cluster, sectors of one FAT, clusters, sectors in all).
/// At least the smallest volume, exactly. None: too large.
fn shape(sizes: &[usize]) -> Option<(usize, usize, usize, usize)> {
    let root = ROOT_ENTRIES * 32 / SECTOR;
    let mut spc = 1;
    while spc <= MAX_SECTORS_PER_CLUSTER {
        let cluster = spc * SECTOR;
        let needed: usize = sizes.iter().map(|n| n.div_ceil(cluster)).sum();
        // (a FAT for the smallest volume's clusters at least: the smallest volume is then exactly its size)
        let fat = fat_sectors(needed.max(MIN_SECTORS / spc));
        let fixed = RESERVED + FATS * fat + root;
        let clusters = needed.max(MIN_SECTORS.saturating_sub(fixed) / spc);
        if clusters <= MAX_CLUSTERS && fat_sectors(clusters) <= fat {
            return Some((spc, fat, clusters, fixed + clusters * spc));
        }
        spc *= 2;
    }
    None
}

/// The short (8.3) name stored for file number `n`: `FILE0001` and no extension. The long name is what the files are
/// known by; the short one only has to be unique and valid.
fn short_name(n: usize) -> [u8; 11] {
    let mut s = [b' '; 11];
    s[..8].copy_from_slice(format!("FILE{:04}", n + 1).as_bytes());
    s
}

/// The checksum of a short name, which ties the long name's entries to it.
fn checksum(short: &[u8; 11]) -> u8 {
    short
        .iter()
        .fold(0u8, |sum, &c| sum.rotate_right(1).wrapping_add(c))
}

/// The long-name entries of `name` (in the order they are stored: the last part first), then the short entry.
fn entries(name: &str, short: [u8; 11], first_cluster: u16, size: u32) -> Vec<[u8; 32]> {
    let mut units: Vec<u16> = name.encode_utf16().collect();
    units.push(0);
    while !units.len().is_multiple_of(13) {
        units.push(0xffff);
    }
    let parts = units.len() / 13;
    let sum = checksum(&short);
    let mut out = Vec::new();
    for p in (0..parts).rev() {
        let mut e = [0u8; 32];
        e[0] = (p as u8 + 1) | if p == parts - 1 { 0x40 } else { 0 };
        e[11] = ATTR_LONG_NAME;
        e[13] = sum;
        let chars = &units[p * 13..p * 13 + 13];
        // the 13 characters sit at bytes 1..11, 14..26 and 28..32
        let places = (1..11)
            .step_by(2)
            .chain((14..26).step_by(2))
            .chain((28..32).step_by(2));
        for (c, at) in chars.iter().zip(places) {
            e[at..at + 2].copy_from_slice(&c.to_le_bytes());
        }
        out.push(e);
    }
    let mut e = [0u8; 32];
    e[..11].copy_from_slice(&short);
    e[11] = ATTR_ARCHIVE;
    // 2026-01-01 00:00 as the creation and modification time (the date: years since 1980, month, day)
    let date: u16 = ((2026 - 1980) << 9) | (1 << 5) | 1;
    for at in [16, 18, 24] {
        e[at..at + 2].copy_from_slice(&date.to_le_bytes());
    }
    e[26..28].copy_from_slice(&first_cluster.to_le_bytes());
    e[28..32].copy_from_slice(&size.to_le_bytes());
    out.push(e);
    out
}

/// A FAT12 volume labelled `label` (at most 11 characters, stored in capitals) holding `files` (name, contents) in its
/// root directory. None: they do not fit.
pub fn volume(label: &str, files: &[(&str, &[u8])]) -> Option<Vec<u8>> {
    let sizes: Vec<usize> = files.iter().map(|(_, d)| d.len()).collect();
    let (spc, fat, clusters, sectors) = shape(&sizes)?;
    let root = ROOT_ENTRIES * 32 / SECTOR;
    let data_start = RESERVED + FATS * fat + root;
    let cluster_bytes = spc * SECTOR;
    let mut img = vec![0u8; sectors * SECTOR];
    let mut name = [b' '; 11];
    for (k, b) in label.to_ascii_uppercase().bytes().take(11).enumerate() {
        name[k] = b;
    }

    // the boot sector and its BIOS parameter block
    let b = &mut img[..SECTOR];
    b[0..3].copy_from_slice(&[0xeb, 0x3c, 0x90]);
    b[3..11].copy_from_slice(b"TIDEMARK");
    b[11..13].copy_from_slice(&(SECTOR as u16).to_le_bytes());
    b[13] = spc as u8; // sectors per cluster
    b[14..16].copy_from_slice(&(RESERVED as u16).to_le_bytes());
    b[16] = FATS as u8;
    b[17..19].copy_from_slice(&(ROOT_ENTRIES as u16).to_le_bytes());
    if sectors < 0x1_0000 {
        b[19..21].copy_from_slice(&(sectors as u16).to_le_bytes());
    } else {
        // (more than 65535 sectors: the 32-bit count)
        b[32..36].copy_from_slice(&(sectors as u32).to_le_bytes());
    }
    b[21] = 0xf8; // a fixed disk
    b[22..24].copy_from_slice(&(fat as u16).to_le_bytes());
    b[24..26].copy_from_slice(&32u16.to_le_bytes()); // sectors per track
    b[26..28].copy_from_slice(&2u16.to_le_bytes()); // heads
    b[36] = 0x80; // drive number
    b[38] = 0x29; // the extended boot signature: the serial number, label and type follow
    b[39..43].copy_from_slice(&0x7469_6465u32.to_le_bytes());
    b[43..54].copy_from_slice(&name);
    b[54..62].copy_from_slice(b"FAT12   ");
    b[510] = 0x55;
    b[511] = 0xaa;

    // the files, each in clusters one after another from cluster 2
    let mut table: Vec<u16> = vec![0; clusters + 2];
    table[0] = 0xff8;
    table[1] = 0xfff;
    let mut dir: Vec<[u8; 32]> = Vec::new();
    let mut label_entry = [0u8; 32];
    label_entry[..11].copy_from_slice(&name);
    label_entry[11] = ATTR_VOLUME_ID;
    dir.push(label_entry);
    let mut next = 2usize;
    for (n, (fname, data)) in files.iter().enumerate() {
        let count = data.len().div_ceil(cluster_bytes);
        if next + count > clusters + 2 {
            return None;
        }
        let first = if count == 0 { 0 } else { next };
        for k in 0..count {
            let c = next + k;
            table[c] = if k + 1 == count {
                0xfff
            } else {
                (c + 1) as u16
            };
            let at = (data_start + (c - 2) * spc) * SECTOR;
            let piece = &data[k * cluster_bytes..((k + 1) * cluster_bytes).min(data.len())];
            img[at..at + piece.len()].copy_from_slice(piece);
        }
        next += count;
        dir.extend(entries(
            fname,
            short_name(n),
            first as u16,
            data.len() as u32,
        ));
    }
    if dir.len() > ROOT_ENTRIES {
        return None;
    }
    // the FAT, 12 bits an entry, twice
    let mut packed = vec![0u8; fat * SECTOR];
    for (k, &v) in table.iter().enumerate() {
        let at = k * 3 / 2;
        if k % 2 == 0 {
            packed[at] = v as u8;
            packed[at + 1] = (packed[at + 1] & 0xf0) | ((v >> 8) as u8 & 0x0f);
        } else {
            packed[at] = (packed[at] & 0x0f) | ((v << 4) as u8);
            packed[at + 1] = (v >> 4) as u8;
        }
    }
    for f in 0..FATS {
        let at = (RESERVED + f * fat) * SECTOR;
        img[at..at + packed.len()].copy_from_slice(&packed);
    }
    let root_at = (RESERVED + FATS * fat) * SECTOR;
    for (k, e) in dir.iter().enumerate() {
        img[root_at + 32 * k..root_at + 32 * k + 32].copy_from_slice(e);
    }
    Some(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Read the volume back as a FAT reader does: the parameters, the root directory with its long names, the chains.
    fn read_back(img: &[u8]) -> (String, Vec<(String, Vec<u8>)>) {
        let u16_at = |at: usize| u16::from_le_bytes([img[at], img[at + 1]]) as usize;
        let (bps, reserved, fats, root_entries, fat) = (
            u16_at(11),
            u16_at(14),
            img[16] as usize,
            u16_at(17),
            u16_at(22),
        );
        let root_at = (reserved + fats * fat) * bps;
        let data_at = root_at + root_entries * 32;
        let cluster = bps * img[13] as usize;
        let entry = |c: usize| {
            let at = reserved * bps + c * 3 / 2;
            let v = u16_at(at);
            if c % 2 == 0 { v & 0xfff } else { v >> 4 }
        };
        let mut label = String::new();
        let mut files = Vec::new();
        let mut long: Vec<u16> = Vec::new();
        for k in 0..root_entries {
            let e = &img[root_at + 32 * k..root_at + 32 * k + 32];
            if e[0] == 0 {
                break;
            }
            match e[11] {
                ATTR_LONG_NAME => {
                    let mut part: Vec<u16> = Vec::new();
                    for at in (1..11)
                        .step_by(2)
                        .chain((14..26).step_by(2))
                        .chain((28..32).step_by(2))
                    {
                        part.push(u16::from_le_bytes([e[at], e[at + 1]]));
                    }
                    part.extend(long);
                    long = part;
                }
                ATTR_VOLUME_ID => {
                    label = String::from_utf8(e[..11].to_vec())
                        .unwrap()
                        .trim_end()
                        .to_string()
                }
                _ => {
                    let end = long.iter().position(|&c| c == 0).unwrap_or(long.len());
                    let name = String::from_utf16(&long[..end]).unwrap();
                    long.clear();
                    let size = u32::from_le_bytes(e[28..32].try_into().unwrap()) as usize;
                    let mut c = u16::from_le_bytes([e[26], e[27]]) as usize;
                    let mut data = Vec::new();
                    while c >= 2 && c < 0xff8 {
                        data.extend_from_slice(
                            &img[data_at + (c - 2) * cluster..data_at + (c - 1) * cluster],
                        );
                        c = entry(c);
                    }
                    data.truncate(size);
                    files.push((name, data));
                }
            }
        }
        (label, files)
    }

    #[test]
    fn a_seed_volume_reads_back() {
        let user_data = "#cloud-config\n".repeat(80);
        let img = volume(
            "cidata",
            &[
                ("meta-data", b"instance-id: x\n"),
                ("user-data", user_data.as_bytes()),
            ],
        )
        .unwrap();
        assert_eq!(img.len(), 1 << 20);
        assert_eq!(&img[43..54], b"CIDATA     ");
        let (label, files) = read_back(&img);
        assert_eq!(label, "CIDATA");
        assert_eq!(
            files[0],
            ("meta-data".to_string(), b"instance-id: x\n".to_vec())
        );
        assert_eq!(files[1].0, "user-data");
        assert_eq!(files[1].1, user_data.as_bytes());
        // the two FATs are the same
        let fat = u16::from_le_bytes([img[22], img[23]]) as usize * SECTOR;
        assert_eq!(
            img[SECTOR..SECTOR + fat],
            img[SECTOR + fat..SECTOR + 2 * fat]
        );
    }

    /// Files larger than the smallest volume take larger clusters; past what FAT12 holds, there is no volume.
    #[test]
    fn a_volume_grows_with_its_files() {
        let big: Vec<u8> = (0..5_000_000u32).map(|k| (k * 7 % 251) as u8).collect();
        let img = volume("cidata", &[("user-data", &big), ("meta-data", b"x")]).unwrap();
        assert!(
            img.len() > 5_000_000 && img[13] > 1,
            "{} bytes, {} sectors a cluster",
            img.len(),
            img[13]
        );
        let (_, files) = read_back(&img);
        assert_eq!(files[0].1, big);
        assert_eq!(files[1].1, b"x");
        assert!(volume("x", &[("huge", &vec![1u8; 200 << 20])]).is_none());
    }

    /// dosfstools' checker and mtools' reader agree (when FSCK_VFAT and MTYPE name them).
    #[test]
    fn fsck_and_mtools_agree() {
        let (Some(fsck), Some(mtype)) = (std::env::var_os("FSCK_VFAT"), std::env::var_os("MTYPE"))
        else {
            eprintln!("FSCK_VFAT or MTYPE is not set: skipped");
            return;
        };
        let big = vec![b'#'; 3_000_000];
        for (n, files) in [
            vec![
                ("meta-data", &b"instance-id: x\n"[..]),
                ("user-data", &b"#cloud-config\nusers: []\n"[..]),
            ],
            vec![
                ("vendor-data", &big[..]),
                ("user-data", &b"#cloud-config\nusers: []\n"[..]),
            ],
        ]
        .into_iter()
        .enumerate()
        {
            check_with_tools(&fsck, &mtype, n, &volume("cidata", &files).unwrap());
        }
    }

    fn check_with_tools(fsck: &std::ffi::OsStr, mtype: &std::ffi::OsStr, n: usize, img: &[u8]) {
        let path = std::env::temp_dir().join(format!("tm-fat-{}-{n}.img", std::process::id()));
        std::fs::write(&path, &img).unwrap();
        let out = std::process::Command::new(&fsck)
            .arg("-n")
            .arg(&path)
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success(),
            "{text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let out = std::process::Command::new(&mtype)
            .arg("-i")
            .arg(&path)
            .arg("::user-data")
            .output()
            .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out.stdout),
            "#cloud-config\nusers: []\n",
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        std::fs::remove_file(&path).unwrap();
    }
}
