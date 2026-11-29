use super::*;

/// A small deterministic random number generator (xorshift64*).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

fn pattern(seed: u64, len: usize) -> Vec<u8> {
    let mut rng = Rng(seed | 1);
    (0..len).map(|_| rng.next() as u8).collect()
}

#[test]
fn a_new_image_reads_zeros_and_keeps_what_is_written() {
    let mut q = Qcow2::create(MemStorage::default(), 1 << 30).unwrap();
    let mut buf = vec![1u8; 200_000];
    q.read(12345, &mut buf).unwrap();
    assert!(buf.iter().all(|&b| b == 0));
    // across clusters, unaligned
    let data = pattern(1, 150_000);
    q.write(65_000, &data).unwrap();
    q.read(65_000, &mut buf[..150_000]).unwrap();
    assert_eq!(&buf[..150_000], &data[..]);
    q.flush().unwrap();
    let mut q = Qcow2::open(q.into_storage()).unwrap();
    q.read(65_000, &mut buf[..150_000]).unwrap();
    assert_eq!(&buf[..150_000], &data[..]);
    assert_eq!(q.check().unwrap(), CheckReport::default());
    assert!(matches!(
        q.read((1 << 30) - 10, &mut [0u8; 11]),
        Err(Error::OutOfRange)
    ));
}

#[test]
fn a_new_image_takes_little_room() {
    let q = Qcow2::create(MemStorage::default(), 80 << 30).unwrap();
    // header, refcount table, one refcount block, the L1 table: four clusters of 64 KiB
    assert_eq!(q.file_size(), 4 * 65536);
}

#[test]
fn discarding_everything_gives_the_room_back() {
    let mut q = Qcow2::create(MemStorage::default(), 64 << 20).unwrap();
    let empty = q.file_size();
    q.write(0, &pattern(2, 8 << 20)).unwrap();
    q.flush().unwrap();
    assert!(q.file_size() > empty + (8 << 20));
    q.discard(0, 64 << 20).unwrap();
    q.flush().unwrap();
    // the data clusters are gone; the L2 table made for them stays (it is at the end of the metadata)
    assert!(
        q.file_size() <= empty + 65536,
        "{} bytes left",
        q.file_size()
    );
    let mut buf = vec![1u8; 4096];
    q.read(4096, &mut buf).unwrap();
    assert!(buf.iter().all(|&b| b == 0));
    assert_eq!(q.check().unwrap(), CheckReport::default());
    // freed clusters are used again
    q.write(0, &pattern(3, 8 << 20)).unwrap();
    q.flush().unwrap();
    assert!(q.file_size() <= empty + 65536 + (8 << 20) + 65536);
    assert_eq!(q.check().unwrap(), CheckReport::default());
}

#[test]
fn zeroing_keeps_or_frees_clusters() {
    let mut q = Qcow2::create(MemStorage::default(), 16 << 20).unwrap();
    q.write(0, &pattern(4, 1 << 20)).unwrap();
    q.flush().unwrap();
    let full = q.file_size();
    // without unmap: the clusters stay; a partial cluster is written with zeros
    q.write_zeroes(1000, 200_000, false).unwrap();
    q.flush().unwrap();
    assert_eq!(q.file_size(), full);
    let mut buf = vec![1u8; 200_000];
    q.read(1000, &mut buf).unwrap();
    assert!(buf.iter().all(|&b| b == 0));
    let mut edge = [0u8; 1];
    q.read(999, &mut edge).unwrap();
    assert_eq!(edge[0], pattern(4, 1000)[999]);
    // a write into a zeroed cluster keeps zeros around it
    q.write(70_000, &[9u8; 10]).unwrap();
    let mut around = vec![1u8; 100];
    q.read(69_950, &mut around).unwrap();
    assert!(
        around[..50].iter().all(|&b| b == 0)
            && around[50..60].iter().all(|&b| b == 9)
            && around[60..].iter().all(|&b| b == 0)
    );
    // with unmap: whole clusters are freed
    q.write_zeroes(0, 1 << 20, true).unwrap();
    q.flush().unwrap();
    assert!(q.file_size() < full);
    assert_eq!(q.check().unwrap(), CheckReport::default());
}

