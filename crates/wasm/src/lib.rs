//! The VM as one wasm module per instruction set: `tidemark.wasm` (x86-64, [`x86`]) and, built with the `arm64`
//! feature, `tidemark-arm64.wasm` ([`arm64`]). Both export the same `tm_*` functions, so the host drives either the
//! same way.
//!
//! The host (`packages/runtime`) instantiates the module once per thread, all on one shared memory: a Worker per
//! processor (`tm_run_cpu`), one that looks at the devices every millisecond (`tm_poll`), and one that serves the
//! disk (`tm_run_disk`). The first instance builds the machine (`tm_boot`). Everything the VM needs from outside
//! comes through the `host_*` imports, which every instance has.
//!
//! The same module, on a memory of its own, also works on disk images outside a running machine ([`image`]).
#![cfg(target_arch = "wasm32")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::SeqCst};

mod image;
mod internet;
mod net;
mod storage;

#[cfg(feature = "arm64")]
mod arm64;
#[cfg(feature = "arm64")]
use arm64 as machine;
#[cfg(not(feature = "arm64"))]
mod x86;
#[cfg(not(feature = "arm64"))]
use x86 as machine;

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
    #[cfg_attr(feature = "arm64", allow(dead_code))]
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

#[cfg_attr(feature = "arm64", allow(dead_code))]
pub(crate) fn random() -> u64 {
    unsafe { ((host_random() as u64) << 32) | host_random() as u64 }
}

/// Zeroed memory that is never freed.
#[allow(dead_code)]
pub(crate) fn leak(bytes: u64) -> u64 {
    let mut v = std::mem::ManuallyDrop::new(vec![0u8; bytes as usize]);
    v.as_mut_ptr() as u64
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
