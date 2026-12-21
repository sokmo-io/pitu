# Benchmarks

Pitu earns its place in Sokmo only by measuring well against the web servers people already trust. This page defines what is measured, how, and the targets Pitu must meet. **Every Pitu figure below is a target until a published run says otherwise.** Results are added to `bench/results/` with the commit, versions and raw output of each run.

## Servers compared

| Server | Why it is here |
| --- | --- |
| [nginx](https://nginx.org) | The reference for throughput and latency |
| [Caddy](https://caddyserver.com) | What Sokmo uses today; automatic HTTPS |
| [Apache httpd](https://httpd.apache.org) (event MPM) | Still widely deployed for PHP and Laravel |
| [Traefik](https://traefik.io) | A modern proxy with automatic HTTPS and metrics |
| **Pitu** | Compare Pingora with hyper and rustls in phase 0 |

Each runs its latest stable release, with the closest equivalent configuration: the same TLS certificates and ciphers, HTTP/2 on, access logs on, compression off unless the scenario says otherwise. The configurations live in `bench/servers/`.

## Test bed

- **Server under test:** 2 vCPU, 4 GB RAM, Ubuntu 26.04 LTS, nothing else running.
- **Load generator:** a separate machine in the same region and private network, larger than the server so it is never the bottleneck.
- **Backend:** a Laravel for Rust app returning a 1 KB JSON response from memory on `127.0.0.1`, so the proxy is what is measured.
- **Tools:** [`oha`](https://github.com/hatoo/oha) for HTTP/1.1 and HTTP/2, [`h2load`](https://nghttp2.org/documentation/h2load-howto.html) for HTTP/2 and TLS handshakes, [`k6`](https://k6.io) for the release switch and reload scenarios.
- **Method:** a 30 s warm-up, then 3 runs of 60 s each; the median run is reported. Latency is measured at a fixed request rate (open model), not at saturation, so tail latency is honest.

## Scenarios

| # | Scenario | Measures |
| --- | --- | --- |
| S1 | Reverse proxy to the app, HTTPS, HTTP/1.1 keep-alive | Requests per second; p50, p99 and p99.9 latency at 5,000 req/s |
| S2 | New TLS connections, no keep-alive | TLS handshakes per second; CPU per handshake |
| S3 | HTTP/2, 1,000 concurrent connections | p99 latency; resident memory |
| S4 | 20 sites on one server, mixed traffic across hosts | Resident memory; correct routing (no request reaches the wrong site) |
| S5 | Release switch at 500 req/s | Failed requests during the switch |
| S6 | Configuration reload at 500 req/s | Reload time; dropped connections; failed requests |
| S7 | Cold start | Time from process start to the first successful response |

## Targets

| Metric | Scenario | Target for Pitu |
| --- | --- | --- |
| Proxy throughput | S1 | At least 90% of nginx, and at least 130% of Caddy |
| Added p99 latency over a direct call | S1 | No more than nginx + 0.3 ms |
| TLS handshakes per second | S2 | At least 90% of nginx |
| Resident memory, 20 sites and 1,000 connections | S3, S4 | 50 MB or less, and lower than Caddy |
| Failed requests during a release switch | S5 | 0 |
| Configuration reload | S6 | 100 ms or less, with no dropped connections |
| Cold start | S7 | 50 ms or less |

nginx, Caddy, Apache and Traefik have no operation that matches S5 (switch a site to a new release and confirm its health check in one step). For them, S5 uses their usual method: update the upstream and reload. Pitu is expected to lead here, because it is built for it.

## Features

The [server survey](research/existing-servers.md) distinguishes optional modules and paid features. [K] marks prior knowledge that was not re-checked and [U] marks an unconfirmed detail. Pitu's column lists [targets](features.md).

| Feature | nginx | Apache | Caddy | Traefik | Pitu (target) |
| --- | --- | --- | --- | --- | --- |
| Automatic HTTPS (ACME) | Optional ACME module | Optional `mod_md` [K] | Yes | Yes [K] | Yes |
| HTTP/3 | Yes | Unconfirmed [U] | Yes [K] | Yes [K] | Yes |
| Memory-safe language | No (C) | No (C) | Yes (Go) | Yes (Go) | Yes (Rust, no `unsafe` in Pitu's code) |
| Release switch with a health check | No | No | No | Partly | Yes |
| Per-site metrics without parsing logs | Paid (Plus) | No | Partly | Yes | Yes |
| Configuration validated before reload | `nginx -t` [K] | `configtest` [K] | Yes [K] | Partly | Yes, typed |

Pingora has no HTTP/3 server yet. Development of River, a proxy built on Pingora, is paused. The scenarios above measure HTTP/1.1 and HTTP/2. For either [engine candidate](rfcs/0001-pitu.md#engine), record the separate QUIC implementation used for the HTTP/3 parity check.

S2 measures handshakes with an existing certificate. Test issuance and renewal of short-lived (six-day) certificates separately from handshake throughput.

## Publishing results

The benchmark harness is built in phase 0 under `bench/`: it provisions the servers, applies each configuration in `bench/servers/`, runs every scenario and writes the tables on this page. A run is published only with its raw output, the exact versions of every server and tool, and the machine details.
