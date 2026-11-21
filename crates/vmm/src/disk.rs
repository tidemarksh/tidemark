//! The thread that serves the disk: it takes the requests the guest made of the virtio disk, runs them against the
//! disk image, and completes them, while the processors run on. One thread holds the image, so the image's file is
//! opened once (a browser lets only one thread open a file for writing).

use std::io;
use std::time::Duration;

use tm_devices::virtio::{self, Done};
use tm_devices::{Disk, Signal};
use tm_memory::PhysMem;

use crate::smp::Smp;

/// How long the thread sleeps at most between two looks at the queue (a notification wakes it at once).
const IDLE: Duration = Duration::from_millis(50);

/// Serve the disk until the machine stops; then flush it. `on_error` hears the errors of the image (the guest sees
/// an I/O error for the request); the returned error is the final flush's.
pub fn serve(
    smp: &Smp,
    mem: &PhysMem,
    disk: &mut dyn Disk,
    signal: &Signal,
    mut on_error: impl FnMut(&io::Error),
) -> io::Result<()> {
    loop {
        let stopping = smp.stopped();
        let requests = smp.with_machine(|pc| {
            pc.blk
                .as_mut()
                .map(|b| b.take_requests(mem))
                .unwrap_or_default()
        });
        if requests.is_empty() {
            if stopping {
                break;
            }
            signal.wait(IDLE);
            continue;
        }
        let done: Vec<Done> = requests
            .iter()
            .map(|r| {
                let (done, failure) = virtio::execute(r, mem, disk);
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
    disk.flush()
}
