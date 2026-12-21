<p align="center">
  <a href="https://sokmo.io#gh-dark-mode-only"><img src="design/banner/pitu-banner-dark.png#gh-dark-mode-only" alt="Pitu: the web server for Laravel apps, built in Rust. Automatic HTTPS, zero-downtime switches, per-site metrics. By Sokmo." width="900"></a>
  <a href="https://sokmo.io#gh-light-mode-only"><img src="design/banner/pitu-banner-light.png#gh-light-mode-only" alt="Pitu: the web server for Laravel apps, built in Rust. Automatic HTTPS, zero-downtime switches, per-site metrics. By Sokmo." width="900"></a>
</p>

<p align="center"><strong>A Rust web server and reverse proxy for Laravel apps on Sokmo servers.</strong></p>

<p align="center">
  <a href="https://crates.io/crates/pitu"><img src="https://img.shields.io/crates/v/pitu.svg?color=028779" alt="crates.io"></a>
  <a href="https://github.com/sokmo-io/pitu/actions/workflows/ci.yml"><img src="https://github.com/sokmo-io/pitu/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-028779.svg" alt="MIT licence"></a>
  <img src="https://img.shields.io/badge/status-early%20development-lightgrey.svg" alt="Status: early development">
</p>

<p align="center">
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/features.md">Features</a> ·
  <a href="docs/research/existing-servers.md">Server survey</a> ·
  <a href="#targets">Targets</a> ·
  <a href="docs/benchmarks.md">Benchmarks</a> ·
  <a href="#roadmap">Roadmap</a> ·
  <a href="#getting-involved">Getting involved</a> ·
  <a href="https://sokmo.io">Sokmo</a>
</p>

