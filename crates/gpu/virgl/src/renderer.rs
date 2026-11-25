//! virglrenderer started on the worker's WebGL2 context, and the device's ring run on it.

extern crate alloc;

use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::vec::Vec;
use core::ffi::{c_char, c_int, c_void};
use core::sync::atomic::{AtomicU32, Ordering};

use tm_emscripten_sys as em;
use tm_gpu_link::{Reader, Record, op, word};
use tm_virglrenderer_sys as v;

use crate::present::Present;
use crate::rt::{Global, ROOM_END, log, now};

// The port's functions (third_party/virglrenderer/port: vctx.h, and the GL errors in epoxy/gl.h).
unsafe extern "C" {
    fn tm_vctx_init();
    fn tm_vctx_create() -> *mut c_void;
    fn tm_vctx_destroy(ctx: *mut c_void);
    fn tm_vctx_make_current(ctx: *mut c_void);
    fn tm_vctx_switch_stats(out: *mut u32);
    fn tm_vctx_check(check: bool);
    fn tm_ask_errors(ask: bool);
}

/// The shortest time between two pictures sent to the page (it shows them at the display's rate): a scanout flushed
/// sooner waits, and the last one is always sent.
const PRESENT_MS: f64 = 8.0;

/// The timings (the machine tab's `virgl-stats`): sums in ms and counts over the last period.
#[derive(Default)]
struct Stats {
    since: f64,
    turns: u32,
    waits: f64,
    submits: u32,
    submit_ms: f64,
    records: u32,
    fences: u32,
    fence_ms: f64,
    fence_max_ms: f64,
    presents: u32,
    present_ms: f64,
    out_sum: u32,
    out_max: usize,
}

struct Scanout {
    resource: u32,
    width: u32,
    height: u32,
}

struct Renderer {
    words: &'static [AtomicU32],
    /// each resource's backing: the iovec array the renderer keeps
    backings: BTreeMap<u32, Vec<v::iovec>>,
    scanout: Option<Scanout>,
    /// the scanout was flushed since its last picture
    flushed: bool,
    presented_at: f64,
    /// the fences out, in the order made: their ids and when. The renderer's fences are mergeable: when several pass
    /// together it reports the last only, which stands for every fence made before it.
    made: VecDeque<(u32, f64)>,
    present: Present,
    stats: Option<Stats>,
    /// when the last turn ended (the time to the next is the worker's waiting)
    turned_at: f64,
}

static RENDERER: Global<Option<Renderer>> = Global::new(None);
/// The fences virglrenderer said passed, not yet taken (filled by its callback, while it runs).
static PASSED: Global<Vec<u32>> = Global::new(Vec::new());
/// The renderer's log level: its lines below it are not shown.
static LOG_LEVEL: Global<u32> = Global::new(v::virgl_log_level_flags_VIRGL_LOG_LEVEL_WARNING);

unsafe extern "C" fn write_fence(_cookie: *mut c_void, fence: u32) {
    PASSED.with(|p| p.push(fence));
}

unsafe extern "C" fn create_gl_context(
    _cookie: *mut c_void,
    _scanout: c_int,
    _param: *mut v::virgl_renderer_gl_ctx_param,
) -> v::virgl_renderer_gl_context {
    unsafe { tm_vctx_create() }
}

unsafe extern "C" fn destroy_gl_context(_cookie: *mut c_void, ctx: v::virgl_renderer_gl_context) {
    unsafe { tm_vctx_destroy(ctx) }
}

unsafe extern "C" fn make_current(
    _cookie: *mut c_void,
    _scanout: c_int,
    ctx: v::virgl_renderer_gl_context,
) -> c_int {
    unsafe { tm_vctx_make_current(ctx) };
    0
}

unsafe extern "C" fn log_line(
    level: v::virgl_log_level_flags,
    message: *const c_char,
    _user: *mut c_void,
) {
    if level < LOG_LEVEL.with(|l| *l) {
        return;
    }
    let text = unsafe { core::ffi::CStr::from_ptr(message) }.to_string_lossy();
    log(
        &format!("virgl: {}", text.trim_end()),
        level >= v::virgl_log_level_flags_VIRGL_LOG_LEVEL_WARNING,
    );
}

