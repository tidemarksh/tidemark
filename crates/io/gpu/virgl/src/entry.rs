//! What the GPU worker calls (the module's exports): start, a turn, a picture drawn, how long to wait, where the
//! device's doorbell is. Each only calls the parts.

use tm_gpu_link::{Local, Reader, Shared, word};

use crate::commands::Commands;
use crate::fences::Fences;
use crate::present::Present;
use crate::stats::Stats;
use tm_gpu_rt::{Global, log, now};

struct Renderer {
    link: Local,
    commands: Commands,
    fences: Fences,
    present: Present,
    stats: Option<Stats>,
    /// when the last turn ended (the time to the next is the worker's waiting)
    turned_at: f64,
}

static RENDERER: Global<Option<Renderer>> = Global::new(None);

/// The link at `link` (the device's, in the VM's memory this module shares).
fn link_at(link: usize) -> Local {
    // SAFETY: the worker passes the device's link, which lives as long as the device
    unsafe { Local::new(link as *mut u8) }
}

/// Start the renderer on the link at `link`: on the canvas the worker gave (Module.canvas), with its whole log when
/// `debug`, the recorded GL state checked at each context switch when `check`, its timings in the log when `stats`;
/// the capability sets filled. Returns 0, or -1 (why is in the log; the link's state tells the device).
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_init(link: usize, debug: u32, check: u32, stats: u32) -> i32 {
    let link = link_at(link);
    let started = crate::room::room()
        .and_then(|()| crate::start::start(debug != 0, check != 0))
        .and_then(|()| crate::caps::fill(&link));
    if let Err(why) = started {
        log(&alloc::format!("3D: {why}"), true);
        link.store(word::STATE, tm_gpu_link::FAILED);
        return -1;
    }
    let t = now();
    RENDERER.with(|slot| {
        *slot = Some(Renderer {
            commands: Commands::new(link.base()),
            fences: Fences::default(),
            present: Present::new(),
            stats: (stats != 0).then(|| Stats::new(t)),
            turned_at: t,
            link,
        })
    });
    RENDERER.with(|r| {
        r.as_ref()
            .unwrap()
            .link
            .store(word::STATE, tm_gpu_link::READY)
    });
    0
}

extern crate alloc;

/// The address of the link's doorbell, for the worker to wait on.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_doorbell() -> usize {
    RENDERER.with(|r| {
        r.as_ref()
            .map_or(0, |r| r.link.base() as usize + 4 * word::DOORBELL)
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
        if commands.work.is_none() {
            // (the device sends nothing after a save or a load until it is done)
            Reader::new(link).take(|record| {
                commands.run(record, link, present, stats.as_mut());
                // a fenced command: its fence follows it
                if let Some(f) = record.fence() {
                    fences.make(f, time);
                }
            });
        }
        if let Some(work) = commands.work.as_ref()
            && let Some(done) = crate::save::step(work)
        {
            let kind = match work {
                crate::save::Work::Save(_) => tm_gpu_link::event::SAVED,
                crate::save::Work::Load(_) => tm_gpu_link::event::LOADED,
            };
            if let Err(why) = &done {
                log(&alloc::format!("3D: {why}"), true);
            }
            // (the device waits for it: it is posted when there is room)
            let event = tm_gpu_link::Event::done(kind, done.is_ok(), *done.as_ref().unwrap_or(&0));
            while !tm_gpu_link::post(link, event) {}
            commands.work = None;
        }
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
        if r.commands.work.is_some() {
            1
        } else if Reader::new(&r.link).pending() {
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
