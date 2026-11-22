use super::*;

fn config() -> Arc<rustls::ClientConfig> {
    tls_config(|| 1_795_000_000)
}

fn events(d: &mut Download) -> Vec<Event> {
    std::iter::from_fn(|| d.next_event()).collect()
}

#[test]
fn urls() {
    let u = Url::parse("https://cdimage.debian.org/debian-cd/current/a.iso?x=1#frag").unwrap();
    assert_eq!(
        (u.tls, u.host.as_str(), u.port, u.path.as_str()),
        (
            true,
            "cdimage.debian.org",
            443,
            "/debian-cd/current/a.iso?x=1"
        )
    );
    assert_eq!(
        Url::parse("http://[::1]:8080").unwrap().host_header(),
        "[::1]:8080"
    );
    assert!(Url::parse("ftp://x/").is_err());
    assert_eq!(
        u.join("https://laotzu.ftp.acc.umu.se/a.iso").unwrap().host,
        "laotzu.ftp.acc.umu.se"
    );
    assert_eq!(
        u.join("/b.iso").unwrap().to_string(),
        "https://cdimage.debian.org/b.iso"
    );
    assert_eq!(
        u.join("c.iso").unwrap().to_string(),
        "https://cdimage.debian.org/debian-cd/current/c.iso"
    );
    assert_eq!(
        u.join("//mirror.example/d.iso").unwrap().to_string(),
        "https://mirror.example/d.iso"
    );
}

/// Plain HTTP: a redirect, then a chunked body that arrives a byte at a time.
#[test]
fn a_redirect_and_a_chunked_body() {
    let mut d = Download::new("http://example.org/file", None, false, config()).unwrap();
    assert_eq!(
        events(&mut d),
        [Event::Connect {
            host: "example.org".into(),
            port: 80
        }]
    );
    let request = String::from_utf8(d.take_output()).unwrap();
    assert!(request.starts_with("GET /file HTTP/1.1\r\nHost: example.org\r\n"));
    d.input(b"HTTP/1.1 302 Found\r\nLocation: http://mirror.example:8080/pub/file\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(
        events(&mut d),
        [Event::Connect {
            host: "mirror.example".into(),
            port: 8080
        }]
    );
    assert!(
        String::from_utf8(d.take_output())
            .unwrap()
            .contains("Host: mirror.example:8080\r\n")
    );
    let answer = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n7;x=y\r\n, world\r\n0\r\n\r\n";
    let mut body = Vec::new();
    for b in answer {
        d.input(std::slice::from_ref(b));
        for e in events(&mut d) {
            match e {
                Event::Body(b) => body.extend(b),
                Event::Started { total, url } => {
                    assert_eq!(
                        (total, url.as_str()),
                        (None, "http://mirror.example:8080/pub/file")
                    );
                }
                Event::Done => assert_eq!(body, b"hello, world"),
                other => panic!("{other:?}"),
            }
        }
    }
    assert!(d.is_finished());
}

/// A range, a length, the end of the connection too early, and a refusal.
#[test]
fn lengths_ranges_and_failures() {
    let mut d = Download::new("http://example.org/f", Some(100), false, config()).unwrap();
    assert!(
        String::from_utf8(d.take_output())
            .unwrap()
            .contains("Range: bytes=100-\r\n")
    );
    d.input(b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 100-109/110\r\nContent-Length: 10\r\n\r\n0123");
    d.closed();
    let e = events(&mut d);
    assert_eq!(
        e[1],
        Event::Started {
            total: Some(110),
            url: "http://example.org/f".into()
        }
    );
    assert_eq!(e[2], Event::Body(b"0123".to_vec()));
    assert!(matches!(&e[3], Event::Failed(why) if why.contains("before the end")));

    let mut d = Download::new("http://example.org/missing", None, true, config()).unwrap();
    d.input(b"HTTP/1.1 404 Not Found\r\n\r\n");
    assert!(matches!(events(&mut d).last(), Some(Event::Failed(why)) if why.contains("404")));

    // a check stops at the head
    let mut d = Download::new("http://example.org/f", None, true, config()).unwrap();
    d.input(b"HTTP/1.1 200 OK\r\nContent-Length: 794820608\r\n\r\nbody");
    assert_eq!(
        events(&mut d)[1..],
        [
            Event::Started {
                total: Some(794_820_608),
                url: "http://example.org/f".into()
            },
            Event::Done
        ]
    );
}

/// HTTPS starts with a TLS ClientHello carrying the server's name (SNI), not the request.
#[test]
fn https_starts_with_tls() {
    let mut d = Download::new(
        "https://cloud-images.ubuntu.com/x.img",
        None,
        false,
        config(),
    )
    .unwrap();
    assert_eq!(
        events(&mut d),
        [Event::Connect {
            host: "cloud-images.ubuntu.com".into(),
            port: 443
        }]
    );
    let hello = d.take_output();
    assert_eq!(hello[0], 0x16, "a TLS handshake record");
    assert!(hello.windows(23).any(|w| w == b"cloud-images.ubuntu.com"));
    assert!(
        !hello.windows(3).any(|w| w == b"GET"),
        "the request is not sent in the clear"
    );
}
