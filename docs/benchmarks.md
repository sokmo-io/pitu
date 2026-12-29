# Benchmarks

Pitu earns its place in Sokmo only by measuring well against the web servers people already trust. This page defines what is measured, how, and the targets Pitu must meet. **Every Pitu figure below is a target until a published run says otherwise.** Results are added to `bench/results/` with the commit, versions and raw output of each run.

## Servers compared

| Server | Why it is here |
| --- | --- |
| [nginx](https://nginx.org) | The reference for throughput and latency |
| [Caddy](https://caddyserver.com) | What Sokmo uses today; automatic HTTPS |
| [Apache httpd](https://httpd.apache.org) (event MPM) | Still widely deployed for PHP and Laravel |
| [Traefik](https://traefik.io) | A modern proxy with automatic HTTPS and metrics |
| **Pitu** | Built on hyper with rustls. Phase 0 also runs the Pingora prototype to confirm [that choice](rfcs/0002-engine.md) |

Each runs its latest stable release, with the closest equivalent configuration: the same TLS certificates and ciphers, HTTP/2 on, access logs on, compression off unless the scenario says otherwise. The published HTTPS runs used uncompressed answers. The load generator sends `Accept-Encoding` and expects the original byte count, so the Pitu comparison sets `response.compress = false`. The separate [gzip comparison](../bench/https/compression.py) verifies the decoded bytes and samples memory with both servers at level 4. It has yet to run. The configurations live in [`bench/servers/`](../bench/servers), so far for nginx, Caddy and Apache. The phase 0 prototypes have no access log, so the engine comparison turns it off everywhere.

## Test bed

- **Server under test:** 2 vCPU, 4 GB RAM, Ubuntu 26.04 LTS, nothing else running.
- **Load generator:** a separate machine in the same region and private network, larger than the server so it is never the bottleneck.
- **Backend:** an application returning a 1 KB JSON response from memory on `127.0.0.1`, so the proxy is what is measured. Phase 0 uses a small stand-in on hyper. Later runs use a Laravel for Rust app.
- **Tools:** phase 0 uses the load generator in [`bench/`](../bench/README.md), which knows which release and site answered each request, and repeats S1 with `oha` as a check. The full comparison uses [`oha`](https://github.com/hatoo/oha) for HTTP/1.1 and HTTP/2, [`h2load`](https://nghttp2.org/documentation/h2load-howto.html) for HTTP/2 and TLS handshakes, [`k6`](https://k6.io) for the release switch and reload scenarios.
- **Method:** 3 runs of 60 s each, every one on a freshly started server after a 30 s warm-up; the median is reported. Latency is measured at a fixed request rate (open model), not at saturation, so tail latency is honest.

## Scenarios

| # | Scenario | Measures |
| --- | --- | --- |
| S1 | Reverse proxy to the app, HTTPS, HTTP/1.1 keep-alive | Requests per second; p50, p99 and p99.9 latency at 5,000 req/s |
| S2 | New TLS connections, no keep-alive, no session resumption | TLS handshakes per second; CPU per handshake |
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

These targets are the first step. The goal after that is to pass nginx in proxy throughput, tail latency and new TLS connections ([issue 9](https://github.com/sokmo-io/pitu/issues/9)). On 22 December 2026 the hyper prototype was behind nginx in the first two and ahead in the third: 17% fewer requests per second over HTTP/1.1 and 22% fewer over HTTP/2, a p99 at 5,000 req/s that was 0.07 ms and 0.16 ms higher, and 67% more new TLS connections. [Faster variants](research/engine-prototypes.md#faster-variants-of-hyper) in an experiment were 9% ahead of nginx over HTTP/1.1 at best and 5% over HTTP/2, but no single variant was best in both, and tail latency is not clearly better. Pitu itself [reached 95% of nginx](research/engine-prototypes.md#one-runtime-for-each-core) in requests per second over plain HTTP/1.1 and 85% in new connections. On 23 December 2026 it was compared [over HTTPS on one small server](research/engine-prototypes.md#https-against-nginx-and-apache): 24% to 42% ahead of nginx over HTTP/1.1 with few connections, about 10% ahead over HTTP/2 for small answers, and behind with 1,000 busy HTTP/2 connections. A [second round](research/engine-prototypes.md#quiet-connections-give-their-memory-back) brought a quiet HTTP/1.1 connection from 27.7 to 10.3 KiB (nginx 14.7) and one over HTTP/2 from 34.3 to 29.6 (nginx 20.3). With 1,000 busy HTTP/2 connections Pitu used 69 MiB then and answered fewer requests than nginx. Since 24 December 2026 it has its [own client for applications](research/engine-prototypes.md#the-second-deciding-run), which needs less memory there.

The first [common run of nginx, Pitu, Apache and Caddy](research/engine-prototypes.md#four-servers-in-one-run) over HTTPS, on 23 December 2026 on one small server, says this about the targets:

| Target | Pitu in the common run | State |
| --- | --- | --- |
| At least 90% of nginx in requests per second | 105% to 144% in seven cases, 87% with 1,000 busy HTTP/2 connections and small answers | Missed in one case |
| At least 130% of Caddy | 224% to 630% | Met there |
| 50 MB with 1,000 connections, and less than Caddy | 15 MiB quiet over HTTP/1.1, 31 quiet over HTTP/2, 65 busy over HTTP/2 with 1 KB answers, 128 with 100 KB, 215 over HTTP/1.1 with 100 KB. Caddy: 68, 75, 174, 239 and 171 | Missed when they are busy. Over HTTP/1.1 with 100 KB also more than Caddy |
| No dropped connection on a reload | Pitu closed no connection in 60 reloads under load. The client reopened connections with nginx, Apache and Caddy | Met there |

At a target of 2,000 requests a second, Apache answered 139,639 requests with reloads and 238,756 without. The target was about 240,000 in each group. The raw file [`reload.jsonl`](../bench/results/2026-12-23-common/reload.jsonl) shows no recorded failures. It does not say how many requests were never sent or how many were still open when the runs ended.

These totals add up `done` for Apache over both protocols, grouped by `reloads`. To estimate the target, multiply the rate in `cell` by the duration of each run (`done` divided by `rps`, rounded to the nearest second) and add the results.

The run had one site and no second machine, so it does not replace the test bed. A minute after a load, Pitu holds 10 to 12 MiB, because it [gives memory back](research/engine-prototypes.md#a-minute-after-large-answers) since that day.

New [reload runs](../bench/README.md#https-on-one-small-server) add and remove the same unused site on every server, while the published runs added sites on Pitu and Caddy and changed only comments on nginx and Apache.

nginx, Caddy, Apache and Traefik have no operation that matches S5 (switch a site to a new release and confirm its health check in one step). For them, S5 uses their usual method: update the upstream and reload. Pitu is expected to lead here, because it is built for it.

## Features

The [server survey](research/existing-servers.md) distinguishes optional modules and paid features. [K] marks prior knowledge that was not re-checked and [U] marks an unconfirmed detail. Pitu's column lists [targets](features.md).

| Feature | nginx | Apache | Caddy | Traefik | Pitu (target) |
| --- | --- | --- | --- | --- | --- |
| Automatic HTTPS (ACME) | Optional ACME module | Optional `mod_md` [K] | Yes | Yes [K] | Yes |
| HTTP/3 | Experimental | Unconfirmed [U] | Yes [K] | Yes [K] | Yes |
| Memory-safe language | No (C) | No (C) | Yes (Go) | Yes (Go) | Yes (Rust, no `unsafe` in Pitu's code) |
| Release switch with a health check | No | No | No | Partly | Yes |
| Per-site metrics without parsing logs | Paid (Plus) | No | Partly | Yes | Yes |
| Configuration validated before reload | `nginx -t` [K] | `configtest` [K] | Yes [K] | Partly | Yes, typed |

Neither hyper nor Pingora has an HTTP/3 server. The scenarios above measure HTTP/1.1 and HTTP/2. Record the separate QUIC implementation used for the HTTP/3 parity check.

S2 measures handshakes with an existing certificate. Test issuance and renewal of short-lived (six-day) certificates separately from handshake throughput.

## Publishing results

The [harness](../bench/README.md#two-machines) in `bench/` prepares two machines, applies each configuration in `bench/servers/` and runs every scenario. The first run on the test bed was on 22 December 2026, with the two engine prototypes in Pitu's place. The [comparison](research/engine-prototypes.md#linux-results) has the table, the limits and the [state of each target](research/engine-prototypes.md#against-the-targets). **The hyper prototype misses two targets: throughput against nginx, and memory with 1,000 busy HTTP/2 connections.** Pitu's own server was measured [on one small server](research/engine-prototypes.md#four-servers-in-one-run), and not yet on this test bed. A run is published only with its raw output, the exact versions of every server and tool, and the machine details.
