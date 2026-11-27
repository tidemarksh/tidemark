//! Downloads from a URL over a byte stream the caller provides: the page carries the bytes
//! through the relay (a Wisp TCP stream), and this speaks TLS (rustls, with ring) and HTTP/1.1 over them, so the relay
//! sees the destination but not what is fetched. No I/O here: the driver opens a stream when asked ([`Event::Connect`]),
//! hands over what arrives ([`Download::input`]) and sends what [`Download::take_output`] gives.
//!
//! HTTP: one GET per connection (`Connection: close`), redirects followed (up to 10), a body by `Content-Length`,
//! `chunked`, or the end of the connection. A `Range` start may be asked for.

mod http;
mod url;

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::sync::Arc;

use rustls::pki_types::{ServerName, UnixTime};

pub use url::Url;

/// What the download needs of its driver, or tells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// Open a TCP stream to this destination (closing any earlier one) and pass its bytes on.
    Connect {
        host: String,
        port: u16,
    },
    /// The response is accepted: the body follows. `total`: the whole file's size, when the server says.
    Started {
        total: Option<u64>,
        url: String,
    },
    Body(Vec<u8>),
    Done,
    Failed(String),
}

const MAX_REDIRECTS: u32 = 10;

/// The wall clock for checking certificates (`rustls` cannot read one on wasm): seconds since 1970.
#[derive(Debug)]
pub struct Clock(pub fn() -> u64);

impl rustls::time_provider::TimeProvider for Clock {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(std::time::Duration::from_secs(
            (self.0)(),
        )))
    }
}

/// The TLS settings for every download: Mozilla's root certificates (webpki-roots), ring's cryptography.
pub fn tls_config(clock: fn() -> u64) -> Arc<rustls::ClientConfig> {
    let roots = rustls::RootCertStore {
        roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
    };
    let config = rustls::ClientConfig::builder_with_details(
        Arc::new(rustls::crypto::ring::default_provider()),
        Arc::new(Clock(clock)),
    )
    .with_safe_default_protocol_versions()
    .expect("ring supports the default protocol versions")
    .with_root_certificates(roots)
    .with_no_client_auth();
    Arc::new(config)
}

pub struct Download {
    config: Arc<rustls::ClientConfig>,
    url: Url,
    range_start: Option<u64>,
    /// stop once the response is known (a check, not a download)
    head_only: bool,
    redirects: u32,
    tls: Option<rustls::ClientConnection>,
    response: http::Response,
    /// the response's head is read and accepted
    started: bool,
    finished: bool,
    out: Vec<u8>,
    events: VecDeque<Event>,
}

impl Download {
    /// A download of `url` (http or https). `head_only`: stop once the response's head is accepted.
    pub fn new(
        url: &str,
        range_start: Option<u64>,
        head_only: bool,
        config: Arc<rustls::ClientConfig>,
    ) -> Result<Download, String> {
        let url = Url::parse(url)?;
        let mut d = Download {
            config,
            url,
            range_start,
            head_only,
            redirects: 0,
            tls: None,
            response: http::Response::new(),
            started: false,
            finished: false,
            out: Vec::new(),
            events: VecDeque::new(),
        };
        d.begin()?;
        Ok(d)
    }

    /// A new connection for the current URL: the request, written into TLS (buffered until the handshake is done).
    fn begin(&mut self) -> Result<(), String> {
        self.response = http::Response::new();
        self.out.clear();
        let request = http::request(&self.url, self.range_start);
        if self.url.tls {
            let name = ServerName::try_from(self.url.host.clone())
                .map_err(|_| format!("bad host name {}", self.url.host))?;
            let mut conn = rustls::ClientConnection::new(self.config.clone(), name)
                .map_err(|e| e.to_string())?;
            conn.writer()
                .write_all(&request)
                .map_err(|e| e.to_string())?;
            self.tls = Some(conn);
            self.pull_tls();
        } else {
            self.tls = None;
            self.out.extend_from_slice(&request);
        }
        self.events.push_back(Event::Connect {
            host: self.url.host.clone(),
            port: self.url.port,
        });
        Ok(())
    }

    pub fn next_event(&mut self) -> Option<Event> {
        self.events.pop_front()
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Bytes to send on the stream.
    pub fn take_output(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.out)
    }

    fn pull_tls(&mut self) {
        if let Some(conn) = self.tls.as_mut() {
            while conn.wants_write() {
                if conn.write_tls(&mut self.out).is_err() {
                    break;
                }
            }
        }
    }

    fn fail(&mut self, why: String) {
        if !self.finished {
            self.finished = true;
            self.events.push_back(Event::Failed(why));
        }
    }

    /// Bytes that arrived on the stream.
    pub fn input(&mut self, mut bytes: &[u8]) {
        if self.finished {
            return;
        }
        let Some(conn) = self.tls.as_mut() else {
            self.plain(bytes);
            return;
        };
        let mut plain = Vec::new();
        while !bytes.is_empty() {
            match conn.read_tls(&mut bytes) {
                Ok(0) => break,
                Ok(_) => {}
                Err(e) => return self.fail(format!("TLS: {e}")),
            }
            if let Err(e) = conn.process_new_packets() {
                self.pull_tls();
                return self.fail(format!("TLS: {e}"));
            }
            let mut buf = [0u8; 16 * 1024];
            loop {
                match conn.reader().read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => plain.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(e) => return self.fail(format!("TLS: {e}")),
                }
            }
        }
        self.pull_tls();
        self.plain(&plain);
    }

    /// The stream ended (the server closed it).
    pub fn closed(&mut self) {
        if self.finished {
            return;
        }
        match self.response.end() {
            Ok(true) => self.finish(),
            Ok(false) => {
                self.fail("the server closed the connection before the end of the file".into())
            }
            Err(e) => self.fail(e),
        }
    }

    fn finish(&mut self) {
        self.finished = true;
        self.events.push_back(Event::Done);
    }

    /// Decrypted (or plain) bytes of the response.
    fn plain(&mut self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let mut body = Vec::new();
        let progress = self.response.feed(bytes, &mut body);
        if !self.started
            && let Some(head) = self.response.head()
        {
            if let Some(location) = head
                .location
                .clone()
                .filter(|_| matches!(head.status, 301 | 302 | 303 | 307 | 308))
            {
                self.redirects += 1;
                if self.redirects > MAX_REDIRECTS {
                    return self.fail("too many redirects".into());
                }
                match self.url.join(&location) {
                    Ok(next) => self.url = next,
                    Err(e) => return self.fail(format!("a bad redirect ({location}): {e}")),
                }
                if let Err(e) = self.begin() {
                    self.fail(e);
                }
                return;
            }
            let expected = if self.range_start.is_some() { 206 } else { 200 };
            if head.status != expected {
                return self.fail(format!(
                    "the server answered {} {}",
                    head.status, head.reason
                ));
            }
            let total = if head.status == 206 {
                head.range_total
            } else {
                head.length
            };
            self.started = true;
            self.events.push_back(Event::Started {
                total,
                url: self.url.to_string(),
            });
            if self.head_only {
                return self.finish();
            }
        }
        if let Err(e) = progress {
            return self.fail(e);
        }
        if self.started && !body.is_empty() {
            self.events.push_back(Event::Body(body));
        }
        if self.started && self.response.complete() {
            self.finish();
        }
    }
}

#[cfg(test)]
mod tests;
