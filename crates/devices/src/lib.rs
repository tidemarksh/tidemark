//! Devices of the machine. A device reaches guest RAM only through `PhysMem` (so that an engine hears of its
//! writes), raises interrupts through [`Msi`], and reaches the outside world through the small traits here.

use std::io;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

pub mod ahci;
pub mod fat;
pub mod qcow2;
pub mod rtc;
pub mod uart;
pub mod vga;
pub mod virtio;

/// Where a device sends a message-signalled interrupt.
pub trait Msi {
    fn msi(&mut self, addr: u32, data: u32);
}

/// What a block device keeps its bytes in: a disk image.
pub trait Disk: Send {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()>;
    /// Durable after the next [`flush`](Disk::flush).
    fn write(&mut self, offset: u64, data: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()>;
    /// Make the bytes read as zeros; `unmap`: they need take no room.
    fn write_zeroes(&mut self, offset: u64, len: u64, unmap: bool) -> io::Result<()>;
    /// The guest no longer needs the bytes (what they read afterwards is not defined).
    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()>;
}

impl<S: qcow2::Storage + Send> Disk for qcow2::Qcow2<S> {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        Ok(qcow2::Qcow2::read(self, offset, buf)?)
    }
    fn write(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        Ok(qcow2::Qcow2::write(self, offset, data)?)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(qcow2::Qcow2::flush(self)?)
    }
    fn write_zeroes(&mut self, offset: u64, len: u64, unmap: bool) -> io::Result<()> {
        Ok(qcow2::Qcow2::write_zeroes(self, offset, len, unmap)?)
    }
    fn discard(&mut self, offset: u64, len: u64) -> io::Result<()> {
        Ok(qcow2::Qcow2::discard(self, offset, len)?)
    }
}

/// A disk held in memory that the guest may only read (the cloud-init seed, made when the machine starts).
/// A raw image read from storage, never written (a CD/DVD image).
pub struct RawImage<S: qcow2::Storage + Send>(pub S);

impl<S: qcow2::Storage + Send> Disk for RawImage<S> {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }
    fn write(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the image is read only",
        ))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write_zeroes(&mut self, _: u64, _: u64, _: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the image is read only",
        ))
    }
    fn discard(&mut self, _: u64, _: u64) -> io::Result<()> {
        Ok(())
    }
}

pub struct ReadOnlyDisk(pub Vec<u8>);

impl Disk for ReadOnlyDisk {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        let at = offset as usize;
        let src = self
            .0
            .get(at..at + buf.len())
            .ok_or_else(|| io::Error::other("past the end of the disk"))?;
        buf.copy_from_slice(src);
        Ok(())
    }
    fn write(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the disk is read only",
        ))
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
    fn write_zeroes(&mut self, _: u64, _: u64, _: bool) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the disk is read only",
        ))
    }
    fn discard(&mut self, _: u64, _: u64) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the disk is read only",
        ))
    }
}

/// A flag one thread raises and another waits for (a device tells the thread that serves it that there is work).
#[derive(Default)]
pub struct Signal {
    raised: Mutex<bool>,
    woken: Condvar,
}

impl Signal {
    pub fn raise(&self) {
        *self.raised.lock().unwrap() = true;
        self.woken.notify_all();
    }

    /// Wait until the flag is raised or `at_most` passed; lower it. True: it was raised.
    pub fn wait(&self, at_most: Duration) -> bool {
        let mut raised = self.raised.lock().unwrap();
        if !*raised {
            raised = self.woken.wait_timeout(raised, at_most).unwrap().0;
        }
        std::mem::take(&mut *raised)
    }
}
