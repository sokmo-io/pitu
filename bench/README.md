# Engine prototypes and local benchmarks

**Experimental and unpublished.** This crate holds the evidence for choosing hyper as Pitu's engine in [RFC 0002](../docs/rfcs/0002-engine.md), and lets anyone repeat the comparison with Pingora. It is not the server.

`pitu-hyper` and `pitu-pingora` serve the same data path: HTTP/1.1 and HTTP/2 over TLS, host and alias routing, the `www` redirect, a streaming proxy to `127.0.0.1`, replaced forwarding headers and a release switch. They share the routing, header and release code in `src/`. Only `src/hyper_engine.rs` and `src/pingora_engine.rs` differ.

## Build and test

Pingora compiles zlib-ng, so building this crate needs CMake and a C compiler. The default workspace members do not.

```sh
cargo test --locked -p pitu-bench
```

`tests/engines.rs` runs every scenario against both prototypes over HTTP/1.1 and HTTP/2.

## Switch a release by hand

Each prototype listens on a Unix socket that only its user can open. One line asks for a switch, for example with `nc -U control.sock`:

```text
switch example.com 8101
```

| Answer | Meaning |
| --- | --- |
| `switched 0` | The candidate is active. The number counts requests still on the old release. |
| `rejected <reason>` | The candidate failed `/up` and received no traffic. |
| `rolled-back 0 <reason>` | `/up` failed through the public route, so the old release is active again. |

## Benchmarks

```sh
ulimit -n 10240
cargo build --release --locked -p pitu-bench
target/release/bench throughput h1
```

| Scenario | Measures | Related to |
| --- | --- | --- |
| `throughput` | Requests per second with 64 concurrent requests, CPU time per request | S1 |
| `latency` | p50, p99 and p99.9 at 5,000 req/s | S1 |
| `switch` | Failed requests during four switches at 500 req/s | S5 |
| `cold-start` | Process start to the first response over TLS | S7 |
| `memory` | Resident memory when idle, with 1,000 connections and after load | S3, S4 |

The second argument is `h1` or `h2`. Each command takes about a minute and prints tab-separated values, with a median and range at the end. Caddy joins the comparison if `caddy` is on the path. It runs with its own configuration, data directory and admin socket. For Caddy, `switch` means a configuration reload, which has no health check.

A run checks itself:

- `failed` counts requests without a complete 200 response, and each distinct error is printed. Outside `switch`, any failure ends the run with `INVALID` and an error status.
- `app_connections` counts connections the application accepted while measuring. A number far above the 64 concurrent requests means that a proxy does not reuse connections, which can use up the machine's ports.
- Each case waits until fewer than 1,000 sockets are in `TIME_WAIT`, for at most a minute.

All proxies may keep 1,024 idle connections to the application. Caddy's default of 32 is lower than the number of concurrent requests here, so it would open connections constantly.

These runs are **preliminary**. The client, the server and the application share one machine over loopback, so the numbers only compare servers with each other on that machine. They cannot show that Pitu meets the [published targets](../docs/benchmarks.md#targets), which need the documented test bed. Raw output is in [`results/`](results), and the [comparison](../docs/research/engine-prototypes.md#clean-results) explains it.
