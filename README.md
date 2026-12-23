<p align="center">
  <a href="https://pitu.sokmo.io#gh-dark-mode-only"><img src="design/banner/pitu-banner-dark.png#gh-dark-mode-only" alt="Pitu: the web server for Laravel apps, built in Rust. Automatic HTTPS, zero-downtime switches, per-site metrics. By Sokmo." width="900"></a>
  <a href="https://pitu.sokmo.io#gh-light-mode-only"><img src="design/banner/pitu-banner-light.png#gh-light-mode-only" alt="Pitu: the web server for Laravel apps, built in Rust. Automatic HTTPS, zero-downtime switches, per-site metrics. By Sokmo." width="900"></a>
</p>

<p align="center"><strong>A Rust web server and reverse proxy for Laravel apps on Sokmo servers.</strong></p>

<p align="center">
  <a href="https://crates.io/crates/pitu"><img src="https://img.shields.io/crates/v/pitu.svg?color=028779" alt="crates.io"></a>
  <a href="https://github.com/sokmo-io/pitu/actions/workflows/ci.yml"><img src="https://github.com/sokmo-io/pitu/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-028779.svg" alt="MIT licence"></a>
  <img src="https://img.shields.io/badge/status-early%20development-lightgrey.svg" alt="Status: early development">
</p>

<p align="center">
  <a href="https://pitu.sokmo.io">Website</a> ·
  <a href="docs/getting-started.md">Getting started</a> ·
  <a href="docs/configuration.md">Configuration</a> ·
  <a href="docs/architecture.md">Architecture</a> ·
  <a href="docs/features.md">Features</a> ·
  <a href="docs/benchmarks.md">Benchmarks</a> ·
  <a href="docs/roadmap.md">Roadmap</a> ·
  <a href="docs/README.md">All documentation</a> ·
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
  - Protect Horizon, Telescope and Pulse, block scanner probes, and trust proxies such as Cloudflare from address ranges that the agent keeps current.

## How it fits

```mermaid
flowchart LR
    client[Client] -->|HTTPS| pitu["Pitu<br/>TLS · routing · metrics"]
    pitu -->|HTTP| app["Laravel site<br/>127.0.0.1:port"]
    agent[Sokmo agent] -->|Configuration and release API| pitu
```

The agent will manage sites and releases locally. Only Pitu will face the internet. The [architecture guide](docs/architecture.md) follows a request and a release switch through the proposed server.

## Status

**Early development, not for production.** This works today:

- A server for HTTP/1.1 and HTTP/2 that sends each request to the right site and streams in both directions.
- HTTPS with automatic certificates over ACME HTTP-01, or with your own from disk. Both are replaced without closing connections.
- Request checks that refuse malformed or ambiguous requests, tested with hostile input and fuzzing in CI.
- A configuration check that names the line and column, and a reload that keeps connections open.
- Limits on size, time and connections, and requests that wait while an application restarts.

Certificates over port 443 and release switches come next. The [roadmap](docs/roadmap.md) links each step to its issue. Sokmo will offer Pitu beside Caddy and nginx once it meets the targets below.

Pitu is built on [hyper](https://hyper.rs) and uses [rustls](https://github.com/rustls/rustls) for TLS. [RFC 0002](docs/rfcs/0002-engine.md) explains the choice, and [RFC 0003](docs/rfcs/0003-pitu-http.md) how `pitu-http`, an engine of our own, will take over one part at a time. Version [0.0.1 on crates.io](https://crates.io/crates/pitu) only reserves the name.

## Try it

You need Rust 1.85 or newer, and an application on `127.0.0.1:8001`.

```sh
git clone https://github.com/sokmo-io/pitu.git && cd pitu
cargo run --locked -p pitu -- --serve examples/pitu.toml --listen 127.0.0.1:8080
curl -H 'Host: example.com' http://127.0.0.1:8080/   # in another terminal
```

[Getting started](docs/getting-started.md) goes through it step by step.

## Targets

Sokmo will let you choose between Caddy, nginx and Pitu ([sokmo#52](https://github.com/sokmo-io/sokmo/issues/52)). It recommends Pitu only when every target below is met.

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
| HTTP/3 | Experimental | Unconfirmed [U] | Yes [K] | Yes [K] | Yes |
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
| **3. Beyond Caddy** | Be a reason to choose it | All Should features are in place. The panel uses release switches, metrics and rate limits. Every performance and safety target is met. |
| **4. Stable** | Recommend it | Pitu 1.0 is a full choice beside Caddy and nginx on every Sokmo server. Could features are optional. |

The [roadmap](docs/roadmap.md) has an issue for each piece of work.

## Getting involved

[Open an issue](https://github.com/sokmo-io/pitu/issues) to report a bug or discuss a change. The [contributing guide](CONTRIBUTING.md) covers local checks and RFCs, [RFC 0001](docs/rfcs/0001-pitu.md) explains the design, and the [changelog](CHANGELOG.md) lists every change.

## Security

No version has production support yet. [Report vulnerabilities privately](https://github.com/sokmo-io/pitu/security/advisories/new) as described in the [security policy](SECURITY.md).

## Licence

[MIT](LICENSE).
