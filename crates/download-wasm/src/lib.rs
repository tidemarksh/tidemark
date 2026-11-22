//! Downloads through the relay, for the image worker: one at a time. A module of its own (WASI preview 1): TLS needs
//! a clock and randomness, which the page gives it through `clock_time_get` and `random_get`, and the VM's module stays
//! without TLS. The worker opens the WebSocket to the relay, passes every message in ([`tm_dl_message`]) and takes
//! what is to be done out ([`tm_dl_next`]): messages to send, the file's bytes, the end. Here the Wisp client
//! (`tm-relay-proto`) carries the download's TCP streams, and the download (`tm-download`) speaks TLS and HTTP over
//! them, so the relay sees the destination and not the file.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};

use tm_download::{Download, Event as Dl, tls_config};
use tm_relay_proto::client::{Client, Credentials, Event};
use tm_relay_proto::{StreamKind, reason};

fn now_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn tls() -> Arc<rustls::ClientConfig> {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    CONFIG.get_or_init(|| tls_config(now_seconds)).clone()
}

/// What the worker is to do next.
enum Item {
    Send(Vec<u8>),
    Body(Vec<u8>),
    Started { total: Option<u64>, url: String },
    Done,
    Failed(String),
}

struct Job {
    client: Client,
    /// none: only the relay's handshake is checked
    download: Option<Download>,
    stream: u32,
    items: VecDeque<Item>,
    finished: bool,
    /// the item the worker is reading now (its bytes stay here until the next call)
    current: Vec<u8>,
    total: f64,
}

static JOB: Mutex<Option<Job>> = Mutex::new(None);

impl Job {
    fn fail(&mut self, why: String) {
        if !self.finished {
            self.finished = true;
            self.items.push_back(Item::Failed(why));
        }
    }

    /// Pass events between the download and the Wisp client until neither has anything new.
    fn pump(&mut self) {
        loop {
            let mut moved = false;
            if let Some(d) = self.download.as_mut() {
                while let Some(e) = d.next_event() {
                    moved = true;
                    match e {
                        Dl::Connect { host, port } => {
                            if self.stream != 0 {
                                self.client.close(self.stream, reason::VOLUNTARY);
                            }
                            self.stream = self.client.connect(StreamKind::Tcp, &host, port);
                        }
                        Dl::Started { total, url } => {
                            self.items.push_back(Item::Started { total, url })
                        }
                        Dl::Body(b) => self.items.push_back(Item::Body(b)),
                        Dl::Done => {
                            self.finished = true;
                            if self.stream != 0 {
                                self.client.close(self.stream, reason::VOLUNTARY);
                            }
                            self.items.push_back(Item::Done);
                        }
                        Dl::Failed(why) => {
                            self.finished = true;
                            self.items.push_back(Item::Failed(why));
                        }
                    }
                }
                let out = d.take_output();
                if !out.is_empty() && self.stream != 0 {
                    self.client.send(self.stream, &out);
                }
            }
            while let Some(e) = self.client.next_event() {
                match e {
                    Event::Ready { .. } => {
                        if self.download.is_none() {
                            self.finished = true;
                            self.items.push_back(Item::Done);
                        }
                    }
                    Event::Refused { reason: r } => {
                        self.fail(format!("the relay refused: {}", reason::describe(r)))
                    }
                    Event::Data { stream, data } if stream == self.stream => {
                        moved = true;
                        if let Some(d) = self.download.as_mut() {
                            d.input(&data);
                        }
                    }
                    Event::Closed { stream, reason: r } if stream == self.stream => {
                        moved = true;
                        if r == reason::VOLUNTARY {
                            if let Some(d) = self.download.as_mut() {
                                d.closed();
                            }
                        } else {
                            self.fail(format!("the relay: {}", reason::describe(r)));
                        }
                    }
                    _ => {}
                }
            }
            while let Some(m) = self.client.take_message() {
                self.items.push_back(Item::Send(m));
            }
            if !moved {
                break;
            }
        }
    }
}

fn text(ptr: *const u8, len: usize) -> String {
    if len == 0 {
        return String::new();
    }
    String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(ptr, len) }).into_owned()
}

