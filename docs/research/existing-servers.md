# Existing web servers and reverse proxies

Surveyed on 22 December 2026 for [RFC 0001](../rfcs/0001-pitu.md). Each
Sokmo server runs several Laravel sites on loopback ports. The question is
how much work the proxy can do for the agent when a site changes release.

Caddy sets the baseline for automatic HTTPS. HAProxy and Sozu show how an
agent can change a running proxy over a local socket. Pingap comes closest
to the proposed Rust server. None of the twelve combines Laravel's release
checks, maintenance page, Reverb routes and asset rules as site defaults.
The [feature inventory](../features.md) sets out what Pitu should provide.

Unmarked project details come from the sources checked for the survey.
**[K]** marks prior knowledge that the survey did not re-check. **[U]**
marks an unconfirmed claim. Complaints describe reported problems. The
survey did not compare performance under controlled conditions.

## nginx and NGINX Plus

| Aspect | Findings |
| --- | --- |
| Best at | Serving static files and proxying to HTTP or PHP-FPM on small servers. Event-driven workers have a reputation for low memory use. [K] |
| Notable features | HTTP, FastCGI, uwsgi, gRPC and Unix sockets. The open-source edition has passive checks, retries, DNS updates with `resolve` (1.27.3), Early Hints (1.29.0), HTTP/2 to upstreams (1.29.4), session persistence with draining (1.29.6) and `least_time` balancing (1.31.0). Plus adds active checks and an API to change upstreams. Its other features include a key-value store, JWT and OIDC, cache purge and shared state. [K] |
| Configuration and reload | Include site files from `nginx.conf`. Test with `nginx -t` [K]. On `nginx -s reload`, new workers accept connections while old workers drain, which can take hours with WebSockets unless `worker_shutdown_timeout` cuts them off. A control API arrived in 1.31.5 and starts the same kind of reload. `USR2` starts a binary upgrade. [K] |
| TLS and ACME | The Rust module `ngx_http_acme_module` brought ACME to both editions in August 2025. It supports HTTP-01 and, since module version 0.2.0, TLS-ALPN-01. It is a separate module. Certbot was the usual external option. The `ssl_stapling` directive controls OCSP stapling. [K] |
| HTTP/3 | Available through `ngx_http_v3_module` since 1.25. The documentation still calls it experimental, and it needs a build option. Users report low throughput on some high-latency links. Production readiness across workloads remains uncertain [U]. With early data enabled, pass `$ssl_early_data` upstream so the app can guard against replay. [K] |
| Observability | `stub_status` gives basic counters and `log_format` supports JSON. [K] Plus has per-zone and upstream statistics and a dashboard. [K] OpenTelemetry uses a separate module. [K] |
| Security | Request and connection limits, IP rules, basic authentication, body limits, read timeouts and trusted proxy settings. [K] A connector supports ModSecurity v3. F5 also sells App Protect. [K] |
| Licence | BSD-2-Clause for nginx. Plus is commercial. [K] |
| Common complaints | Site changes need a reload. Interactions between `location`, `if` and `try_files` are easy to misread. Active checks require Plus. |

## Caddy

