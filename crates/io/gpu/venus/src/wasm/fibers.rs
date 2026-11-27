//! vkr's threads as fibers of the renderer's one thread (Emscripten's fibers, on Asyncify): a thread vkr starts
//! (`pthread_create`) is a fiber; where it waits (a condition, a yield, a sleep) it switches back to the scheduler, which
//! runs each fiber that can go, in turn, until none can. The guest's command stream (the link's records) runs in a fiber
//! too, as vkr waits there as well (for a ring to catch up).
//!
//! Waiting never blocks: a fiber waiting on a condition goes on when it is signaled; one that yields or sleeps goes on at
//! the next turn of the worker. Mutexes have nothing to guard (one fiber runs at a time, switching only where it waits).
//! The functions on a fiber's stack when it switches are the ones Asyncify instruments (module.toml).

extern crate alloc;

use alloc::boxed::Box;
use alloc::vec::Vec;
use core::ffi::c_void;

use tm_gpu_rt::{Global, now};

/// emscripten_fiber_t (its size, generously)
#[repr(C, align(16))]
struct Fiber([u8; 64]);

unsafe extern "C" {
    fn emscripten_fiber_init(
        f: *mut Fiber,
        entry: extern "C" fn(*mut c_void),
        arg: *mut c_void,
        c_stack: *mut u8,
        c_size: usize,
        a_stack: *mut u8,
        a_size: usize,
    );
    fn emscripten_fiber_init_from_current_context(f: *mut Fiber, a_stack: *mut u8, a_size: usize);
    fn emscripten_fiber_swap(old: *mut Fiber, new: *mut Fiber);
    fn malloc(n: usize) -> *mut u8;
    fn free(p: *mut u8);
}

/// A fiber's C stack, and the room for its unwound frames (only the instrumented ones are kept).
const C_STACK: usize = 1 << 20;
const ASYNCIFY_STACK: usize = 64 << 10;

#[derive(Clone, Copy, PartialEq)]
enum Wait {
    /// it can go
    No,
    /// on a condition (its address), or until a time (ms) passes, if given
    On(usize, Option<f64>),
    /// until the next turn
    Turn,
}

type Entry = unsafe extern "C" fn(*mut c_void) -> *mut c_void;

struct Task {
    fiber: Box<Fiber>,
    /// its C stack and Asyncify's room (freed when it is joined)
    stacks: (*mut u8, *mut u8),
    wait: Wait,
    /// its last wait ended by its time, not by its condition
    timed_out: bool,
    done: bool,
    entry: Entry,
    arg: *mut c_void,
}

struct Scheduler {
    /// the scheduler's own context (the worker's call into the module)
    main: Fiber,
    started: bool,
    tasks: Vec<Task>,
    current: Option<usize>,
}

static SCHEDULER: Global<Scheduler> = Global::new(Scheduler {
    main: Fiber([0; 64]),
    started: false,
    tasks: Vec::new(),
    current: None,
});

/// (the scheduler's state; switching happens outside of it)
fn scheduler() -> *mut Scheduler {
    SCHEDULER.with(|s| s as *mut Scheduler)
}

/// The scheduler, for a moment (no reference to it is held across a switch: the fibers each take it).
fn with<R>(f: impl FnOnce(&mut Scheduler) -> R) -> R {
    // SAFETY: one thread; the reference ends before any switch
    unsafe { f(&mut *scheduler()) }
}

extern "C" fn trampoline(arg: *mut c_void) {
    let k = arg as usize;
    let (entry, a) = with(|s| (s.tasks[k].entry, s.tasks[k].arg));
    unsafe { entry(a) };
    // (the fiber's end: back to the scheduler, never to come here again)
    let (fiber, main) = with(|s| {
        s.tasks[k].done = true;
        (
            &mut *s.tasks[k].fiber as *mut Fiber,
            &mut s.main as *mut Fiber,
        )
    });
    unsafe { emscripten_fiber_swap(fiber, main) };
}

/// Start a fiber running `entry(arg)`: its number.
pub fn spawn(entry: Entry, arg: *mut c_void) -> usize {
    let (k, fiber, first) = with(|s| {
        let first = !s.started;
        s.started = true;
        let k = s.tasks.len();
        s.tasks.push(Task {
            fiber: Box::new(Fiber([0; 64])),
            stacks: (core::ptr::null_mut(), core::ptr::null_mut()),
            wait: Wait::No,
            timed_out: false,
            done: false,
            entry,
            arg,
        });
        (
            k,
            &mut *s.tasks[k].fiber as *mut Fiber,
            first.then_some(&mut s.main as *mut Fiber),
        )
    });
    unsafe {
        if let Some(main) = first {
            emscripten_fiber_init_from_current_context(
                main,
                malloc(ASYNCIFY_STACK),
                ASYNCIFY_STACK,
            );
        }
        let stacks = (malloc(C_STACK), malloc(ASYNCIFY_STACK));
        with(|s| s.tasks[k].stacks = stacks);
        emscripten_fiber_init(
            fiber,
            trampoline,
            k as *mut c_void,
            stacks.0,
            C_STACK,
            stacks.1,
            ASYNCIFY_STACK,
        );
    }
    k
}