static CALLBACKS: Global<v::virgl_renderer_callbacks> = Global::new(v::virgl_renderer_callbacks {
    version: 1,
    write_fence: Some(write_fence),
    create_gl_context: Some(create_gl_context),
    destroy_gl_context: Some(destroy_gl_context),
    make_current: Some(make_current),
    get_drm_fd: None,
    write_context_fence: None,
    get_server_fd: None,
    get_egl_display: None,
});

/// The link's words at `link` (the device's `tm_gpu_link` memory, in the VM's memory this module shares).
fn words_at(link: u32) -> &'static [AtomicU32] {
    // SAFETY: the worker passes the device's link, which lives as long as the device
    unsafe { core::slice::from_raw_parts(link as usize as *const AtomicU32, word::COUNT) }
}

/// Start the renderer on the link at `link`: the WebGL2 context on the canvas the worker gave (Module.canvas), with
/// its whole log when `debug`, its timings in the log when `stats`; the capability sets filled. Returns 0, or why not
/// (negative), said in the log; the link's state says the same to the device.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_init(link: u32, debug: u32, stats: u32) -> i32 {
    let words = words_at(link);
    let fail = |why: &str, code: i32| {
        log(&format!("3D: {why}"), true);
        words[word::STATE].store(tm_gpu_link::FAILED, Ordering::Release);
        code
    };
    if (core::arch::wasm32::memory_size(0) << 16) < ROOM_END || !crate::rt::in_room() {
        return fail(
            "the machine's memory does not leave the renderer its room",
            -1,
        );
    }
    if debug != 0 {
        LOG_LEVEL.with(|l| *l = v::virgl_log_level_flags_VIRGL_LOG_LEVEL_DEBUG);
        unsafe {
            tm_ask_errors(true);
            tm_vctx_check(true);
        }
    }
    // the WebGL2 context
    let mut a = core::mem::MaybeUninit::<em::EmscriptenWebGLContextAttributes>::uninit();
    let gl = unsafe {
        em::emscripten_webgl_init_context_attributes(a.as_mut_ptr());
        let mut a = a.assume_init();
        a.majorVersion = 2;
        a.minorVersion = 0;
        a.alpha = false;
        a.depth = false;
        a.stencil = false;
        a.antialias = false;
        a.premultipliedAlpha = false;
        a.preserveDrawingBuffer = false;
        a.enableExtensionsByDefault = true;
        em::emscripten_webgl_create_context(c"#canvas".as_ptr(), &a)
    };
    if (gl as isize) <= 0 {
        return fail(
            &format!(
                "the renderer could not start on WebGL2 (no context: {})",
                gl as isize
            ),
            -2,
        );
    }
    if unsafe { em::emscripten_webgl_make_context_current(gl) }
        != em::EMSCRIPTEN_RESULT_SUCCESS as i32
    {
        return fail(
            "the renderer could not start on WebGL2 (its context cannot be made current)",
            -3,
        );
    }
    unsafe { tm_vctx_init() };
    let present = Present::new(unsafe { tm_vctx_create() });
    // virglrenderer (a cookie is required; the callbacks have no use for one)
    static COOKIE: Global<u32> = Global::new(0);
    let r = unsafe {
        v::virgl_set_log_callback(Some(log_line), core::ptr::null_mut(), None);
        v::virgl_renderer_init(
            COOKIE.with(|c| c as *mut u32 as *mut c_void),
            v::VIRGL_RENDERER_USE_GLES as c_int,
            CALLBACKS.with(|c| c as *mut v::virgl_renderer_callbacks),
        )
    };
    if r < 0 {
        return fail(&format!("the renderer could not start on WebGL2 ({r})"), -4);
    }
    // the capability sets: each one's version and size, then the sets
    let mut sets = [(0u32, 0usize); tm_gpu_link::CAPSETS];
    for (k, set) in sets.iter_mut().enumerate() {
        let (mut version, mut size) = (0u32, 0u32);
        unsafe { v::virgl_renderer_get_cap_set(k as u32 + 1, &mut version, &mut size) };
        *set = (version, size as usize);
    }
    let sizes: [usize; tm_gpu_link::CAPSETS] = core::array::from_fn(|k| sets[k].1);
    let caps = words[word::CAPS_ADDR].load(Ordering::Acquire) as usize as *mut u32;
    let caps_words = words[word::CAPS_SIZE].load(Ordering::Acquire) as usize / 4;
    if tm_gpu_link::capset_at(&sizes, tm_gpu_link::CAPSETS)
        + sizes[tm_gpu_link::CAPSETS - 1].div_ceil(4)
        > caps_words
    {
        return fail("the capability sets do not fit", -5);
    }
    for (k, &(version, size)) in sets.iter().enumerate() {
        unsafe {
            let at = caps.add(tm_gpu_link::capset_at(&sizes, k + 1));
            v::virgl_renderer_fill_caps(k as u32 + 1, version, at as *mut c_void);
            caps.add(2 * k).write_volatile(version);
            caps.add(2 * k + 1).write_volatile(size as u32);
        }
    }
    let t = now();
    RENDERER.with(|slot| {
        *slot = Some(Renderer {
            words,
            backings: BTreeMap::new(),
            scanout: None,
            flushed: false,
            presented_at: f64::NEG_INFINITY,
            made: VecDeque::new(),
            present,
            stats: (stats != 0).then(|| Stats {
                since: t,
                ..Stats::default()
            }),
            turned_at: t,
        })
    });
    words[word::STATE].store(tm_gpu_link::READY, Ordering::Release);
    0
}