Each Laravel site on a [Sokmo](https://sokmo.io) server listens on its own loopback port. Pitu will route requests by host name. During a deployment, the Sokmo agent will be able to send new requests to the next release while the previous one finishes serving its clients.

## Highlights

These capabilities are part of the [proposed design](docs/rfcs/0001-pitu.md).

- Automatic HTTPS with certificate issuance and renewal.
- HTTP/1.1, HTTP/2 and HTTP/3 on the same public endpoint.
- Zero-downtime release switches driven by Sokmo, with health checks and rollback.
- Built-in per-site metrics for traffic, status codes and latency.
- Typed configuration validated before each reload.
- Memory-safe Rust, with no `unsafe` code in Pitu itself.
- **Laravel-native**
  - Serve a maintenance page with a bypass secret and check `/up` before switching releases.
  - Enable Reverb with one switch and cache fingerprinted Vite assets as immutable.
  - Protect Horizon, Telescope and Pulse, block scanner probes and trust configured proxies with built-in Cloudflare ranges.

## How it fits

```mermaid
flowchart LR
    client[Client] -->|HTTPS| pitu["Pitu<br/>TLS · routing · metrics"]
    pitu -->|HTTP| app["Laravel site<br/>127.0.0.1:port"]
    agent[Sokmo agent] -->|Configuration and release API| pitu
```

The agent will manage sites and releases locally. Only Pitu will face the internet. The [architecture guide](docs/architecture.md) follows a request and a release switch through the proposed server.

## Status

**Early development.** The workspace validates TOML, resolves hosts and aliases, selects loopback addresses and records metrics in memory. The binary checks configuration files. It does not serve traffic yet. Version [0.0.1 on crates.io](https://crates.io/crates/pitu) reserves the name and is owned by the Sokmo maintainers team.

Pitu will use [hyper](https://hyper.rs) with [rustls](https://github.com/rustls/rustls) as its engine. [RFC 0002](docs/rfcs/0002-engine.md) explains why it was chosen over Cloudflare's [Pingora](https://github.com/cloudflare/pingora) and what Pitu has to build itself. The choice still has to hold up against the [benchmark targets](docs/benchmarks.md). Experimental [prototypes](bench/README.md) on both engines route two sites and switch releases under load. Automatic HTTPS comes next. Caddy remains Sokmo's default until Pitu meets the targets below.

The [feature inventory](docs/features.md) gives each feature a priority and a phase. The [survey of existing servers](docs/research/existing-servers.md) explains which approaches Pitu can use.

## Targets

Pitu replaces Caddy in Sokmo only when every target below is met.

### Parity with how Sokmo uses Caddy

- [ ] Automatic HTTPS with ACME HTTP-01 and TLS-ALPN-01, including issuance and renewal of short-lived (six-day) certificates.
- [ ] HTTP/1.1, HTTP/2 and HTTP/3.
- [ ] Passthrough for WebSockets and server-sent events (SSE), with no buffering of the event stream.
- [ ] Routing by host and alias, the `www` redirect, and a fallback for unknown hosts.
- [ ] Reverse proxy to each site's port on loopback, with the original client address and protocol forwarded.
- [ ] Trusted proxies per site, including Cloudflare ranges, with untrusted forwarding headers replaced.
- [ ] gzip and zstd, request size limits, and timeouts per site.
- [ ] Access logs in the format the Sokmo panel reads today.
- [ ] Configuration reload without dropping open connections.

### Performance against nginx and Caddy

Measured on the same server (2 vCPU, 4 GB, Ubuntu 26.04) with equivalent configurations. The scenarios, tools and method are in [Benchmarks](docs/benchmarks.md); every figure is a target until a published run says otherwise.

| Metric | Target for Pitu |
| --- | --- |
| Proxy throughput | at least 90% of nginx, and at least 130% of Caddy |
| Added p99 latency over a direct call | no more than nginx + 0.3 ms |
| TLS handshakes per second | at least 90% of nginx |
| Memory with 20 sites and 1,000 connections | 50 MB or less, and lower than Caddy |
| Failed requests during a release switch at 500 req/s | 0 |
| Configuration reload under load | 100 ms or less, no dropped connections |
| Cold start | 50 ms or less |
| `unsafe` code in Pitu's own crates | none |
| Fuzzing of request parsing and routing | in CI |

### Compared with other web servers

The [survey](docs/research/existing-servers.md) marks prior knowledge with [K] and unconfirmed details with [U].

| Feature | nginx | Apache | Caddy | Traefik | Pitu (target) |
| --- | --- | --- | --- | --- | --- |
| Automatic HTTPS (ACME) | Optional ACME module | Optional `mod_md` [K] | Yes | Yes [K] | Yes |
| HTTP/3 | Yes | Unconfirmed [U] | Yes [K] | Yes [K] | Yes |
| Memory-safe language | No (C) | No (C) | Yes (Go) | Yes (Go) | Yes (Rust) |
| Release switch with a health check | No | No | No | Partly | Yes |
| Per-site metrics without parsing logs | Paid (Plus) | No | Partly | Yes | Yes |
| Configuration validated before reload | `nginx -t` [K] | `configtest` [K] | Yes [K] | Partly | Yes, typed |

### Beyond Caddy

- [ ] Release switches from the panel with health checks, rollback and confirmation that the old release has drained.
- [ ] Per-site metrics endpoint: requests, status codes, p50/p95/p99 latency, bytes, over 1 minute and 1 hour.
- [ ] Per-site rate limits and simple block rules set from the panel.

## Roadmap

| Phase | Goal | Done when |
| --- | --- | --- |
| **0. Research** | Prove the idea | A prototype serves two sites with automatic HTTPS and switches releases under load with no failed requests. Published [benchmarks](docs/benchmarks.md) against nginx and Caddy confirm the choice of engine and inform whether to continue. |
| **1. Parity** | Do what Sokmo needs from Caddy | Tests for all [Must features](docs/features.md#priorities-and-phases) and every parity check pass in CI and on a test server. |
| **2. Sokmo integration** | Run behind the panel | The phase 2 Should features work with the agent. It writes and validates configuration and can switch a server from Caddy to Pitu and back. |
| **3. Beyond Caddy** | Earn the switch | All Should features are in place. The panel uses release switches, metrics and rate limits. Every performance and safety target is met. |
| **4. Default** | Ship it | New Sokmo servers use Pitu by default and Caddy remains available. Could features are optional. |

Progress and decisions are tracked in [sokmo-io/sokmo#55](https://github.com/sokmo-io/sokmo/issues/55).

## Getting involved

With Rust 1.85 or newer (the minimum version, checked in CI), build from the repository root and check the [sample configuration](examples/pitu.toml).

```sh
cargo build --locked --workspace
cargo test --locked --workspace
cargo run --locked -p pitu -- --check examples/pitu.toml
```

Read [RFC 0001](docs/rfcs/0001-pitu.md) for the design and open questions. [Open an issue](https://github.com/sokmo-io/pitu/issues) to report a bug or discuss a change. The [contributing guide](CONTRIBUTING.md) covers local checks and new RFCs, and the [changelog](CHANGELOG.md) lists every change.

## Security

No version has production support yet. [Report vulnerabilities privately](https://github.com/sokmo-io/pitu/security/advisories/new) as described in the [security policy](SECURITY.md).

## About the name

*Pitu* is Kelantanese for *pintu*, a door.

## Licence

[MIT](LICENSE).
