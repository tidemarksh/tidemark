//! The machine as one wasm module per machine kind: the crate built with that kind's feature (`x86_64-q35`,
//! `aarch64-virt`, `riscv64-virt`; `cargo xtask wasm` puts each in `target/modules/<kind>/tidemark.wasm`). Every module exports
//! the same `tm_*` functions ([`entry`]), so the host drives each the same way. It runs on its instruction set's
//! engine, a module of its own on the same guest memory ([`engine`]).
//!
//! The host (`packages/system`) instantiates the module once per thread, all on one shared memory: a Worker per
//! processor (`tm_run_cpu`), one that looks at the devices every millisecond (`tm_poll`), and one that serves the
//! disk (`tm_run_disk`). The first instance builds the machine (`tm_boot`). Everything the machine needs from outside
//! comes through the `host_*` imports, which every instance has, and the `engine` imports (the engine's instance on
//! the same thread).
//!
//! The same module, on a memory of its own, also works on disk images outside a running machine ([`image`]).
#![cfg(target_family = "wasm")]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering::SeqCst};

mod engine;
mod image;
mod renderer;
mod storage;

mod entry;

// The machine kind this module is built for: one feature, one machine crate (with its instruction set's engine).
#[cfg(feature = "aarch64-virt")]
use tm_platform_aarch64_virt as platform;
#[cfg(feature = "riscv64-virt")]
use tm_platform_riscv64_virt as platform;
#[cfg(feature = "x86_64-q35")]
use tm_platform_x86_64_q35 as platform;
#[cfg(not(any(
    feature = "x86_64-q35",
    feature = "aarch64-virt",
    feature = "riscv64-virt"
)))]
compile_error!("build with one machine kind's feature");
#[cfg(any(
    all(feature = "x86_64-q35", feature = "aarch64-virt"),
    all(feature = "x86_64-q35", feature = "riscv64-virt"),
    all(feature = "aarch64-virt", feature = "riscv64-virt")
))]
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
    /// what the guest agent (qemu-ga) wrote
    fn host_agent_out(ptr: *const u8, len: usize);
    /// what the page has for the guest agent now: copies up to `len` bytes, returns how many
    fn host_agent_in(ptr: *mut u8, len: usize) -> usize;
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

pub(crate) fn agent_out(b: &[u8]) {
    unsafe { host_agent_out(b.as_ptr(), b.len()) }
}

pub(crate) fn agent_in(buf: &mut [u8]) -> usize {
    unsafe { host_agent_in(buf.as_mut_ptr(), buf.len()) }
}

pub(crate) fn random() -> u64 {
    unsafe { ((host_random() as u64) << 32) | host_random() as u64 }
}

/// Where the screen's words are (`tm_devices::screen`).
#[unsafe(no_mangle)]
pub extern "C" fn tm_display() -> *const AtomicU32 {
    tm_devices::screen::words()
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