/// Random reads, writes, zeros, discards and flushes against a plain copy of the disk; with a small L2 cache and
/// small clusters, so that tables leave the cache and several refcount blocks are made.
#[test]
fn random_use_matches_a_plain_copy() {
    for seed in 1..=8u64 {
        let size = 1u64 << 20;
        let mut q = Qcow2::create_with(MemStorage::default(), size, 10).unwrap();
        q.set_l2_cache_tables(3);
        let mut model = vec![0u8; size as usize];
        let mut rng = Rng(seed * 7919);
        for step in 0..3000u64 {
            let at = rng.below(size);
            let len = (1 + rng.below(3000)).min(size - at);
            match rng.below(12) {
                0..=5 => {
                    let data = pattern(seed * 1000 + step, len as usize);
                    q.write(at, &data).unwrap();
                    model[at as usize..(at + len) as usize].copy_from_slice(&data);
                }
                6 => {
                    q.write_zeroes(at, len, rng.below(2) == 0).unwrap();
                    model[at as usize..(at + len) as usize].fill(0);
                }
                7 => {
                    // whole clusters (discard leaves parts of clusters as they are)
                    let (a, l) = (at & !1023, ((len + 1023) & !1023).min(size - (at & !1023)));
                    q.discard(a, l).unwrap();
                    model[a as usize..(a + l) as usize].fill(0);
                }
                8 => q.flush().unwrap(),
                9 => {
                    q.flush().unwrap();
                    q = Qcow2::open(q.into_storage()).unwrap();
                    q.set_l2_cache_tables(3);
                }
                _ => {
                    let mut buf = vec![0u8; len as usize];
                    q.read(at, &mut buf).unwrap();
                    assert_eq!(
                        buf,
                        model[at as usize..(at + len) as usize],
                        "seed {seed} step {step}"
                    );
                }
            }
        }
        q.flush().unwrap();
        let mut whole = vec![0u8; size as usize];
        q.read(0, &mut whole).unwrap();
        assert_eq!(whole, model, "seed {seed}");
        let mut q = Qcow2::open(q.into_storage()).unwrap();
        assert_eq!(q.check().unwrap(), CheckReport::default(), "seed {seed}");
    }
}

/// A file that remembers every write, size change and flush, so that it can be cut off anywhere: what was flushed
/// stays, and of what came after the last flush, any part may have reached the disk.
#[derive(Default, Clone)]
struct RecordingStorage {
    now: MemStorage,
    log: Vec<Op>,
}

#[derive(Clone)]
enum Op {
    Write(u64, Vec<u8>),
    SetSize(u64),
    Flush,
}

impl Storage for RecordingStorage {
    fn size(&mut self) -> io::Result<u64> {
        self.now.size()
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.now.read_at(offset, buf)
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.log.push(Op::Write(offset, data.to_vec()));
        self.now.write_at(offset, data)
    }
    fn set_size(&mut self, size: u64) -> io::Result<()> {
        self.log.push(Op::SetSize(size));
        self.now.set_size(size)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.log.push(Op::Flush);
        Ok(())
    }
}

/// The file as it could be after stopping at log entry `cut`: everything up to the last flush before it, then a
/// random part of what followed, in order.
fn crashed(log: &[Op], cut: usize, rng: &mut Rng) -> MemStorage {
    let last_flush = log[..cut]
        .iter()
        .rposition(|op| matches!(op, Op::Flush))
        .map_or(0, |k| k + 1);
    let mut file = MemStorage::default();
    for (k, op) in log[..cut].iter().enumerate() {
        if k >= last_flush && rng.below(2) == 0 {
            continue;
        }
        match op {
            Op::Write(at, data) => file.write_at(*at, data).unwrap(),
            Op::SetSize(size) => file.set_size(*size).unwrap(),
            Op::Flush => {}
        }
    }
    file
}

