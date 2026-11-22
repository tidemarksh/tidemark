//! `tm-relay`: the relay for Tidemark pages. By default it listens on 127.0.0.1:8765 for the
//! development server's pages; set the page's relay URL to `ws://127.0.0.1:8765/`.
//!
//!     tm-relay [--listen ADDRESS:PORT] [--allow-origin ORIGIN]... [--user NAME --password PASSWORD]
//!              [--tls-cert FILE --tls-key FILE] [--behind-tls-proxy] [--allow-private] [--buffer PACKETS] [--quiet]
//!
//! On this machine only (a loopback address, not behind a proxy) it serves pages of the development server, or of
//! the sites given with `--allow-origin`, and reaches this machine's own services. A relay others reach (another
//! address, or `--behind-tls-proxy`) serves every page, or only the `--allow-origin` sites, and does not connect to
//! addresses inside this machine and its networks unless `--allow-private`. A user name and password are optional
//! (the password may be given in `TM_RELAY_PASSWORD`); TLS is its own (`--tls-cert`, `--tls-key`, PEM files) or a
//! proxy's. Browsers reach a relay without TLS only from pages on their own machine.

use std::net::SocketAddr;
use std::sync::Arc;

use tm_relay::{Config, serve};
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

const DEFAULT_ORIGINS: [&str; 2] = ["http://localhost:5173", "http://127.0.0.1:5173"];

fn fail(message: &str) -> ! {
    eprintln!("tm-relay: {message}");
    std::process::exit(2)
}

fn main() {
    let mut listen: SocketAddr = "127.0.0.1:8765".parse().unwrap();
    let mut origins: Vec<String> = Vec::new();
    let mut user = None;
    let mut password = std::env::var("TM_RELAY_PASSWORD").ok();
    let (mut cert, mut key) = (None, None);
    let mut behind_proxy = false;
    let mut allow_private = false;
    let mut buffer = 128;
    let mut verbose = true;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || {
            args.next()
                .unwrap_or_else(|| fail(&format!("{arg} needs a value")))
        };
        match arg.as_str() {
            "--listen" => {
                listen = value()
                    .parse()
                    .unwrap_or_else(|_| fail("--listen ADDRESS:PORT"))
            }
            "--allow-origin" => origins.push(value().trim_end_matches('/').to_owned()),
            "--user" => user = Some(value()),
            "--password" => password = Some(value()),
            "--tls-cert" => cert = Some(value()),
            "--tls-key" => key = Some(value()),
            "--behind-tls-proxy" => behind_proxy = true,
            "--allow-private" => allow_private = true,
            "--buffer" => {
                buffer = value()
                    .parse()
                    .ok()
                    .filter(|&b| b > 0)
                    .unwrap_or_else(|| fail("--buffer N"))
            }
            "--quiet" => verbose = false,
            "--help" | "-h" => {
                println!(
                    "{}",
                    include_str!("main.rs")
                        .lines()
                        .skip(3)
                        .take(9)
                        .map(|l| l.trim_start_matches("//!").trim_start_matches(' '))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
                return;
            }
            other => fail(&format!("unknown argument {other} (see --help)")),
        }
    }
    // others reach it: listening beyond this machine, or behind a proxy that takes connections from outside
    let reached_by_others = !listen.ip().is_loopback() || behind_proxy;
    let origins = if !origins.is_empty() {
        Some(origins)
    } else if reached_by_others {
        None
    } else {
        Some(DEFAULT_ORIGINS.iter().map(|o| o.to_string()).collect())
    };
    let credentials = match (user, password) {
        (Some(u), Some(p)) if !p.is_empty() => Some((u, p)),
        (None, None) => None,
        _ => fail("give both --user and --password"),
    };
    let tls = match (cert, key) {
        (Some(cert), Some(key)) => {
            let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_file_iter(&cert)
                .and_then(|i| i.collect())
                .unwrap_or_else(|e| fail(&format!("{cert}: {e}")));
            let key =
                PrivateKeyDer::from_pem_file(&key).unwrap_or_else(|e| fail(&format!("{key}: {e}")));
            let config = rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .and_then(|b| b.with_no_client_auth().with_single_cert(certs, key))
            .unwrap_or_else(|e| fail(&format!("TLS: {e}")));
            Some(tokio_rustls::TlsAcceptor::from(Arc::new(config)))
        }
        (None, None) => None,
        _ => fail("give both --tls-cert and --tls-key"),
    };
    let scheme = if tls.is_some() || behind_proxy {
        "wss"
    } else {
        "ws"
    };
    let block_private = reached_by_others && !allow_private;
    // (allowed, as the host may want it; but it opens the networks inside this machine to anyone who reaches it)
    if reached_by_others && allow_private && credentials.is_none() {
        eprintln!(
            "tm-relay: warning: others can reach this relay, it has no password, and --allow-private lets it reach \
             the networks inside this machine: anyone who reaches it can reach them. Give --user and --password, \
             or keep it to this machine."
        );
    }
    let config = Arc::new(Config {
        origins,
        block_private,
        credentials,
        buffer,
        verbose,
    });
    let runtime = tokio::runtime::Runtime::new().unwrap_or_else(|e| fail(&e.to_string()));
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind(listen)
            .await
            .unwrap_or_else(|e| fail(&format!("{listen}: {e}")));
        let pages = config.origins.as_ref().map_or("every site".to_owned(), |o| o.join(", "));
        let who = if config.credentials.is_some() { "with the user name and password" } else { "no password" };
        let inside = if config.block_private { "outside this machine's networks only" } else { "anywhere" };
        eprintln!("tm-relay: the relay URL is {scheme}://{listen}/ ({who}; pages of {pages}; reaches {inside})");
        if let Err(e) = serve(listener, tls, config).await {
            fail(&e.to_string());
        }
    });
}
