//! A machine's network in a browser tab, for its module's network thread (packages/runtime's `net-thread.ts`): the
//! frames out of and into the module's cards ([`set_cards`], [`wake`]), the services of the networks the tab serves,
//! and the guests' internet through the relay. Its functions are the module's exports (`tm_net_*`, `tm_services_*`,
//! `tm_gw_*`, `tm_relay_*`); it imports the page's `host_log` and `host_notify`.
//!
//! (Moved from the system product's machine module, 2026-11-28, for the program product's devices module too.)
#![cfg(target_family = "wasm")]

mod internet;
mod net;

pub use net::{Cards, set_cards, wake};

#[link(wasm_import_module = "host")]
unsafe extern "C" {
    fn host_log(ptr: *const u8, len: usize);
}

fn log(s: &str) {
    unsafe { host_log(s.as_ptr(), s.len()) }
}
