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

Pitu stands in front of the sites on a server. It answers the visitor over HTTPS, sends each request to the right application, and will switch a site to its next release while the previous one finishes serving its clients. It is made for [Sokmo](https://sokmo.io) and Laravel in Rust, Go and PHP, and works in front of any application that speaks HTTP.

## Highlights

These capabilities are part of the [design](docs/rfcs/0001-pitu.md). [Status](#status) says which of them work today.

- Automatic HTTPS with certificate issuance and renewal.
- HTTP/1.1, HTTP/2 and HTTP/3 on the same public endpoint.
- Zero-downtime release switches driven by Sokmo, with health checks and rollback.
- Built-in per-site metrics for traffic, status codes and latency.
- Typed configuration validated before each reload.
- PHP sites through PHP-FPM, built in: no plugin and no second web server.
- An HTTP engine of our own, [`pitu-http`](#pitu-http), that takes over one part at a time.
- Memory-safe Rust, with no `unsafe` code in Pitu itself.
- **Laravel-native**
  - Serve a maintenance page with a bypass secret and check `/up` before switching releases.
  - Enable Reverb with one switch and cache fingerprinted Vite assets as immutable.
  - Protect Horizon, Telescope and Pulse, block scanner probes, and trust proxies such as Cloudflare from address ranges that the agent keeps current.

## How it fits

```mermaid
flowchart LR
    client[Visitor] -->|HTTPS| front
    agent[Sokmo agent] -->|"Configuration<br/>and releases"| route
    subgraph pitu [Pitu]
        front["TLS and HTTP<br/>rustls · hyper"] --> route["Routing · limits<br/>metrics"] --> http["pitu-http<br/>our own client"]
    end
    http -->|HTTP| app["Rust or Go site<br/>127.0.0.1:port"]
    route -.->|"FastCGI (planned)"| php["PHP site<br/>PHP-FPM"]
```

Our own client `pitu-http` talks to the application. For two releases, [one setting](docs/configuration.md#the-client-for-applications) gives that work back to hyper. The agent will manage sites and releases locally. Only Pitu will face the internet. The [architecture guide](docs/architecture.md) follows a request and a release switch through the proposed server.

## Status

**Early development, not for production.** This works today:

- A server for HTTP/1.1 and HTTP/2 that sends each request to the right site and streams in both directions.
- HTTPS with automatic certificates over ACME HTTP-01, or with your own from disk. Both are replaced without closing connections.
- Request checks that refuse malformed or ambiguous requests, tested with hostile input and fuzzing in CI.
- A configuration check that names the line and column, and a reload that keeps connections open.
- Quiet connections that give their memory back.
- Limits on size, time and connections, and requests that wait while an application restarts.

Certificates over port 443 and release switches come next. PHP-FPM follows in phase 2 ([#39](https://github.com/sokmo-io/pitu/issues/39)). The [roadmap](docs/roadmap.md) links each step to its issue. Sokmo will offer Pitu beside Caddy and nginx once it meets the targets below.

Version [0.0.1 on crates.io](https://crates.io/crates/pitu) only reserves the name.

## Measured so far

Four web servers as an HTTPS proxy in front of the same application, one after the other on the same machine, on 23 December 2026. Each has one processor of a small shared server (2 vCPU, 4 GB, Ubuntu 26.04).

| Requests a second | nginx 1.30 | Pitu | Apache 2.4 | Caddy 2.11 |
| --- | ---: | ---: | ---: | ---: |
| HTTP/1.1, 1 KB, 16 connections | 14,730 | **16,606** | 4,165 | 3,513 |
| HTTP/1.1, 100 KB, 1,000 connections | 2,856 | **3,743** | 1,241 | 1,672 |
| HTTP/2, 1 KB, 8 connections with 8 requests each | 14,391 | **16,494** | 3,342 | 2,618 |
| HTTP/2, 1 KB, 1,000 busy connections | **8,598** | 7,813 | 2,439 | 2,261 |
| All eight cases, compared with nginx | 100% | **117%** | 34% | 37% |

| Memory in MiB | nginx 1.30 | Pitu | Apache 2.4 | Caddy 2.11 |
| --- | ---: | ---: | ---: | ---: |
| 1 site, no connection | 11.1 | **5.5** | 10.3 | 27.1 |
| 1,000 quiet HTTP/1.1 connections | 33.4 | **14.7** | 125.2 | 67.7 |
| 1,000 quiet HTTP/2 connections | 38.8 | **31.3** | 208.3 | 74.8 |
| HTTP/2, 1 KB, 1,000 busy connections | **57.2** | 65.1 | 255.4 | 174.2 |
| One minute later | 57.2 | **10.1** | 230.1 | 174.2 |

Ten reloads under load closed no connection in Pitu, and 1,000 or more in each of the others. No server lost a request for good.

**Where Pitu is behind nginx:** with 1,000 busy HTTP/2 connections and small answers, and in memory while many connections are busy. The largest distance is 1,000 HTTP/1.1 clients that load 100 KB: 215 MiB against 28. With 1,000 connections nginx also answers most visitors sooner, but lets a few wait much longer. Pitu does less than the others today: it writes no access log, so the log was off in all four. It cannot run PHP yet. Runs on a shared server differ by 10% to 40%, so small differences mean nothing.

[All cases, ranges and the method](docs/research/engine-prototypes.md#four-servers-in-one-run) are public, and so is the [raw output](bench/results/2026-12-23-common).

## pitu-http

Today Pitu is built on [hyper](https://hyper.rs), a good general HTTP library, and [RFC 0002](docs/rfcs/0002-engine.md) explains that choice. A proxy needs only part of what hyper does. With 1,000 busy HTTP/2 connections, half of the memory goes into the client that talks to the application. A first prototype of our own client answered about 30% more requests in that case, with 40% less memory ([measured earlier](docs/research/engine-prototypes.md#quiet-connections-give-their-memory-back), on another server). So we build an engine of our own, `pitu-http`, as a crate in this repository.

| Part | What it does | State |
| --- | --- | --- |
| 1. Client | HTTP/1.1 from Pitu to the application | The default, [measured](docs/rfcs/0003-pitu-http.md#result-for-part-1) within all limits. [A setting](docs/configuration.md#the-client-for-applications) goes back to hyper ([#71](https://github.com/sokmo-io/pitu/issues/71)) |
| 2. HTTP/1.1 server | Requests from visitors | Works with [a setting](docs/configuration.md#the-engine-for-visitors) for tests. [Measured](docs/rfcs/0003-pitu-http.md#result-for-part-2): 40% less memory with 1,000 busy connections, about the same speed. Not reviewed from outside yet, so hyper is the default ([#100](https://github.com/sokmo-io/pitu/issues/100)) |
| 3. HTTP/2 server | Frames, header compression and flow control | [Written](docs/rfcs/0005-http2-for-visitors.md), and Pitu uses it with a [setting](docs/configuration.md#the-engine-for-visitors) for tests. hyper is the default. Not measured yet ([#101](https://github.com/sokmo-io/pitu/issues/101)) |
| 4. HTTP/3 server | The same over QUIC, with a library for QUIC itself | [Designed](docs/rfcs/0006-http3.md). Frames and headers are written ([#24](https://github.com/sokmo-io/pitu/issues/24)) |

A part stays only if it is measured to be worth it: at least 10% more requests or 20% less memory in its main case, and no other case clearly worse. In its main case the client answers 32% more requests than hyper with 42% less memory. It needs less memory in all 18 cases, and answers clearly more requests in 10 of 14 at full load. The other four are about level. A first run missed the limit for memory in one case, and the second one [met all limits](docs/rfcs/0003-pitu-http.md#result-for-part-1). So it is the default. Encryption stays with [rustls](https://github.com/rustls/rustls) and sockets with [tokio](https://tokio.rs). [RFC 0003](docs/rfcs/0003-pitu-http.md) has the design, the limits and the tests each part must pass.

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
- [ ] PHP sites through PHP-FPM, with a PHP version for each site.
- [ ] Trusted proxies per site, including Cloudflare ranges, with untrusted forwarding headers replaced.
- [ ] gzip and zstd, request size limits, and timeouts per site.
- [ ] Access logs in the format the Sokmo panel reads today.
- [ ] Configuration reload without dropping open connections.

### Performance against nginx and Caddy

To be measured on one server (2 vCPU, 4 GB, Ubuntu 26.04) with load from a second machine and equivalent configurations. The scenarios, tools and method are in [Benchmarks](docs/benchmarks.md). These are targets; what we have so far is under [Measured so far](#measured-so-far).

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