| Aspect | Findings |
| --- | --- |
| Best at | Automatic HTTPS with a short Caddyfile, including on-demand certificates for customer domains. |
| Notable features | `reverse_proxy` offers active and passive checks, retries, balancing, dynamic DNS and Unix sockets. `php_fastcgi` simplifies PHP-FPM routing. [K] The file server can select precompressed Brotli, zstd and gzip files. [K] |
| Configuration and reload | An adapter converts the Caddyfile to JSON. The admin API listens on `localhost:2019` by default. A successful reload replaces the configuration in one step while a failed one leaves the previous revision running. [K] |
| TLS and ACME | Automatic HTTP-01 and TLS-ALPN-01, DNS plugins for wildcards and ZeroSSL fallback after Let's Encrypt. [K] On-demand issuance checks an `ask` endpoint or permission module before issuing at handshake time. Caddy handles OCSP stapling automatically where applicable. [K] |
| HTTP/3 | Enabled by default through quic-go. [K] |
| Observability | Optional Prometheus metrics with per-host labels. HTTP counters reset on reload. The admin API records reload success. JSON logs and OpenTelemetry tracing are available. [K] |
| Security | Basic authentication, body limits, IP matchers and trusted proxies, with a plugin for Cloudflare ranges. [K] Rate limiting and the Coraza web application firewall (WAF) require plugins. [K] The `header` directive can set HSTS. [K] |
| Licence | Apache-2.0. |
| Common complaints | Plugins require a custom build. Users report metrics overhead, memory use with many certificates and awkward Caddyfile edge cases. Some report higher memory use than nginx [K]. There is no built-in response cache or rate limiter. |

## Apache httpd

| Aspect | Findings |
| --- | --- |
| Best at | Shared hosting, compatibility with existing applications and per-directory configuration in `.htaccess`. [K] |
| Notable features | The `mod_proxy` family covers balancing, FastCGI, WebSockets and active health checks. [K] |
| Configuration and reload | Define virtual hosts in `httpd.conf` or included files. Run `apachectl configtest` before `apachectl graceful`. [K] |
| TLS and ACME | Bundled since 2.4.30, `mod_md` handles HTTP-01, TLS-ALPN-01 and DNS-01 via a script. [K] Both `mod_ssl` and `mod_md` support OCSP stapling. [K] |
| HTTP/3 | The survey found module work using ngtcp2 and nghttp3 but could not confirm a release in 2.4 [U]. HTTP/2 uses `mod_http2` with a compatible processing module such as event. |
| Observability | `mod_status` and configurable access logs. [K] |
| Security | ModSecurity, `mod_evasive`, request read timeouts and client address handling through `mod_remoteip`. [K] |
| Licence | Apache-2.0. |
| Common complaints | Per-directory lookups add I/O. The event model reduces the cost per connection compared with prefork. [K] Memory under load, older mod_php deployments and slower static file delivery than nginx are recurring concerns. [K] |

## Traefik Proxy v3

| Aspect | Findings |
| --- | --- |
| Best at | Discovering services through Docker labels or Kubernetes and obtaining certificates for them. [K] |
| Notable features | Active health checks, weighted services, traffic mirroring, sticky sessions, retries and circuit breakers. [K] |
| Configuration and reload | Static settings choose entry points and providers. Files, Docker, Kubernetes resources or Consul supply live routes. The file provider watches for changes. [K] |
| TLS and ACME | Built-in HTTP-01, TLS-ALPN-01 and DNS-01 through lego, including wildcard certificates. [K] |
| HTTP/3 | Generally available in v3. [K] |
| Observability | Dashboard, JSON access logs, Prometheus, Datadog, StatsD, InfluxDB and OpenTelemetry metrics and traces. [K] |
| Security | Token-bucket rate limits, IP allowlists, basic and delegated authentication, headers and body limits. Proxy runs Coraza as a WebAssembly plugin. Native Coraza middleware requires Hub. |
| Licence | MIT for Proxy. Hub is commercial. [K] |
| Common complaints | Labels and custom resources take time to learn. Route priority and migration from v2 can be hard to diagnose. [K] |

## HAProxy

