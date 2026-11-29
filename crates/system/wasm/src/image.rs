//! Work on a disk image outside a running machine: make a new one, convert a raw image into one, import a qcow2
//! image made elsewhere (written anew), grow one, read one out, check one. The host instantiates the module on a
//! memory of its own for this, and gives it the image's file as storage 0 (and the file being imported as storage
//! 1, read only). One image is open at a time.

use std::sync::Mutex;

use tm_devices::qcow2::{self, Qcow2};

use crate::log;
use crate::storage::HostStorage;

static IMAGE: Mutex<Option<Qcow2<HostStorage>>> = Mutex::new(None);
/// A qcow2 image being imported: read from storage 1 (the file the user picked), written anew into the open image.
static SOURCE: Mutex<Option<(qcow2::Source<HostStorage>, u64)>> = Mutex::new(None);

fn with_image(what: &str, f: impl FnOnce(&mut Qcow2<HostStorage>) -> qcow2::Result<()>) -> i32 {
    let mut image = IMAGE.lock().unwrap();
    let Some(image) = image.as_mut() else {
        log(&format!("{what}: no image is open"));
        return 0;
    };
    match f(image) {
        Ok(()) => 1,
        Err(e) => {
            log(&format!("{what}: {e}"));
            0
        }
    }
}

/// 1 if the bytes at `ptr` start a qcow2 image, 0 if not (a raw image).
///
/// # Safety
/// `ptr` and `len` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_image_probe(ptr: *const u8, len: usize) -> i32 {
    let head = unsafe { std::slice::from_raw_parts(ptr, len) };
    qcow2::is_qcow2(head) as i32
}

/// Make storage 0 a new, empty image of `size` bytes and open it. 1: done; 0: failed (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_create(size: f64) -> i32 {
    match Qcow2::create(HostStorage(0), size as u64) {
        Ok(image) => {
            *IMAGE.lock().unwrap() = Some(image);
            1
        }
        Err(e) => {
            log(&format!("create: {e}"));
            0
        }
    }
}

/// Make storage 0 a new image of `size` bytes over the image named by `len` bytes at `name` (its backing file), and
/// open it. 1: done; 0: failed (logged).
///
/// # Safety
/// `name..name + len` is memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_image_create_over(size: f64, name: *const u8, len: usize) -> i32 {
    let name =
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name, len) }).into_owned();
    match Qcow2::create_over(HostStorage(0), size as u64, &name) {
        Ok(image) => {
            *IMAGE.lock().unwrap() = Some(image);
            1
        }
        Err(e) => {
            log(&format!("create over {name}: {e}"));
            0
        }
    }
}

/// The images the image in storage 0 is over: the image named by `len` bytes at `name` is `storage` (before
/// `tm_image_open`).
///
/// # Safety
/// `name..name + len` is memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_image_below(storage: u32, name: *const u8, len: usize) {
    let name =
        String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(name, len) }).into_owned();
    BELOW.lock().unwrap().push((name, storage));
}

static BELOW: Mutex<Vec<(String, u32)>> = Mutex::new(Vec::new());

/// Open the image in storage 0, and the images it is over (`tm_image_below`; none given: the image alone, which
/// grows but does not read where it holds nothing). Its size in bytes; -1: it cannot be used (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_open() -> f64 {
    let below = std::mem::take(&mut *BELOW.lock().unwrap());
    let image = if below.is_empty() {
        Qcow2::open(HostStorage(0))
    } else {
        Qcow2::open_chain(HostStorage(0), &mut |name| {
            below
                .iter()
                .find(|(n, _)| n == name)
                .map(|&(_, s)| HostStorage(s))
        })
    };
    match image {
        Ok(image) => {
            let size = image.size() as f64;
            *IMAGE.lock().unwrap() = Some(image);
            size
        }
        Err(e) => {
            log(&format!("open: {e}"));
            -1.0
        }
    }
}

/// Copy `len` bytes of a raw image, found at `offset` of it, into the open image, which must be new: clusters that
/// are all zeros are left out (they read as zeros already). 1: done; 0: failed (logged).
///
/// # Safety
/// `ptr` and `len` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_image_import(offset: f64, ptr: *const u8, len: usize) -> i32 {
    let data = unsafe { std::slice::from_raw_parts(ptr, len) };
    let offset = offset as u64;
    with_image("import", |image| {
        let cluster = 1usize << qcow2::DEFAULT_CLUSTER_BITS;
        let mut at = 0usize;
        while at < data.len() {
            // pieces end at cluster boundaries of the image
            let n = (cluster - ((offset as usize + at) % cluster)).min(data.len() - at);
            let piece = &data[at..at + n];
            if !is_zero(piece) {
                image.write(offset + at as u64, piece)?;
            }
            at += n;
        }
        Ok(())
    })
}

