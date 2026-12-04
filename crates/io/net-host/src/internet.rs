//! The guests' internet in this tab: a gateway per card on a network that goes out to the internet
//! (`tm_netstack::gateway`), and one connection to the relay (Wisp) whose streams carry the gateways' connections. The
//! network thread owns the relay's WebSocket: it passes every message in (`tm_relay_message`), sends what
//! `tm_relay_take` gives, and calls `tm_gw_pump` often (the gateways' TCP has timers).
//!
//! The page's own connections to a guest's ports (the portal) go through the same gateways: `tm_portal_open` (TCP) or
//! `tm_portal_open_udp` (datagrams), `tm_portal_send`, `tm_portal_close`, and what comes back through
//! `tm_portal_take`.

use std::collections::VecDeque;

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;

use tm_netstack::gateway::{Action, Gateway, Kind};
use tm_relay_proto::client::{Client, Credentials, Event};
use tm_relay_proto::{StreamKind, reason};

use crate::log;

/// How much of a connection's data may wait for the relay before the guest is held back.
const WAITING: usize = 512 * 1024;

struct State {
    /// by card number
    gateways: HashMap<u32, Gateway>,
    client: Option<Client>,
    credentials: Option<Credentials>,
    /// relay stream -> (card, the gateway's flow), and back
    streams: HashMap<u32, (u32, u32)>,
    flows: HashMap<(u32, u32), u32>,
    out: Vec<Vec<u8>>,
    /// the Wisp session, as `tm_relay_status` gives it
    status: u32,
    /// the page's connections to guests: (card, the gateway's flow) -> connection, and back; what came for the page
    /// (a connection's data, or None for its end)
    portal: HashMap<(u32, u32), u32>,
    conns: HashMap<u32, (u32, u32)>,
    next_conn: u32,
    portal_out: VecDeque<(u32, Option<Vec<u8>>)>,
    /// the page's connections that exchange datagrams: what comes for them is passed a datagram at a time, whole
    datagrams: HashSet<u32>,
}

/// `tm_relay_status`: the session is being set up (or there is none)
const SETTING_UP: u32 = 0;
/// `tm_relay_status`: ready; the low byte is the Wisp version
const READY: u32 = 0x100;
/// `tm_relay_status`: the relay refused; the low byte is its close reason (`tm_relay_reason` says it in words)
const REFUSED: u32 = 0x200;

static STATE: Mutex<Option<State>> = Mutex::new(None);

fn text(ptr: *const u8, len: usize) -> String {
    if len == 0 {
        return String::new();
    }
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len) }).into_owned()
}

/// Give card `k` a gateway to the internet: its network `base`/`prefix`, the gateway's MAC address at `gateway`, the
/// card's at `mac` (6 bytes each). The user name and password are the relay's (empty: none).
///
/// # Safety
/// The pointers are memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_gw_start(
    k: u32,
    base: u32,
    prefix: u32,
    gateway: *const u8,
    mac: *const u8,
    user: *const u8,
    user_len: usize,
    password: *const u8,
    password_len: usize,
    now: f64,
) {
    let six = |p: *const u8| -> [u8; 6] {
        unsafe { std::slice::from_raw_parts(p, 6) }
            .try_into()
            .unwrap()
    };
    let (user, password) = (text(user, user_len), text(password, password_len));
    let mut guard = STATE.lock().unwrap();
    let state = guard.get_or_insert_with(|| State {
        gateways: HashMap::new(),
        client: None,
        credentials: (!user.is_empty()).then_some(Credentials { user, password }),
        streams: HashMap::new(),
        flows: HashMap::new(),
        out: Vec::new(),
        status: SETTING_UP,
        portal: HashMap::new(),
        conns: HashMap::new(),
        next_conn: 1,
        portal_out: VecDeque::new(),
        datagrams: HashSet::new(),
    });
    let g = Gateway::new(
        base.into(),
        prefix as u8,
        six(gateway),
        six(mac),
        now as u64,
    );
    state.gateways.insert(k, g);
}

