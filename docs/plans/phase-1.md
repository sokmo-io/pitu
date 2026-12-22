# Phase 1 plan: parity

Phase 1 builds the server that Sokmo needs to replace Caddy. It ends when every
[Must feature](../features.md#priorities-and-phases) has tests and every
[parity check](../../README.md#parity-with-how-sokmo-uses-caddy) passes in CI
and on a test server. This page splits the work into slices, one pull request
each. The order can change. A slice that grows too big is split again.

## What done means for every slice

- Unit tests, table tests for hostile input, and an invariant in the
  [shared checks](../../crates/pitu/tests/invariants/mod.rs) for any new
  decision about untrusted input.
- No `unsafe`, and no input that causes a panic.
- CI passes, including Rust 1.85, both dependency policies and the fuzz targets.
- The architecture notes, example file and changelog match the code.
- The pull request justifies each new dependency.

A slice that serves traffic also needs an integration test over real sockets.

## Slices

Slice 1 does not depend on the engine. The others build on hyper. The
[Linux benchmark](../rfcs/0002-engine.md#how-to-verify) supports that choice on speed and found a memory
problem with busy HTTP/2 connections, which slice 5 has to solve.

| # | Slice | Status | Features it completes | Done when |
| --- | --- | --- | --- | --- |
| 1 | **Configuration, routing and request checks**, as a library | [Done](https://github.com/sokmo-io/pitu/pull/6) | Host names, Configuration validation (both phase 0) | Errors give line and column. A failed reload keeps the old revision. Ambiguous requests are refused, and forged forwarding headers never reach the application. |
| 2 | **HTTP/1.1 server** on a plain listener, with a streaming proxy and reload on `SIGHUP` | [Done](https://github.com/sokmo-io/pitu/pull/7) | HTTP/1.1, Loopback TCP, Server-sent events (SSE), Aliases, Canonical host, Unknown hosts, Forwarded headers, Live reload | The [raw socket cases](#raw-socket-cases) pass. A reload under load drops no connection. Events arrive without buffering. |
| 3 | **[RFC for site settings](../rfcs/0004-site-settings.md)**: limits, trusted proxies, path rules and access rules in the schema | [Done](https://github.com/sokmo-io/pitu/pull/26) | None | The RFC is accepted. Slices 4, 9, 10 and 13 to 16 depend on it. |
| 4 | **Limits** | [#11](https://github.com/sokmo-io/pitu/issues/11) | Timeouts, Request size, Slow requests, Connection caps, Waiting for a restart | Slow, oversized and excess clients are cut off while other clients are served. |
| 4b | **One runtime for each CPU core** | [#50](https://github.com/sokmo-io/pitu/issues/50) | Worker threads | Limits and counters hold for the whole process. Two cores differ by less than 15% with a few long connections. |
| 5 | **TLS and HTTP/2** with certificates from disk | [#12](https://github.com/sokmo-io/pitu/issues/12) | TLS defaults, HTTP/2, Certificate storage | Certificates change without closing connections. The request checks pass over HTTP/2. A TLS name and authority for different sites have a tested rule. |
| 6 | **ACME HTTP-01** and renewal | [#13](https://github.com/sokmo-io/pitu/issues/13) | ACME HTTP-01, Short-lived certificates, HTTPS redirect, Certificate alerts | A test ACME server issues and renews six-day certificates, and a failed renewal is reported in time. |
| 7 | **ACME TLS-ALPN-01** | [#14](https://github.com/sokmo-io/pitu/issues/14) | ACME TLS-ALPN-01 | Issuance works with port 80 closed. |
| 8 | **Releases** over a local socket, after an RFC for the protocol | [#15](https://github.com/sokmo-io/pitu/issues/15) | Release switch and rollback, Release health check, Local admin API, Configuration on disk, Passive health checks | A switch at 500 requests per second loses none. An unhealthy candidate leaves the old release active. A restart keeps the active port. |
| 9 | **Trusted proxies** | [#16](https://github.com/sokmo-io/pitu/issues/16) | Trusted proxies, Laravel trusted proxies | Only a configured peer can state the client address. A Laravel app reports the right address and scheme. |
| 10 | **Paths and WebSockets** | [#17](https://github.com/sokmo-io/pitu/issues/17) | Path routing, WebSocket passthrough, Reverb | A Reverb client stays connected through a reload. No spelling of a path avoids its rule. |
| 11 | **Access logs** | [#18](https://github.com/sokmo-io/pitu/issues/18) | Access logs, Log rotation | The panel reads the logs unchanged. A header value cannot forge a log entry. |
| 12 | **Metrics endpoint** | [#19](https://github.com/sokmo-io/pitu/issues/19) | Prometheus metrics | Unknown hosts create no series. The endpoint is not public. |
| 13 | **Access rules** | [#20](https://github.com/sokmo-io/pitu/issues/20) | IP rules, Staging authentication, Sensitive paths | Rules hold for encoded and unusual paths. ACME challenges and health probes still work. |
| 14 | **Rate limits** | [#21](https://github.com/sokmo-io/pitu/issues/21) | Rate limits | Memory stays bounded with many client addresses. |
| 15 | **Response rules** | [#22](https://github.com/sokmo-io/pitu/issues/22) | Security headers, HSTS, Immutable assets, Vite, Compression, Conditional and range requests | Headers from the application win where the inventory says so. Event streams are never compressed into a buffer. |
| 16 | **Maintenance mode** | [#23](https://github.com/sokmo-io/pitu/issues/23) | Maintenance mode | The page is served with the application stopped, and the bypass cookie works. |
| 17 | **HTTP/3** | [#24](https://github.com/sokmo-io/pitu/issues/24) | HTTP/3 over QUIC | The same tests pass over HTTP/3, with shared certificates, routes and counters. |

Phase 1 then ends with the parity checks on a test server ([#25](https://github.com/sokmo-io/pitu/issues/25)).

## Slice 1 in detail

| Part | Where |
| --- | --- |
| Schema, validation and errors with a location | [pitu-config](../../crates/pitu-config/src/lib.rs) |
| One normal form for a host and port | [authority](../../crates/pitu/src/authority.rs) |
| Checks on the target, host, body length and `Connection` header | [request](../../crates/pitu/src/request.rs) |
| Hop-by-hop, forwarding and cookie headers | [forwarding](../../crates/pitu/src/forwarding.rs) |
| Host lookup | [routing](../../crates/pitu/src/routing.rs) |
| The complete decision for one request | [proxy](../../crates/pitu/src/proxy.rs) |
| Atomic reload | [live](../../crates/pitu/src/live.rs) |

The schema does not change. Until slice 9, no peer is trusted, so every
forwarding header from a client is replaced.

## Slice 2 in detail

[`server`](../../crates/pitu/src/server.rs) is the only module that uses hyper.
It is off by default. `pitu --serve <config> --listen <address>` starts it, and
it is not for production: it has no TLS, no access logs and few limits.

| Event | What happens |
| --- | --- |
| A request that Pitu refuses | The connection closes after the answer. |
| The application is down, or breaks before its response starts | 502. The request is not sent again, even if it is safe to repeat. |
| The application breaks during a response | The client's connection closes early, so the response never looks complete. |
| The client leaves | The connection to the application closes too. |
| `SIGHUP` | The file is loaded again. Connections stay open, and a request that already started keeps its application. |
| `SIGTERM` or `SIGINT` | No new connections. Unused connections close at once, and open requests get 30 seconds to finish. |

Bodies stream in both directions. When one side is slow, the other waits, and
Pitu holds only small buffers. The limits so far are 5 seconds to connect to an
application and hyper's 30 seconds to receive request headers, which also ends
idle client connections. There is no limit on the size or speed of a body, or on
the number of connections, until slice 4.

The address is an option and not part of the schema.
[RFC 0004](../rfcs/0004-site-settings.md) moves it to the `[server]` table in slice 4.

## Raw socket cases

An engine parses a request before Pitu's checks see it. With hyper 1.13.1,

- `Content-Length` together with `Transfer-Encoding: chunked`, in either order,
  arrives without `Content-Length`. hyper reads the body as chunked and closes
  the connection after the response. RFC 9112 allows this, and a request hidden
  in the body does not reach the application. Pitu's refusal does not run.
- Repeated `Content-Length` headers with the same value arrive as one.
- Different lengths, a space before the colon and folded headers get a 400
  from hyper.

**Decision for the first case:** keep hyper's behaviour. Refusing it would need a
second parser in front of hyper, and two parsers that can disagree are the
problem that these checks exist to prevent. The
[raw socket tests](../../crates/pitu/tests/server/raw.rs) send such requests and
record what the application receives. They fail if a hyper update lets the
hidden request through, forwards two lengths or keeps the connection open.

## Open decisions

- **Unknown hosts** get 421, as in the prototypes. [RFC 0001](../rfcs/0001-pitu.md#open-questions) leaves the answer open.
- **Canonical host** only redirects `www` to the primary name, with 308 as in the prototypes. A site whose primary name starts with `www.` needs a schema change for the other direction. [RFC 0004](../rfcs/0004-site-settings.md) replaces `redirect_www` with a list of names in slice 4.
- **A port change in a reload** and a release switch can both set a site's port. Slice 8 must define which one wins.