/// The address of the link's doorbell, for the worker to wait on.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_doorbell() -> u32 {
    RENDERER.with(|r| {
        r.as_ref()
            .map_or(0, |r| r.words[word::DOORBELL].as_ptr() as usize as u32)
    })
}

/// Run what the device put into the ring, take the fences that passed, and say whether a picture is due: the
/// scanout's size (width in the high 16 bits, height in the low), for the worker to size the canvas and call
/// [`tm_gpu_virgl_present`]; 0 if none is due.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_turn(time: f64) -> u32 {
    RENDERER.with(|slot| {
        let Some(r) = slot.as_mut() else { return 0 };
        if let Some(s) = r.stats.as_mut() {
            s.waits += time - r.turned_at;
        }
        // SAFETY: the device's link (its ring is in the memory this module shares)
        let mut reader = unsafe { Reader::new(r.words) };
        reader.take(|record| r.run(record, time));
        // the fences that passed (the renderer looks at its GL fences)
        unsafe { v::virgl_renderer_poll() };
        let passed = PASSED.with(core::mem::take);
        if let Some(&last) = passed.last() {
            r.words[word::FENCE_DONE].store(last, Ordering::Release);
            for id in passed {
                let Some(k) = r.made.iter().position(|&(f, _)| f == id) else {
                    continue;
                };
                for (_, at) in r.made.drain(..=k) {
                    if let Some(s) = r.stats.as_mut() {
                        s.fences += 1;
                        s.fence_ms += time - at;
                        s.fence_max_ms = s.fence_max_ms.max(time - at);
                    }
                }
            }
        }
        let due = match &r.scanout {
            Some(s) if r.flushed && time - r.presented_at >= PRESENT_MS => {
                r.flushed = false;
                r.presented_at = time;
                (s.width.min(0xffff) << 16) | s.height.min(0xffff)
            }
            _ => 0,
        };
        r.statistics(time);
        r.turned_at = now();
        due
    })
}

/// Draw the scanout over the canvas (the worker sized it as [`tm_gpu_virgl_turn`] said). Returns 0, or -1 if the
/// scanout shows no texture.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_present() -> i32 {
    RENDERER.with(|slot| {
        let Some(r) = slot.as_mut() else { return -1 };
        let Some(s) = &r.scanout else { return -1 };
        let t = now();
        let done = r.present.draw(s.resource, s.width, s.height);
        if let Some(st) = r.stats.as_mut() {
            st.presents += 1;
            st.present_ms += now() - t;
        }
        if done { 0 } else { -1 }
    })
}

