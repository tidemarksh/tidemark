# syntax=docker/dockerfile:1
# The relay's image, built from the repository's root (`docker build -f crates/io/relay/Dockerfile .`): tm-relay on
# port 8080, behind a proxy that handles TLS. The pages it serves are given as arguments (`--allow-origin`), and
# the rest of its options (docs/hosting/relay.md).

FROM rust:1-trixie AS build
WORKDIR /src
COPY . .
# (the repository's pinned toolchain: rust-toolchain.toml)
RUN rustup toolchain install && cargo build --release --locked -p tm-relay && cp target/release/tm-relay /tm-relay

FROM gcr.io/distroless/cc-debian13
COPY --from=build /tm-relay /tm-relay
EXPOSE 8080
ENTRYPOINT ["/tm-relay", "--listen", "0.0.0.0:8080", "--behind-tls-proxy"]