/// The relay's WebSocket opened: a new Wisp session (the earlier one's connections are gone).
#[unsafe(no_mangle)]
pub extern "C" fn tm_relay_open() {
    if let Some(s) = STATE.lock().unwrap().as_mut() {
        s.client = Some(Client::new(s.credentials.clone()));
        s.status = SETTING_UP;
    }
}

/// The relay's WebSocket closed: every connection through it is reset.
#[unsafe(no_mangle)]
pub extern "C" fn tm_relay_closed() {
    if let Some(s) = STATE.lock().unwrap().as_mut() {
        s.client = None;
        s.status = SETTING_UP;
        s.streams.clear();
        s.flows.clear();
        for g in s.gateways.values_mut() {
            g.reset();
        }
    }
}

/// A message from the relay.
///
/// # Safety
/// `ptr..ptr + len` is memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_relay_message(ptr: *const u8, len: usize, now: f64) {
    let message = unsafe { std::slice::from_raw_parts(ptr, len) };
    let frames = {
        let mut guard = STATE.lock().unwrap();
        let Some(s) = guard.as_mut() else { return };
        if let Some(c) = s.client.as_mut()
            && let Err(e) = c.receive(message)
        {
            log(&format!("relay: {e}"));
        }
        pump(s, now as u64)
    };
    give(frames);
}

/// The next message for the relay, copied to `buf` (room for `cap`): its length; -1: none.
///
/// # Safety
/// `buf` and `cap` are memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_relay_take(buf: *mut u8, cap: usize) -> i32 {
    let mut guard = STATE.lock().unwrap();
    let Some(s) = guard.as_mut() else { return -1 };
    if s.out.is_empty() {
        return -1;
    }
    let m = s.out.remove(0);
    if m.len() > cap {
        // (larger than the room: the caller's room is made for the largest message)
        log("relay: a message larger than the buffer was dropped");
        return 0;
    }
    unsafe { std::ptr::copy_nonoverlapping(m.as_ptr(), buf, m.len()) };
    m.len() as i32
}

/// A frame card `k` sent: 1 if it went out to the internet (it is not for the network).
///
/// # Safety
/// `ptr..ptr + len` is memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_gw_frame(k: u32, ptr: *const u8, len: usize, now: f64) -> u32 {
    let frame = unsafe { std::slice::from_raw_parts(ptr, len) };
    let (taken, frames) = {
        let mut guard = STATE.lock().unwrap();
        let Some(s) = guard.as_mut() else { return 0 };
        let Some(g) = s.gateways.get_mut(&k) else {
            return 0;
        };
        if !g.take_frame(frame, now as u64) {
            return 0;
        }
        (1, pump(s, now as u64))
    };
    give(frames);
    taken
}

/// Let the gateways do what is due (TCP's timers), and carry what is waiting.
#[unsafe(no_mangle)]
pub extern "C" fn tm_gw_pump(now: f64) {
    let frames = {
        let mut guard = STATE.lock().unwrap();
        let Some(s) = guard.as_mut() else { return };
        pump(s, now as u64)
    };
    give(frames);
}

/// The frames for the cards, given outside the state's lock.
fn give(frames: Vec<(u32, Vec<u8>)>) {
    if frames.is_empty() {
        return;
    }
    let frames: Vec<(u32, &[u8])> = frames.iter().map(|(k, f)| (*k, f.as_slice())).collect();
    crate::net::give(&frames);
}

