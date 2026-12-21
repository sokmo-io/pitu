<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="design/logo/svg/pitu-dark.svg">
    <img src="design/logo/svg/pitu-light.svg" alt="Pitu" height="88">
  </picture>
</p>

<p align="center"><strong>A Rust web server and reverse proxy for Laravel apps, by <a href="https://sokmo.io">Sokmo</a>.</strong></p>

<p align="center">
  <a href="https://crates.io/crates/pitu"><img src="https://img.shields.io/crates/v/pitu.svg?color=028779" alt="crates.io"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-028779.svg" alt="MIT licence"></a>
  <img src="https://img.shields.io/badge/status-research-lightgrey.svg" alt="Status: research">
</p>

<p align="center">
  <a href="#why-pitu">Why Pitu</a> ·
  <a href="#targets">Targets</a> ·
  <a href="#roadmap">Roadmap</a> ·
  <a href="https://github.com/sokmo-io/sokmo/issues/55">Tracking issue</a> ·
  <a href="https://sokmo.io">sokmo.io</a>
</p>

> [!NOTE]
> Pitu is at the research stage and is not usable yet. Sokmo uses Caddy today and keeps it until Pitu meets every target below.

**Pitu** sits in front of every site on a Sokmo server: it terminates HTTPS, routes each request by host to the right app on loopback, and lets the Sokmo panel switch releases without dropping a request. It is built on [Pingora](https://github.com/cloudflare/pingora), the Rust proxy framework from Cloudflare.

The name is Kelantanese for *pintu*, a door: the way every request comes in. Sokmo, also Kelantanese, means *always*.

## Why Pitu

Caddy serves Sokmo well. Pitu exists only if it can do three things Caddy cannot do for Sokmo without plugins or log parsing:

1. **Release switches the panel controls.** Drain the old release, switch, and confirm `/up`, as one operation the panel drives, with no failed requests.
2. **Per-site metrics built in.** Requests, status codes and latency percentiles for each site, read by the panel and by public status pages, without parsing access logs.
3. **One small binary that Sokmo understands.** Configuration written and validated by the Sokmo agent, typed end to end, with errors the panel can show in plain words.

If the research shows Caddy can do these as well, Pitu stops and Sokmo keeps Caddy.

## Targets

Pitu replaces Caddy in Sokmo only when every target is met on the same test server (2 vCPU, 4 GB, Ubuntu 26.04), measured against Caddy with the same sites.

### Parity with how Sokmo uses Caddy

- [ ] Automatic HTTPS: ACME HTTP-01 and TLS-ALPN-01, renewal before expiry, OCSP stapling.
- [ ] HTTP/1.1, HTTP/2 and HTTP/3.
- [ ] Routing by host and alias, the `www` redirect, and a fallback for unknown hosts.
- [ ] Reverse proxy to each site's port on loopback, with the original client address and protocol forwarded.
- [ ] gzip and zstd, request size limits, and timeouts per site.
- [ ] Access logs in the format the Sokmo panel reads today.
- [ ] Configuration reload without dropping open connections.

### Performance and safety

| Target | Goal |
| --- | --- |
| Added latency at the median, proxy versus direct | under 0.5 ms |
| Added latency at p99 under load | under 2 ms |
| Memory with 20 sites and 1,000 open connections | under 50 MB, and below Caddy |
| Configuration reload | under 100 ms, no dropped connections |
| Release switch under 500 requests per second | 0 failed requests |
| Cold start | under 50 ms |
| Unsafe Rust in Pitu's own code | none |
| Fuzzing of request parsing and routing | in CI |

### Beyond Caddy

- [ ] Release switch API for the Sokmo agent: drain, switch, health check, roll back.
- [ ] Per-site metrics endpoint: requests, status codes, p50/p95/p99 latency, bytes, over 1 minute and 1 hour.
- [ ] Per-site rate limits and simple block rules set from the panel.

## Roadmap

| Phase | Goal | Done when |
| --- | --- | --- |
| **0. Research** | Prove the idea | A prototype serves two sites with automatic HTTPS on a test server, survives a release switch under load with no failed requests, and a written comparison with Caddy decides whether to continue. |
| **1. Parity** | Do what Sokmo needs from Caddy | Every parity target above passes in CI and on a test server. |
| **2. Sokmo integration** | Run behind the panel | The Sokmo agent writes and validates Pitu's configuration; a server can switch between Caddy and Pitu and back. |
| **3. Beyond Caddy** | Earn the switch | Release switches, metrics and rate limits are used by the panel; every performance target is met. |
| **4. Default** | Ship it | New Sokmo servers use Pitu; Caddy stays available as an option. |

Progress and decisions are tracked in [sokmo-io/sokmo#55](https://github.com/sokmo-io/sokmo/issues/55).

## Not goals

- A general-purpose replacement for nginx or Caddy outside Sokmo.
- A plugin system or a configuration language for people to write by hand.
- Running app code. Pitu only proxies to each site's own server.
- Windows or macOS as production targets.

## Logo

The logo files and how to use them are in [`design/logo/`](design/logo/). Earlier concepts are kept in `design/logo/archive/`.

## Contributing and security

Pitu follows Sokmo's [contributing guide](https://github.com/sokmo-io/.github/blob/main/CONTRIBUTING.md) and [code of conduct](https://github.com/sokmo-io/.github/blob/main/CODE_OF_CONDUCT.md). Report security problems privately through [Sokmo's security policy](https://github.com/sokmo-io/sokmo/security/policy).

## Licence

MIT. See [LICENSE](LICENSE).