/// How long the worker may wait for the doorbell before the next turn, in ms: 0 when records wait in the ring (the
/// worker only yields to its event loop), 1 while fences are out (WebGL's fences pass only between tasks), the time
/// to a picture that is due, else 100.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gpu_virgl_wait_ms(time: f64) -> u32 {
    RENDERER.with(|slot| {
        let Some(r) = slot.as_ref() else { return 100 };
        // SAFETY: as in tm_gpu_virgl_turn
        if unsafe { Reader::new(r.words) }.pending() {
            0
        } else if !r.made.is_empty() {
            1
        } else if r.flushed && r.scanout.is_some() {
            (PRESENT_MS - (time - r.presented_at)).clamp(1.0, PRESENT_MS) as u32
        } else {
            100
        }
    })
}

impl Renderer {
    fn drop_backing(&mut self, id: u32) {
        if self.backings.remove(&id).is_some() {
            unsafe {
                v::virgl_renderer_resource_detach_iov(
                    id as c_int,
                    core::ptr::null_mut(),
                    core::ptr::null_mut(),
                )
            };
        }
    }

    /// Run one record.
    fn run(&mut self, rec: Record<'_>, time: f64) {
        let a = |k: usize| rec.arg(k);
        // (the record's words and bytes, in the ring: the renderer copies what it keeps)
        let body = rec.body().as_ptr() as *mut c_void;
        let after = |words: usize| rec.bytes_after(words).as_ptr() as *mut c_void;
        unsafe {
            match rec.op() {
                op::CTX_CREATE => {
                    v::virgl_renderer_context_create(a(0), a(1), after(2) as *const c_char);
                }
                op::CTX_DESTROY => v::virgl_renderer_context_destroy(a(0)),
                op::CTX_ATTACH => {
                    v::virgl_renderer_ctx_attach_resource(a(0) as c_int, a(1) as c_int)
                }
                op::CTX_DETACH => {
                    v::virgl_renderer_ctx_detach_resource(a(0) as c_int, a(1) as c_int)
                }
                op::RESOURCE_CREATE => {
                    // (the record's words are virgl_renderer_resource_create_args, in its order)
                    v::virgl_renderer_resource_create(
                        body as *mut v::virgl_renderer_resource_create_args,
                        core::ptr::null_mut(),
                        0,
                    );
                }
                op::RESOURCE_UNREF => {
                    self.drop_backing(a(0));
                    v::virgl_renderer_resource_unref(a(0));
                    if self.scanout.as_ref().is_some_and(|s| s.resource == a(0)) {
                        self.scanout = None;
                    }
                }
                op::ATTACH_BACKING => {
                    let (id, count) = (a(0), a(1) as usize);
                    self.drop_backing(id);
                    let mut iov: Vec<v::iovec> = (0..count)
                        .map(|k| v::iovec {
                            iov_base: a(2 + 2 * k) as usize as *mut c_void,
                            iov_len: a(3 + 2 * k) as usize,
                        })
                        .collect();
                    if v::virgl_renderer_resource_attach_iov(
                        id as c_int,
                        iov.as_mut_ptr(),
                        count as c_int,
                    ) == 0
                    {
                        self.backings.insert(id, iov);
                    }
                }
                op::DETACH_BACKING => self.drop_backing(a(0)),
                c @ (op::TRANSFER_TO_HOST | op::TRANSFER_FROM_HOST) => {
                    let offset = a(11) as u64 | (a(12) as u64) << 32;
                    let bx = rec.bytes_after(5).as_ptr() as *mut v::virgl_box;
                    if c == op::TRANSFER_TO_HOST {
                        v::virgl_renderer_transfer_write_iov(
                            a(0),
                            a(1),
                            a(2) as c_int,
                            a(3),
                            a(4),
                            bx,
                            offset,
                            core::ptr::null_mut(),
                            0,
                        );
                    } else {
                        v::virgl_renderer_transfer_read_iov(
                            a(0),
                            a(1),
                            a(2),
                            a(3),
                            a(4),
                            bx,
                            offset,
                            core::ptr::null_mut(),
                            0,
                        );
                    }
                }
                op::SUBMIT => {
                    let t = now();
                    v::virgl_renderer_submit_cmd(after(2), a(0) as c_int, (a(1) / 4) as c_int);
                    if let Some(s) = self.stats.as_mut() {
                        s.submits += 1;
                        s.submit_ms += now() - t;
                    }
                }
                op::SCANOUT => {
                    self.scanout = (a(0) != 0).then(|| Scanout {
                        resource: a(0),
                        width: a(3),
                        height: a(4),
                    });
                    self.flushed = self.scanout.is_some();
                }
                op::FLUSH => {
                    if self.scanout.as_ref().is_some_and(|s| s.resource == a(0)) {
                        self.flushed = true;
                    }
                }
                op::CURSOR => self.cursor(a(0)),
                op::RESET => {
                    let ids: Vec<u32> = self.backings.keys().copied().collect();
                    for id in ids {
                        self.drop_backing(id);
                    }
                    v::virgl_renderer_reset();
                    self.scanout = None;
                }
                _ => {}
            }
            // a fenced command: its fence follows it (fences pass in order)
            if let Some((id, ctx)) = rec.fence() {
                v::virgl_renderer_create_fence(id as c_int, ctx);
                self.made.push_back((id, time));
            }
        }
        if let Some(s) = self.stats.as_mut() {
            s.records += 1;
        }
    }

