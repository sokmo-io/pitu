# Pitu architecture

Pitu will sit between the internet and the Laravel sites on one Sokmo server.
Each site runs its own application server. The Sokmo agent assigns ports,
starts releases and tells Pitu where to send requests.

```mermaid
flowchart LR
    client[Visitor] -->|HTTPS| front
    agent[Sokmo agent] -->|"Configuration<br/>and releases"| route
    subgraph pitu [Pitu]
        front["TLS and HTTP<br/>rustls · hyper"] --> route["Routing · limits<br/>metrics"] --> http["pitu-http<br/>our own client"]
    end
    http -->|HTTP| app["Rust or Go site<br/>127.0.0.1:port"]
    route -->|"FastCGI"| php["PHP site<br/>PHP-FPM"]
```

The client [`pitu-http`](rfcs/0003-pitu-http.md) became the default under the [original plan](rfcs/0003-pitu-http.md#result-for-part-1). The later p99 rule leaves four cases undecided. For two releases, [a setting](configuration.md#the-client-for-applications) goes back to hyper. The part of it that reads visitors over HTTP/1.1 and HTTP/2 has [a setting of its own](configuration.md#the-engine-for-visitors), for tests.

Today, [pitu-config](../crates/pitu-config/src/lib.rs) defines and validates
the schema. [pitu](../crates/pitu/src/lib.rs) provides a configuration checker,
request checks, a router, header rules for the proxy, limits on time and size,
atomic reload and an experimental [server](../crates/pitu/src/server.rs) for
development. It speaks HTTP/1.1 and HTTP/2, has [TLS](#tls-and-http2) with certificates from disk
or [from an issuer](#automatic-certificates), and runs [one runtime for each core](#cores).
The rest of this document describes the intended server. It uses hyper and rustls, as decided in [RFC 0002](rfcs/0002-engine.md). The
[phase 1 plan](plans/phase-1.md) lists what works and what comes next.

The [editor schema](rfcs/0010-editor-schema.md) comes from the configuration types and their field descriptions. Only the tests generate it. The server reads TOML and never fetches the schema.

## Request lifecycle

1. **Accept the connection.** Pitu selects a certificate using the TLS server
   name. [Automatic certificates](#automatic-certificates) cover all configured
   names, including redirects. They use ACME HTTP-01 today, and TLS-ALPN-01 later.
2. **Resolve the site.** For each request, read the HTTP/1.1 `Host` header
   or the HTTP/2 or HTTP/3 `:authority`. The [router](../crates/pitu/src/routing.rs)
   ignores ASCII case, an optional final dot and a valid port. An unknown
   host never falls through to the first site. The [request checks](#request-checks)
   refuse malformed or conflicting authorities first. On a site with
   [path rules](configuration.md#path-rules), an address rule or maintenance mode, check that the path has a
   [normal form](../crates/pitu-config/src/paths.rs). Keep the request URI as it came.
3. **Redirect or proxy.** Answer the [check of an issuer](#automatic-certificates)
   first. Send plain HTTP to HTTPS if the name has a certificate. For a name in
   `redirect_from`, use the configured primary name and retain the path and query. An alias serves the site
   directly. An explicit block or a [sensitive path](configuration.md#sensitive-paths)
   on any reading answers 404, even on a public path. The built-in list ignores
   ASCII case and checks for a host before and after decoding. Outside maintenance mode, on sites without
   path or address rules, a path without a normal form gets a separate check
   for sensitive names. Its spelling never changes for the application.
   The site and every
   [access rule](configuration.md#access-rules) matching any reading must accept
   the visitor address or Pitu answers 403. Only an exact public path that
   agrees with the original spelling and every reading skips these rules.
   Apply every matching [rate limit](#rate-limits), including on a public path.
   In [maintenance mode](configuration.md#maintenance-mode), answer 503 unless
   the same exact public path exception applies. Each revision holds its pages
   in memory. A request needs no file lookup on disk.
   Choose the port from
   the normal form alone. Resolve each limit for every reading using the most
   specific match that sets it or the site value, then keep the lowest value.
   Check the announced body size before looking
   for a [file](rfcs/0008-public-files.md). If there is none, forward to the
   selected port on `127.0.0.1` or to the [socket of PHP-FPM](rfcs/0009-php-fpm.md).
   Both clients use the selected limits throughout the exchange. The site ID and
   selected port together identify the connections that can be reused after a reload.
   [Who the visitor is](#who-the-visitor-is) comes from the connection, or from
   a proxy that the site trusts.
4. **Finish the request.** Stream the response, account for the status,
   bytes and elapsed time, and write an access log entry. A request keeps
   its chosen upstream even if the agent switches releases mid-response.

[Compression](rfcs/0012-compression.md) is part of the response body inside `Reply`. The watch counts a part when the engine takes it. It never counts the source parts consumed to produce it. Both visitor engines get the compressed length for a whole answer and an unknown length for a stream. Pitu finishes a gzip member or a zstd frame only after the source ends cleanly.

Pitu uses `zlib-rs` directly for gzip so the benchmark dependencies cannot select a different compressor. Answers compressed during a request use gzip level 4. One background thread reads public files and makes [reusable copies](rfcs/0012-compression.md#files) at gzip level 6. It only works on files whose change time is at least two seconds behind the server clock. Both paths use zstd level 1 with a 32 KiB window.

Pitu takes all the memory of a compressor before it sends the headers, so the original bytes can still leave when there is none. Both formats share a limit of 64 compressors, including idle ones. A core can keep two idle compressors for ten seconds, and one of each format when both are in use. Another core can borrow one.

### Request checks

[`proxy::decide`](../crates/pitu/src/proxy.rs) takes the parsed request and
facts about the connection. It returns the visitor, and the site, a redirect, the answer to a check of an issuer or a refusal. It
does no input or output and does not depend on the engine.

| Request | Answer |
| --- | --- |
| No host, more than one `Host` header, or no `Host` header in HTTP/1.1 | 400 |
| A malformed host or port, or a target and `Host` header that differ | 400 |
| `Content-Length` that is repeated, not a number, or sent with `Transfer-Encoding` | 400 |
| `Transfer-Encoding` in HTTP/1.0 or HTTP/2 | 400 |
| Any transfer coding except a single `chunked` | 501 |
| A `Connection` header that names `Host`, `Content-Length` or `Transfer-Encoding` | 400 |
| A target that is not a path or a full URL | 400 |
| `CONNECT` | 501 |
| A scheme other than `http` or `https`, or `https` on a connection without TLS. `http` on a connection with TLS is accepted, because Pitu takes the scheme from the connection or from a trusted proxy. Over HTTP/2 there is [one exception](configuration.md#the-engine-for-visitors) with hyper. | 400, 421 |
| A well-formed host that no site uses | 421 |
| A host that does not belong on [this TLS connection](#names-on-a-tls-connection) | 421 |
| More than 100 headers. The parts of a split `Cookie` header count as one. | 431 |
| A path with no normal form on a site with path rules, access rules or maintenance mode | 400 |
| A blocked or sensitive path after challenges and redirects | 404 |
| An address refused by the site or any matching path | 403 |
| A request above a rate limit | 429 |
| A site in maintenance mode, except on an exact public path | 503 |
| A `Content-Length` above the limit of the site | 413 |

Over HTTP/1.1 the connection closes after a refused request, except that a
maintenance 503 keeps the connection open when the request has no body.
Over HTTP/2 it stays open, because the frames show where a request ends.

The engine that reads the request settles some of these cases before Pitu sees
them. Equal repeated lengths count as one, except over HTTP/2 with hyper. With
`Transfer-Encoding: chunked` hyper reads the chunks, drops the length and closes the
connection after the answer. The application always gets one clear length. The
plan records every case over [HTTP/1.1](plans/phase-1.md#raw-socket-cases) and
[HTTP/2](plans/phase-1.md#http2-cases).

For an accepted request, Pitu removes hop-by-hop headers and everything the
client said about its own address, scheme or host. It then sets `Host`,
`Forwarded` and `X-Forwarded-For`, `-Host`, `-Port` and `-Proto`. The host is
sent in lower case without a final dot. Names with `_`, a dot or another sign in
place of `-` are removed too, because an application that reads headers as CGI
variables cannot tell them apart. So are `Remote-Addr`, `Https` and `Server-Port`,
which some application servers take for facts about the connection.

### Who the visitor is

[`Client::of`](../crates/pitu/src/client.rs) decides it once for each request, and
the redirect to HTTPS, access rules, rate limits, the count of open requests and the headers
for the application all use that address. The [reference](configuration.md#trusted-proxies)
has the rules.

- **The connection comes first.** Only if its address is a proxy of this site, Pitu
  looks at a header at all. Another site on the same server can trust others.
- **After the checks, before the headers change.** The host, the names of the TLS
  connection and the site are settled by then, so no proxy can state another site. A
  `Connection` header can name any header to be removed. If Pitu removed those first, a
  visitor could take away what the proxy said.
- **One header, read in one way.** With two, whoever controls the one that the proxy does
  not set would be believed.
- **Counted twice.** The thread that accepts connections counts them for each address. A
  connection has no site yet, so an address that any site trusts is not counted there.
  Behind it, `max_requests_per_ip` counts the open requests of each visitor.

[`Visitors`](../crates/pitu/src/load.rs) has one entry for each address with something
open, and the entry goes with the last of it. So the table is never larger than the number
of open connections and requests, whatever addresses a proxy states. A connection keeps its
entry, so a request without a proxy adds one to a number and takes no lock.

### Rate limits

The [counter](../crates/pitu/src/rate.rs) represents a token bucket by the time it will be full again. Keeping a balance and the time of the last refill would require updating two numbers. One deadline gives the same answer and the wait for the next request. Multiplying nanoseconds by `requests` makes each charge exactly one period, even at three requests a second. Under one lock the cores check all matches at the same instant, then charge all or none. A site without a rate on it or its paths skips matching rates, reading the clock and taking the lock.

One [priority search tree](../crates/pitu/src/rate/clients.rs) serves every rule and core. The earliest expiry is at the root and each level chooses one more bit of the key. Each request first frees up to 64 places whose time is over, so they do not count against a rule. Every five seconds a background task frees the rest in batches of 64, yielding between batches.

Before giving a client a new place, Pitu checks whether its rule holds fewer than three times the number of places still free. It checks again for each match, counting any places just taken. A rule on its own can take 49,152 of the 65,536 places. Several crowds can use them all, especially if they arrive one after another. Nobody loses a place to make room. A place lasts at least until the allowance refills, and a rule that refuses a client keeps its place through the promised retry.

Each place holds one weak reference to its rule. The number of weak references gives the count directly under the table lock. Moving an entry in the tree leaves that count alone and freeing it returns one place. Only matching rules take part in the decision. A reload keeps the same rule and count when the rate is unchanged. A changed or removed rule can still hold places until its old counts expire. When the last revision or waiting request using it goes, Pitu frees the shared allowances. The rule’s allocation stays until the last place expires.

A client without a place uses one of its rule’s 256 [shared allowances](../crates/pitu/src/rate/shared.rs). A random hash of the IPv4 /24 or IPv6 /48 chooses which one. Several networks can land together, and very many networks can use up all 256. If a place opens, it carries over the shared debt. Going the other way is possible only after the private allowance has refilled.

Pitu warns when it first charges a shared allowance or fills the last place. The same lock protects the warning and the count returned by `Server::load().rate_table_full()`. Both cover all cores and rules, even across reloads. The count advances even with logging off. Another warning needs at least half the places free for a full second. That second starts at the expiry that freed enough places, even when Pitu reclaims them later. Pitu looks up the configured selector and writes the warning after releasing the table lock.

The [layout test](../bench/results/2026-12-30-rate/README.md) measured 64 bytes per entry on 64-bit macOS, including the key, expiry, rule reference and both links. The exact refill time fits as a difference from expiry because only rounding and a retry hold can separate them. The table still uses at most 4 MiB for nodes across all revisions. The count adds no bytes to a rule. A rule that has used a shared allowance keeps 4 KiB for its shared deadlines. These figures exclude allocator overhead.

### Dropped requests

Over HTTP/2, a visitor can open a request and drop it at once. That costs them almost
nothing, and the application may work on it already. 200 of these are the most, and each
complete answer of an application makes up for one. A file that Pitu sends itself counts
in the same way. A request that Pitu ends because the application or the disk was too slow
does not count.

- **A visitor who connects directly** loses the connection after that.
- **Behind a proxy that a site trusts**, one connection has requests of many visitors, so
  its end would hit all of them. [`Drops`](../crates/pitu/src/drops.rs) counts for each
  visitor there. Whoever dropped 200 gets 429 for new requests, and time makes up for ten
  each second. What is open goes on, and so does everybody else.
- **All visitors of such a connection together** may drop 50 times as much. The addresses
  come from the proxy, so a broken one could state a new one each time. Above that, all new
  requests on this connection get 429 until time made up for it.
- **What the proxy itself does wrong** still ends its connection, such as frames that break
  the rules of HTTP/2.

A reload can change whether an address is such a proxy. Then an open HTTP/2 connection
from it asks for its end with the next thing that it sends. What is open still gets its
answer, and the next connection counts in the new way. All others stay as they are.

The counts belong to one connection and go with it. An entry stays only for visitors who
dropped something that nothing made up for yet, so the second limit bounds the memory too.

### Limits

The [configuration reference](configuration.md#limits-of-a-site) lists the limits.
They work at three places:

- **The client's socket** reports each read and write. From that, one timer knows
  how long a connection may stay unused, send its headers or leave a response
  unread.
- **The request body** is counted on its way to the application. It is cut off
  when it is too large or runs out of time. The application then
  sees a broken connection, never a body that looks complete.
- **The way to the application** has a limit to connect, to take the request and to
  start its answer.

**Requests without a body.** With the default client for applications,
[pitu-http](../crates/pitu/src/server/exchange.rs), such a request needs no
state that its two sides share. The limits are the same. If the application
answers before it has taken all headers, both sides hold the place of the
request until both are done. WebSocket handshakes, PHP and `application_client =
"hyper"` always share it.

**Uploads that take turns over HTTP/2.** Both engines measure the body when
the application asks for it. Each upload starts with 20 seconds to spare.
Its own bytes earn time back at 500 bytes per second, as over HTTP/1.1.
[Buffered bytes](configuration.md#limits-of-a-site) can earn that time later.

The connection also counts how many reads wait for the visitor. Before that
number changes, charge the elapsed time at 500 bytes per second for each of
those reads. Thus 90 waiting uploads need 45 KB per second. Use the clock
that already stops while the connection window is full.

Subtract arriving body bytes from what is due. Only when they cover all of
it does the connection mark the time paid through, never beyond now. A read
waiting since before that mark counts only the time after it, both when its
alarm rings and when its next part arrives. If a small part comes before
the part that pays for both, keep the earlier allowance so that wait can
also be covered. A trickle earns time only for its own upload. Joining or
leaving changes future cost and gives no time back. A read that hyper
only collects while a write is blocked uses its own pace alone.

When nobody waits, the next group starts with a fresh time mark. Any
shortfall stays until the connection catches up or the last upload closes.
An upload always has at least as much time as its own pace allows.

The count, amount due and times live beside the window clock under its
existing lock. No part needs to visit the other requests. The separate
limit on time without a byte still applies to each exchange.

When the application refuses the connection, or the server has no free local port
for it, the request waits and Pitu tries again every 250 ms, spread so that
waiting requests do not all return at once. Pitu hands over a request only on a connection that stands.

The decisions are [pure functions](../crates/pitu/src/limits.rs) that get the time
as an argument. Every slot belongs to a [guard](../crates/pitu/src/load.rs) that
gives it back when the request ends, in whichever way.

## TLS and HTTP/2

[`certificates`](../crates/pitu/src/certificates.rs) reads the files and
[`tls`](../crates/pitu/src/tls.rs) turns them into settings for rustls, once for each
revision. A handshake only looks up the name. The certificates belong to the
revision with the routes, so a reload replaces both in one step. An open connection
keeps the certificate that it started with.

- **Files.** A key that other users can use is refused. So is a pipe, a file above
  256 KiB, a key that does not belong to its certificate, and a key in the file with
  the certificate. The site then keeps the certificate that worked, or has no HTTPS.
  A certificate outside its dates does not replace one that is valid. Without a valid
  one it is used, so that the site does not go back to plain HTTP. This is decided for
  each name, so an earlier certificate that is still valid goes first for its names.
  A name that a new certificate lacks keeps an earlier one that has it and is valid. If
  there are several, it gets the one that lasts longest. A site has eight of them at most.
  Each handshake checks the end of such an earlier one. After a restart, the saved ones also
  work if the current file is missing or broken. A name that leaves the configuration
  has no HTTPS any more. If it comes back, it can use an earlier automatic certificate of
  the site while that is valid.
  The other sites do not notice. Messages name the file and the reason, and never
  repeat text from a file.
- **Versions.** TLS 1.3 and 1.2, with the cipher suites of rustls. ALPN offers `h2`
  and then `http/1.1`.
- **Key exchange.** X25519 for every client that knows it, then the post-quantum
  X25519MLKEM768, then P-256. P-384 is not offered, because it made handshakes
  [much slower](research/engine-prototypes.md#p-384-makes-rustls-handshakes-slow).
  rustls ranks the groups by itself, so Pitu holds two settings for each
  certificate and picks one when it has seen the client's list.
- **Session tickets.** A returning visitor skips a part of the handshake. All cores
  share one set of keys, which changes every six hours. A ticket works for twelve
  hours at most, and also after a reload. The keys are only in memory, so a restart
  of Pitu ends them. Early data (0-RTT) is off.

### Memory of a quiet connection

Most open connections of a site do nothing: a browser keeps them in case it needs
more. Pitu holds little memory for them.

- **TLS.** rustls can keep its buffers itself or use those of its caller. Pitu lends it
  [one set for each core](../crates/pitu/src/records.rs), because a core works on one
  connection at a time. A connection keeps only what is not finished: a part of a
  record, text that nobody read yet and records that the client did not take yet.
- **HTTP/1.1.** hyper allocates 16 KiB for each connection and keeps them until it closes.
  Pitu therefore starts hyper when the first bytes arrive, and
  [takes the socket back](../crates/pitu/src/early.rs) when nothing happened for 250 ms
  after a complete answer. Bytes of a next request that are there already are kept. The
  next bytes start hyper again. With [`visitor_engine`](configuration.md#the-engine-for-visitors)
  `= "pitu-http"` there is nothing to take back, because that engine has no buffer between
  two requests.
- **HTTP/2.** A connection has state that both sides share, such as the table of recent
  headers, and hyper offers no way to take it out and put it back. So hyper stays, with
  its buffers. The [measurement](research/engine-prototypes.md#quiet-connections-give-their-memory-back)
  says where they are. With `visitor_engine = "pitu-http"` a quiet connection keeps only
  that state.
- **After many clients.** The allocator of glibc keeps the memory of a wave of clients when
  they are gone, because a few small blocks between the holes are still in use. On Linux
  with glibc, the `pitu` program therefore uses
  [jemalloc](https://github.com/jemalloc/jemalloc), which
  [gives it back](research/engine-prototypes.md#a-minute-after-large-answers) within
  seconds. The time comes from [`.cargo/config.toml`](../.cargo/config.toml) when Pitu is
  built, and `_RJEM_MALLOC_CONF` changes it for one process.

All limits go on while a connection rests. `idle_seconds` counts from the end of the last
answer, or of its upload if that ends later, a part of a TLS record is not a request and buys no time, and the first byte of a
request starts `header_seconds`. If the previous answer still waits for the visitor, the
limits for slow visitors apply until it leaves. Only then does the time for the next head
begin. Pitu looks up `header_seconds` only when a head did not arrive
in one piece. A head whose first bytes came together with the request before it counts from
the end of that answer, with the limit of then. With hyper that can start 250 ms later,
when Pitu takes the bytes back. A rested connection sees a reload at its next request,
also for the limits of its headers, and closes with a goodbye when Pitu stops.

### Names on a TLS connection

The client checked the certificate for one name, but a request can state another.
[RFC 9110](https://www.rfc-editor.org/rfc/rfc9110#section-7.4) wants a server to
refuse a host that it does not serve on that connection, and
[RFC 9113](https://www.rfc-editor.org/rfc/rfc9113#section-9.1.1) lets browsers use one
connection for every name in a certificate. Pitu's rule:

| Host of the request | Answer |
| --- | --- |
| The name of the handshake | Served |
| Another name of the same site that the certificate covers | Served, also for a redirect |
| A name of the same site that the certificate does not cover | 421 |
| A name of another site, even if the certificate covers it | 421 |
| A name that a reload gave to another site since the handshake | 421, also for a redirect |
| A name that no site uses | 421 |

After 421 a browser opens a new connection and asks again. So one connection never
reaches two sites, and rules for one site cannot be avoided with the certificate of
another. That holds after a reload too: a connection belongs to the site with the `id`
of its handshake, and a site without an `id` is another one when its `host` changes. A
handshake without a name, or with an unknown one, is refused with a TLS error. There is
no default site.

### Limits over HTTP/2

One connection carries many requests, so [each request](../crates/pitu/src/server/secured.rs)
has the limits that a connection has over HTTP/1.1. When a limit of one request
passes, only that request is reset. These limits are for the
[whole connection](../crates/pitu/src/streams.rs):

| What | Limit |
| --- | --- |
| Open requests | 100. More are refused, and the client can send them again. |
| Data held for one request | 64 KiB of its body, and 64 KiB of its response. A complete copy of a file counts in the room that all copies share: [2 MiB](rfcs/0008-public-files.md#the-disk-memory-and-open-files) for build files and [16 MiB](rfcs/0012-compression.md#files) for compressed ones. |
| Request bodies held for the connection | 1 MiB. While that is used up, no upload on it counts as slow. |
| Headers of a request | `header_kib` |
| Answers that wait for the client | At least 30,000 bytes in 60 seconds if a window is the reason, and in 180 seconds if the socket is. If the window of one request is the reason, that request ends, and otherwise the connection. Meanwhile the time of each single request goes on at a tenth of its speed. |
| A head or another frame without a body that is not complete | `header_seconds` from its first byte. With hyper only while no request is open. With `pitu-http` always, and the connection ends with [all its requests](configuration.md#the-engine-for-visitors). Only a head may take longer than `idle_seconds`, and its fourth byte tells what it is. |
| Time without an open request | `idle_seconds`, as it is when the last one ends, with its upload and the last byte of its answer. A `PING` does not count as use. |
| Requests that the client drops | A budget of 200 for the connection. Each one costs 1, and each complete answer of an application gives 1 back, up to 200. An answer of Pitu itself gives nothing back. When the budget is used up, Pitu starts no request of this connection. |
| Requests that the client drops before Pitu has seen them | 20 |
| Requests that break the rules of HTTP/2 | 100 |

hyper passes a part of an answer on as soon as one byte of it may leave, and is done with
the request after the last part. So [Pitu counts](../crates/pitu/src/parts.rs) what waits
in hyper, and the place in `max_connections` is free only when nothing does. An answer
whose rest has no room in the windows of the client also keeps its request open, so that
the client can lose this one alone. An answer that had room and then waits, because the
client made the windows smaller, has no request any more. The connection ends unless
30,000 bytes of such answers leave in 60 seconds, whatever other answers do.

After hyper, the bytes go through buffers of the connection: up to 16 KiB in hyper itself,
and a batch, which TLS holds after that. The next batch begins when TLS has none left. A
batch has 16 KiB, and 64 KiB after the socket took 256 KiB without a wait. So 32 KiB of
bodies can wait for a socket without a place, or 80 KiB when a fast client stops, and
the heads of up to 100 answers. That is for each connection, however many requests it had.

An application can answer before it has the whole request. When such an answer is given up,
[its upload ends too](../crates/pitu/src/parts.rs), or else hyper would keep the request.

Bytes count as taken when the socket took them, not when TLS did. TLS keeps up to 64 KiB
for a client who is behind, so Pitu [asks it](../crates/pitu/src/watch.rs) how much left.
When the application has sent all of an answer, `stream_idle_seconds` is over for it, and
only the time for 30,000 bytes counts. The time for the window of the connection stands
still while the socket is full, because no window can open before the client has what waits
there. The time of a single answer runs at a tenth of its speed while the socket is full or
that window is used up. It may only wait for its turn, but an answer that nobody wants must
not keep its place for as long as the client slowly takes another one. `pitu-http` knows
the window of each answer, so there this is only for one whose own window is shut too. The
time of the others stands still, and they end with the connection.

Before Pitu closes a connection it says so (`GOAWAY`) and waits 5 seconds. A request that
was on its way then is answered as usual. If the client dropped or held up too much, it is
refused (`REFUSED_STREAM`), and no application sees it. So the client can safely send it
again on another connection.

With [`visitor_engine`](configuration.md#the-engine-for-visitors) `= "pitu-http"` these
limits hold too, and [more](rfcs/0005-http2-for-visitors.md#limits) that hyper has no
setting for. Then [one task](../crates/pitu/src/server/visitor/http2.rs) serves the
connection with all of its requests, and one timer all limits on time. The place in
`max_connections` is free when the socket took the last byte of the answer, so nothing
waits without one. The upload of a request keeps its own pace, so a slow one still gets
408. If the client dropped or held up too much, the connection ends at once. Its `GOAWAY`
names the last request that Pitu took, and the client can safely send later ones again.

Connections to applications are separate for each site, also when two sites have the same
port. With hyper they are separate for HTTP/1.1 and HTTP/2 clients too. For HTTP/2
they read at most 64 KiB at once, because one client can have 100 responses open. This
is also the largest size for the headers of such a response.

With both engines of our own, an answer waits in the socket of the application and not in
Pitu. At most 16 KiB come with its headers. After that the connection tells each answer
how much of it can leave now, by both windows and by the room in the next write, and Pitu
reads no more than that. An answer that starts before the application has the whole
request has a task of its own, and keeps up to 32 KiB.

The [HTTP/2 tests](../crates/pitu-http/tests/http2/traffic.rs) count the parts the
connection takes from each answer. If either window is shut before the body starts,
the connection asks for no part. If the socket takes nothing, one batch waits and
the connection asks for no more until it leaves. A quiet connection keeps its header
tables and [gives back its buffers](../crates/pitu-http/tests/memory.rs).

HTTP/2 remembers recent header values for as long as the connection is open. hyper
hands these out as parts of its read buffer, so every value kept a whole buffer in
memory. That was the [memory problem](research/engine-prototypes.md#memory-grows-with-busy-http2-connections)
of the prototype. Pitu copies the values of a response before it hands them to HTTP/2.
HTTP/1.1 remembers nothing, so it needs no copy. A
[test](../crates/pitu/tests/server/command.rs) watches the memory of the process.

Pitu answers `Expect: 100-continue` itself, as soon as the application is reached,
and does not pass it on. Over HTTP/2 only the own visitor engine sends the 100. hyper,
the default, sends none there, and the visitor sends the body after a moment by itself.
A `POST`, `PUT` or `PATCH` without a body gets `Content-Length: 0`, because some
applications answer 411 without it.

Trailers, the fields after a body, are dropped in both directions and over both
protocols. They arrive when every decision has been made.

## Automatic certificates

[`acme`](../crates/pitu/src/acme.rs) runs on one thread of its own, with its own
runtime. It works on at most four sites at a time, and a slow issuer never holds
up a request. A new certificate is published like a [reload](#what-cores-share), but with
the routes that are in use. So a handshake finds it like any other certificate, with one
lookup and without a lock.

- **One order.** Pitu makes a new key for each certificate, asks for an order, answers a
  check for each name, and downloads the chain. It writes each step to disk before the
  next one, so a restart goes on with the open order in place of a new one, and
  remembers the names that the issuer refused before it. The note that an order is finished
  comes last. If it is missing, the key of the certificate in use shows which order that was.
- **A check that a restart interrupted.** The issuer can have looked while nobody was there
  to answer. So a name that fails in an order from before a restart gets one new order
  before Pitu goes on without it.
- **A reload at the same time.** The last look at the configuration and the change of the
  file happen while no reload can. After a reload, nothing from the issuer before it
  replaces a certificate.
- **The answer to a check.** The issuer asks for
  `/.well-known/acme-challenge/<token>` over plain HTTP. `proxy::decide` answers only if
  Pitu waits for that token and name, before redirects and later rules. The path is never
  a file. Pitu compares the token with every open one, all in full, so the time of an
  answer says nothing about them. Only such a path takes the lock on the list. Any other
  challenge path goes the normal way.
- **The way to the issuer.** Only `https`, with the authorities of the system, through the
  client of [`pitu-http`](rfcs/0003-pitu-http.md) and one connection for each request. A request
  ends after 30 seconds and an answer after 256 KiB. Redirects are not followed, and an
  issuer cannot send Pitu to plain HTTP. If its directory came from a public address, it
  cannot send Pitu to one inside a network either. Pitu looks at the address that it
  connects to, not at the name. A new certificate must fit its key and names before Pitu
  uses it.
- **Limits of the issuer.** Pauses [grow](configuration.md#automatic-certificates) and have
  a random part. Two certificates for the same names are at least a sixth of their
  lifetime apart, at most six hours, whatever the clock or the issuer says. The clock can
  go back, so a saved time counts as 30 hours away at most. If the issuer is busy, all
  sites wait. A renewal names the certificate that it replaces, which Let's Encrypt does
  not count.
- **Names that were refused.** Before a certificate with fewer names replaces another one,
  Pitu writes what the other names still need into `earlier`, together with what was
  needed until then. For that moment there can be nine of them. When the new one has its
  place, Pitu removes the rest from that file, so a crash at any point loses nothing. If
  the file or its folder cannot be used, for example because other users can write to it,
  Pitu saves nothing there and the log says so. The new certificate is used all the same,
  and the other names keep theirs until a restart. As soon as one certificate covers all
  names again, that file is deleted.
- **Files.** Pitu creates folders with mode `0700` and files with `0600`. Each is written under
  another name, flushed and renamed. The names come from the `id` of a site and a hash of
  the directory address, and never from an answer.

## Cores

Pitu runs one thread with its own single-threaded runtime for each CPU core that
the system gives it. A connection stays on one core for its whole life, with its
requests, timers and connections to applications. So a request never waits for a
lock or a thread of another core.

The main thread only listens for signals, loads revisions and accepts
connections. It [chooses the core](../crates/pitu/src/cores.rs) with the fewest
open connections. When two cores have the same number, the one with fewer open
requests gets the connection. A request counts for as long as it holds a place
in the server limit, including any upload still running after an early answer.

### Why one thread accepts

Linux can also spread connections itself, over one listener for each core with
`SO_REUSEPORT`. It picks a listener from a hash of the addresses and ports, and
does not look at how busy a core is. That is even for thousands of short
connections, but not for a few long ones. The goal is that two cores differ by
less than 15%. This is how often a random spread reaches it, by calculation:

| Long connections | 2 cores | 4 cores | 8 cores |
| --- | --- | --- | --- |
| 8 | 27% | 4% | less than 1% |
| 200 | 77% | 16% | less than 1% |

Pitu asks for room for 4,096 new connections that wait for that thread, on each
address. The system can allow fewer. When the room is full, a new visitor waits
longer or gets no connection.

With one thread that counts, new connections differ by at most one between cores.
Other reasons for this choice:

- **It is the same on Linux and macOS.** On macOS, `SO_REUSEPORT` does not balance
  connections, so development would run different code from a server.
- **A used address stays an error.** With `SO_REUSEPORT`, a second Pitu of the same
  user could start by mistake and quietly take a part of the connections.
- **The cap on connections needs no share for each core.** One place takes the slot,
  and refuses the connection if there is none.
- **A connection never waits behind a busy core** in the queue of its listener, and no
  queue is lost when Pitu stops.
- **systemd can hand over a socket later**, because Pitu needs only one for each
  address.

Each new connection takes one step from thread to thread. Each core updates
its request count when a request starts and ends. One thread can also accept
only so many connections per second. On two cores that is
[not the main limit](research/engine-prototypes.md#one-runtime-for-each-core):
a listener for each core that gives connections away when it has too many took 5%
more new connections per second, and `SO_REUSEPORT` alone took 6% fewer. Servers
with more cores are not measured.

The request count only breaks ties. A core with one busy connection can still
get the next connection before a core with two quiet ones. Existing connections
never move, so the load can stay uneven until more connections arrive.

### What cores share

| Shared by all cores | Own for each core |
| --- | --- |
| Slots for connections, requests and connections to applications | Client connections |
| Places in the queue of a restarting application | Unused connections to applications |
| The revision in use and its version, with the certificates | A reference to that revision, and one to its settings |
| The keys for session tickets | |

Slots are atomic numbers, so every limit is exact for the whole process. Each
number has its own cache line, so two cores do not slow each other down by
changing different ones.

- **Requests.** A request has its slot until its answer and its body are both over. An
  application can answer an upload early and go on reading it, and both need their
  sockets for as long as that takes. A WebSocket has the slot of its request.
- **Connections to applications with hyper.** Each core keeps its own unused ones, at most
  30 seconds. A quiet site can thus have one unused connection for each core in
  place of one. Every core can close those of the others.
- **Connections to applications with `pitu-http`**, the default of
  [`application_client`](configuration.md#the-client-for-applications). A core never
  looks at the connections of another one, so keeping one needs no lock. Each core keeps at
  most its share of `max_connections` and never less than 4. If all cores together
  have too many, a core does not keep the next one, and closes some of its own at its
  check every 5 seconds. Until then there can be more than `max_connections`. The
  same check closes connections that were unused for 30 seconds, that the application
  closed, and those to a port that their site does not have any more.
- **Room for a new connection to an application.** It counts before Pitu opens it. If there
  are more than `max_connections` then, or the system lets Pitu open no more files, Pitu
  first closes the connection of this core that has been unused for the longest time. If
  this core has none, it asks the others. A core that was asked is not asked again before it
  answers, so many requests at once do not wake it each time, and a busy core keeps nobody
  from the others. A request waits for them 50 ms at most, and not at all if no other core
  can have an unused connection. If nobody made room, there is one more try to connect. All
  of this together ends after `connect_seconds`, and then the client gets 502. A request on
  a connection that was kept does none of this. One limit is known: with
  `application_client = "hyper"`, the oldest unused connection can belong to a core that is
  busy for long. Pitu waits 50 ms for it at each try, so the time can end although another
  core has unused connections too.
- **Turns with `pitu-http`.** Requests over HTTP/1.1 let the others that are ready go
  first, once before they are written to the application and once before the answer.
  So requests that arrive together leave together, and
  [one wake-up of the application serves several](research/engine-prototypes.md#small-answers-over-http11).
  With more than 128 client connections for each core, and over HTTP/2, this would
  only cost time, and nobody waits.
- **Uploads with `pitu-http`.** The parts that have arrived go to the application
  [together](../crates/pitu-http/src/outgoing.rs), because each write costs more than the
  bytes in it. What is there at once leaves together up to 64 KiB, and an upload with less
  than 32 KiB looks for more in another turn. While at most 16 uploads run on the core,
  both limits are 128 KiB. With more uploads that would need too much memory. At most 8
  parts leave together. The last one goes along as a whole, so there can be almost one part
  more than the limit. Over HTTP/1.1 a part has up to 64 KiB with our own engine and about
  `header_kib` with hyper. A turn that brings nothing new ends this, so nothing waits for
  the client.
- **Reload.** Pitu publishes the new revision and then a new version number. A core
  compares the number at every request, and a request starts with one revision.
  After looking for a file, it keeps only the settings of that revision, without
  the open folders. For PHP it also keeps the real path of the release with its
  socket and queue. After a reload has finished, no core starts a request with the
  old revision.
- **Stop.** All cores drain at the same time, within one limit of 30 seconds.
- **Failure.** Pitu opens every address and starts every core before it accepts a
  connection, and exits if one of them fails. A panic in a request ends only its
  connection. If a core itself stops, the process exits with an error, so that a
  service manager can start it again. It never goes on with fewer cores.

Pitu uses fewer cores if it may open very few files: one for every 64.

## Switching releases

Suppose the current release listens on port 8001. The agent starts a
candidate on 8101 before requesting a switch. Both processes must remain
available while Pitu decides which port should receive new requests.

```mermaid
sequenceDiagram
    participant Agent as Sokmo agent
    participant Pitu
    participant Old as Current release (8001)
    participant New as Candidate (8101)
    Agent->>Pitu: Switch example.com to 8101
    Pitu->>Old: Begin draining idle connections
    Pitu->>New: GET /up with Host example.com
    alt Healthy
        New-->>Pitu: 200 OK
        Pitu->>Pitu: Switch new requests to 8101
        Old-->>Pitu: Finish outstanding responses
        Pitu->>New: Verify /up through the active route
        alt Verification succeeds
            Pitu-->>Agent: Switched and drained, safe to stop 8001
        else Verification fails
            Pitu->>Pitu: Restore 8001 for new requests
            Pitu-->>Agent: Rolled back, report failed check
        end
    else Unhealthy or timed out
        Pitu->>Pitu: Resume normal use of 8001
        Pitu-->>Agent: Switch rejected, 8001 still active
    end
```

Draining starts by retiring idle upstream connections. The current release
continues to accept requests until the candidate passes its check. At that
point Pitu publishes the new port in one step and stops assigning work to
the old release. It never retries an in-flight write against the new one.

A drain timeout must leave the old process running and tell the agent that
requests are still active. The agent owns process shutdown. After rollback,
the same rule protects requests already sent to the candidate.

## Configuration flow

The [example file](../examples/pitu.toml) describes two independent sites.
The first entry adds an alias and a name that redirects.

```toml
[[sites]]
host = "example.com"
aliases = ["example.org"]
redirect_from = ["www.example.com"]
port = 8001
```

`example.com` and `example.org` both select port 8001. Only
`www.example.com` redirects. Both lists can be left out. The schema accepts a
port between 1 and 65535. It has no field for a remote address.

Run `cargo run -p pitu -- --check examples/pitu.toml` to validate the
complete file. The checker rejects unknown fields, empty site lists,
numbers outside their range, invalid DNS names and name collisions, including
names that redirect.
An error gives the file, line and column.
It checks certificates, site folders and maintenance pages on disk. Only [`--server`](configuration.md#checking-the-server)
checks the open file limit, binds and releases addresses without listening,
connects to applications and PHP-FPM, and checks [DNS for automatic certificates](configuration.md#dns-for-automatic-certificates).
The server check skips public name advice and DNS lookups for sites with
their own certificate files. For automatic certificates it asks the system
resolver, flags addresses a public issuer cannot reach and tests the others
by binding without listening. Only the text report groups DNS findings.
Neither check sends an application request or starts the certificate manager.

For a reload, the agent will write a complete TOML revision to a temporary
file, validate it and rename it into place. Pitu will then call
[`Live::reload`](../crates/pitu/src/live.rs), which parses the revision and
builds a complete routing table before publishing it. An invalid configuration
leaves the previous revision active. If a public folder cannot be opened,
Pitu keeps that site's previous folder and port together when building the
routes. Other sites get their changes. Existing requests finish using the
revision they started with. The experimental server
reloads on `SIGHUP` and prints the result. A reload cannot change the addresses
that Pitu listens on, because opening and closing them can fail halfway.
The agent must persist a successful release's port so a restart uses the
same upstream.

## Why requests fail

[`failures`](../crates/pitu/src/failures.rs) has the list of reasons and decides what the
log says about them. [The guide](configuration.md#when-a-request-fails) has each line.

- **One entry for each site, reason and number.** The number is the port, or
  `max_connections`. The first three failures have a line, and the others of that minute
  are counted. The entry goes away after a minute without that failure. So memory depends
  on the configuration and not on the visitors. There are at most 10,000 entries, because
  very many sites can fail together, and reloads can bring new ones while nobody reads the
  log. All others share one. If new visitors cannot be accepted, there is always a place
  for that, with one line and no count. It would be the number of tries.
- **Requests never write.** They change the entry, and a thread of its own writes the
  lines. It holds the lock only while it takes them, and sorts and writes them without it.
  If whoever reads the log stands still, three lines for each entry wait, and the count
  goes on.
- **All messages of a running server take this way**, also those about a reload, a
  certificate and the stop. One that wrote by itself would wait for the same log. At most
  1,000 of them wait, and later ones are lost. Once 500 wait, Pitu drops further lines
  from PHP. The writer takes the count of missing messages with the queue and writes it
  in place of the first missing message. This line takes no place in the queue. A stop
  waits at most one second for the last lines. Lines that the disk refuses are lost,
  because Pitu does not try them again.
- **Nothing of a request is in a line.** The site and the numbers come from the
  configuration.
- **The first complete answer after a failure** on an application port has a line of
  its own, with the same limit as a failure. The site keeps its mark until the log
  accepts the line or counts the answer. If there is no room for the entry, the next
  complete answer tries again. A reload keeps the mark only for the same site
  and port. When no application has a mark, an answer checks one atomic count and
  skips the log.

- **Each reason has a counter.** The entry and the counter change in one place, so the
  limit on lines leaves nothing out of the count. A reader takes the numbers without the
  lock of the log. They have [fixed names](rfcs/0013-metrics.md#why-requests-failed) and
  no site.

The access log ([#18](https://github.com/sokmo-io/pitu/issues/18)) can use the same list.

## Metrics

The server counts how often a rule finds no room in the [rate table](#rate-limits),
how many messages the log had no room for, and how often each
[reason for a failure](#why-requests-fail) came up.
Only tests collect [per-site metrics](rfcs/0013-metrics.md) today.
Each [`SiteMetrics`](../crates/pitu/src/metrics.rs) row covers one site on
one worker. A reload keeps the counters of each site whose `id` stays in use.
A request still in flight keeps its own row, so it cannot change the counters
of a site that leaves and returns. Aliases and redirects share its counters.
An unknown host must never create a series.

An answer adds one status and one end, even when dropped. A 200 can
count alongside `application` if the source breaks off halfway through.
A clean end means the visitor engine took the whole answer. It says
nothing about how much reached the visitor. Without a clean end, a
single proven cause wins and conflicting causes give `unknown`. Dropping
an open body counts as `left` unless another cause is known or the last
part might have been final. Cancellation without a head or a known
cause counts as `unknown`.

The row also counts request and response body bytes and elapsed
microseconds. Each answer goes into one latency bucket with an inclusive
limit from 100 µs to 5 minutes, or the overflow bucket. The sum of the buckets
gives the request count. All counters and sums saturate at the largest
unsigned 64-bit value. The planned reader will take differences between
totals.

## Security model

- **Process privileges.** Prefer systemd socket activation for ports 80 and
  443 so Pitu can start as its own unprivileged user. Where Pitu binds
  directly, grant only `CAP_NET_BIND_SERVICE` for binding, drop that
  capability and handle traffic as the dedicated Pitu user.
- **Local control.** Restrict the configuration files and release API to
  Pitu and the Sokmo agent. The proposed API uses a Unix socket with file
  permissions. Public listeners expose neither release controls nor metrics.
- **Site boundaries.** Only the agent assigns application ports. Loopback
  alone cannot distinguish a site from another local service. The agent
  must verify port ownership before requesting a switch. Certificate keys are
  in `/var/lib/pitu/certs` and `/var/lib/pitu/acme`, outside site directories. Pitu refuses a key that other
  users can use, and no message contains any part of one.
- **Files.** Pitu opens a file only from the open public folder of the site and
  never through a link. The user of a site cannot lead it to a folder of
  somebody else ([RFC 0008](rfcs/0008-public-files.md)).
- **PHP.** Whoever can open the socket of PHP-FPM can run code as the site, so only
  Pitu and the site may have that right. Pitu uses a socket only if nobody but root and
  Pitu can change the way to it. It always runs `index.php` of the public
  folder, and no header can change a setting of PHP ([RFC 0009](rfcs/0009-php-fpm.md)).
- **The queue of PHP.** [`turns`](../crates/pitu/src/turns.rs) decides who is next when all
  processes are busy, without a socket. One visitor cannot fill the queue, and gets no further
  process while requests that they [dropped](rfcs/0009-php-fpm.md#the-queue) hold half of them.
- **Uploads on the disk.** Large bodies for PHP are in files without a name, in a
  folder that only Pitu can open. No name has anything of a visitor in it. All of
  them together leave about 1 GiB of the disk [free](rfcs/0009-php-fpm.md#uploads).
- **Rust code.** Every crate inherits `unsafe_code = "forbid"`. This covers
  Pitu's own code. Dependencies need separate review and advisory checks.

See [RFC 0001](rfcs/0001-pitu.md) for the alternatives, rollout criteria
and unresolved details.
