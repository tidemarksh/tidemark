# Running a relay

The relay opens the guests' TCP and UDP connections to the internet, and fetches files from URLs for the page,
which a browser cannot do itself. It speaks the Wisp protocol over a WebSocket, so any Wisp server works too.

## Starting it

```
cargo run --release -p tm-relay
```

listens on `127.0.0.1:8765`: set `ws://127.0.0.1:8765/` as the relay's address on the app's **Networks** page.
Browsers reach a relay without TLS only from pages on their own computer.

## Options

```
tm-relay [--listen ADDRESS:PORT] [--allow-origin ORIGIN]... [--user NAME --password PASSWORD]
         [--tls-cert FILE --tls-key FILE] [--behind-tls-proxy] [--allow-private] [--buffer PACKETS] [--quiet]
```

- `--listen`: the address and port. On a loopback address (and not behind a proxy) the relay serves the pages of
  the development server, or of the sites given with `--allow-origin`, and reaches this computer's own services.
- `--allow-origin`: the pages' origins the relay serves (repeatable). A relay others reach (another address, or
  `--behind-tls-proxy`) serves every page unless some are given.
- `--user`, `--password`: ask the page for a user name and password (the password may be given in
  `TM_RELAY_PASSWORD` instead).
- `--tls-cert`, `--tls-key`: TLS of its own (PEM files); or `--behind-tls-proxy` when a proxy in front of it ends
  TLS.
- `--allow-private`: a relay others reach does not connect to addresses inside its own computer and networks unless
  this is given.

## What it carries

TCP and UDP. ICMP (ping) does not cross it.