/// Move everything between the gateways and the relay until nothing moves; the frames for the cards.
fn pump(s: &mut State, now: u64) -> Vec<(u32, Vec<u8>)> {
    let mut frames = Vec::new();
    for _ in 0..64 {
        let mut moved = false;
        let State {
            gateways,
            client,
            streams,
            flows,
            out,
            status,
            portal,
            portal_out,
            ..
        } = s;
        for (&k, g) in gateways.iter_mut() {
            let waiting = |flow: u32| {
                let stream = flows.get(&(k, flow)).copied();
                match (client.as_ref(), stream) {
                    (Some(c), Some(st)) => WAITING.saturating_sub(c.waiting(st)),
                    _ => 0,
                }
            };
            g.poll(now, |flow| {
                if portal.contains_key(&(k, flow)) {
                    WAITING
                } else {
                    waiting(flow)
                }
            });
            while let Some(a) = g.next_action() {
                moved = true;
                // (a connection the page opened to the guest: its data and its end are the page's)
                match &a {
                    Action::Send { id, data } if portal.contains_key(&(k, *id)) => {
                        portal_out.push_back((portal[&(k, *id)], Some(data.clone())));
                        continue;
                    }
                    Action::Close { id } if portal.contains_key(&(k, *id)) => {
                        portal_out.push_back((portal[&(k, *id)], None));
                        continue;
                    }
                    _ => {}
                }
                let Some(c) = client.as_mut() else {
                    // (no relay now: the connection fails at once)
                    if let Action::Open { id, .. } = a {
                        g.closed(id, false);
                    }
                    continue;
                };
                match a {
                    Action::Open {
                        id,
                        kind,
                        host,
                        port,
                    } => {
                        let kind = if kind == Kind::Tcp {
                            StreamKind::Tcp
                        } else {
                            StreamKind::Udp
                        };
                        let st = c.connect(kind, &host.to_string(), port);
                        streams.insert(st, (k, id));
                        flows.insert((k, id), st);
                    }
                    Action::Send { id, data } => {
                        if let Some(&st) = flows.get(&(k, id)) {
                            c.send(st, &data);
                        }
                    }
                    Action::Close { id } => {
                        if let Some(st) = flows.remove(&(k, id)) {
                            streams.remove(&st);
                            c.close(st, reason::VOLUNTARY);
                        }
                    }
                }
            }
            while let Some(f) = g.next_frame() {
                moved = true;
                frames.push((k, f));
            }
        }
        if let Some(c) = client.as_mut() {
            while let Some(e) = c.next_event() {
                moved = true;
                match e {
                    Event::Ready { version } => {
                        *status = READY | version as u32;
                        log(&format!("relay: connected (Wisp v{version})"));
                    }
                    Event::Refused { reason: r } => {
                        *status = REFUSED | r as u32;
                        log(&format!("relay: refused: {}", reason::describe(r)));
                        for g in gateways.values_mut() {
                            g.reset();
                        }
                    }
                    Event::Opened { .. } => {}
                    Event::Data { stream, data } => {
                        if let Some(&(k, flow)) = streams.get(&stream)
                            && let Some(g) = gateways.get_mut(&k)
                        {
                            g.data(flow, &data, now);
                        }
                    }
                    Event::Closed { stream, reason: r } => {
                        if let Some((k, flow)) = streams.remove(&stream) {
                            flows.remove(&(k, flow));
                            if let Some(g) = gateways.get_mut(&k) {
                                g.closed(flow, r == reason::VOLUNTARY);
                            }
                        }
                    }
                }
            }
            while let Some(m) = c.take_message() {
                out.push(m);
            }
        }
        if !moved {
            break;
        }
    }
    frames
}

/// Connect to TCP `port` of the guest behind card `k`: the connection's number; -1: the card has no gateway, or its
/// guest has not been heard from yet.
#[unsafe(no_mangle)]
pub extern "C" fn tm_portal_open(k: u32, port: u32, now: f64) -> i32 {
    portal_open(k, now, false, |g| g.connect_guest(port as u16, now as u64))
}

/// Exchange UDP datagrams with `port` of the guest behind card `k`: the connection's number, on which each
/// `tm_portal_send` is one datagram and each piece `tm_portal_take` gives is one; -1 as `tm_portal_open`'s.
#[unsafe(no_mangle)]
pub extern "C" fn tm_portal_open_udp(k: u32, port: u32, now: f64) -> i32 {
    portal_open(k, now, true, |g| {
        g.connect_guest_udp(port as u16, now as u64)
    })
}

