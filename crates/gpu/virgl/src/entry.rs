//! What the GPU worker calls (the module's exports): start, a turn, a picture drawn, how long to wait, where the
//! device's doorbell is. Each only calls the parts.

use core::sync::atomic::{AtomicU32, Ordering};

use tm_gpu_link::{Reader, word};

use crate::commands::Commands;
use crate::fences::Fences;
use crate::present::Present;
use crate::rt::{Global, log, now};
use crate::stats::Stats;

struct Renderer {
    link: &'static [AtomicU32],
    commands: Commands,
    fences: Fences,
    present: Present,
    stats: Option<Stats>,
    /// when the last turn ended (the time to the next is the worker's waiting)
    turned_at: f64,
}

static RENDERER: Global<Option<Renderer>> = Global::new(None);

/// The link's words at `link` (the device's `tm_gpu_link` memory, in the VM's memory this module shares).
fn link_at(link: u32) -> &'static [AtomicU32] {
    // SAFETY: the worker passes the device's link, which lives as long as the device
    unsafe { core::slice::from_raw_parts(link as usize as *const AtomicU32, word::COUNT) }
}

/// Start the renderer on the link at `link`: on the canvas the worker gave (Module.canvas), with its whole log when
/// `debug`, the recorded GL state checked at each context switch when `check`, its timings in the log when `stats`;
/// the capability sets filled. Returns 0, or -1 (why is in the log; the link's state tells the device).
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_init(link: u32, debug: u32, check: u32, stats: u32) -> i32 {
    let words = link_at(link);
    let started = crate::rt::room()
        .and_then(|()| crate::start::start(debug != 0, check != 0))
        .and_then(|()| crate::caps::fill(words));
    if let Err(why) = started {
        log(&alloc::format!("3D: {why}"), true);
        words[word::STATE].store(tm_gpu_link::FAILED, Ordering::Release);
        return -1;
    }
    let t = now();
    RENDERER.with(|slot| {
        *slot = Some(Renderer {
            link: words,
            commands: Commands::new(words),
            fences: Fences::default(),
            present: Present::new(),
            stats: (stats != 0).then(|| Stats::new(t)),
            turned_at: t,
        })
    });
    words[word::STATE].store(tm_gpu_link::READY, Ordering::Release);
    0
}

extern crate alloc;

/// The address of the link's doorbell, for the worker to wait on.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_doorbell() -> u32 {
    RENDERER.with(|r| {
        r.as_ref()
            .map_or(0, |r| r.link[word::DOORBELL].as_ptr() as usize as u32)
    })
}

/// Run what the device put into the ring, take the fences that passed, and say whether a picture is due: the
/// scanout's size (width in the high 16 bits, height in the low), for the worker to size the canvas and call
/// [`tm_gpu_virgl_present`]; 0 if none is due.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_turn(time: f64) -> u32 {
    RENDERER.with(|slot| {
        let Some(r) = slot.as_mut() else { return 0 };
        let Renderer {
            link,
            commands,
            fences,
            present,
            stats,
            turned_at,
        } = r;
        let waited = time - *turned_at;
        // SAFETY: the device's link (its ring is in the memory this module shares)
        let mut reader = unsafe { Reader::new(link) };
        reader.take(|record| {
            commands.run(record, present, stats.as_mut());
            // a fenced command: its fence follows it (fences pass in order)
            if let Some((id, ctx)) = record.fence() {
                fences.make(id, ctx, time);
            }
        });
        fences.poll(link, time, stats.as_mut());
        let due = present
            .due(time)
            .map_or(0, |(w, h)| (w.min(0xffff) << 16) | h.min(0xffff));
        if let Some(s) = stats.as_mut() {
            s.turn(time, waited, fences.out());
        }
        *turned_at = now();
        due
    })
}

/// Draw the scanout over the canvas (the worker sized it as [`tm_gpu_virgl_turn`] said). Returns 0, or -1 if the
/// scanout shows no texture.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_present() -> i32 {
    RENDERER.with(|slot| {
        let Some(r) = slot.as_mut() else { return -1 };
        let t = now();
        let drawn = r.present.draw();
        if let Some(s) = r.stats.as_mut() {
            s.presented(now() - t);
        }
        if drawn { 0 } else { -1 }
    })
}

/// How long the worker may wait for the doorbell before the next turn, in ms: 0 when records wait in the ring (the
/// worker only yields to its event loop), 1 while fences are out (WebGL's fences pass only between tasks), the time to
/// a picture that is due, else 100.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_wait_ms(time: f64) -> u32 {
    RENDERER.with(|slot| {
        let Some(r) = slot.as_ref() else { return 100 };
        // SAFETY: as in tm_gpu_virgl_turn
        if unsafe { Reader::new(r.link) }.pending() {
            0
        } else if r.fences.out() > 0 {
            1
        } else {
            r.present
                .wait(time)
                .map_or(100, |ms| ms.clamp(1.0, 100.0) as u32)
        }
    })
}