    /// The cursor's image read back into the link's (64 x 64, B, G, R, A as the guest drew it).
    fn cursor(&mut self, resource: u32) {
        let side = tm_gpu_link::CURSOR_SIDE;
        let (mut width, mut height) = (0u32, 0u32);
        let data = unsafe { v::virgl_renderer_get_cursor_data(resource, &mut width, &mut height) }
            as *mut u32;
        if data.is_null() {
            return;
        }
        let out = self.words[word::CURSOR_ADDR].load(Ordering::Acquire) as usize as *mut u32;
        unsafe {
            core::ptr::write_bytes(out, 0, side * side);
            for y in 0..(height as usize).min(side) {
                core::ptr::copy_nonoverlapping(
                    data.add(y * width as usize),
                    out.add(y * side),
                    (width as usize).min(side),
                );
            }
            unsafe extern "C" {
                fn free(p: *mut c_void);
            }
            free(data as *mut c_void);
        }
        self.words[word::CURSOR_SHAPE].fetch_add(1, Ordering::Release);
    }

    /// The timings in the log, every two seconds (with `virgl-stats`).
    fn statistics(&mut self, time: f64) {
        let out = self.made.len();
        let Some(s) = self.stats.as_mut() else { return };
        s.turns += 1;
        s.out_sum += out as u32;
        s.out_max = s.out_max.max(out);
        if time - s.since < 2000.0 {
            return;
        }
        let mut sw = [0u32; 3];
        unsafe { tm_vctx_switch_stats(sw.as_mut_ptr()) };
        let avg = |sum: f64, n: u32| {
            if n == 0 {
                alloc::string::String::from("-")
            } else {
                format!("{:.2}", sum / n as f64)
            }
        };
        log(
            &format!(
                "3D stats (2 s): {} turns, waited {} ms a turn; {} records, {} submits {} ms each; {} fences passed {} ms \
                 after made (max {:.1}), {} out (max {}); {} presents {} ms each; {} context switches {} ms each \
                 (saving {})",
                s.turns,
                avg(s.waits, s.turns),
                s.records,
                s.submits,
                avg(s.submit_ms, s.submits),
                s.fences,
                avg(s.fence_ms, s.fences),
                s.fence_max_ms,
                avg(s.out_sum as f64, s.turns),
                s.out_max,
                s.presents,
                avg(s.present_ms, s.presents),
                sw[0],
                avg(sw[1] as f64 / 1000.0, sw[0]),
                avg(sw[2] as f64 / 1000.0, sw[0]),
            ),
            false,
        );
        *s = Stats {
            since: time,
            ..Stats::default()
        };
    }
}