fn portal_open(
    k: u32,
    now: f64,
    datagrams: bool,
    open: impl FnOnce(&mut Gateway) -> Option<u32>,
) -> i32 {
    let frames = {
        let mut guard = STATE.lock().unwrap();
        let Some(s) = guard.as_mut() else { return -1 };
        let Some(flow) = s.gateways.get_mut(&k).and_then(open) else {
            return -1;
        };
        let conn = s.next_conn;
        s.next_conn = s.next_conn.wrapping_add(1).max(1);
        s.portal.insert((k, flow), conn);
        s.conns.insert(conn, (k, flow));
        if datagrams {
            s.datagrams.insert(conn);
        }
        let frames = pump(s, now as u64);
        (conn, frames)
    };
    give(frames.1);
    frames.0 as i32
}

/// Bytes the page sends on connection `conn` (one datagram, on one that exchanges datagrams).
///
/// # Safety
/// `ptr..ptr + len` is memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_portal_send(conn: u32, ptr: *const u8, len: usize, now: f64) {
    let data = unsafe { std::slice::from_raw_parts(ptr, len) };
    let frames = {
        let mut guard = STATE.lock().unwrap();
        let Some(s) = guard.as_mut() else { return };
        let Some(&(k, flow)) = s.conns.get(&conn) else {
            return;
        };
        if let Some(g) = s.gateways.get_mut(&k) {
            g.data(flow, data, now as u64);
        }
        pump(s, now as u64)
    };
    give(frames);
}

/// The page ends connection `conn` (its side, after what it sent).
#[unsafe(no_mangle)]
pub extern "C" fn tm_portal_close(conn: u32, now: f64) {
    let frames = {
        let mut guard = STATE.lock().unwrap();
        let Some(s) = guard.as_mut() else { return };
        let Some((k, flow)) = s.conns.remove(&conn) else {
            return;
        };
        s.portal.remove(&(k, flow));
        s.datagrams.remove(&conn);
        if let Some(g) = s.gateways.get_mut(&k) {
            g.closed(flow, true);
        }
        pump(s, now as u64)
    };
    give(frames);
}

/// What came for the page on its connections, one piece at a time, copied to `buf` (room for `cap`): the
/// connection's number (4 bytes, little-endian), 1 and its data, or 2 for its end; the length. -1: nothing. On a
/// connection that exchanges datagrams, a piece is one datagram.
///
/// # Safety
/// `buf` and `cap` are memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_portal_take(buf: *mut u8, cap: usize) -> i32 {
    let mut guard = STATE.lock().unwrap();
    let Some(s) = guard.as_mut() else { return -1 };
    let room = cap.saturating_sub(5);
    loop {
        let Some((conn, piece)) = s.portal_out.pop_front() else {
            return -1;
        };
        let mut m = conn.to_le_bytes().to_vec();
        match piece {
            // (a datagram is passed whole or not at all: one larger than the room is lost, as a datagram may be. The
            // guest's frames are of at most 1500 bytes, the page's room of 64 KiB)
            Some(data) if data.len() > room && s.datagrams.contains(&conn) => continue,
            Some(data) => {
                // (a piece of a stream larger than the room goes in parts)
                m.push(1);
                if data.len() > room {
                    m.extend_from_slice(&data[..room]);
                    s.portal_out.push_front((conn, Some(data[room..].to_vec())));
                } else {
                    m.extend_from_slice(&data);
                }
            }
            None => m.push(2),
        }
        unsafe { std::ptr::copy_nonoverlapping(m.as_ptr(), buf, m.len()) };
        return m.len() as i32;
    }
}

/// The relay's Wisp session: `SETTING_UP` (0), `READY` | version, or `REFUSED` | close reason.
#[unsafe(no_mangle)]
pub extern "C" fn tm_relay_status() -> u32 {
    STATE
        .lock()
        .unwrap()
        .as_ref()
        .map_or(SETTING_UP, |s| s.status)
}

/// A Wisp close reason in words, copied to `buf` (room for `cap`): its length.
///
/// # Safety
/// `buf` and `cap` are memory of this module.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_relay_reason(code: u32, buf: *mut u8, cap: usize) -> usize {
    let text = reason::describe(code as u8).as_bytes();
    let n = text.len().min(cap);
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), buf, n) };
    n
}