#[test]
fn stopping_anywhere_leaves_a_consistent_image_with_the_flushed_data() {
    let size = 1u64 << 20;
    for seed in 1..=12u64 {
        let mut q = Qcow2::create_with(RecordingStorage::default(), size, 10).unwrap();
        q.set_l2_cache_tables(3);
        let mut rng = Rng(seed * 104_729);
        let mut model = vec![0u8; size as usize];
        // (log length when a flush of the image had returned, the disk's contents then)
        let mut flushed: Vec<(usize, Vec<u8>)> = vec![(q.storage.log.len(), model.clone())];
        // (log length when an operation began, the bytes it changed)
        let mut changes: Vec<(usize, u64, u64)> = Vec::new();
        for step in 0..600u64 {
            let at = rng.below(size);
            let len = (1 + rng.below(4000)).min(size - at);
            let began = q.storage.log.len();
            match rng.below(10) {
                0..=4 => {
                    let data = pattern(seed * 10_000 + step, len as usize);
                    q.write(at, &data).unwrap();
                    model[at as usize..(at + len) as usize].copy_from_slice(&data);
                    changes.push((began, at, len));
                }
                5 => {
                    q.write_zeroes(at, len, rng.below(2) == 0).unwrap();
                    model[at as usize..(at + len) as usize].fill(0);
                    changes.push((began, at, len));
                }
                6 => {
                    let (a, l) = (at & !1023, ((len + 1023) & !1023).min(size - (at & !1023)));
                    q.discard(a, l).unwrap();
                    model[a as usize..(a + l) as usize].fill(0);
                    changes.push((began, a, l));
                }
                _ => {
                    q.flush().unwrap();
                    flushed.push((q.storage.log.len(), model.clone()));
                }
            }
        }
        let log = q.into_storage().log;
        for _ in 0..60 {
            let cut = flushed[0].0 + rng.below((log.len() - flushed[0].0) as u64 + 1) as usize;
            let mut file = crashed(&log, cut, &mut rng);
            // what the guest was told is durable: the last flush that returned before the cut, less what was
            // changed after it began
            let (since, expected) = flushed.iter().rev().find(|(at, _)| *at <= cut).unwrap();
            let mut keep = vec![true; size as usize];
            for &(began, a, l) in &changes {
                if began >= *since {
                    keep[a as usize..(a + l) as usize].fill(false);
                }
            }
            let mut q = Qcow2::open(std::mem::take(&mut file))
                .unwrap_or_else(|e| panic!("seed {seed} cut {cut}: {e}"));
            let report = q.check().unwrap();
            assert!(
                report.errors.is_empty(),
                "seed {seed} cut {cut}: {:?}",
                report.errors
            );
            let mut now = vec![0u8; size as usize];
            q.read(0, &mut now).unwrap();
            for b in 0..size as usize {
                if keep[b] {
                    assert_eq!(now[b], expected[b], "seed {seed} cut {cut}: byte {b} lost");
                }
            }
            // and it can be used on: written, flushed, checked
            q.write(4096, &pattern(seed, 50_000)).unwrap();
            q.discard(0, 4096).unwrap();
            q.flush().unwrap();
            let report = q.check().unwrap();
            assert!(
                report.errors.is_empty(),
                "seed {seed} cut {cut} after use: {:?}",
                report.errors
            );
        }
    }
}

