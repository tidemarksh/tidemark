//! A small web server, with Rust's standard library only. Run it with `cargo run`, then open http://localhost:3001.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

const PORT: u16 = 3001;

/// How many times the page was shown.
static VISITS: AtomicU64 = AtomicU64::new(0);

fn main() -> std::io::Result<()> {
    let listener = TcpListener::bind(("0.0.0.0", PORT))?;
    println!("Listening on http://localhost:{PORT}");
    for stream in listener.incoming() {
        let stream = stream?;
        thread::spawn(move || {
            if let Err(e) = handle(stream) {
                eprintln!("a request failed: {e}");
            }
        });
    }
    Ok(())
}

/// Answers one request: its first line says what is asked; the headers after it are read and left.
fn handle(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header)? == 0 || header == "\r\n" {
            break;
        }
    }
    let path = request.split_whitespace().nth(1).unwrap_or("/");
    let (status, kind, body) = match path {
        "/" => {
            let visits = VISITS.fetch_add(1, Ordering::Relaxed) + 1;
            ("200 OK", "text/html; charset=utf-8", page(visits))
        }
        "/api/hello" => {
            let visits = VISITS.load(Ordering::Relaxed);
            let json = format!(r#"{{"message":"Hello from Rust","visits":{visits}}}"#);
            ("200 OK", "application/json", json)
        }
        _ => ("404 Not Found", "text/plain", "Not found\n".to_string()),
    };
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn page(visits: u64) -> String {
    format!(
        r#"<!doctype html>
<meta charset="utf-8">
<title>Hello from Rust</title>
<style>body {{ font: 16px/1.5 system-ui, sans-serif; max-width: 40rem; margin: 3rem auto; padding: 0 1rem }}</style>
<h1>Hello from Rust</h1>
<p>A Rust program, running in the machine in your browser, made this page. Times shown: {visits}.</p>
<p>The same as JSON: <a href="/api/hello">/api/hello</a></p>
"#
    )
}
