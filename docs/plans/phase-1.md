# Phase 1 plan: parity

Phase 1 builds a server that can do what Caddy does for Sokmo. It ends when every
[Must feature](../features.md#priorities-and-phases) has tests and every
[parity check](../status.md#parity-with-how-sokmo-uses-caddy) passes in CI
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
problem with busy HTTP/2 connections, which [slice 5](#slice-5-in-detail) solves.

| # | Slice | Status | Features it completes | Done when |
| --- | --- | --- | --- | --- |
| 1 | **Configuration, routing and request checks**, as a library | [Done](https://github.com/sokmo-io/pitu/pull/6) | Host names, Configuration validation (both phase 0) | Errors give line and column. A failed reload keeps the old revision. Ambiguous requests are refused, and forged forwarding headers never reach the application. |
| 2 | **HTTP/1.1 server** on a plain listener, with a streaming proxy and reload on `SIGHUP` | [Done](https://github.com/sokmo-io/pitu/pull/7) | HTTP/1.1, Loopback TCP, Server-sent events (SSE), Aliases, Canonical host, Unknown hosts, Forwarded headers, Live reload | The [raw socket cases](#raw-socket-cases) pass. A reload under load drops no connection. Events arrive without buffering. |
| 3 | **[RFC for site settings](../rfcs/0004-site-settings.md)**: limits, trusted proxies, path rules and access rules in the schema | [Done](https://github.com/sokmo-io/pitu/pull/26) | None | The RFC is accepted. Slices 4, 9, 10 and 13 to 16 depend on it. |
| 4 | **Limits** | Done, [#11](https://github.com/sokmo-io/pitu/issues/11) | Timeouts, Request size, Slow requests, Connection caps, Waiting for a restart | Slow, oversized and excess clients are cut off while other clients are served. |
| 4b | **One runtime for each CPU core** | Done, [#50](https://github.com/sokmo-io/pitu/issues/50) | Worker threads | Limits and counters hold for the whole process. Two cores differ by less than 15% with a few long connections. |
| 5 | **TLS and HTTP/2** with certificates from disk | Done, [#12](https://github.com/sokmo-io/pitu/issues/12) | TLS defaults, HTTP/2, Certificate storage | Certificates change without closing connections. The request checks pass over HTTP/2. A TLS name and authority for different sites have a tested rule. |
| 6 | **ACME HTTP-01** and renewal | Done, [#13](https://github.com/sokmo-io/pitu/issues/13) | ACME HTTP-01, Short-lived certificates, HTTPS redirect, Certificate alerts | A test ACME server issues and renews six-day certificates, and a failed renewal is reported in time. |
| 7 | **ACME TLS-ALPN-01** | [#14](https://github.com/sokmo-io/pitu/issues/14) | ACME TLS-ALPN-01 | Issuance works with port 80 closed. |
| 8 | **Releases** over a local socket, after an RFC for the protocol | [#15](https://github.com/sokmo-io/pitu/issues/15) | Release switch and rollback, Release health check, Local admin API, Configuration on disk, Passive health checks | A switch at 500 requests per second loses none. An unhealthy candidate leaves the old release active. A restart keeps the active port. |
| 9 | **Trusted proxies** | Done, [#16](https://github.com/sokmo-io/pitu/issues/16) | Trusted proxies, Laravel trusted proxies | Only a configured peer can state the client address. A Laravel app reports the right address and scheme. |
| 10 | **Paths and WebSockets** | [#17](https://github.com/sokmo-io/pitu/issues/17) | Path routing, WebSocket passthrough, Reverb | A Reverb client stays connected through a reload. No spelling of a path avoids its rule. |
| 11 | **Access logs** | [#18](https://github.com/sokmo-io/pitu/issues/18) | Access logs, Log rotation | The panel can read every line. A header value cannot forge a log entry. |
| 12 | **Metrics endpoint** | [#19](https://github.com/sokmo-io/pitu/issues/19) | Prometheus metrics | Unknown hosts create no series. The endpoint is not public. |
| 13 | **Access rules** | [#20](https://github.com/sokmo-io/pitu/issues/20) · [Step 1 done](../configuration.md#access-rules) | IP rules, exact public paths and sensitive paths done. Staging authentication remains. | Rules hold for encoded and unusual paths. ACME challenges and health probes still work. |
| 14 | **Rate limits** | [#21](https://github.com/sokmo-io/pitu/issues/21) · [Room for other rules](https://github.com/sokmo-io/pitu/issues/291) done | Rate limits | Memory stays bounded with many client addresses. |
| 15 | **Response rules** | [Headers and immutable assets](../configuration.md#response-headers) and [gzip and zstd](../configuration.md#gzip-and-zstd) done and [measured](../../bench/results/2026-12-30-compression/README.md). [Public files are compressed once](../rfcs/0012-compression.md#files) and reused ([#22](https://github.com/sokmo-io/pitu/issues/22)) | Security headers, HSTS, Immutable assets, Vite, Compression, Conditional and range requests | Headers from the application win where the inventory says so. Event streams are never compressed into a buffer. |
| 16 | **Maintenance mode** | [#23](https://github.com/sokmo-io/pitu/issues/23) · [Maintenance page](../configuration.md#maintenance-mode) done | Maintenance mode | The page is served with the application stopped, and the bypass cookie works. |
| 17 | **Public files** | [#32](https://github.com/sokmo-io/pitu/issues/32) · [Precompressed files](../configuration.md#precompressed-files) done | Public directory, precompressed files | A path never leaves the public folder, also through a link. Everything else goes to the application. |
| 18 | **PHP sites through PHP-FPM** | [#39](https://github.com/sokmo-io/pitu/issues/39) | FastCGI, PHP-FPM front controller | A Laravel app runs as it does behind nginx. An uploaded file never runs, and a request keeps the files of its own release. |

[HTTP/3](../rfcs/0006-http3.md) was slice 17 until 26 December 2026. It is part of phase 2 now, because more sites need PHP-FPM ([#24](https://github.com/sokmo-io/pitu/issues/24)).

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

The schema does not change. Until [slice 9](#slice-9-in-detail), no
peer was trusted, and every forwarding header from a client was replaced.

## Slice 2 in detail

- [x] Help at the first start and when checking a file ([#200](https://github.com/sokmo-io/pitu/issues/200))
- [x] [Suggest the spelling or table for an unknown key](../configuration.md#checking-a-file) ([#308](https://github.com/sokmo-io/pitu/issues/308))
- [x] [Check the server before the first start](../configuration.md#checking-the-server) ([#215](https://github.com/sokmo-io/pitu/issues/215))
- [x] [Preview a reload](../configuration.md#previewing-a-reload) with `pitu plan` ([#137](https://github.com/sokmo-io/pitu/issues/137))
- [x] [Show the plan as JSON for the panel](../configuration.md#the-plan-as-json) ([#137](https://github.com/sokmo-io/pitu/issues/137))
- [x] [Check expected routes](../configuration.md#checking-expected-routes) before a reload ([#137](https://github.com/sokmo-io/pitu/issues/137))
- [x] Test [idle processor time](../../crates/pitu/tests/server/command/idle.rs) and [certificate renewals](../../crates/pitu/tests/acme/site/reload.rs) after accepted and refused reloads ([#216](https://github.com/sokmo-io/pitu/issues/216))

[`server`](../../crates/pitu/src/server.rs) is the only module that uses hyper.
It is off by default. `pitu --serve <config> --listen <address>` starts it, and
it is not for production: it has no access logs. It
says [why requests fail](../configuration.md#when-a-request-fails).

| Event | What happens |
| --- | --- |
| A request that Pitu refuses | The connection closes after the answer. |
| The application breaks before its response starts | 502. The request is not sent again, even if it is safe to repeat. |
| The application is down | The request waits, see [slice 4](#slice-4-in-detail). |
| The application breaks during a response | The client's connection closes early, so the response never looks complete. |
| The client leaves | The connection to the application closes too. |
| `SIGHUP` | The file is loaded again. Connections stay open, and a request that already started keeps its application. |
| `SIGTERM` or `SIGINT` | No new connections. Unused connections close at once, and open requests get 30 seconds to finish. |

Bodies stream in both directions. When one side is slow, the other waits, and
Pitu holds only small buffers. Slice 4 added the limits and moved the address to
the `[server]` table.

## Slice 4 in detail

[RFC 0004](../rfcs/0004-site-settings.md#limits) defines the settings, and the
[configuration reference](../configuration.md) lists them with every answer.

| Part | Where |
| --- | --- |
| Ranges, defaults and the check of open files | [pitu-config](../../crates/pitu-config/src/limits.rs) |
| Decisions about time and speed, without a clock | [limits](../../crates/pitu/src/limits.rs) |
| Size of an announced body | [proxy](../../crates/pitu/src/proxy.rs) |
| The clock, and what happens on a client's socket | [watch](../../crates/pitu/src/watch.rs) |
| Counters for connections, requests and waiting requests | [load](../../crates/pitu/src/load.rs) |
| Unused connections to applications | [pool](../../crates/pitu/src/pool.rs) |

- **One timer for each client connection.** It knows whether the connection has no
  request, a part of a head, or an open response. hyper's own timer cannot tell
  the first two apart, so it is off.
- **Pitu connects to applications itself.** hyper-util's client has one connect
  timeout for all sites, starts connections in the background and gives a
  request back only in some cases. Pitu opens the connection first and hands
  over the request when it stands, so a request that waits was never sent.
- **Counts belong to guards.** Dropping a request gives back its slot, its place in
  the queue and its connection, in every way a request can end. The tests end
  requests in 19 ways and check that the counters return.
- **An answer to a client that is still sending.** Pitu reads on for at most
  5 seconds after a refusal. Closing at once would reset the connection, and a
  browser would show an error in place of the 413.

A client that leaves while its request waits for a restart gives its place back at
once. The exception is a body that is large or not complete: Pitu does not read the
rest before the application is back, and the end of the connection is behind it. Such
a request keeps its place until the wait ends, at most `restart_wait_seconds`.

## Slice 4b in detail

The [architecture notes](../architecture.md#cores) explain the design and why one
thread accepts for all cores.

| Part | Where |
| --- | --- |
| Threads, the choice of a core, stop and failure | [cores](../../crates/pitu/src/cores.rs) |
| The revision that a core sees | [live](../../crates/pitu/src/live.rs) |
| Unused connections of every core | [pool](../../crates/pitu/src/pool.rs) |
| Tests with four cores over real sockets | [cores](../../crates/pitu/tests/server/cores.rs) |

- **Even by count.** The tests open 8 and 200 long connections and find the same
  number on every core, also after half of them left. On a Linux server with two
  cores, 8 busy connections used [both cores equally](../research/engine-prototypes.md#one-runtime-for-each-core),
  within 5%.
- **Release builds** treat the whole program as one unit (`lto = "fat"`). They take
  longer. A panic still unwinds, so it ends one connection and not the server.

## Slice 5 in detail

The [architecture notes](../architecture.md#tls-and-http2) explain the design, and the
[configuration reference](../configuration.md#https) the files.

| Part | Where |
| --- | --- |
| The `https` addresses | [pitu-config](../../crates/pitu-config/src/limits.rs) |
| Files with certificates and keys | [certificates](../../crates/pitu/src/certificates.rs) |
| Versions, key exchange, tickets and the names of a connection | [tls](../../crates/pitu/src/tls.rs) |
| Certificates and routes in one revision | [live](../../crates/pitu/src/live.rs) |
| The rule for a host on a TLS connection | [proxy](../../crates/pitu/src/proxy.rs) |
| The handshake, and HTTP/2 with a task for each request | [secured](../../crates/pitu/src/server/secured.rs) |
| Limits of an HTTP/2 connection, without a clock | [streams](../../crates/pitu/src/streams.rs) |
| Tests with a client that writes its own frames | [http2](../../crates/pitu/tests/server/http2.rs) |

- **No key for the folder.** RFC 0004 names one folder, so another one is an option of
  the command line, for development and tests.
- **Not checked:** the owner of a key. It matters when the package of phase 2 creates
  the user. Slice 6 added the check of the dates.
- **The cap for each visitor** (`max_connections_per_ip`) came with [slice 9](#slice-9-in-detail).
- **Uploads over a long distance.** 64 KiB for each request body bounds memory, but
  also speed: a client 100 ms away can send at most about 640 KB per second for each
  request. A larger number needs a change of RFC 0004.

## Slice 6 in detail

The [architecture notes](../architecture.md#automatic-certificates) explain the design, and the
[configuration reference](../configuration.md#automatic-certificates) the settings, the
schedule and the status file.

| Part | Where |
| --- | --- |
| The `[acme]` table | [pitu-config](../../crates/pitu-config/src/acme.rs) |
| The thread, and which site is next | [acme](../../crates/pitu/src/acme.rs) |
| Times to renew and to try again, without a clock | [schedule](../../crates/pitu/src/acme/schedule.rs) |
| One order from start to end, also after a restart | [order](../../crates/pitu/src/acme/order.rs) |
| Messages to the issuer | [client](../../crates/pitu/src/acme/client.rs) and [http](../../crates/pitu/src/acme/http.rs) |
| Tokens that Pitu waits for | [challenges](../../crates/pitu/src/acme/challenges.rs) |
| Files, and the status for the agent | [store](../../crates/pitu/src/acme/store.rs) and [status](../../crates/pitu/src/acme/status.rs) |
| Dates and names in a certificate | [x509](../../crates/pitu/src/x509.rs) |
| Tests with an issuer that makes mistakes, and with Pebble | [acme](../../crates/pitu/tests/acme/main.rs) |

**Decision: a small client of our own**, on hyper, rustls and aws-lc-rs, which Pitu has
already. Compared on 22 December 2026:

| Client | Renewal information, profiles | Why not |
| --- | --- | --- |
| instant-acme 0.8.6 | Yes, yes | The best one, active and Apache-2.0. Its renewal information needs the `time` crate. The last `time` for Rust 1.85 has an open advisory (RUSTSEC-2026-0009), and the fixed one needs Rust 1.88, so `cargo deny` or the Rust version would have to give way. It also hides how long a busy issuer wants Pitu to wait. |
| rustls-acme 0.15.4 | No, no | Brings a second async runtime and its own web client |
| tokio-rustls-acme 0.11.0 | No, no | Brings reqwest and a `time` that needs Rust 1.88 |

With any of them, Pitu would still need the schedule, the storage, the resumed orders and
the reports, which are most of this slice. The cost of our own client is that a change of
the protocol is our work. The [Pebble test](../../crates/pitu/tests/acme/pebble.sh) in CI
checks it against the test server of Let's Encrypt. Look at instant-acme again when Pitu
needs a newer Rust.

- **Roots from the system** (`rustls-native-certs`), because the licence of the
  `webpki-roots` list is not in the policy. The server needs its `ca-certificates` package.
- **A file for the agent**, not a call. The socket comes with slice 8, and a file also
  tells about a Pitu that has stopped.
- **When a person is told.** This answers a question of
  [RFC 0001](../rfcs/0001-pitu.md#open-questions): after three failures in a row, about
  half an hour, or at the first failure with less than a quarter of the lifetime left.
- **Not covered:** an issuer that needs an external account binding, and two processes with
  one storage folder.

## Slice 9 in detail

The [architecture notes](../architecture.md#who-the-visitor-is) explain the design, and the
[configuration reference](../configuration.md#trusted-proxies) the settings.

| Part | Where |
| --- | --- |
| `[networks]`, `trusted_proxies` and their errors | [pitu-config](../../crates/pitu-config/src/networks.rs) |
| Who the visitor is, with the hostile cases as tables | [client](../../crates/pitu/src/client.rs) |
| Headers for the application | [forwarding](../../crates/pitu/src/forwarding.rs) |
| Connections and requests of each visitor | [load](../../crates/pitu/src/load.rs) |
| Requests that a visitor behind a proxy drops | [drops](../../crates/pitu/src/drops.rs) |
| Tests with a proxy and a stranger over real sockets | [proxies](../../crates/pitu/tests/server/proxies.rs) |

- **A second limit.** `max_connections_per_ip` cannot count a proxy, so one visitor behind
  it could have filled every place. `max_requests_per_ip` counts open requests for each
  visitor. RFC 0004 has a note about it.
- **Dropped requests behind a proxy** count for each visitor and not for the connection,
  which belongs to all of them. The [architecture notes](../architecture.md#dropped-requests)
  have the rule.
- **No list of any provider in the program.** The agent writes the ranges into the file.
  Without Sokmo, a [script](../../examples/cloudflare-networks.py) compares them.
- **For PHP-FPM** ([slice 18](https://github.com/sokmo-io/pitu/issues/39)): `REMOTE_ADDR`,
  `HTTPS`, `REQUEST_SCHEME` and `SERVER_PORT` come from the same answer. `REMOTE_PORT` is
  left out when a proxy stated the address, because the port would belong to the proxy.
- **Not tried:** a site behind Cloudflare itself.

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

## HTTP/2 cases

With hyper 1.13.1 and h2 0.4.21, these requests are reset before Pitu's checks see
them, which fits RFC 9113:

- `Connection`, `Keep-Alive`, `Proxy-Connection`, `Transfer-Encoding` and `Upgrade`,
  and `TE` with anything but `trailers`
- a pseudo-header that is missing, repeated, unknown, or after a normal header
- a body that does not match its `Content-Length`, and a `Content-Length` that is not
  a number or has two values
- a name with an upper-case letter, and a line break or a zero byte in a value

Pitu's checks answer the others with a status, such as a `Host` header that differs
from `:authority` (400). The [HTTP/2 tests](../../crates/pitu/tests/server/http2.rs) send
every case and fail if an update of these libraries lets one through.

## Open decisions

- **Unknown hosts** get 421, as in the prototypes, and a TLS error during a handshake. [RFC 0001](../rfcs/0001-pitu.md#open-questions) leaves the answer open.
- **Post-quantum key exchange.** Browsers offer X25519 and X25519MLKEM768 together. The order here is the fastest first, so they get X25519. Putting the hybrid first would protect recorded traffic against a future quantum computer, at a cost for each handshake that is not measured yet.
- **Measured defaults.** RFC 0004 asks whether 1,000 waiting requests suit a server with 1 GB of memory. Slice 4 tests that the number holds, but did not measure memory on such a server.
- **A port change in a reload** and a release switch can both set a site's port. Slice 8 must define which one wins.