| Aspect | Findings |
| --- | --- |
| Best at | TCP and HTTP load balancing, tracking clients in stick tables and diagnosing slow requests. [K] |
| Notable features | Active and passive checks, selective retries, redispatch, slow start, several balancing algorithms and FastCGI since 2.1. [K] |
| Configuration and reload | Workers inherit listening sockets on reload. The Runtime API changes weights, maps, access rules and certificates over a socket. The Data Plane API provides REST access to configuration. [K] |
| TLS and ACME | Version 3.2 introduced experimental ACME with a placeholder certificate. HTTP-01 support [K] and DNS-01 availability in later versions [U] need checking by release. External clients can update certificates through the Runtime API. |
| HTTP/3 | QUIC support dates from 2.6, with improvements in 3.x. [K] |
| Observability | Prometheus exporter, statistics page and detailed logs with timings and termination state. |
| Security | Stick tables for abuse detection, access rules, request timeouts and the PROXY protocol. ModSecurity can run through SPOE. Enterprise offers a commercial WAF. [K] |
| Licence | GPLv2 with LGPL headers. Enterprise is commercial. [K] |
| Common complaints | Dense configuration, limited static file serving and the experimental status of ACME in 3.2. [K] |

## Envoy

| Aspect | Findings |
| --- | --- |
| Best at | Service meshes and edge deployments that need dynamic configuration and detailed telemetry. [K] |
| Notable features | The xDS APIs let a control service update listeners, routes, clusters and endpoints independently. [K] |
| Configuration and reload | Start with YAML or JSON, then apply xDS updates. A hot restart passes listeners to a new process. [K] |
| TLS and ACME | External tooling such as cert-manager handles issuance. The Secret Discovery Service can supply certificates. [K] |
| HTTP/3 | Available for client connections [K]. The maturity of upstream HTTP/3 remains unclear [U]. |
| Observability | Detailed counters, a Prometheus endpoint, OpenTelemetry and Zipkin tracing and an access log service. [K] |
| Security | Local and global rate limits, role-based access, delegated authorisation, JWT verification and Coraza through WebAssembly. [K] |
| Licence | Apache-2.0. [K] |
| Common complaints | Running a control service adds work on a single server. Memory use grows with the number of statistics. [K] |

## OpenLiteSpeed and LiteSpeed Enterprise

| Aspect | Findings |
| --- | --- |
| Best at | PHP hosting through LSAPI, particularly WordPress sites using LSCache. |
| Notable features | Full-page caching and integration with hosting panels. Enterprise also reads Apache configuration. |
| Configuration and reload | OpenLiteSpeed uses WebAdmin or files and a graceful restart. It reads rewrite rules from `.htaccess` on restart and ignores other Apache directives. Enterprise reads changes live. |
| TLS and ACME | CyberPanel or an external client such as acme.sh manages certificates. [K] |
| HTTP/3 | Available in both editions. |
| Observability | Live statistics and a Prometheus exporter. |
| Security | Connection and bandwidth limits, reCAPTCHA and ModSecurity v3. Enterprise uses its own ModSecurity engine. |
| Licence | GPLv3 for OpenLiteSpeed [K]. Enterprise is commercial with worker limits per licence. |
| Common complaints | Differences in `.htaccess` handling, automating a graphical interface and a smaller community outside WordPress. [K] |

## FrankenPHP and Laravel Octane

| Aspect | Findings |
| --- | --- |
| Best at | Running PHP applications in long-lived workers. FrankenPHP is a Go module for Caddy [K]. Laravel Octane supports it alongside Swoole and RoadRunner. [K] |
| Notable features | Worker mode boots the application once. It can restart workers after a request count or repeated failures. Other features include 103 Early Hints [K], Mercure [K] and binaries that embed the application [K]. |
| Configuration and reload | Caddy's admin API manages server configuration [K]. Octane starts the app with `octane:start --server=frankenphp` [K]. Worker recycling is a separate operation. |
| TLS and ACME | Inherits Caddy's automatic HTTPS [K]. |
| HTTP/3 | Inherits Caddy's HTTP/3 support [K]. |
| Observability | Caddy's access logs and metrics cover HTTP traffic [K]. |
| Security | Workers share process state across requests. The application must clear any request-specific state before the next request. |
| Licence | MIT. [K] |
| Common complaints | The worker guide warns that error state, tokeniser state and random number seeds can carry over between requests. |

## Pingora

