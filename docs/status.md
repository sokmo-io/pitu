# Status and targets

What Pitu does today, what it has to do before Sokmo recommends it, and how that compares with other servers. The order of the work is in the [roadmap](roadmap.md).

## Status

**Early development, not for production.** This works today:

- A server for HTTP/1.1 and HTTP/2 that sends each request to the right site and streams in both directions.
- HTTPS with automatic certificates over ACME HTTP-01, or with your own from disk. Both are replaced while connections stay open.
- Request checks that refuse malformed or ambiguous requests, tested with hostile input and fuzzing in CI.
- A configuration check that names the line and column, and a reload that keeps connections open.
- [A check of the server](configuration.md#checking-the-server) before the first start, and [a preview of a reload](configuration.md#previewing-a-reload).
- WebSockets and event streams.
- [Gzip and zstd](configuration.md#gzip-and-zstd) for files, PHP and application answers, on by default. The published server comparisons ran with compression off.
- [Response headers](configuration.md#response-headers) for applications, PHP and public files, including HSTS over HTTPS and one year of caching for hashed assets.
- [Paths](configuration.md#path-rules) with a port and limits of their own, and paths that no visitor can open.
- [Sensitive paths](configuration.md#sensitive-paths) such as `/.env` and `/storage/logs` get 404 by default on every site.
- [Access rules](configuration.md#access-rules) by client address for sites and paths, with exact public paths for health checks.
- [Rate limits](configuration.md#rate-limits) by client address for sites and paths, answered with 429 and `Retry-After`.
- [Maintenance pages](configuration.md#maintenance-mode) with 503 and `Retry-After`, even when the application is stopped.
- Quiet connections that give their memory back.
- Limits on size, time and connections, and requests that wait while an application restarts.
- Trusted proxies for each site, such as a CDN, and limits for one visitor.
- Files from the public folder and uploads, sent without the application. Pitu can send [precompressed public files](configuration.md#precompressed-files). Build files of earlier releases still need work.
- PHP sites through PHP-FPM, [built in](guides/php.md). A slow upload holds no process, however large it is. With `processes`, visitors take turns when every process is busy, and `/up` goes first.

Release switches, the rest of PHP-FPM and certificates over port 443 come next. HTTP/3 follows in phase 2 ([#24](https://github.com/sokmo-io/pitu/issues/24)). The [roadmap](roadmap.md) links each step to its issue. Sokmo will offer Pitu beside Caddy and nginx once it meets the targets below.

Version [0.0.1 on crates.io](https://crates.io/crates/pitu) only reserves the name.

## Targets

Sokmo lets you choose between nginx and Caddy today. Pitu will be the third choice ([sokmo#52](https://github.com/sokmo-io/sokmo/issues/52)). Sokmo recommends Pitu only when every target below is met.

### Parity with how Sokmo uses Caddy

- [ ] Automatic HTTPS with ACME HTTP-01 and TLS-ALPN-01, including issuance and renewal of short-lived (six-day) certificates.
- [ ] HTTP/1.1, HTTP/2 and HTTP/3.
- [ ] Passthrough for WebSockets and server-sent events (SSE), with no buffering of the event stream.
- [ ] Routing by host and alias, the `www` redirect, and a fallback for unknown hosts.
- [ ] Reverse proxy to each site's port on loopback, with the original client address and protocol forwarded.
- [ ] PHP sites through PHP-FPM, with a PHP version for each site.
- [ ] Trusted proxies per site, including Cloudflare ranges, with untrusted forwarding headers replaced.
- [ ] gzip and zstd, request size limits, and timeouts per site.
- [ ] Access logs that the Sokmo panel can read.
- [ ] Configuration reload without dropping open connections.

### Performance against nginx and Caddy

To be measured on one server (2 vCPU, 4 GB, Ubuntu 26.04) with load from a second machine and equivalent configurations. The scenarios, tools and method are in [Benchmarks](benchmarks.md). These are targets. The [README](../README.md#performance) has the results so far.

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

The [survey](research/existing-servers.md) marks prior knowledge with [K] and unconfirmed details with [U].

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
