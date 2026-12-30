# Pitu feature inventory

## Laravel-native

None of the twelve [servers surveyed](research/existing-servers.md) offers
these Laravel defaults together. Pitu will provide them per site.

- Serve a maintenance page even when the app is down. A secret URL sets a bypass cookie.
- Enable Reverb WebSockets with one switch for `/app` and `/apps`.
- Protect `/horizon`, `/telescope` and `/pulse` with an IP allowlist or basic authentication.
- Send immutable cache headers for fingerprinted Vite files under `/build/assets/` and leave the manifest out of that policy.
- Check `/up` before sending traffic to a release and again before retiring the old one.
- Trust known proxies, with Cloudflare ranges that the agent keeps current in the configuration.
- Block probes for `.env`, `.git` and other common scanner targets before they reach Laravel.

## Priorities and phases

These are proposed features. The [roadmap](roadmap.md) links each to its issue. The [current status](status.md#status)
and [phases](roadmap.md) describe what runs today and how
Sokmo will decide when to switch.

- **Must** features land by phase 1 (parity). Phase 0 covers the first routing and validation work and tests HTTPS and release switches on two sites. HTTP/3 is the one that comes in phase 2, still before Sokmo recommends Pitu.
- **Should** features land in phase 2 (agent integration) or phase 3 (panel features and performance).
- **Could** features are options for phase 4. None is a condition for Pitu 1.0.

The tables give the phase for the complete feature, even when a prototype
comes earlier. As in the survey, **[K]** marks prior knowledge that was
not re-checked and **[U]** marks unconfirmed details.

## TLS and certificates

Let's Encrypt ended OCSP in August 2025. Pitu must handle
[six-day certificates](research/existing-servers.md#sources) without
assuming a fixed renewal date.

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| ACME HTTP-01 | Answer `/.well-known/acme-challenge/` for configured names before redirects or authentication, and only for a token that Pitu waits for. | Must | 1 | Caddy automates this. nginx offers a separate ACME module and HAProxy 3.2 introduced experimental support. |
| ACME TLS-ALPN-01 | Prove control of a name on port 443 when port 80 is unavailable. | Must | 1 | Caddy, Traefik and Apache's `mod_md` support it [K], and so does the nginx module. |
| Certificate storage | Keep keys in `/var/lib/pitu/certs`, and those that Pitu gets itself in `/var/lib/pitu/acme`, with mode `0600` and outside site directories. Refuse a key that other users can read. | Must | 1 | Caddy manages local certificate storage. |
| Short-lived certificates | Renew six-day certificates using ACME Renewal Information (ARI) where available. Otherwise renew with a third of the lifetime left and stagger retries. | Must | 1 | Caddy manages renewal automatically. |
| TLS defaults | Negotiate TLS 1.2 or 1.3. Prefer X25519, and offer the hybrid X25519MLKEM768 to clients without it. Share session tickets between cores. | Must | 1 | Pingora offers several TLS back ends, including rustls. |
| ACME DNS-01 | Issue wildcard certificates through Cloudflare DNS first, then add a provider hook. | Should | 2 | Pingap supports DNS-01. Caddy uses plugins. HAProxy support is unconfirmed [U]. |
| Uploaded certificates | Accept a matching certificate and key from the panel for a site. | Should | 2 | HAProxy updates certificates through its Runtime API [K]. |
| HSTS | Send [HSTS](configuration.md#response-headers) over HTTPS when absent. Use one year by default and send `max-age=0` to clear it. | Must | 1 | Traefik sets HSTS through header middleware. |
| Issuer fallback | Try a second configured issuer if Let's Encrypt fails, with external account binding where required. | Should | 3 | Caddy can fall back to ZeroSSL [K]. |
| On-demand TLS | Issue at handshake time only with agent approval and rate limits. Leave off by default. | Could | 4 | Caddy checks an `ask` endpoint or permission module. |
| Mutual TLS | Require a trusted client certificate for selected services. | Could | 4 | nginx, HAProxy and Envoy can verify client certificates. |

## Protocols

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| HTTP/1.1 | Accept persistent connections and reuse loopback connections. Works today with hyper, and for tests with Pitu's [own engine](configuration.md#the-engine-for-visitors). | Must | 1 | Both Caddy and Pingora support persistent HTTP/1.1 connections. |
| HTTP/2 | Negotiate HTTP/2 with clients by default through ALPN, with the same request checks and limits as HTTP/1.1. Works today with hyper, and for tests with Pitu's [own engine](configuration.md#the-engine-for-visitors). | Must | 1 | Pingora handles HTTP/2 on both sides of the proxy. |
| HTTP/3 over QUIC | Serve on UDP port 443 and advertise `Alt-Svc` only when that port is reachable. | Must | 2 | Caddy enables it by default [K]. Pingora has no HTTP/3 yet. River is paused. Pingap support is unclear [U]. |
| WebSocket passthrough | Handle upgrades automatically and allow long idle periods on WebSocket routes. | Must | 1 | nginx needs explicit `Upgrade` and `Connection` headers. |
| Server-sent events (SSE) | Stream events as they arrive. Honour `text/event-stream` and `X-Accel-Buffering: no`. | Must | 1 | nginx streams when proxy buffering is disabled. |
| [Inbound PROXY protocol](rfcs/0014-connections.md#from-a-load-balancer) | Accept v1 and v2 only from allowlisted load balancers on a configured listener. | Should | 2 | HAProxy, nginx and Traefik accept it, as do Caddy [K] and Sozu [K]. |
| HTTP/2 upstreams | Offer cleartext HTTP/2 (h2c) for applications that request it. | Could | 4 | Pingora supports HTTP/2 upstreams, and nginx does since 1.29.4. |
| gRPC | Forward calls over HTTP/2 to an h2c upstream. | Could | 4 | Pingora proxies gRPC. Pingap lists gRPC-Web. |
| Outbound PROXY protocol | Send connection details to an upstream that explicitly expects them. | Could | 4 | HAProxy and Traefik can send the header. |
| TLS early data (0-RTT) | Leave off by default. Restrict opt-in to safe methods and pass `Early-Data: 1` so the app can refuse a replay. | Could | 4 | nginx exposes `ssl_early_data`. Caddy also supports early data [K]. |

## Routing

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| Host names | Look up exact names without regard to case, a final dot or a valid port. | Must | 0 | nginx selects a virtual server by name. |
| Aliases | Route extra names to the same site and include them in certificate issuance. | Must | 1 | Apache groups names with `ServerAlias`. |
| Canonical host | Redirect between `www` and the apex with a 301 or 308, preserving the path and query. | Must | 1 | nginx needs an explicit redirect rule. |
| HTTPS redirect | Redirect HTTP once a certificate is ready. Keep HTTP-01 reachable. | Must | 1 | Caddy redirects automatically. |
| Path routing | Choose the longest matching path prefix on a segment boundary for Reverb, assets or the app. | Must | 1 | Traefik uses router priorities. |
| Unknown hosts | Reject unmatched names without exposing another site's content or requesting a certificate. | Must | 1 | nginx allows a default virtual server. |
| Wildcard hosts | Match `*.example.com` after exact names. Require a matching certificate from DNS-01 or an upload. | Should | 2 | nginx supports wildcard server names. |
| Custom redirects | Match exact paths, prefixes or regular expressions in order and return 301, 302, 307 or 308. | Should | 2 | Caddy and nginx offer configurable redirects. |
| Path rewrites | Strip or replace a prefix before forwarding. | Could | 4 | Apache and nginx also support regular expressions. |

## Upstreams and releases

The [release sequence](architecture.md#switching-releases) specifies
when the agent may stop a process. Phase 1 provides the switch API. The
agent uses it in phase 2 and the panel exposes it to operators in phase 3.

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| Loopback TCP | Select the site's port on `127.0.0.1` and pool keep-alive connections by upstream. | Must | 1 | Pingora pools upstream connections. |
| Forwarded headers | Replace untrusted values. Set `Forwarded` and `X-Forwarded-For`, `-Proto`, `-Host` and `-Port` from validated details. | Must | 1 | Caddy sets forwarding headers in `reverse_proxy`. |
| Passive health checks | After repeated failures or timeouts, mark the upstream unavailable and serve a 502 or 503 page. | Must | 1 | nginx uses `max_fails` and `fail_timeout`. |
| Timeouts | Set connect, read, write and idle limits per route. Start with 5 s to connect, 5 min for the response to start and 1 h idle for streams and WebSockets. | Must | 1 | HAProxy separates connection and request timeouts [K]. |
| Waiting for a restart | Hold new requests for up to 10 s while the application restarts, then answer 502. At most 1,000 per site wait at once. | Must | 1 | Caddy holds requests with `lb_try_duration`. |
| Release switch and rollback | Check the candidate, switch new requests in one step, verify and roll back on failure. Report outstanding requests until the old release drains. | Must | 1 | nginx reloads upstreams. Plus offers live updates. Neither operation confirms an application release. |
| [Unix sockets](rfcs/0014-connections.md#an-http-application-on-a-unix-socket) | Let the agent select a local socket with file permissions instead of a TCP port. | Should | 2 | nginx, Caddy and Pingora support Unix sockets. |
| Active health checks | Probe the configured health route every 5–10 s and report changes to the panel. | Should | 2 | Caddy provides active checks [K]. nginx requires Plus. |
| Retries | Retry only idempotent requests on connection failure. Never replay a write across a switch. | Should | 3 | nginx uses `proxy_next_upstream` and HAProxy has `retry-on` [K]. |
| Request buffering | Stream uploads by default. Allow bounded buffering on routes with slow uploads. | Should | 3 | nginx buffers by default. Traefik offers middleware. |
| Response buffering | Stream by default. Enable bounded buffering on selected cacheable routes. | Should | 3 | nginx exposes `proxy_buffering`. |
| FastCGI | Talk to PHP-FPM directly, with a client of our own and no plugin. | Must | 1 | Caddy offers `php_fastcgi`. Traefik, Envoy, Pingora and Pingap lack a built-in equivalent [K]. |
| Circuit breaker | Pause requests after repeated failures and send a trial request before reopening. | Could | 4 | Envoy and Traefik have circuit breakers. |
| Weighted releases | Send a chosen share of new traffic to a candidate. | Could | 4 | Traefik uses weighted services [K]. |
| Copied requests | Send copies of real `GET` requests to a new release before the switch and compare the answers. Off by default. | Should | 3 | nginx has `mirror`, without a comparison. |
| Several applications | Share the visitors of a site between applications on one or more servers, with draining and a slow start. | Could | 4 | nginx has several methods, `least_time` among them since 1.31.0. Slow start is part of its paid edition. |
| Sticky sessions | Keep a client on one instance when a site has several. | Could | 4 | HAProxy uses stick tables [K]. nginx has `sticky` since 1.29.6. |

## Static files and caching

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| Compression | [Gzip and zstd](configuration.md#gzip-and-zstd) for selected types from 512 bytes or with unknown length. Skip event streams, encoded answers, ranges and `no-transform`. | Must | 1 | Caddy's `encode` supports zstd and gzip [K]. |
| Immutable assets | Send `Cache-Control: public, max-age=31536000, immutable` when absent for hashed files under the configured prefixes: on 200, 206 and 304 answers for files that Pitu serves, and on 200 and 206 answers of an application that are not HTML. | Must | 1 | Other servers need an explicit header rule. |
| Files of earlier releases | Look up a hashed build file that the current release no longer has in the earlier releases on the server, so a page that was open during a deploy keeps working. | Should | 2 | Other servers answer 404 unless the files are copied along. |
| Conditional and range requests | Honour `ETag`, `Last-Modified` and byte ranges for assets, including resumable downloads. | Must | 1 | nginx and Apache handle these for static files. |
| Public directory | Optionally serve existing files from `public/` and the configured `storage` link. Proxy misses to the app. | Must | 1 | Caddy has `file_server` [K]. Pingap has a static file plugin. |
| Precompressed files | Send a [smaller, current `.zst`, `.br` or `.gz` file](configuration.md#precompressed-files) beside an eligible public file when the client accepts it. | Should | 1 | Caddy selects precompressed variants [K]. nginx has `gzip_static`. |
| Cached public responses | Keep explicitly public responses in memory, off by default. One request fills an entry while the others wait. Never store an answer that sets a cookie or belongs to a signed-in visitor. | Should | 3 | nginx has `proxy_cache` and LiteSpeed has LSCache. Pingora's cache API is experimental. |
| Stale responses | Honour `stale-while-revalidate` and `stale-if-error` within the allowed window. | Should | 3 | nginx can update in the background. Envoy also supports stale responses [K]. |
| Clearing by tag | Let the application clear entries by tag over the local socket. Tags of one site never touch another. | Should | 3 | The purge API of nginx is part of its paid edition. |
| 103 Early Hints | Forward upstream hints and optionally generate preload hints for Vite assets. | Could | 4 | FrankenPHP and Caddy support hints [K], and nginx does since 1.29.0. LiteSpeed needs checking [U]. |

## Security

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| Security headers | Supply `nosniff`, `strict-origin-when-cross-origin` and `SAMEORIGIN` where absent. Remove `Server`. | Must | 1 | Traefik has headers middleware. |
| Rate limits | Limit requests per site and IP and allow short bursts. Offer stricter rules for `/login`, `/register`, `/password/*` and `/api`. Return 429 with `Retry-After`. | Must | 1 | nginx has `limit_req` [K]. Caddy needs a plugin [K]. |
| IP rules | Allow or deny CIDR ranges per site or path. | Must | 1 | Traefik provides `ipAllowList`. |
| Staging authentication | Protect a site with basic authentication and Argon2 or bcrypt hashes. Exempt ACME challenges and the health probe. | Must | 1 | Caddy, nginx and Apache support basic authentication. |
| Sensitive paths | Block `.env`, `.git`, `storage/logs`, `composer.json`, `composer.lock` and `.DS_Store`. Deny PHP files on Rust and Go sites. | Must | 1 | Other servers need site rules for Laravel's sensitive files. |
| Request size | Limit body, header and URI sizes per site. Start with a 64 MB body limit and align PHP upload limits where applicable. | Must | 1 | nginx uses `client_max_body_size` [K]. |
| Rate limits that only count | Log and count whom a new limit would refuse, and refuse nobody. | Should | 1 | nginx has `limit_req_dry_run`. |
| Blocks for a time | Block an address or network until a given time, changed over the local socket and kept after a restart. | Should | 3 | nginx changes such a list while it runs only in its paid edition. |
| Slow requests | Allow 10 s for headers, enforce a minimum body rate and expire idle keep-alive connections. | Must | 1 | Apache has `mod_reqtimeout` and HAProxy has `timeout http-request` [K]. |
| Trusted proxies | Trust forwarded details only from configured peers. Use the Cloudflare ranges refreshed by the agent and accept `CF-Connecting-IP` only from those addresses when enabled. | Must | 1 | Caddy has `trusted_proxies` and a Cloudflare plugin [K]. |
| [Site connection limits](rfcs/0014-connections.md#one-visitor-on-one-site) | Allow a site to set a tighter concurrent connection limit per IP within the server cap. | Should | 2 | nginx has `limit_conn` [K]. |
| Origin firewall | Let the agent restrict ports 80 and 443 to Cloudflare ranges on a dedicated origin. | Should | 2 | A host firewall can apply the same restriction in front of nginx. |
| Web application firewall | Evaluate an optional OWASP Core Rule Set integration. Coraza has no direct Rust binding [K]. | Could | 4 | Traefik Proxy uses Coraza through WebAssembly. Native support requires Hub. |
| Sign-in with an account | Ask for an account before a staging site or a dashboard opens. Who knows the accounts is not decided. | Could | 4 | nginx has OpenID Connect in its paid edition. |
| Rules by country | Allow or deny by the country of an address. Needs a database that is kept current. | Could | 4 | nginx reads GeoIP databases. |
| Scanner and bot controls | Match user agents, log JA4 fingerprints and temporarily block repeated probes for missing sensitive files. | Could | 4 | Pingap offers user-agent rules and JA4 logging. |

## Laravel

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| Maintenance mode | Serve custom HTML with 503 and `Retry-After` independently of the app. Allow a secret URL to set a bypass cookie or allow selected IPs. | Must | 1 | Laravel PHP handles `artisan down --secret` inside the application. |
| Reverb | Route `/app` and `/apps` to Reverb's port with WebSocket upgrades and long timeouts on the site or a `ws.` subdomain. | Must | 1 | nginx needs separate path and upgrade rules. |
| Vite | Default to hashed files under `/build/assets/`. Leave `/build/manifest.json` out of the immutable policy. | Must | 1 | Other servers need separate rules for the manifest and assets. |
| Release health check | Probe `/up` with the site's host before and after switching. Exempt the probe from authentication and rate limits. Allow a different path per site. | Must | 1 | Laravel PHP 11 introduced `/up`. The Rust and Go defaults are unconfirmed [U]. |
| Laravel trusted proxies | Document how to trust Pitu on `127.0.0.1` so `request()->ip()` and `isSecure()` reflect the original request. | Must | 1 | Laravel's `TrustProxies` must agree with the proxy's forwarding rules. |
| Dashboard protection | Add IP rules or basic authentication to `/horizon`, `/telescope`, `/pulse` and `/log-viewer` alongside Laravel's own authorisation. | Should | 2 | Other proxies need explicit path matchers. |
| Octane and FrankenPHP | Proxy over loopback HTTP, check for exposed `X-Powered-By` headers and tell the agent when workers can restart. | Should | 3 | FrankenPHP keeps the app in memory between requests. |
| PHP-FPM front controller | Serve public files first. Set `SCRIPT_FILENAME` only to `public/index.php` so uploads cannot select a PHP script. | Must | 1 | nginx combines `try_files` with FastCGI. |
| Private downloads | Let Laravel authorise signed URLs and delegate delivery to Pitu from a restricted internal directory. | Could | 4 | nginx uses `X-Accel-Redirect`. Apache can use `X-Sendfile`. |

## Operations and observability

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| Configuration validation | Check typed TOML with `pitu --check` and the shared schema. Identify invalid names, fields and conflicting sites. | Must | 0 | nginx and Pingap provide `-t` checks. |
| Configuration on disk | Persist the complete set of sites and active ports in one TOML revision so a restart restores the same routes. | Must | 1 | Pingap supports TOML and revision history. |
| Live reload | Validate the full revision before swapping routes. Keep the last good revision on error and let existing requests finish. | Must | 1 | Caddy reloads through its API. Pingap can update routes in place. |
| Local admin API | Accept versioned JSON from the agent over a Unix socket with restricted file permissions. Validate changes and make repeated site updates idempotent. | Must | 1 | Sozu changes routes and certificates over a Unix socket. |
| Access logs | Write JSON lines that the panel can read, with host, method, path, status, bytes, total and upstream time, client IP, user agent, TLS version, protocol and request ID when present. | Must | 1 | Caddy emits JSON and nginx offers `escape=json` [K]. |
| Failure log | Say why a request failed, with the site and a reason from a [fixed list](configuration.md#when-a-request-fails). A burst becomes a few lines and a count, and nothing of the request is in them. | Must | 1 | nginx writes a line with the address of the visitor for each request [K]. |
| Log rotation | Cap disk use with size or time limits, or use journald retention. | Must | 1 | Caddy rotates files [K]. Other servers often use logrotate. |
| Prometheus metrics | Expose `/metrics` locally. Label series by configured site and keep unknown host names out of labels. | Must | 1 | Caddy offers per-host labels. HAProxy has a built-in exporter. |
| Certificate alerts | Report renewal failures and impending expiry to the agent for panel or webhook alerts, in a [status file](configuration.md#automatic-certificates) and the log. | Must | 1 | Caddy logs failures. Pingap supports webhooks. |
| Request IDs | Generate `X-Request-Id` when absent, pass it to the app and include it in logs. | Should | 2 | nginx exposes `$request_id`. Envoy and Traefik also use request IDs [K]. |
| Local status | Return version, uptime, certificate expiry, upstream health and connection counts from `GET /status` on the admin socket. | Should | 2 | HAProxy provides a statistics page. Apache has `mod_status` [K]. |
| Binary upgrades | Pass listening sockets to the next process or use systemd socket activation while existing requests drain. | Should | 2 | Pingora and Pingap hand sockets to a new process. |
| Panel metrics | Aggregate requests, status codes, bytes and p50, p95 and p99 latency per site over one minute and one hour without a separate collector. | Should | 3 | Pingap charts 15 minutes of traffic without Prometheus. |
| Panel controls | Let the panel drive release checks, show drain and rollback results and adjust rate limits and block rules. | Should | 3 | NGINX Plus offers a live upstream API. HAProxy exposes runtime controls [K]. |
| OpenTelemetry | Pass `traceparent` through and optionally export spans over OTLP. | Could | 4 | Envoy and Traefik integrate with OpenTelemetry [K]. |
| Configuration import | Translate supported nginx and Caddyfile settings into a revision for review. | Could | 4 | Pingap provides `--from-nginx` and `--from-caddy`. |

## Limits

| Feature | What Pitu will do | Priority | Phase | Other servers |
| --- | --- | --- | --- | --- |
| Connection caps | Set global and per-IP ceilings within the process file descriptor limit. | Must | 1 | HAProxy has `maxconn`. nginx limits worker connections. |
| Memory | Bound buffers and reject new work at a soft limit. Measure against the [memory target](benchmarks.md#targets). | Should | 3 | Envoy has an overload manager. |
| Worker threads | Run one runtime for each core, with limits and counters that hold for the whole process. Measure idle memory against a proposed 20 MB budget. | Must | 1 | Pingora lets operators choose the thread count. |
| systemd hardening | Run as a dedicated user with `ProtectSystem=strict` and `NoNewPrivileges`. Use socket activation or drop `CAP_NET_BIND_SERVICE` after binding. | Should | 2 | systemd can apply the same restrictions to other servers. |
| Site bandwidth | Limit the transfer rate for a site's responses. | Could | 4 | nginx uses `limit_rate`. OpenLiteSpeed has bandwidth throttling. |