| Aspect | Findings |
| --- | --- |
| Best at | Building a proxy in Rust. Cloudflare uses the framework to serve production traffic. |
| Notable features | End-to-end HTTP/1 and HTTP/2, gRPC, WebSockets, pooled connections, balancing, failover and request filters. TinyUFO provides an in-memory cache. The proxy cache API is experimental. |
| Configuration and reload | The application defines its own configuration and filters in Rust. Graceful upgrades pass listening sockets between processes. |
| TLS and ACME | Supports OpenSSL, BoringSSL, s2n and rustls. The application must arrange certificate issuance. |
| HTTP/3 | No server support yet. Issue 905 points to issue 95. The quiche work in pull request 524 concerns a client. |
| Observability | Integrations with Prometheus, Sentry and OpenTelemetry. |
| Security | `pingora-limits` estimates rates. Applications enforce their own policies in filters. |
| Licence | Apache-2.0. |
| Common complaints | Adopters must supply a configuration format, ACME and HTTP/3. Graceful upgrades favour Linux [K]. |

## River

| Aspect | Findings |
| --- | --- |
| Best at | Showing how to build a configurable Rust reverse proxy on Pingora. Prossimo has paused development. |
| Notable features | Version 0.5.0 (30 August 2024) supports load balancing, rate limits and static files. WebAssembly scripting was planned. |
| Configuration and reload | KDL files and graceful reloads. Issue 25 requested live configuration changes within the running process. |
| TLS and ACME | The survey could not confirm support for automatic certificate issuance [U]. |
| HTTP/3 | No HTTP/3 support in the surveyed release. |
| Observability | The survey did not establish which metrics River exposes [U]. |
| Security | CIDR blocks and rate limits. |
| Licence | Apache-2.0. The README also discusses dual licensing for contributions. |
| Common complaints | The project warns that interfaces may change. The pause leaves open requests for live configuration updates. |

## Pingap

| Aspect | Findings |
| --- | --- |
| Best at | Running a configurable gateway on Pingora. It is the closest existing product to Pitu. |
| Notable features | Over 30 plugins, route simulation, imports from nginx and Caddy, gRPC-Web, TCP and UDP proxying and SNI passthrough. |
| Configuration and reload | TOML or a web interface with validation, revision history and restore. `--autoreload` updates upstreams, routes, plugins and certificates in place. For listener changes, `--autorestart` hands over sockets and keeps the old process serving if startup fails. |
| TLS and ACME | Let's Encrypt HTTP-01 and DNS-01, including wildcards. |
| HTTP/3 | The protocol list covers HTTP/1.1 and HTTP/2. HTTP/3 remains unconfirmed [U]. |
| Observability | A 15-minute traffic chart works without Prometheus. Other options include structured logs, JA4 fingerprints, Prometheus, OpenTelemetry, Sentry and Pyroscope. |
| Security | Read-only admin accounts and API tokens. Per-route plugins cover JWT, IP and user-agent restrictions, rate limits, CORS and header changes. |
| Licence | Apache-2.0 [U]. |
| Common complaints | The survey recorded no recurring complaint. Listener changes still require a process restart. |

## Sozu

| Aspect | Findings |
| --- | --- |
| Best at | Reconfiguring a running Rust proxy. Clever Cloud uses it in front of applications. |
| Notable features | The CLI changes front ends, back ends and certificates independently. Workers can upgrade without downtime. |
| Configuration and reload | The `sozu` CLI sends commands over a Unix socket. Routine changes need no reload. |
| TLS and ACME | rustls with aws-lc-rs or ring. An external tool handles ACME [K]. |
| HTTP/3 | No HTTP/3 [K]. HTTP/2 support [U] and plans for UDP load balancing in 2.1.0 [U] need checking separately. |
| Observability | The CLI reports metrics over the control socket. |
| Security | Local control socket and releases signed with cosign. |
| Licence | AGPL-3.0. The project's licence notes distinguish a separate control service from changes to Sozu itself. Pitu should study the interface and keep its own implementation. |
| Common complaints | The survey recorded no recurring complaint. External certificate management [K] would add work for Sokmo. |

