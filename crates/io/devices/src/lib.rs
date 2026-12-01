//! Devices of the machine. A device reaches guest RAM only through `PhysMem` (so that an engine hears of its
//! writes), raises interrupts through [`Msi`], and reaches the outside world through the small traits here.
// (the VirGL GPU wakes the page's GPU worker with memory.atomic.notify, a nightly intrinsic in Rust)

use std::io;
use std::sync::{Condvar, Mutex};
use std::time::Duration;

pub mod ahci;
pub mod ecam;
pub mod fat;
pub mod fdt;
pub mod flash;
pub mod fw_cfg;
pub mod goldfish_rtc;
pub mod intx;
pub mod mc146818;
pub mod mmc;
pub mod ns16550;
pub mod pci;
pub mod pl011;
pub mod pl031;
pub mod pl061;
pub mod qcow2;
pub mod screen;
pub mod vga;
pub mod virtio;

/// A read of a CD/DVD drive's image, taken from a controller (AHCI's ATAPI drives, a virtio SCSI host) to be run by
/// the thread that holds the machine's files, without the machine's lock.
pub trait CdJob {
    /// What is handed back to the controller.
    type Done;
    /// Which of the machine's CD/DVD drives (its image).
    fn drive(&self) -> usize;
    fn run(
        &self,
        mem: &tm_memory::PhysMem,
        image: &mut dyn Disk,
    ) -> (Self::Done, Option<std::io::Error>);
}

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

/// A raw image a disk reads and writes: its bytes are the disk's, one for one (the program product's disks, when the
/// page gives a raw image as it is).
pub struct RawDisk<S: qcow2::Storage + Send>(pub S);

impl<S: qcow2::Storage + Send> Disk for RawDisk<S> {
    fn read(&mut self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        self.0.read_at(offset, buf)
    }
    fn write(&mut self, offset: u64, data: &[u8]) -> io::Result<()> {
        self.0.write_at(offset, data)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
    fn write_zeroes(&mut self, offset: u64, len: u64, _: bool) -> io::Result<()> {
        // (in pieces of 1 MiB: a request may cover the whole disk)
        let zeros = vec![0u8; len.min(1 << 20) as usize];
        let mut at = 0;
        while at < len {
            let n = (len - at).min(zeros.len() as u64) as usize;
            self.0.write_at(offset + at, &zeros[..n])?;
            at += n as u64;
        }
        Ok(())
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

/// Helpers for saving the machine's state (serde): byte arrays longer than serde's derives take, as byte strings.
pub mod state {
    pub mod bytes {
        use serde::{Deserializer, Serializer};

        pub fn serialize<S: Serializer, const N: usize>(
            v: &[u8; N],
            s: S,
        ) -> Result<S::Ok, S::Error> {
            s.serialize_bytes(v)
        }

        pub fn deserialize<'de, D: Deserializer<'de>, const N: usize>(
            d: D,
        ) -> Result<[u8; N], D::Error> {
            let v: Vec<u8> = serde_bytes_compat::deserialize(d)?;
            v.try_into().map_err(|v: Vec<u8>| {
                serde::de::Error::invalid_length(v.len(), &"the array's length")
            })
        }

        /// (a byte string, or a sequence of bytes from a format that has no byte strings)
        mod serde_bytes_compat {
            use serde::Deserializer;
            use serde::de::{SeqAccess, Visitor};
            use std::fmt;

            struct Bytes;
            impl<'de> Visitor<'de> for Bytes {
                type Value = Vec<u8>;
                fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                    write!(f, "bytes")
                }
                fn visit_bytes<E>(self, v: &[u8]) -> Result<Vec<u8>, E> {
                    Ok(v.to_vec())
                }
                fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Vec<u8>, E> {
                    Ok(v)
                }
                fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Vec<u8>, A::Error> {
                    let mut out = Vec::new();
                    while let Some(b) = seq.next_element::<u8>()? {
                        out.push(b);
                    }
                    Ok(out)
                }
            }

            /// (an owned buffer: CBOR's reader, ciborium, takes a borrowed byte string only as long as its scratch
            /// buffer, 4 KiB, and a virtio GPU's cursor image is 16)
            pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
                d.deserialize_byte_buf(Bytes)
            }
        }
    }
}
