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
    std::fs::remove_dir_all(&dir).ok();
}