#[test]
fn what_is_not_supported_is_refused() {
    let image = Qcow2::create(MemStorage::default(), 1 << 20)
        .unwrap()
        .into_storage();
    let with = |at: usize, bytes: &[u8]| {
        let mut s = image.clone();
        s.data[at..at + bytes.len()].copy_from_slice(bytes);
        Qcow2::open(s).err().map(|e| e.to_string())
    };
    assert!(with(0, b"QFI\0").unwrap().contains("magic"));
    assert!(with(4, &2u32.to_be_bytes()).unwrap().contains("version 2"));
    assert!(
        with(8, &512u64.to_be_bytes())
            .unwrap()
            .contains("backing file")
    );
    assert!(
        with(32, &1u32.to_be_bytes())
            .unwrap()
            .contains("encryption")
    );
    assert!(with(60, &1u32.to_be_bytes()).unwrap().contains("snapshots"));
    assert!(
        with(72, &1u64.to_be_bytes())
            .unwrap()
            .contains("qemu-img check")
    );
    assert!(
        with(72, &16u64.to_be_bytes())
            .unwrap()
            .contains("incompatible")
    );
    assert!(
        with(96, &3u32.to_be_bytes())
            .unwrap()
            .contains("reference counts")
    );
    assert!(with(36, &0u32.to_be_bytes()).unwrap().contains("L1 table"));
    assert!(with(0, b"QFI\xfb").is_none());
    // a compressed cluster is refused when it is read
    let mut q = Qcow2::open(image.clone()).unwrap();
    q.write(0, &[1u8; 512]).unwrap();
    q.flush().unwrap();
    let mut s = q.into_storage();
    let l2_at =
        u64::from_be_bytes(s.data[3 * 65536..3 * 65536 + 8].try_into().unwrap()) & OFFSET_MASK;
    s.data[l2_at as usize] |= 0x40;
    let mut q = Qcow2::open(s).unwrap();
    assert!(matches!(
        q.read(0, &mut [0u8; 512]),
        Err(Error::Unsupported(_))
    ));
}

