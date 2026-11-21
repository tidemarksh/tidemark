//! Work on a disk image outside a running machine: make a new one, convert a raw image into one, read one out, check
//! one. The host instantiates the module on a memory of its own for this, and gives it the image's file as storage 0.
//! One image is open at a time.

use std::sync::Mutex;

use tm_devices::qcow2::{self, Qcow2};

use crate::log;
use crate::storage::HostStorage;

static IMAGE: Mutex<Option<Qcow2<HostStorage>>> = Mutex::new(None);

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

/// Open the image in storage 0. Its size in bytes; -1: it cannot be used (logged).
#[unsafe(no_mangle)]
pub extern "C" fn tm_image_open() -> f64 {
    match Qcow2::open(HostStorage(0)) {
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
