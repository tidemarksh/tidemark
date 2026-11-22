//! HTTP/1.1, as much as a download needs: a GET, and a response read as it arrives (its head, then the body by length,
//! chunks, or until the connection ends).

use crate::url::Url;

/// The most a response's head may take.
const MAX_HEAD: usize = 64 * 1024;

pub fn request(url: &Url, range_start: Option<u64>) -> Vec<u8> {
    let range = range_start.map_or(String::new(), |start| format!("Range: bytes={start}-\r\n"));
    format!(
        "GET {} HTTP/1.1\r\nHost: {}\r\nUser-Agent: Tidemark\r\nAccept: */*\r\nAccept-Encoding: identity\r\n\
         Connection: close\r\n{range}\r\n",
        url.path,
        url.host_header()
    )
    .into_bytes()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub status: u16,
    pub reason: String,
    /// `Content-Length`
    pub length: Option<u64>,
    /// the whole file's size from `Content-Range` (a 206)
    pub range_total: Option<u64>,
    pub location: Option<String>,
}

#[derive(Debug)]
enum Body {
    Length(u64),
    Chunked(Chunk),
    UntilClose,
    Done,
}

#[derive(Debug)]
enum Chunk {
    /// reading a chunk's size line
    Size(Vec<u8>),
    Data(u64),
    /// the CR LF after a chunk's data (bytes of it seen)
    DataEnd(u8),
    /// after the last chunk: trailer lines until an empty one
    Trailer(Vec<u8>),
}

pub struct Response {
    head_bytes: Vec<u8>,
    head: Option<Head>,
    body: Body,
}

impl Response {
    pub fn new() -> Response {
        Response {
            head_bytes: Vec::new(),
            head: None,
            body: Body::UntilClose,
        }
    }

    pub fn head(&self) -> Option<&Head> {
        self.head.as_ref()
    }

    /// The body is complete (its length reached, or its last chunk read).
    pub fn complete(&self) -> bool {
        matches!(self.body, Body::Done) || matches!(self.body, Body::Length(0))
    }

    /// The connection ended: true if the response is complete (a body without length ends with the connection).
    pub fn end(&mut self) -> Result<bool, String> {
        if self.head.is_none() {
            return Err("the server closed the connection without an answer".into());
        }
        Ok(self.complete() || matches!(self.body, Body::UntilClose))
    }

    /// Bytes of the response; the body's bytes are added to `body`.
    pub fn feed(&mut self, mut bytes: &[u8], body: &mut Vec<u8>) -> Result<(), String> {
        if self.head.is_none() {
            self.head_bytes.extend_from_slice(bytes);
            let Some(end) = self.head_bytes.windows(4).position(|w| w == b"\r\n\r\n") else {
                if self.head_bytes.len() > MAX_HEAD {
                    return Err("the server's answer has an over-long head".into());
                }
                return Ok(());
            };
            let head = std::mem::take(&mut self.head_bytes);
            self.parse_head(&head[..end])?;
            return self.body(&head[end + 4..], body);
        }
        self.body(std::mem::take(&mut bytes), body)
    }

    fn parse_head(&mut self, head: &[u8]) -> Result<(), String> {
        let text = String::from_utf8_lossy(head);
        let mut lines = text.split("\r\n");
        let status_line = lines.next().unwrap_or("");
        let mut parts = status_line.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/1.") {
            return Err(format!(
                "not an HTTP/1 answer: {}",
                status_line.chars().take(40).collect::<String>()
            ));
        }
        let status: u16 = parts
            .next()
            .and_then(|s| s.parse().ok())
            .ok_or("an answer without a status")?;
        let reason = parts.next().unwrap_or("").to_owned();
        let (mut length, mut range_total, mut location, mut chunked) = (None, None, None, false);
        for line in lines {
            let Some((name, value)) = line.split_once(':') else {
                continue;
            };
            let value = value.trim();
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.parse().ok(),
                "transfer-encoding" => chunked = value.to_ascii_lowercase().contains("chunked"),
                "content-range" => {
                    range_total = value.rsplit('/').next().and_then(|t| t.parse().ok())
                }
                "location" => location = Some(value.to_owned()),
                _ => {}
            }
        }
        self.body = if status == 204 || status == 304 {
            Body::Done
        } else if chunked {
            Body::Chunked(Chunk::Size(Vec::new()))
        } else if let Some(n) = length {
            Body::Length(n)
        } else {
            Body::UntilClose
        };
        self.head = Some(Head {
            status,
            reason,
            length: if chunked { None } else { length },
            range_total,
            location,
        });
        Ok(())
    }

    fn body(&mut self, mut bytes: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        while !bytes.is_empty() {
            match &mut self.body {
                Body::Done => return Ok(()),
                Body::UntilClose => {
                    out.extend_from_slice(bytes);
                    return Ok(());
                }
                Body::Length(left) => {
                    let n = (*left).min(bytes.len() as u64) as usize;
                    out.extend_from_slice(&bytes[..n]);
                    *left -= n as u64;
                    if *left == 0 {
                        self.body = Body::Done;
                    }
                    return Ok(());
                }
                Body::Chunked(chunk) => match chunk {
                    Chunk::Size(line) => {
                        let b = bytes[0];
                        bytes = &bytes[1..];
                        if b != b'\n' {
                            line.push(b);
                            if line.len() > 1024 {
                                return Err("a bad chunk size".into());
                            }
                            continue;
                        }
                        let text = String::from_utf8_lossy(line);
                        let size = text
                            .trim_end_matches('\r')
                            .split(';')
                            .next()
                            .unwrap_or("")
                            .trim();
                        let size = u64::from_str_radix(size, 16)
                            .map_err(|_| format!("a bad chunk size {size:?}"))?;
                        *chunk = if size == 0 {
                            Chunk::Trailer(Vec::new())
                        } else {
                            Chunk::Data(size)
                        };
                    }
                    Chunk::Data(left) => {
                        let n = (*left).min(bytes.len() as u64) as usize;
                        out.extend_from_slice(&bytes[..n]);
                        bytes = &bytes[n..];
                        *left -= n as u64;
                        if *left == 0 {
                            *chunk = Chunk::DataEnd(0);
                        }
                    }
                    Chunk::DataEnd(seen) => {
                        let b = bytes[0];
                        bytes = &bytes[1..];
                        if b == b'\n' {
                            *chunk = Chunk::Size(Vec::new());
                        } else if b != b'\r' || *seen > 0 {
                            return Err("a chunk without its line end".into());
                        } else {
                            *seen = 1;
                        }
                    }
                    Chunk::Trailer(line) => {
                        let b = bytes[0];
                        bytes = &bytes[1..];
                        if b != b'\n' {
                            line.push(b);
                            continue;
                        }
                        if line.iter().all(|&c| c == b'\r') {
                            self.body = Body::Done;
                        } else {
                            line.clear();
                        }
                    }
                },
            }
        }
        Ok(())
    }
}