## What Pitu takes from each

| Server | Decision for Pitu |
| --- | --- |
| nginx | Measure memory and throughput against nginx. Keep route precedence explicit and test the configuration before a reload. |
| Caddy | Automate HTTPS for every configured name. Keep the last valid revision serving after a failed reload. |
| Apache | Keep file lookups inside the site's public directory and put rules in the agent's configuration. |
| Traefik | Apply routing changes while serving traffic and offer per-site rate limits. |
| HAProxy | Give the agent a local socket and report why a request or a health check failed. |
| Envoy | Separate upstream health from request statistics. Bound the number of metric series on a small server. |
| OpenLiteSpeed | Set cache rules for fingerprinted assets separately from application responses. |
| FrankenPHP | Try PHP through Octane on a loopback port before adding a FastCGI client. |
| Pingora | Benchmark connection reuse and socket handover. Account for a separate HTTP/3 implementation. |
| River | Study its design and reload boundaries. The paused project is unsuitable as a dependency. |
| Pingap | Study validation, revision restore, route simulation and local charts before designing the panel integration. |
| Sozu | Use the control protocol as a design reference. Keep the agent responsible for starting and stopping releases. |

Let's Encrypt ended OCSP in August 2025. Pitu must renew short-lived
certificates with a six-day lifetime. Test renewal failures early enough
for the panel to warn the operator before a site loses HTTPS.

Pitu uses the MIT licence. Study the designs of Sozu (AGPL-3.0), HAProxy
(GPLv2 [K]) and OpenLiteSpeed (GPLv3 [K]) without copying their code.
Check the licences of Pingap [U] and the Rust nginx ACME module [U]
before considering reuse. The nginx core licence [K] does not establish
the module's terms.

## Open questions

- How does nginx HTTP/3 behave on high-latency links? [U]
- Has Apache shipped HTTP/3 in a stable 2.4 release? [U]
- Which HAProxy 3.x releases support each ACME challenge, particularly DNS-01? [U]
- Which licence covers Pingap, and does it serve HTTP/3? [U]
- What HTTP/2 support and UDP changes are available in Sozu 2.x? [U]
- How mature is Envoy's upstream HTTP/3 support? [U]
- Do Laravel for Rust and Laravel for Go 0.4 expose `/up` and share PHP's maintenance conventions? [U]
- Do the reported memory and throughput differences [K] hold for Sokmo's workload? The [benchmark plan](../benchmarks.md) describes how to check.

## Sources