/// Fiber `k` is joined: it was told to stop (vkr's threads end their loop without cleaning anything up once told), so
/// it is not run again, wherever it waits, and its stacks are freed. (Joining does not switch: the paths that join are
/// many, and each would have to be instrumented.)
pub fn join(k: usize) {
    let stacks = with(|s| {
        if s.current == Some(k) {
            return None;
        }
        let t = s.tasks.get_mut(k)?;
        if t.stacks.0.is_null() {
            return None;
        }
        t.done = true;
        Some(core::mem::replace(
            &mut t.stacks,
            (core::ptr::null_mut(), core::ptr::null_mut()),
        ))
    });
    if let Some((c, a)) = stacks {
        unsafe {
            free(c);
            free(a);
        }
    }
}

/// Switch from the current fiber to the scheduler, waiting as `wait` says. Outside of a fiber, nothing.
fn switch(wait: Wait) {
    let Some((fiber, main)) = with(|s| {
        let k = s.current?;
        s.tasks[k].wait = wait;
        Some((
            &mut *s.tasks[k].fiber as *mut Fiber,
            &mut s.main as *mut Fiber,
        ))
    }) else {
        return;
    };
    unsafe { emscripten_fiber_swap(fiber, main) };
}

/// Wait on condition `cond` (its address), until `until` (ms) if given. False: the time ran out first.
pub fn wait_on(cond: usize, until: Option<f64>) -> bool {
    switch(Wait::On(cond, until));
    with(|s| s.current.is_none_or(|k| !s.tasks[k].timed_out))
}

/// Let the others run; go on at the next turn.
pub fn yield_turn() {
    switch(Wait::Turn);
}

/// Wake the fibers waiting on `cond`.
pub fn wake(cond: usize) {
    with(|s| {
        for t in s.tasks.iter_mut() {
            if matches!(t.wait, Wait::On(c, _) if c == cond) {
                t.wait = Wait::No;
                t.timed_out = false;
            }
        }
    });
}

/// Run the fibers that can go until none can (each yielding one runs once a turn). Whether one waits for the next turn
/// (or a time), for the worker to come back soon.
#[inline(never)]
pub fn run() -> bool {
    // what waits for the turn, or for a time that has passed, goes now
    let t = now();
    with(|s| {
        for task in s.tasks.iter_mut() {
            match task.wait {
                Wait::Turn => task.wait = Wait::No,
                Wait::On(_, Some(until)) if t >= until => {
                    task.wait = Wait::No;
                    task.timed_out = true;
                }
                _ => {}
            }
        }
    });
    while let Some((fiber, main)) = with(|s| {
        let k = s.tasks.iter().position(|t| !t.done && t.wait == Wait::No)?;
        s.current = Some(k);
        Some((
            &mut *s.tasks[k].fiber as *mut Fiber,
            &mut s.main as *mut Fiber,
        ))
    }) {
        unsafe { emscripten_fiber_swap(main, fiber) };
        with(|s| s.current = None);
    }
    with(|s| {
        s.tasks
            .iter()
            .any(|t| !t.done && matches!(t.wait, Wait::Turn | Wait::On(_, Some(_))))
    })
}

/// The driver's yield (its vkWaitForFences): let the others run.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_yield() {
    yield_turn();
}

/// The fibers as a line for the log: each one's state (done, runnable, waiting on a condition or for the turn).
pub fn describe() -> alloc::string::String {
    use core::fmt::Write;
    let t = now();
    with(|s| {
        let mut out = alloc::string::String::new();
        for (k, task) in s.tasks.iter().enumerate() {
            let state = match (task.done, task.wait) {
                (true, _) => alloc::string::String::from("done"),
                (_, Wait::No) => "runnable".into(),
                (_, Wait::Turn) => "turn".into(),
                (_, Wait::On(c, None)) => alloc::format!("on {c:#x}"),
                (_, Wait::On(c, Some(u))) => alloc::format!("on {c:#x} for {:.0} ms", u - t),
            };
            let _ = write!(out, "{}{k}: {state}", if k == 0 { "" } else { "; " });
        }
        out
    })
}