/// With QEMU's tools (set QEMU_IMG to qemu-img): images written here pass `qemu-img check` and convert to the same
/// bytes, and images qemu-img writes read the same here.
#[test]
fn qemu_img_agrees() {
    let Some(qemu_img) = std::env::var_os("QEMU_IMG") else {
        eprintln!("QEMU_IMG is not set: skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("tm-qcow2-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&std::ffi::OsStr]| {
        let out = std::process::Command::new(&qemu_img)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "qemu-img {args:?}: {}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let size = 256u64 << 20;
    let mut model = vec![0u8; size as usize];
    let mut rng = Rng(77);
    let ours = dir.join("ours.qcow2");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&ours)
        .unwrap();
    let mut q = Qcow2::create(file, size).unwrap();
    for step in 0..400u64 {
        let at = rng.below(size);
        let len = (1 + rng.below(300_000)).min(size - at);
        if rng.below(5) == 0 {
            let (a, l) = (
                at & !65535,
                ((len + 65535) & !65535).min(size - (at & !65535)),
            );
            q.discard(a, l).unwrap();
            model[a as usize..(a + l) as usize].fill(0);
        } else {
            let data = pattern(step, len as usize);
            q.write(at, &data).unwrap();
            model[at as usize..(at + len) as usize].copy_from_slice(&data);
        }
    }
    q.flush().unwrap();
    drop(q);
    let report = run(&[
        "check".as_ref(),
        "-f".as_ref(),
        "qcow2".as_ref(),
        ours.as_os_str(),
    ]);
    assert!(report.contains("No errors were found"), "{report}");
    let raw = dir.join("ours.raw");
    run(&[
        "convert".as_ref(),
        "-f".as_ref(),
        "qcow2".as_ref(),
        "-O".as_ref(),
        "raw".as_ref(),
        ours.as_os_str(),
        raw.as_os_str(),
    ]);
    assert!(
        std::fs::read(&raw).unwrap() == model,
        "qemu-img reads other bytes"
    );

    // the other way: qemu-img writes, this reads and writes on, qemu-img checks
    let theirs = dir.join("theirs.qcow2");
    run(&[
        "convert".as_ref(),
        "-f".as_ref(),
        "raw".as_ref(),
        "-O".as_ref(),
        "qcow2".as_ref(),
        "-o".as_ref(),
        "compat=1.1,cluster_size=65536".as_ref(),
        raw.as_os_str(),
        theirs.as_os_str(),
    ]);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&theirs)
        .unwrap();
    let mut q = Qcow2::open(file).unwrap();
    let mut back = vec![0u8; size as usize];
    q.read(0, &mut back).unwrap();
    assert!(
        back == model,
        "the image qemu-img wrote reads other bytes here"
    );
    q.write(12345, &pattern(9, 1 << 20)).unwrap();
    q.discard(64 << 20, 32 << 20).unwrap();
    q.flush().unwrap();
    assert_eq!(q.check().unwrap(), CheckReport::default());
    drop(q);
    let report = run(&[
        "check".as_ref(),
        "-f".as_ref(),
        "qcow2".as_ref(),
        theirs.as_os_str(),
    ]);
    assert!(report.contains("No errors were found"), "{report}");

    // grown here (the L1 table moves with 4 KiB clusters), checked and read there
    let grown = dir.join("grown.qcow2");
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&grown)
        .unwrap();
    let mut q = Qcow2::create_with(file, 1 << 20, 12).unwrap();
    q.write(4096, &pattern(11, 100_000)).unwrap();
    q.grow(1536 << 20).unwrap();
    q.write((1536 << 20) - 4096, &pattern(12, 4096)).unwrap();
    q.flush().unwrap();
    drop(q);
    let report = run(&[
        "check".as_ref(),
        "-f".as_ref(),
        "qcow2".as_ref(),
        grown.as_os_str(),
    ]);
    assert!(report.contains("No errors were found"), "{report}");
    let info = run(&[
        "info".as_ref(),
        "-f".as_ref(),
        "qcow2".as_ref(),
        grown.as_os_str(),
    ]);
    assert!(info.contains("1.5 GiB (1610612736 bytes)"), "{info}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Growing keeps the data, makes the new end usable, and moves the L1 table when it no longer fits.
#[test]
fn growing_keeps_the_data_and_moves_the_l1_table() {
    // 4 KiB clusters: an L1 entry maps 2 MiB, an L1 cluster 512 entries (1 GiB)
    let big: u64 = 1536 << 20;
    let mut q = Qcow2::create_with(MemStorage::default(), 1 << 20, 12).unwrap();
    let data = pattern(5, 300_000);
    q.write(100_000, &data).unwrap();
    q.flush().unwrap();
    let l1_before = q.l1_offset;
    assert!(q.grow(100).is_err(), "smaller");
    q.grow(big).unwrap();
    assert_ne!(q.l1_offset, l1_before, "the table moved");
    assert_eq!(q.size(), big);
    let tail = pattern(6, 70_000);
    q.write(big - 70_000, &tail).unwrap();
    q.flush().unwrap();
    let mut q = Qcow2::open(q.into_storage()).unwrap();
    assert_eq!(q.size(), big);
    assert_eq!(q.check().unwrap(), CheckReport::default());
    let mut back = vec![0u8; data.len()];
    q.read(100_000, &mut back).unwrap();
    assert_eq!(back, data);
    let mut back = vec![0u8; tail.len()];
    q.read(big - 70_000, &mut back).unwrap();
    assert_eq!(back, tail);
    // the refcount table of a tiny image with tiny clusters cannot count a large disk: refused, nothing changed
    let mut q = Qcow2::create_with(MemStorage::default(), 1 << 20, 9).unwrap();
    assert!(matches!(q.grow(64 << 30), Err(Error::Unsupported(_))));
    assert_eq!(Qcow2::open(q.into_storage()).unwrap().size(), 1 << 20);
    // a growth within the table's clusters keeps it in place
    let mut q = Qcow2::create(MemStorage::default(), 1 << 30).unwrap();
    let at = q.l1_offset;
    q.grow(2 << 30).unwrap();
    assert_eq!(q.l1_offset, at);
    assert_eq!(Qcow2::open(q.into_storage()).unwrap().size(), 2 << 30);
}

/// Stopping anywhere in a growth leaves an image of the old size or of the new one, with the data.
#[test]
fn stopping_anywhere_in_a_growth_leaves_a_usable_image() {
    let big: u64 = 1536 << 20;
    let mut q = Qcow2::create_with(RecordingStorage::default(), 1 << 20, 12).unwrap();
    let data = pattern(9, 200_000);
    q.write(300_000, &data).unwrap();
    q.flush().unwrap();
    let start = q.storage.log.len();
    q.grow(big).unwrap();
    let log = q.into_storage().log;
    let mut rng = Rng(41);
    for cut in start..=log.len() {
        for _ in 0..4 {
            let file = crashed(&log, cut, &mut rng);
            let mut q = Qcow2::open(file).unwrap_or_else(|e| panic!("cut {cut}: {e}"));
            assert!(
                q.size() == 1 << 20 || q.size() == big,
                "cut {cut}: {}",
                q.size()
            );
            let report = q.check().unwrap();
            assert!(report.errors.is_empty(), "cut {cut}: {:?}", report.errors);
            let mut back = vec![0u8; data.len()];
            q.read(300_000, &mut back).unwrap();
            assert_eq!(back, data, "cut {cut}");
        }
    }
}

/// An image of this implementation, read as one made elsewhere.
#[test]
fn source_reads_an_image_of_ours() {
    let mut q = Qcow2::create(MemStorage::default(), 8 << 20).unwrap();
    let data = pattern(3, 1_000_000);
    q.write(2_000_000, &data).unwrap();
    q.write_zeroes(0, 65536, false).unwrap();
    q.flush().unwrap();
    let mut s = Source::open(q.into_storage()).unwrap();
    assert_eq!((s.size(), s.cluster_size()), (8 << 20, 65536));
    let mut disk = vec![0u8; 8 << 20];
    let mut buf = vec![0u8; 65536];
    for c in 0..128u64 {
        if s.read_cluster(c, &mut buf).unwrap() {
            disk[(c * 65536) as usize..((c + 1) * 65536) as usize].copy_from_slice(&buf);
        }
    }
    assert_eq!(&disk[2_000_000..3_000_000], &data[..]);
    assert!(!s.read_cluster(0, &mut buf).unwrap(), "a zero cluster");
}

/// Images that QEMU's tool made, compressed with zlib and zstd, of version 2, with other cluster sizes: read as the
/// raw image they came from. Runs when QEMU_IMG names qemu-img.
#[test]
fn source_reads_what_qemu_img_makes() {
    let Some(qemu_img) = std::env::var_os("QEMU_IMG") else {
        eprintln!("QEMU_IMG is not set: skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("tm-qcow2-source-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // 24 MiB and a bit (not whole clusters): random runs, text (compresses), zeros
    let size = (24 << 20) + 4096;
    let mut raw = vec![0u8; size];
    let mut rng = Rng(5);
    for k in 0..60 {
        let at = rng.below(size as u64 - 300_000) as usize;
        let len = 1 + rng.below(300_000) as usize;
        if k % 2 == 0 {
            raw[at..at + len].copy_from_slice(&pattern(k, len));
        } else {
            for (j, b) in raw[at..at + len].iter_mut().enumerate() {
                *b = b"cloud image text "[j % 17];
            }
        }
    }
    let raw_path = dir.join("source.raw");
    std::fs::write(&raw_path, &raw).unwrap();
    let cases: [&[&str]; 5] = [
        &["-c"],
        &["-c", "-o", "compression_type=zstd"],
        &["-c", "-o", "compat=0.10"],
        &["-o", "cluster_size=4096"],
        &["-c", "-o", "cluster_size=2M"],
    ];
    for (n, opts) in cases.iter().enumerate() {
        let out = dir.join(format!("case{n}.qcow2"));
        let mut cmd = std::process::Command::new(&qemu_img);
        cmd.args(["convert", "-f", "raw", "-O", "qcow2"])
            .args(*opts)
            .arg(&raw_path)
            .arg(&out);
        let o = cmd.output().unwrap();
        assert!(
            o.status.success(),
            "{opts:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
        let file = std::fs::File::open(&out).unwrap();
        let mut s = Source::open(file).unwrap_or_else(|e| panic!("{opts:?}: {e}"));
        assert_eq!(s.size(), size as u64, "{opts:?}");
        let cs = s.cluster_size();
        let mut buf = vec![0u8; cs as usize];
        let mut back = vec![0u8; size.next_multiple_of(cs as usize)];
        for c in 0..(size as u64).div_ceil(cs) {
            if s.read_cluster(c, &mut buf)
                .unwrap_or_else(|e| panic!("{opts:?} cluster {c}: {e}"))
            {
                back[(c * cs) as usize..((c + 1) * cs) as usize].copy_from_slice(&buf);
            }
        }
        assert!(back[..size] == raw[..], "{opts:?}: the contents differ");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A base image of `size` bytes holding `pattern(seed, ..)` in its first `filled` bytes.
fn base(size: u64, filled: usize, seed: u64) -> Qcow2<MemStorage> {
    let mut b = Qcow2::create(MemStorage::default(), size).unwrap();
    b.write(0, &pattern(seed, filled)).unwrap();
    b.flush().unwrap();
    b
}

#[test]
fn an_image_over_a_backing_image_reads_it_where_it_holds_nothing() {
    let cs = 1usize << DEFAULT_CLUSTER_BITS;
    let below = pattern(7, 4 * cs);
    let mut o = Qcow2::create_over(MemStorage::default(), 1 << 30, "base").unwrap();
    assert_eq!(o.backing_name(), Some("base"));
    let mut buf = vec![0u8; 4 * cs];
    assert!(
        o.read(0, &mut buf).is_err(),
        "no backing image is given yet"
    );
    o.set_backing(Box::new(base(1 << 30, 4 * cs, 7)));
    o.read(0, &mut buf).unwrap();
    assert_eq!(buf, below);
    // a write to part of a cluster keeps the rest of it from the backing image
    o.write(cs as u64 + 100, &[0xaa; 50]).unwrap();
    o.read(0, &mut buf).unwrap();
    let mut want = below.clone();
    want[cs + 100..cs + 150].fill(0xaa);
    assert_eq!(buf, want);
    // a discarded cluster and zeroed ones read as zeros, not as the backing image
    o.discard(2 * cs as u64, cs as u64).unwrap();
    o.write_zeroes(3 * cs as u64, cs as u64, true).unwrap();
    o.write_zeroes(100, 10, false).unwrap();
    o.read(0, &mut buf).unwrap();
    want[2 * cs..4 * cs].fill(0);
    want[100..110].fill(0);
    assert_eq!(buf, want);
    // the base is not written
    let b = o.take_backing().unwrap();
    let mut b = b;
    let mut seen = vec![0u8; 4 * cs];
    b.read(0, &mut seen).unwrap();
    assert_eq!(seen, below);
    // opened again: it names its backing image, and reads the same with it
    o.flush().unwrap();
    let mut o = Qcow2::open(o.into_storage()).unwrap();
    assert_eq!(o.backing_name(), Some("base"));
    o.set_backing(Box::new(base(1 << 30, 4 * cs, 7)));
    o.read(0, &mut buf).unwrap();
    assert_eq!(buf, want);
    assert_eq!(o.check().unwrap(), CheckReport::default());
}

#[test]
fn past_a_smaller_backing_image_an_image_reads_zeros() {
    let mut o = Qcow2::create_over(MemStorage::default(), 1 << 30, "small").unwrap();
    o.set_backing(Box::new(base(1 << 20, 1 << 20, 3)));
    let mut buf = vec![1u8; 4096];
    o.read((1 << 20) - 2048, &mut buf).unwrap();
    assert_eq!(&buf[..2048], &pattern(3, 1 << 20)[(1 << 20) - 2048..]);
    assert!(buf[2048..].iter().all(|&b| b == 0));
}

#[test]
fn qemu_img_reads_an_image_over_another_as_we_do() {
    let Some(qemu_img) = std::env::var_os("QEMU_IMG") else {
        eprintln!("QEMU_IMG is not set: skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("tm-qcow2-over-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let open = |name: &str| {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(dir.join(name))
            .unwrap()
    };
    let size = 64u64 << 20;
    let mut b = Qcow2::create(open("base.qcow2"), size).unwrap();
    b.write(0, &pattern(5, 8 << 20)).unwrap();
    b.flush().unwrap();
    let mut o = Qcow2::create_over(open("over.qcow2"), size, "base.qcow2").unwrap();
    o.set_backing(Box::new(b));
    let mut rng = Rng(11);
    for step in 0..200u64 {
        let at = rng.below(size);
        let len = (1 + rng.below(200_000)).min(size - at);
        match rng.below(6) {
            0 => o
                .discard(at & !65535, 65536.min(size - (at & !65535)))
                .unwrap(),
            1 => o.write_zeroes(at, len, rng.below(2) == 0).unwrap(),
            _ => o.write(at, &pattern(100 + step, len as usize)).unwrap(),
        }
    }
    o.flush().unwrap();
    let mut ours = vec![0u8; size as usize];
    o.read(0, &mut ours).unwrap();
    let raw = dir.join("theirs.raw");
    let out = std::process::Command::new(&qemu_img)
        .arg("convert")
        .args(["-O", "raw"])
        .arg(dir.join("over.qcow2"))
        .arg(&raw)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let theirs = std::fs::read(&raw).unwrap();
    assert!(
        ours == theirs,
        "qemu-img reads the image over its backing image otherwise"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_image_reads_one_of_ours_below_through_the_importers_reader() {
    let cs = 1usize << DEFAULT_CLUSTER_BITS;
    let below = base(1 << 30, 3 * cs + 777, 9);
    let mut o = Qcow2::create_over(MemStorage::default(), 1 << 30, "below").unwrap();
    o.set_backing(Box::new(SourceBelow::new(
        Source::open(below.into_storage()).unwrap(),
    )));
    let mut buf = vec![0u8; 4 * cs];
    // (small reads, as a guest's, across clusters)
    for at in (0..4 * cs).step_by(4096) {
        o.read(at as u64, &mut buf[at..at + 4096]).unwrap();
    }
    let mut want = pattern(9, 3 * cs + 777);
    want.resize(4 * cs, 0);
    assert_eq!(buf, want);
}

#[test]
fn an_image_reads_a_compressed_one_below() {
    let Some(qemu_img) = std::env::var_os("QEMU_IMG") else {
        eprintln!("QEMU_IMG is not set: skipped");
        return;
    };
    let dir = std::env::temp_dir().join(format!("tm-qcow2-compressed-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let data = pattern(21, 3 << 20);
    // (half of it compressible)
    let mut raw = data.clone();
    raw[1 << 20..2 << 20].fill(7);
    std::fs::write(dir.join("below.raw"), &raw).unwrap();
    let out = std::process::Command::new(&qemu_img)
        .args(["convert", "-c", "-f", "raw", "-O", "qcow2"])
        .arg(dir.join("below.raw"))
        .arg(dir.join("below.qcow2"))
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let file = std::fs::File::open(dir.join("below.qcow2")).unwrap();
    let mut o = Qcow2::create_over(MemStorage::default(), 4 << 20, "below.qcow2").unwrap();
    o.set_backing(Box::new(SourceBelow::new(Source::open(file).unwrap())));
    o.write(5, b"over").unwrap();
    let mut buf = vec![0u8; 4 << 20];
    o.read(0, &mut buf).unwrap();
    let mut want = raw.clone();
    want[5..9].copy_from_slice(b"over");
    want.resize(4 << 20, 0);
    assert!(
        buf == want,
        "the image over a compressed one reads otherwise"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}
