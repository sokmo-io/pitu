# Pitu by Sokmo

**Pitu** is a Rust web server and reverse proxy for [Sokmo](https://sokmo.io) sites, built on [Pingora](https://github.com/cloudflare/pingora). The name is Kelantanese for *pintu*, a door: the way every request comes in.

> [!NOTE]
> Pitu is at the research stage and not usable yet. Sokmo uses Caddy today, and keeps it until Pitu is proven better.

## Goals

- Automatic HTTPS, HTTP/2 and HTTP/3, per-site routing by host and alias.
- Reverse proxy to each site on loopback, with health-aware retries and reloads that drop no connections.
- Zero-downtime release switches driven by the Sokmo panel.
- Built-in per-site metrics (requests, latency percentiles, status codes) for the panel and status pages.

Progress, scope and the comparison with Caddy: [sokmo-io/sokmo#55](https://github.com/sokmo-io/sokmo/issues/55).

## Licence

MIT. See [LICENSE](LICENSE).
