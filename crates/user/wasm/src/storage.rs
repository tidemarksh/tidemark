//! The disks' images, as the page opens them for the disk's thread: storage `k` is the `k`-th image (the browser's
//! storage, or files in Node.js's tests: the page's `host_storage_*`, as the system product's machine has them).

use std::io;

use tm_devices::qcow2::Storage;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// the image's size in bytes, or -1
    fn host_storage_size(k: u32) -> f64;
    /// 1: `len` bytes at `offset` were read into `ptr`; 0: failed
    fn host_storage_read(k: u32, offset: f64, ptr: *mut u8, len: usize) -> i32;
    /// 1: written; 0: failed
    fn host_storage_write(k: u32, offset: f64, ptr: *const u8, len: usize) -> i32;
    fn host_storage_set_size(k: u32, size: f64) -> i32;
    fn host_storage_flush(k: u32) -> i32;
}

pub struct HostStorage(pub u32);

fn done(ok: i32, what: &str) -> io::Result<()> {
    if ok != 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "the page's storage refused to {what}"
        )))
    }
}

impl Storage for HostStorage {
    fn size(&mut self) -> io::Result<u64> {
        let n = unsafe { host_storage_size(self.0) };
        if n < 0.0 {
            return Err(io::Error::other(
                "the page's storage has no size for the image",
            ));
        }
        Ok(n as u64)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        done(
            unsafe { host_storage_read(self.0, offset as f64, buf.as_mut_ptr(), buf.len()) },
            "read",
        )
    }
    fn write_at(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        done(
            unsafe { host_storage_write(self.0, offset as f64, data.as_ptr(), data.len()) },
            "write",
        )
    }
    fn set_size(&mut self, size: u64) -> io::Result<()> {
        done(
            unsafe { host_storage_set_size(self.0, size as f64) },
            "set the size",
        )
    }
    fn flush(&mut self) -> io::Result<()> {
        done(unsafe { host_storage_flush(self.0) }, "flush")
    }
}