/// Start a download of the URL through the relay, from byte `range` (negative: from the start). `url_len` 0: only
/// check that the relay answers (its handshake, with the credentials). `head_only`: stop once the server's answer is
/// known (a check of the URL). Returns 0, or -1 for a URL that cannot be downloaded (logged).
///
/// # Safety
/// The pointers and lengths are strings in the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_dl_begin(
    url: *const u8,
    url_len: usize,
    user: *const u8,
    user_len: usize,
    password: *const u8,
    password_len: usize,
    range: f64,
    head_only: u32,
) -> i32 {
    let (url, user, password) = (
        text(url, url_len),
        text(user, user_len),
        text(password, password_len),
    );
    let credentials = (!user.is_empty()).then_some(Credentials { user, password });
    let download = if url.is_empty() {
        None
    } else {
        let range = (range >= 0.0).then_some(range as u64);
        match Download::new(&url, range, head_only != 0, tls()) {
            Ok(d) => Some(d),
            Err(e) => {
                eprintln!("download: {e}");
                return -1;
            }
        }
    };
    let mut job = Job {
        client: Client::new(credentials),
        download,
        stream: 0,
        items: VecDeque::new(),
        finished: false,
        current: Vec::new(),
        total: -1.0,
    };
    job.pump();
    *JOB.lock().unwrap() = Some(job);
    0
}

/// A message that arrived on the relay's WebSocket.
///
/// # Safety
/// `ptr..ptr + len` is in the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_dl_message(ptr: *const u8, len: usize) {
    let message = unsafe { std::slice::from_raw_parts(ptr, len) };
    if let Some(job) = JOB.lock().unwrap().as_mut() {
        if let Err(e) = job.client.receive(message) {
            job.fail(format!("the relay does not speak Wisp ({e})"));
        }
        job.pump();
    }
}

/// The relay's WebSocket closed (or could not open).
#[unsafe(no_mangle)]
pub extern "C" fn tm_dl_disconnected() {
    if let Some(job) = JOB.lock().unwrap().as_mut() {
        job.client.disconnected();
        job.pump();
        job.fail("the connection to the relay closed".into());
    }
}

/// The next thing to do: 0 nothing now, 1 send the bytes on the WebSocket, 2 write the bytes to the file, 3 the
/// server's answer is accepted (the bytes: the final URL; `tm_dl_total`: the file's size, or -1), 4 done, 5 failed
/// (the bytes: why). `place` receives the bytes' address and length (two u32); they stay valid until the next call.
///
/// # Safety
/// `place` points to two u32 in the module's memory.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_dl_next(place: *mut u32) -> u32 {
    let mut guard = JOB.lock().unwrap();
    let Some(job) = guard.as_mut() else { return 0 };
    let (kind, bytes) = match job.items.pop_front() {
        None => return 0,
        Some(Item::Send(b)) => (1, b),
        Some(Item::Body(b)) => (2, b),
        Some(Item::Started { total, url }) => {
            job.total = total.map_or(-1.0, |t| t as f64);
            (3, url.into_bytes())
        }
        Some(Item::Done) => (4, Vec::new()),
        Some(Item::Failed(why)) => (5, why.into_bytes()),
    };
    job.current = bytes;
    unsafe {
        *place = job.current.as_ptr() as u32;
        *place.add(1) = job.current.len() as u32;
    }
    kind
}

/// The file's size the server gave (-1: not said).
#[unsafe(no_mangle)]
pub extern "C" fn tm_dl_total() -> f64 {
    JOB.lock().unwrap().as_ref().map_or(-1.0, |j| j.total)
}

/// End the download (its state is dropped).
#[unsafe(no_mangle)]
pub extern "C" fn tm_dl_end() {
    *JOB.lock().unwrap() = None;
}

/// `len` bytes for the page to write into (a message, a string); freed with [`tm_free`].
#[unsafe(no_mangle)]
pub extern "C" fn tm_alloc(len: usize) -> *mut u8 {
    let mut v = Vec::<u8>::with_capacity(len.max(1));
    let p = v.as_mut_ptr();
    std::mem::forget(v);
    p
}

/// # Safety
/// `ptr` and `len` are what [`tm_alloc`] was given and returned.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tm_free(ptr: *mut u8, len: usize) {
    drop(unsafe { Vec::from_raw_parts(ptr, 0, len.max(1)) });
}
