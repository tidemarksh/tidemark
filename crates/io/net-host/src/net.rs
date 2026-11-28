//! The machine's network, for the tab's network thread: frames out of and into the cards,
//! and the services of the networks this tab serves. The cards are the module's: it says how to reach them
//! ([`set_cards`]).
//!
//! The network thread is a thread of this module that never blocks: it waits for the word at `tm_net_word` with
//! `Atomics.waitAsync`, takes what the cards sent (`tm_net_take`), carries it on the networks' channels, and gives the
//! cards what arrives for them (`tm_net_give`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering::SeqCst};

use tm_netstack::{Config, Services, decode_leases, encode_leases, gateway_mac};

use crate::log;

/// How the network reaches the module's cards: the next frame card `k` sent, and frames from their networks for
/// them (by their numbers).
pub struct Cards {
    pub take: fn(usize) -> Option<Vec<u8>>,
    pub give: fn(&[(u32, &[u8])]),
}

static CARDS: std::sync::OnceLock<Cards> = std::sync::OnceLock::new();

/// The module's cards (once, before the network thread starts).
pub fn set_cards(cards: Cards) {
    let _ = CARDS.set(cards);
}

pub(crate) fn give(frames: &[(u32, &[u8])]) {
    if let Some(c) = CARDS.get() {
        (c.give)(frames)
    }
}

/// Counts the frames the guest sent: the network thread waits on it.
static WORD: AtomicI32 = AtomicI32::new(0);

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    /// Wake whoever waits on the word at `ptr` (`Atomics.notify`).
    fn host_notify(ptr: *const i32);
}

/// A card has something to send.
pub fn wake() {
    WORD.fetch_add(1, SeqCst);
    unsafe { host_notify(WORD.as_ptr()) };
}

/// The address of the word the network thread waits on.
#[unsafe(no_mangle)]
pub extern "C" fn tm_net_word() -> *const i32 {
    WORD.as_ptr()
}

/// The next frame card `k` sent, copied to `buf` (room for `cap` bytes). Its length; -1: none.
///
/// # Safety
/// `buf` and `cap` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_net_take(k: u32, buf: *mut u8, cap: usize) -> i32 {
    let frame = CARDS.get().and_then(|c| (c.take)(k as usize));
    match frame {
        Some(f) if f.len() <= cap => {
            unsafe { std::ptr::copy_nonoverlapping(f.as_ptr(), buf, f.len()) };
            f.len() as i32
        }
        // (a frame larger than the room is dropped)
        Some(_) => 0,
        None => -1,
    }
}

/// Give card `k` the `len` bytes at `ptr`: a frame from its network.
///
/// # Safety
/// `ptr` and `len` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_net_give(k: u32, ptr: *const u8, len: usize) {
    let frame = unsafe { std::slice::from_raw_parts(ptr, len) };
    give(&[(k, frame)]);
}

/// The services this tab runs, by the network's number in this tab.
static SERVICES: Mutex<Vec<Option<Services>>> = Mutex::new(Vec::new());

fn with_services<R>(net: u32, f: impl FnOnce(&mut Services) -> R) -> Option<R> {
    SERVICES
        .lock()
        .unwrap()
        .get_mut(net as usize)
        .and_then(|s| s.as_mut())
        .map(f)
}

/// The gateway's MAC address of the network whose id is the `len` bytes at `id`, written to `out` (6 bytes).
///
/// # Safety
/// The pointers must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_gateway_mac(id: *const u8, len: usize, out: *mut u8) {
    let id = String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(id, len) }).into_owned();
    let mac = gateway_mac(&id);
    unsafe { std::ptr::copy_nonoverlapping(mac.as_ptr(), out, 6) };
}

/// Start serving network `net` (this tab's number for it): the subnet `base`/`prefix`, the gateway's MAC address at
/// `mac`, the leases known so far (`leases_len` bytes at `leases`, as `tm_services_leases` gives them), at `now` (ms
/// since 1970).
///
/// # Safety
/// The pointers must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_services_start(
    net: u32,
    base: u32,
    prefix: u32,
    mac: *const u8,
    leases: *const u8,
    leases_len: usize,
    now: f64,
) {
    let mac: [u8; 6] = unsafe { std::slice::from_raw_parts(mac, 6) }
        .try_into()
        .unwrap();
    let leases = decode_leases(unsafe { std::slice::from_raw_parts(leases, leases_len) });
    let config = Config {
        subnet: base.into(),
        prefix: prefix as u8,
        mac,
    };
    let services = Services::new(config, leases, now as u64);
    log(&format!(
        "network {net}: serving DHCP and DNS, the gateway at {}",
        services.gateway()
    ));
    let mut all = SERVICES.lock().unwrap();
    if all.len() <= net as usize {
        all.resize_with(net as usize + 1, || None);
    }
    all[net as usize] = Some(services);
}

/// A frame seen on network `net`.
///
/// # Safety
/// `ptr` and `len` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_services_input(net: u32, ptr: *const u8, len: usize, now: f64) {
    let frame = unsafe { std::slice::from_raw_parts(ptr, len) };
    with_services(net, |s| s.input(frame, now as u64));
}

/// Let the services of network `net` do what is due.
#[unsafe(no_mangle)]
pub extern "C" fn tm_services_poll(net: u32, now: f64) {
    with_services(net, |s| s.poll(now as u64));
}

/// The next frame the services of network `net` send, copied to `buf`. Its length; -1: none.
///
/// # Safety
/// `buf` and `cap` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_services_take(net: u32, buf: *mut u8, cap: usize) -> i32 {
    match with_services(net, |s| s.output()).flatten() {
        Some(f) if f.len() <= cap => {
            unsafe { std::ptr::copy_nonoverlapping(f.as_ptr(), buf, f.len()) };
            f.len() as i32
        }
        Some(_) => 0,
        None => -1,
    }
}

/// The leases of network `net`, copied to `buf`, if they changed since this was last asked: their length; -1: they
/// did not change; -2: they do not fit.
///
/// # Safety
/// `buf` and `cap` must be memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_services_leases(net: u32, buf: *mut u8, cap: usize) -> i32 {
    let encoded =
        with_services(net, |s| s.take_changed().then(|| encode_leases(s.leases()))).flatten();
    match encoded {
        None => -1,
        Some(b) if b.len() > cap => -2,
        Some(b) => {
            unsafe { std::ptr::copy_nonoverlapping(b.as_ptr(), buf, b.len()) };
            b.len() as i32
        }
    }
}