/// Start importing the qcow2 image in storage 1 (any version, compressed or not): storage 0 becomes a new image of
/// the same size, which `tm_image_convert_next` fills. The size in bytes; -1: the image cannot be used (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_convert_begin() -> f64 {
    let source = match qcow2::Source::open(HostStorage(1)) {
        Ok(s) => s,
        Err(e) => {
            log(&format!("import: {e}"));
            return -1.0;
        }
    };
    if source.snapshots() > 0 {
        log(&format!(
            "import: the image's {} internal snapshots are left out",
            source.snapshots()
        ));
    }
    // (a size that is not whole sectors is rounded up)
    let size = source.size().div_ceil(512) * 512;
    match Qcow2::create(HostStorage(0), size) {
        Ok(image) => {
            *IMAGE.lock().unwrap() = Some(image);
            *SOURCE.lock().unwrap() = Some((source, 0));
            size as f64
        }
        Err(e) => {
            log(&format!("import: {e}"));
            -1.0
        }
    }
}

/// Import about `bytes` more of the image's virtual disk. The bytes done so far (the size when all is done); -1:
/// failed (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_convert_next(bytes: f64) -> f64 {
    let mut source = SOURCE.lock().unwrap();
    let Some((src, next)) = source.as_mut() else {
        log("import: nothing is being imported");
        return -1.0;
    };
    let cs = src.cluster_size();
    let clusters = src.size().div_ceil(cs);
    let end = (*next + (bytes as u64 / cs).max(1)).min(clusters);
    let mut buf = vec![0u8; cs as usize];
    let done = with_image("import", |image| {
        for c in *next..end {
            if src.read_cluster(c, &mut buf)? {
                let at = c * cs;
                let n = cs.min(src.size() - at) as usize;
                // (what is all zeros is left out: it reads as zeros already)
                if !is_zero(&buf[..n]) {
                    image.write(at, &buf[..n])?;
                }
            }
        }
        Ok(())
    });
    if done != 1 {
        return -1.0;
    }
    *next = end;
    if end == clusters {
        let size = src.size().div_ceil(512) * 512;
        *source = None;
        return size as f64;
    }
    (end * cs) as f64
}

/// Grow the open image to `size` bytes. 1: done (durable); 0: failed (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_grow(size: f64) -> i32 {
    with_image("grow", |image| image.grow(size as u64))
}

fn is_zero(bytes: &[u8]) -> bool {
    let (head, words, tail) = unsafe { bytes.align_to::<u64>() };
    head.iter().all(|&b| b == 0) && words.iter().all(|&w| w == 0) && tail.iter().all(|&b| b == 0)
}

/// Read `len` bytes of the open image at `offset` into `ptr`. 1: done; 0: failed (logged).
///
/// # Safety
/// `ptr` and `len` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_image_read(offset: f64, ptr: *mut u8, len: usize) -> i32 {
    let buf = unsafe { std::slice::from_raw_parts_mut(ptr, len) };
    with_image("read", |image| image.read(offset as u64, buf))
}

/// Check the open image (logged). 1: no errors (leaked clusters, if any, are only logged); 0: errors.
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_check() -> i32 {
    let mut ok = true;
    let done = with_image("check", |image| {
        let report = image.check()?;
        if report.leaked_clusters > 0 {
            log(&format!(
                "check: {} clusters are counted as used but unused (room wasted, no data lost)",
                report.leaked_clusters
            ));
        }
        for e in report.errors.iter().take(20) {
            log(&format!("check: {e}"));
        }
        ok = report.errors.is_empty();
        Ok(())
    });
    (done == 1 && ok) as i32
}

/// Flush the open image and close it. 1: done; 0: the flush failed (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_close() -> i32 {
    let done = with_image("close", |image| image.flush());
    *IMAGE.lock().unwrap() = None;
    done
}

/// The SHA-512 crypt hash (`$6$...`, as `/etc/shadow` and cloud-init's `hashed_passwd` take it) of the `pw_len` bytes
/// of a password at `pw`, with the salt made from the `salt_len` random bytes at `salt`, written to `out` (room for
/// `cap` bytes). Its length; -1: it does not fit.
///
/// # Safety
/// The (pointer, length) pairs must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_password_hash(
    pw: *const u8,
    pw_len: usize,
    salt: *const u8,
    salt_len: usize,
    out: *mut u8,
    cap: usize,
) -> i32 {
    use sha_crypt::{PasswordHasher, ShaCrypt};
    let (password, salt) = unsafe {
        (
            std::slice::from_raw_parts(pw, pw_len),
            std::slice::from_raw_parts(salt, salt_len),
        )
    };
    let Ok(hash) = ShaCrypt::SHA512.hash_password_with_salt(password, salt) else {
        log("password: the hash cannot be made");
        return -1;
    };
    let text = hash.to_string();
    if text.len() > cap {
        return -1;
    }
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len()) };
    text.len() as i32
}
