//! The thread that holds the machine's files: it serves the disks (takes the requests the guest made of the virtio
//! disks and the reads of the CD/DVD drives, runs them against the images, completes them, while the processors run
//! on) and keeps the firmware's variable store (writes what the guest wrote to the flash). One thread holds the files, so each is opened once (a
//! browser lets only one thread open a file for writing).

use std::io;
use std::time::Duration;

use tm_devices::ahci::{self, CdDone, CdRead};
use tm_devices::qcow2::Storage;
use tm_devices::virtio::{self, Done};
use tm_devices::{Disk, Signal};
use tm_memory::PhysMem;

use crate::smp::Smp;

/// How long the thread sleeps at most between two looks (a disk notification wakes it at once; the variable store
/// is looked at this often).
const IDLE: Duration = Duration::from_millis(50);

/// Serve the disks (in the order of the machine's devices) and keep the variable store until the machine stops; then
/// flush them. `on_error` hears the errors of the files (the guest sees an I/O error for a disk request); the returned
/// error is the final flushes'.
pub fn serve(
    smp: &Smp,
    mem: &PhysMem,
    mut disks: Vec<&mut dyn Disk>,
    mut cds: Vec<Option<&mut dyn Disk>>,
    mut vars: Option<&mut dyn Storage>,
    signal: &Signal,
    mut on_error: impl FnMut(&io::Error),
) -> io::Result<()> {
    loop {
        let stopping = smp.stopped();
        if let Some(v) = vars.as_deref_mut()
            && let Err(e) = save_vars(smp, v)
        {
            on_error(&e);
        }
        let (requests, reads): (Vec<Vec<virtio::Request>>, Vec<CdRead>) = smp.with_machine(|pc| {
            let requests: Vec<Vec<virtio::Request>> = pc
                .blk
                .iter_mut()
                .take(disks.len())
                .map(|b| b.take_requests(mem))
                .collect();
            let reads = pc.ahci.take_reads();
            // (held until they are completed: the machine's state is not taken meanwhile)
            if requests.iter().any(|r| !r.is_empty()) || !reads.is_empty() {
                smp.io_busy.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            (requests, reads)
        });
        if requests.iter().all(|r| r.is_empty()) && reads.is_empty() {
            if stopping {
                break;
            }
            signal.wait(IDLE);
            continue;
        }
        let done: Vec<Vec<Done>> = requests
            .iter()
            .zip(disks.iter_mut())
            .map(|(rs, d)| {
                rs.iter()
                    .map(|r| {
                        let (done, failure) = virtio::execute(r, mem, *d);
                        if let Some(e) = failure {
                            on_error(&e);
                        }
                        done
                    })
                    .collect()
            })
            .collect();
        let read: Vec<CdDone> = reads
            .iter()
            .map(|r| {
                let image = cds.get_mut(r.port).and_then(|c| c.as_deref_mut());
                let (done, failure) = match image {
                    Some(image) => ahci::execute_read(r, mem, image),
                    // (a drive without an image has no medium: the read was refused before it came here)
                    None => ahci::execute_read(r, mem, &mut tm_devices::ReadOnlyDisk(Vec::new())),
                };
                if let Some(e) = failure {
                    on_error(&e);
                }
                done
            })
            .collect();
        smp.with_machine(|pc| {
            let tm_platform_pc::Pc {
                blk,
                ahci,
                lapic,
                mem: pc_mem,
                ..
            } = pc;
            for (b, done) in blk.iter_mut().zip(&done) {
                if !done.is_empty() {
                    b.complete(pc_mem, done, lapic);
                }
            }
            if !read.is_empty() {
                ahci.complete(pc_mem, &read, lapic);
            }
            smp.io_busy
                .store(false, std::sync::atomic::Ordering::SeqCst);
        });
    }
    let mut result = Ok(());
    if let Some(v) = vars {
        result = save_vars(smp, v);
    }
    for d in disks {
        result = result.and(d.flush());
    }
    result
}

/// Write the blocks of the variable store the guest changed, and make them durable.
fn save_vars(smp: &Smp, vars: &mut dyn Storage) -> io::Result<()> {
    let dirty = smp.with_machine(|pc| {
        pc.flash
            .as_mut()
            .map(|f| f.take_dirty())
            .unwrap_or_default()
    });
    if dirty.is_empty() {
        return Ok(());
    }
    for (at, bytes) in dirty {
        vars.write_at(at as u64, &bytes)?;
    }
    vars.flush()
}
