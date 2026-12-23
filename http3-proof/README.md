# A proof for HTTP/3

**Experimental, unpublished and not the server.** This program shows that the design in [RFC 0006](../docs/rfcs/0006-http3.md) works: QUIC from quinn, HTTP/3 from `crates/pitu-http`, and certificates from Pitu. It answers with a fixed text and has no applications behind it.

It is a workspace of its own, so nothing of it is in Pitu or in its list of dependencies.

## Test

```sh
cargo test --locked --manifest-path http3-proof/Cargo.toml
cargo deny --manifest-path http3-proof/Cargo.toml --config http3-proof/deny.toml check
```

The tests use the `h3` crate as a client. They change the address of 12 visitors, replace a certificate, stop the server with an open request, and break rules on purpose.

## Run

It needs a Pitu configuration with a site, and a folder with `shop.crt` and `shop.key` for the site with the id `shop`. The last number is how many cores serve.

```sh
cd http3-proof
cargo build --release --locked --bins --examples
target/release/pitu-http3-proof pitu.toml certificates 127.0.0.1:8443 2
target/release/examples/load ask 127.0.0.1:8443 certificates/shop.crt shop.example.com /bytes/10000 8 8 4
target/release/examples/load hold 127.0.0.1:8443 certificates/shop.crt shop.example.com 1000 30
```

`/bytes/10000` answers with that many bytes, and every other path with a short text. `hold` keeps quiet connections open. Read the memory of the server meanwhile, for example with `ps -o rss= -p <pid>`.

`examples/quiet.rs` is a server without HTTP/3 that compares the memory of QUIC libraries. Use it with `load bare`.

Client and server share one machine here, so the numbers only show a direction. Those in the RFC come from a Mac laptop on 23 December 2026.

## Read

| File | What |
| --- | --- |
| `src/receive.rs` | The thread that receives, and which core gets a datagram |
| `src/ids.rs` | Connection IDs that name the core, hidden |
| `src/socket.rs` | The socket that all cores send on |
| `src/handshake.rs` | The certificate for the name, and the limits of QUIC |
| `src/connection.rs` | Streams, requests and answers with `pitu-http` |
| `src/server.rs` | Threads, `Retry`, and the stop |
