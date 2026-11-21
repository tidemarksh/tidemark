//! The thread that holds the machine's files: it serves the disk (takes the requests the guest made of the virtio
//! disk, runs them against the disk image, completes them, while the processors run on) and keeps the firmware's
//! variable store (writes what the guest wrote to the flash). One thread holds the files, so each is opened once (a
//! browser lets only one thread open a file for writing).

use std::io;
use std::time::Duration;

use tm_devices::qcow2::Storage;
use tm_devices::virtio::{self, Done};
use tm_devices::{Disk, Signal};
use tm_memory::PhysMem;

use crate::smp::Smp;

/// How long the thread sleeps at most between two looks (a disk notification wakes it at once; the variable store
/// is looked at this often).
const IDLE: Duration = Duration::from_millis(50);

/// Serve the disk and keep the variable store until the machine stops; then flush both. `on_error` hears the errors
/// of the files (the guest sees an I/O error for a disk request); the returned error is the final flushes'.
pub fn serve(
    smp: &Smp,
    mem: &PhysMem,
    mut disk: Option<&mut dyn Disk>,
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
        let requests = match &disk {
            Some(_) => smp.with_machine(|pc| {
                pc.blk
                    .as_mut()
                    .map(|b| b.take_requests(mem))
                    .unwrap_or_default()
            }),
            None => Vec::new(),
        };
        if requests.is_empty() {
            if stopping {
                break;
            }
            signal.wait(IDLE);
            continue;
        }
        let d = disk.as_deref_mut().expect("requests come from a disk");
        let done: Vec<Done> = requests
            .iter()
            .map(|r| {
                let (done, failure) = virtio::execute(r, mem, d);
                if let Some(e) = failure {
                    on_error(&e);
                }
                done
            })
            .collect();
        smp.with_machine(|pc| {
            let tm_platform_pc::Pc {
                blk,
                lapic,
                mem: pc_mem,
                ..
            } = pc;
            if let Some(b) = blk {
                b.complete(pc_mem, &done, lapic);
            }
        });
    }
    let mut result = Ok(());
    if let Some(v) = vars {
        result = save_vars(smp, v);
    }
    if let Some(d) = disk {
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
