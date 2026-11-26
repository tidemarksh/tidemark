//! The VM as one wasm module per machine kind: the crate built with that kind's feature (`x86_64-q35`,
//! `aarch64-virt`; `cargo xtask wasm` puts each in `packages/webui/public/<kind>/tidemark.wasm`). Every module exports
//! the same `tm_*` functions ([`entry`]), so the host drives each the same way.
//!
//! The host (`packages/runtime`) instantiates the module once per thread, all on one shared memory: a Worker per
//! processor (`tm_run_cpu`), one that looks at the devices every millisecond (`tm_poll`), and one that serves the
//! disk (`tm_run_disk`). The first instance builds the machine (`tm_boot`). Everything the VM needs from outside
//! comes through the `host_*` imports, which every instance has.
//!
//! The same module, on a memory of its own, also works on disk images outside a running machine ([`image`]).
#![cfg(target_family = "wasm")]
// (the size of the 64-bit memory, `core::arch::wasm64::memory_size`, is a nightly API)
#![feature(simd_wasm64)]

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};
use std::sync::{Arc, Mutex};

mod code;
mod image;
mod internet;
mod net;
mod renderer;
mod storage;

mod entry;

// The machine kind this module is built for: one feature, one machine crate (with its instruction set's engine).
#[cfg(all(feature = "aarch64-virt", not(feature = "x86_64-q35")))]
use tm_platform_aarch64_virt as platform;
#[cfg(all(feature = "x86_64-q35", not(feature = "aarch64-virt")))]
use tm_platform_x86_64_q35 as platform;
#[cfg(not(any(feature = "x86_64-q35", feature = "aarch64-virt")))]
compile_error!("build with one machine kind's feature");
#[cfg(all(feature = "x86_64-q35", feature = "aarch64-virt"))]
compile_error!("build with one machine kind's feature, not two");

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// monotonic time (ns)
    fn host_now_ns() -> f64;
    /// wall-clock time (ms since 1970)
    fn host_wall_ms() -> f64;
    fn host_console_out(ptr: *const u8, len: usize);
    /// console input available now: copies up to `len` bytes, returns how many
    fn host_console_in(ptr: *mut u8, len: usize) -> usize;
    /// 32 random bits
    fn host_random() -> u32;
    fn host_log(ptr: *const u8, len: usize);
}

pub(crate) fn log(s: &str) {
    unsafe { host_log(s.as_ptr(), s.len()) }
}

/// The machine's clock (ns). Each thread has its own JavaScript clock (its own time origin, rounded on its own):
/// read alone, one processor could see a time earlier than one another processor has already seen. The guest's
/// clocks must be one clock for all processors, so no thread is given a time behind what any thread has been given.
pub(crate) fn clock() -> Arc<dyn Fn() -> u64 + Send + Sync> {
    static LAST: AtomicU64 = AtomicU64::new(0);
    Arc::new(|| {
        let t = unsafe { host_now_ns() as u64 };
        LAST.fetch_max(t, SeqCst).max(t)
    })
}

pub(crate) fn wall_ns() -> u64 {
    unsafe { (host_wall_ms() * 1e6) as u64 }
}

pub(crate) fn console_out(b: &[u8]) {
    unsafe { host_console_out(b.as_ptr(), b.len()) }
}

pub(crate) fn console_in(buf: &mut [u8]) -> usize {
    unsafe { host_console_in(buf.as_mut_ptr(), buf.len()) }
}

pub(crate) fn random() -> u64 {
    unsafe { ((host_random() as u64) << 32) | host_random() as u64 }
}

/// What the screen shows, for the page (it reads these words): a count of changes, whether a mode is set, width,
/// height, bytes a line, where the first pixel is (in this module's memory), bits a pixel, whether the guest uses the
/// tablet (else the pointer moves the PS/2 mouse: the page captures the pointer and sends its motion); then the
/// virtio GPU's cursor: a count of its image's changes, whether it is shown, its hot spot (x, y), where its 64 x 64
/// B, G, R, A image is, and 1 if the display has a cursor of its own (a virtio GPU); then 1 if the screen is on the
/// GPU worker's canvas (a VirGL GPU showing a resource of the renderer's); then the high halves of the two addresses
/// (the first pixel's, the cursor image's: the memory is 64-bit).
const DISPLAY_WORDS: usize = 17;
static DISPLAY: [AtomicU32; DISPLAY_WORDS] = [const { AtomicU32::new(0) }; DISPLAY_WORDS];
static PREFERRED: Mutex<(u32, u32)> = Mutex::new((0, 0));

