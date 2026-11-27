//! Files of the browser's storage (OPFS), as the host opens them for this thread: storage `k` is the `k`-th file the
//! host gave the thread.

use std::io;

use tm_devices::qcow2::Storage;

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// the file's size in bytes, or -1
    fn host_storage_size(k: u32) -> f64;
    /// 1: `len` bytes at `offset` were read into `ptr`; 0: failed
    fn host_storage_read(k: u32, offset: f64, ptr: *mut u8, len: usize) -> i32;
    /// 1: written; 0: failed (no room left in the browser's storage, among others)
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
            "the browser's storage refused to {what}"
        )))
    }
}

impl Storage for HostStorage {
    fn size(&mut self) -> io::Result<u64> {
        let size = unsafe { host_storage_size(self.0) };
        if size < 0.0 {
            Err(io::Error::other(
                "the browser's storage cannot tell the file's size",
            ))
        } else {
            Ok(size as u64)
        }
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
            "change the file's size",
        )
    }
    fn flush(&mut self) -> io::Result<()> {
        done(unsafe { host_storage_flush(self.0) }, "flush")
    }
}