- **nginx** — [changelog up to 1.31.11](https://nginx.org/en/CHANGES), [reload and control](https://nginx.org/en/docs/control.html), [HTTP/3 module](https://nginx.org/en/docs/http/ngx_http_v3_module.html), [active checks](https://nginx.org/en/docs/http/ngx_http_upstream_hc_module.html), [ACME announcement](https://blog.nginx.org/blog/native-support-for-acme-protocol), [module directives](https://nginx.org/en/docs/http/ngx_http_acme_module.html), [module source](https://github.com/nginx/nginx-acme), [F5 setup guide](https://docs.f5.com/nginx/admin-guide/dynamic-modules/acme/), [upstream module](https://nginx.org/en/docs/http/ngx_http_upstream_module.html), [DNS updates in 1.27.3](https://www.getpagespeed.com/server-setup/nginx/nginx-upstream-resolve), [Gateway Fabric health checks](https://docs.nginx.com/nginx-gateway-fabric/how-to/control-plane-configuration/), [QUIC throughput report](https://community.nginx.org/t/http-3-quic-very-poor-throughput-with-high-latency-high-bandwidth-connections/245).
- **Caddy** — [Automatic HTTPS](https://caddyserver.com/docs/automatic-https), [on-demand permissions](https://caddyserver.com/docs/json/apps/tls/automation/on_demand/permission), [metrics](https://caddyserver.com/docs/metrics), [issue 4885](https://github.com/caddyserver/caddy/issues/4885), [issue 3784](https://github.com/caddyserver/caddy/issues/3784), [issue 6531](https://github.com/caddyserver/caddy/issues/6531).
- **Apache** — [HTTP/2](https://httpd.apache.org/docs/trunk/mod/mod_http2.html), [Managed Domains](https://github.com/icing/mod_md), [HTTP/3 issue 951](https://github.com/apache/httpd/issues/951), [issue 948](https://github.com/apache/httpd/issues/948).
- **Traefik** — [Rate limiting](https://doc.traefik.io/traefik/middlewares/http/ratelimit/), [Hub WAF](https://doc.traefik.io/traefik/reference/routing-configuration/http/middlewares/waf/), [Coraza plugin](https://traefik.io/blog/traefik-3-deep-dive-into-wasm-support-with-coraza-waf-plugin).
- **HAProxy** — [3.2 release](https://www.haproxy.com/blog/announcing-haproxy-3-2), [ACME](https://www.haproxy.com/documentation/haproxy-configuration-tutorials/security/ssl-tls/acme/), [Prometheus](https://www.haproxy.com/documentation/haproxy-configuration-tutorials/alerts-and-monitoring/prometheus/), [statistics](https://www.haproxy.com/documentation/haproxy-configuration-tutorials/alerts-and-monitoring/statistics/).
- **LiteSpeed** — [Editions](https://www.litespeedtech.com/products/litespeed-web-server/editions), [Enterprise differences](https://openlitespeed.org/upgrade-to-litespeed-enterprise/), [OpenLiteSpeed](https://openlitespeed.org/), [licences](https://docs.litespeedtech.com/licenses/).
- **FrankenPHP** — [Project](https://frankenphp.dev/), [worker mode](https://frankenphp.dev/docs/worker/).
- **Laravel** — [Reverb configuration](https://laravel.com/docs/10.x/reverb), [Reverb](https://reverb.laravel.com/).
- **Pingora** — [Repository](https://github.com/cloudflare/pingora), [Cloudflare overview](https://blog.cloudflare.com/pingora-open-source/), [HTTP/3 issue 95](https://github.com/cloudflare/pingora/issues/95), [issue 905](https://github.com/cloudflare/pingora/issues/905), [quiche client work](https://github.com/cloudflare/pingora/pull/524).
- **River** — [Repository](https://github.com/memorysafety/river), [0.5.0 release](https://github.com/memorysafety/river/blob/main/docs/release-notes/2024-08-30-v0.5.0.md), [design](https://github.com/memorysafety/river/blob/main/docs/what-is-it.md), [project status](https://www.memorysafety.org/initiative/reverse-proxy/), [reload request](https://github.com/memorysafety/river/issues/25).
- **Pingap** — [Project](https://pingap.io/), [repository](https://github.com/vicanso/pingap), [modules](https://pingap.io/guide/modules), [plugins](https://pingap.io/plugins/), [proxy](https://pingap.io/crates/proxy).
- **Sozu** — [Repository](https://github.com/sozu-proxy/sozu), [licence](https://github.com/sozu-proxy/sozu/blob/main/LICENSE), [project notes](https://www.sozu.io/about/), [CLI](https://github.com/sozu-proxy/sozu/blob/main/doc/configure_cli.md).
- **Certificates** — [Let's Encrypt OCSP shutdown](https://community.letsencrypt.org/t/let-s-encrypt-to-end-support-for-online-certificate-status-protocol-ocsp/230401/7), [six-day certificates](https://community.letsencrypt.org/t/lets-encrypt-blog-we-issued-our-first-six-day-cert/233972), [revocation overview](https://axelspire.com/vault/operations/certificate-revocation-crl-ocsp/).