/// What the guest shows.
pub(crate) struct Shown {
    pub width: u32,
    pub height: u32,
    pub stride: u32,
    /// where the first pixel is, in this module's memory
    pub at: u64,
    pub bpp: u32,
    /// on the GPU worker's canvas
    pub on_gpu: bool,
}

/// The screen's words for the page (see `DISPLAY`), counted as changed when they are.
/// `cursor`: its words (shape, shown, hot x, hot y, own), and where its image is.
pub(crate) fn publish_display(seen: Option<Shown>, tablet: u32, cursor: ([u32; 5], u64)) {
    let mut words = [0u32; DISPLAY_WORDS - 1];
    if let Some(s) = &seen {
        words[..6].copy_from_slice(&[1, s.width, s.height, s.stride, s.at as u32, s.bpp]);
        words[14] = (s.at >> 32) as u32;
    }
    words[6] = tablet;
    let ([shape, shown, hot_x, hot_y, own], image) = cursor;
    words[7..13].copy_from_slice(&[shape, shown, hot_x, hot_y, image as u32, own]);
    words[15] = (image >> 32) as u32;
    words[13] = seen.as_ref().is_some_and(|s| s.on_gpu) as u32;
    if DISPLAY[1..]
        .iter()
        .zip(words)
        .any(|(d, w)| d.load(SeqCst) != w)
    {
        for (d, w) in DISPLAY[1..].iter().zip(words) {
            d.store(w, SeqCst);
        }
        DISPLAY[0].fetch_add(1, SeqCst);
    }
}

/// Whether the page's screen size (0: none) is new: the guest is then told.
pub(crate) fn preferred_changed(width: u32, height: u32) -> bool {
    let want = (width, height);
    let mut p = PREFERRED.lock().unwrap();
    if width > 0 && *p != want {
        *p = want;
        true
    } else {
        false
    }
}

/// Where the screen's words are (see `DISPLAY`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_display() -> *const AtomicU32 {
    DISPLAY.as_ptr()
}

/// Zeroed memory that is never freed, starting at a multiple of 64 KiB (a wasm page: guest memory's store, whose pages
/// then start at multiples of 4 KiB in this memory as in the store).
#[allow(dead_code)]
pub(crate) fn leak(bytes: u64) -> u64 {
    let layout =
        std::alloc::Layout::from_size_align(bytes.max(1) as usize, 65536).expect("a layout");
    // SAFETY: a layout of non-zero size
    let p = unsafe { std::alloc::alloc_zeroed(layout) };
    if p.is_null() {
        std::alloc::handle_alloc_error(layout);
    }
    p as u64
}

/// Memory for the host to copy a file into, or to give a thread as its stack.
#[unsafe(no_mangle)]
pub extern "C" fn tm_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len);
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// Named pieces packed as `tm_boot` takes them: for each, its name's length and name, its length and bytes (lengths
/// 32-bit little-endian). None: cut short.
pub(crate) fn unpack_named(packed: &[u8]) -> Option<Vec<(String, &[u8])>> {
    let pieces = unpack_list(packed);
    if pieces.len() % 2 != 0 {
        return None;
    }
    pieces
        .chunks_exact(2)
        .map(|p| Some((String::from_utf8(p[0].to_vec()).ok()?, p[1])))
        .collect()
}

/// Pieces packed one after another, each its length (32-bit little-endian) and bytes. (A piece cut short ends it.)
pub(crate) fn unpack_list(packed: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while let Some(len) = packed.get(at..at + 4) {
        let n = u32::from_le_bytes(len.try_into().unwrap()) as usize;
        let Some(piece) = packed.get(at + 4..at + 4 + n) else {
            break;
        };
        out.push(piece);
        at += 4 + n;
    }
    out
}

/// The cloud-init seed's volume from the packed files (see `tm_boot`).
pub(crate) fn seed_volume(packed: &[u8]) -> Option<Vec<u8>> {
    let files = unpack_named(packed)?;
    let list: Vec<(&str, &[u8])> = files.iter().map(|(n, d)| (n.as_str(), *d)).collect();
    tm_devices::fat::volume("cidata", &list)
}
