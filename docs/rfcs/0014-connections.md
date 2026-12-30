# RFC 0014 — Connections

**Draft**, 30 December 2026 · [Issue 35](https://github.com/sokmo-io/pitu/issues/35) · [Phase 2](../roadmap.md#phase-2-sokmo-integration)

**Nothing of this is built.** The examples are proposals. A shop on one server should still need only [a host and a port](../../crates/pitu-config/src/lib.rs). It should pay nothing for reading a load balancer's header, looking for a socket or counting requests a second time.

A connection arrives before Pitu knows the shop. A request names the shop. Only then can Pitu choose the application. Put each setting where Pitu first knows enough to use it, as in [RFC 0004](0004-site-settings.md#principles).

## From a load balancer

**May an HTTP header change the visitor named by the balancer?** I propose that the PROXY header settle the address for the whole connection. Build this **later**, when a server has a load balancer that passes TCP through to Pitu. A server that takes connections directly gains nothing.

```toml
[server]
http = ["[::]:80"]
https = ["[::]:443", "192.0.2.10:8443"]

[[server.proxy_protocol]]
listen = "192.0.2.10:8443"
from = ["balancers"]

[networks]
balancers = ["192.0.2.20", "192.0.2.21"]
```

Here only port 8443 requires a PROXY header, even for a health check. Accept v1 and v2 there. Without an entry a listener goes straight to HTTP or TLS. Never look at the first bytes to decide whether to trust the sender.

Each entry must name exactly one address and port in [`http` or `https`](../../crates/pitu-config/src/limits.rs). A wildcard must match as written. A second entry for the same listener is an error. The entry opens no address. Refuse it with [`--listen` or `--listen-https`](../../crates/pitu/src/main.rs), which replace the file's listeners.

Require a nonempty `from` of [network names](../../crates/pitu-config/src/networks.rs). Refuse unknown names, empty lists, repeated addresses and ranges wider than one address. Give each balancer an address only it can use. It must write the header itself and open a fresh connection for each visitor. Anyone who shares that source address would have the same right.

### Before HTTP or TLS

1. Keep the rule with the listener in [Server::serve](../../crates/pitu/src/server.rs). Compare the actual TCP peer with its list before reading. Compare mapped IPv4 as IPv4. An unlisted peer gets a silent close, even if a site trusts it for HTTP.
2. Take one place in `max_connections` at accept. While waiting for the header, limit pending connections from that balancer to `max_connections_per_ip`. Keep this count separate. Give the connection to a [core](../../crates/pitu/src/cores.rs) immediately. The next accept never waits for a header.
3. On that core read exactly one header before [Gateway::connection](../../crates/pitu/src/server/gateway.rs) starts HTTP or [the TLS handshake](../../crates/pitu/src/server/secured.rs). Give it `header_seconds` from accept, including silence. A byte buys no more time. Read only as far as the end of the header. The first request or handshake may follow in the same write.
4. Exchange the pending place for a [Visitor::connect](../../crates/pitu/src/load.rs) place at the stated source, keeping the same server place throughout. Apply `max_connections_per_ip` even if [Router::is_proxy](../../crates/pitu/src/routing.rs) recognises that source. Keep both places until the connection closes.

If a place is full, close silently. On any failure or stop give back every place taken. Ordinary listeners keep [Entrance::new](../../crates/pitu/src/server.rs), including its exception for peers trusted by any site.

| What arrives | What Pitu does |
| --- | --- |
| v1 | Require `PROXY TCP4` or `PROXY TCP6`, source and destination of that family and two decimal ports, with single spaces and a final CRLF. Allow at most 107 bytes including CRLF. |
| v2 | Require the binary signature, version 2, command `PROXY` and stream transport over IPv4 or IPv6. Require at least 12 or 36 bytes respectively after the 16-byte head, and at most 1,024. Read lengths and ports in network byte order. |
| No header, plain HTTP or TLS first, wrong signature or version, incomplete, late, too long or malformed header | Close without an HTTP answer or TLS handshake. Refuse an impossible length as soon as it is known. Never allocate from it or try plain HTTP. |
| v2 `LOCAL` | The balancer speaks for itself, usually for a health check. The [protocol](https://www.haproxy.org/download/3.0/doc/proxy-protocol.txt) says that this must be accepted. Skip the rest of the header and use the balancer's own address as the visitor. |
| v1 `UNKNOWN`, UNIX, unspecified or unknown family, datagram, unknown command | Close the same way. Never substitute the balancer's address. |
| v2 extensions (TLVs) after the addresses, including a claim about TLS | Skip them unread, up to the length above. Balancers add them on their own. Pitu believes none of them. |

Require both ports in 1 to 65535. Reject unspecified or multicast addresses. Use the source address and port for the visitor. Validate the destination but never let it choose a listener, site, scheme or port. A balancer may have forwarded to a different address.

### Who the application sees

Keep the peer and the stated source distinct in [Origin](../../crates/pitu/src/server/gateway.rs) and [Peer](../../crates/pitu/src/forwarding.rs). On ordinary listeners [Client::of](../../crates/pitu/src/client.rs) lets a site's `trusted_proxies` supply the visitor and scheme. On a PROXY listener ignore `X-Forwarded-For`, `CF-Connecting-IP` and `X-Forwarded-Proto` even when the stated address is itself trusted. Leave a second PROXY header to HTTP or TLS to reject.

Use Pitu's TLS handshake for HTTPS. Use the listener port and the validated Host as for a direct request. [Replace forwarding headers](../../crates/pitu/src/forwarding.rs) from those facts. Use the same visitor for [access and rates](../../crates/pitu/src/proxy.rs), both request limits, logs and [PHP's `REMOTE_ADDR` and `REMOTE_PORT`](../../crates/pitu/src/server/php.rs). Keep the real peer for diagnosing the balancer. Adding it to this listener gives it no rights on any other listener.

**Reload.** Extend [Config::check_reload](../../crates/pitu-config/src/lib.rs) to compare each listener and its resolved set of senders. Adding or removing the rule or changing the set needs a restart, even through an edit to `[networks]`. Reordering is harmless. A refused reload leaves the old rules in force. An ordinary reload cannot change who opened a connection.

**Cost and proof.** Select the reader once per listener. Ordinary connections need no extra read, timer, buffer or address search. Table-test the two formats at every split and length boundary. Advance a test clock for silence and trickled bytes. For arbitrary input, only a listed peer on the right listener with a complete valid header can supply a PROXY source. Check the untouched tail byte for byte.

Send the same claim to a plain listener, from an unlisted peer and through a listed balancer. Try conflicting HTTP headers on two sites, mapped addresses, a second header, TLS and concurrent HTTP/2 streams. Check what the application receives, who spends the allowance and that a slow balancer leaves other listeners answering.

## An HTTP application on a Unix socket

**Who says which user owns the site?** I propose that the person who writes the file give the numeric user id of a dedicated site account. Build this **later**, when the installer can give each site that account and a private directory. A PHP-FPM site already has [its own way to name a socket](../../crates/pitu-config/src/lib.rs).

```toml
[[sites]]
host = "shop.example.com"
socket = { path = "/run/shop/http.sock", uid = 1001 }
```

Require exactly one of `port`, `socket` and `php`. There is no default socket. This one speaks HTTP/1.1. It needs no `public` folder. Keep [path overrides](../../crates/pitu-config/src/rules.rs) to ports for now. A path without an override goes to the site's application.

Require both fields. Refuse a relative path, an empty component, `.`, `..`, a zero byte or a path over [107 bytes](../../crates/pitu-config/src/lib.rs). Require a positive Linux uid. Refuse Pitu's own account or an HTTP socket or uid shared between sites. A name in a request can never supply part of the path.

Keep [Config::check_ports and check_open](../../crates/pitu-config/src/lib.rs) for every site and path port, including wildcard listeners and [the addresses actually opened](../../crates/pitu/src/main.rs). Keep the [TCP check for a connection to itself](../../crates/pitu/src/server/application.rs) too. A Unix path has no port to compare. Refuse any socket reserved for Pitu, including [the proposed metrics socket](0013-metrics.md#the-socket), or used for PHP-FPM. Check resolved names and file identities as well as spelling.

### Who can change the socket

For PHP-FPM, [place_of](../../crates/pitu/src/files/folder.rs) checks that root or Pitu owns the directories and links on the way, and that nobody else can write in those directories. Only the final socket may be missing. For a present socket it checks the file type and leaves the socket owner's uid unchecked. [Gateway::open_php](../../crates/pitu/src/server/php.rs) also checks after connecting whether a reload gave the socket away.

Leave that rule alone. An HTTP application must be able to replace its own socket on restart. Check the following separately on Linux.

- Walk from `/` without following links. Require root or Pitu to own the ancestors and the site uid to own the immediate directory. Refuse group or other write permission on any directory. Give Pitu search permission and permission to connect. Keep other site accounts out.
- On **each attempt** open the socket name relative to the checked directory with `O_PATH` and `O_NOFOLLOW`. Require a socket owned by the site uid. Connect through the held descriptor's `/proc/self/fd` name and require the same uid from the connected peer before sending any byte. A second lookup by the original name would let a replacement slip between check and use.
- Prove that the connection reaches the held socket even during replacement. Where that or the peer check cannot be guaranteed, refuse the setting. Never fall back to an unchecked path or port.

Do the walk away from the network threads with bounded work and a deadline. Include temporary descriptors in [Config::fit_open_files](../../crates/pitu-config/src/limits.rs) when a socket is configured. Bound the number of walks even when a caller gives up.

### Sending a request

Give [Destination](../../crates/pitu/src/proxy.rs) and [Owner](../../crates/pitu/src/server/gateway.rs) three distinct choices. Today `Gateway::receiver` takes the absence of a port to mean PHP and `Owner` uses port zero for it. A Unix HTTP request must never enter that branch.

Use [Gateway::reach](../../crates/pitu/src/server/application.rs) for the application place and connect deadline. Give the checked stream to [pitu-http](../../crates/pitu-http/src/connection.rs) through [exchange.rs](../../crates/pitu/src/server/exchange.rs), or to hyper through [Reported](../../crates/pitu/src/server/reported.rs) and [Gateway::connect](../../crates/pitu/src/server/application.rs). Skip TCP options. Keep WebSocket upgrades with [pitu-http](../../crates/pitu/src/server/exchange.rs) and the [refusal of a 101 with hyper](../../crates/pitu/src/server/application.rs).

For the first version open a fresh Unix connection per request. Bypass both idle pools on taking **and** returning a connection. A new process can have the same path. Port sites keep their pools and do no extra directory or credential checks.

| What went wrong | What the visitor gets |
| --- | --- |
| Only the socket is missing, or nobody listens | Wait as for a restart, using [Wait::pause](../../crates/pitu/src/server/transfer.rs) and the site's share of [Waiting](../../crates/pitu/src/load.rs). With no place, zero wait or `restart_wait_seconds` spent, give 502. |
| Missing directory, link, wrong type or owner, permission denied, unknown peer, reassignment or any other failure to open the socket | 502 at once. Send no request and do not retry. |
| `connect_seconds` spent, including the walk | 502. Once connected, keep [the application failures](../../crates/pitu/src/failures.rs), including 504 for a late response head. |
| Request bytes may have left | Never repeat the request. A broken answer before the head gives 502. After the head, cut the answer short. |

**Reload.** Check the directory and any present socket at startup and in [Live::reload_with](../../crates/pitu/src/live.rs) before publication. Refuse to start with an unsafe path. On reload refuse the revision and keep the old one. Allow a missing final socket for a restart. Publish the application and its public folder together. Extend [Folders::try_open and use_ports](../../crates/pitu/src/files/folder.rs) to refuse a change that would pair old files with a new socket.

Give the route a new identity when its site, path or uid changes or disappears. Check it after every dial and before handing the stream to either client. A waiting request that lost its route gets 502, even if the name has since come back. An exchange already handed over finishes on its own connection.

**Proof.** Test a restart, a stalled walk, a full queue, a path port back to Pitu, links at each level, a regular file, other owners and a change of site during a dial. Replace the socket between every pair of checks. The other account must receive no request bytes. Run uploads and early answers through both clients and check that cancelling releases the places and files.

## One visitor on one site

**Does the owner want to limit open requests or open TCP connections?** I propose **open requests, now**. One visitor can tie up a small Laravel pool with slow requests while another site has work to do. This would change the unit in [issue 35](https://github.com/sokmo-io/pitu/issues/35). It would leave idle connections under the server limit alone.

```toml
[[sites]]
host = "shop.example.com"
port = 8001

[sites.limits]
max_requests_per_ip = 8
```

[Entrance::new](../../crates/pitu/src/server.rs) has no Host. [Gateway::answer](../../crates/pitu/src/server/gateway.rs) looks up the site afresh on each request. A later request can name another site. [HTTP/2](../../crates/pitu/src/server/visitor/http2.rs) can have several requests open together. Charging the connection to the first site would miss the others.

Without this key only [the server limits](../../crates/pitu-config/src/limits.rs) apply. Require a positive integer lower than `server.max_requests_per_ip`. Refuse equality, a higher value, a path setting or a site `max_connections_per_ip`. Check both values together on every reload.

### Taking a place

1. Keep the order in [Gateway::receiver](../../crates/pitu/src/server/gateway.rs). A full server gives 503 before lookup. [The proxy decision](../../crates/pitu/src/proxy.rs) finds the site and visitor. A rate refusal keeps its 429 and wait. Then [Place::count](../../crates/pitu/src/server/transfer.rs) checks the server's open requests for that visitor.
2. If those checks pass and there is a site with a limit, take one more place. Count by [Site::id](../../crates/pitu-config/src/lib.rs) and [counted](../../crates/pitu-config/src/networks.rs) on the final client address. All aliases and paths share it. Mapped IPv4 counts as IPv4 and IPv6 by /64. People behind one office address share the allowance.
3. Count every remaining request with that owner, including redirects, challenges, refusals, files, PHP and HTTP. When this visitor has no place left at the site, give [429 with `Retry-After: 1`](../../crates/pitu/src/server/reply.rs) immediately, before opening a file or joining a PHP queue. Give back the request places before answering. Keep any rate allowance already spent. Close HTTP/1.1 after the answer. On HTTP/2 refuse only that stream.

Keep one table per limited site across all cores. Hold its lock only to take or return a place. Remove the address at zero. Every live entry needs a server request place. A site without the key needs only the check for the setting, with no table lookup, lock or allocation.

Keep the guard in [Place](../../crates/pitu/src/server/transfer.rs). Retries use it once. Return it with the server place after both upload and [reply](../../crates/pitu/src/server/reply.rs), also on timeout or cancellation. A [WebSocket](../../crates/pitu/src/server/tunnel.rs) keeps it to close. [PHP work left behind](../../crates/pitu/src/server/php.rs) keeps no visitor place.

**Reload.** Publish the table with [the routes](../../crates/pitu/src/live.rs). Reuse it for the same site id across consecutive revisions with a limit. Apply the new number to new requests, including on old connections. Lowering it ends no work. Refuse until the count falls below it. Removal leaves old guards to drain. A newly limited or returning site starts empty. Requests admitted without a count cannot be counted afterwards.

**Proof.** Hold the last place and request the same site by an alias and a different site from the same address. The alias gets 429. The other site must finish before the first lets go, provided both server limits have room. This reserves no server capacity. Test across cores, through trusted proxies, with both IP families and interleaved streams. For every order of admission, reload, reset and drop, check the count against live guards and that draining leaves no entries.

## Checking a change

Keep unknown keys as errors. Add each key to [pitu-config](../../crates/pitu-config/src/lib.rs) only when it works. Give errors the [location](../../crates/pitu-config/src/check.rs) of the offending value.

| Command | What to add |
| --- | --- |
| [`pitu --check pitu.toml`](../../crates/pitu/src/check.rs) | Validate all three settings. Report local socket problems as advice without connecting. A different machine or user may run the check. |
| [`pitu --check pitu.toml --server`](../../crates/pitu/src/check/server.rs) | Keep the [bind check](../../crates/pitu/src/check/ports.rs) for each listener. It cannot prove who sends the header. Check the file allowance and the socket as the service user. Connect once per safe target under the probe deadline, verify the peer and close without sending. Report a missing or unsafe socket as an application error. A site limit needs no traffic. |
| [`pitu plan`](../../crates/pitu/src/plan.rs) | Show the listener rule change and restart requirement, a distinct Unix HTTP destination and changes of socket or uid, and the old and new site limit. Keep sender lists, paths and uids private in [text](../../crates/pitu/src/plan/text.rs) and JSON. [Route questions](../../crates/pitu/src/plan/questions.rs) still ask about a direct GET, without simulating a balancer, live counts or a dial. |

Table-test bad settings, including very long lists and paths, and check the location in both reports. Compare the plan in text and JSON with a real reload. Change just the senders in a named network, just the uid and just the server limit. Check that a refused revision changes no route, trust or count.

### Metrics

[Live::with_metrics](../../crates/pitu/src/live.rs) enables the index for tests and benchmarks. Follow [RFC 0013](0013-metrics.md). Include a pending header on the visitor side of the [connection gauges](../../crates/pitu/src/metrics/server.rs) and a Unix dial on the application side. Never count either twice.

Count a rejected PROXY header or unlisted peer once in a separate server total. There was no HTTP request to refuse. Use [the site's guard](../../crates/pitu/src/server/observation.rs) and [status counts](../../crates/pitu/src/metrics.rs) for a socket failure or a site 429. Give the site limit its own refusal count so the owner can tell it from rate refusals. Never label a count with an address, path or uid.

## Steps

Each step can merge alone. Keep unfinished work behind tests. For each setting add the checks, plan, example, reference and changelog with the setting. Run the socket tests on [all four engine pairs](../../crates/pitu/tests/server/support.rs). [Measure](../benchmarks.md#test-bed) before and after each change on the request path. Publish [runs](../../bench/results/) with the feature off and on, including a busy shop beside a quiet one. A slowdown on an ordinary server means the change needs more work.

1. Agree on the unit. Test the site table and the lifetime of a place across cores and reloads.
2. Add the site limit, its refusal count and the two-site tests.
3. Agree on one source of the visitor address. Test the two pure PROXY readers and the rule for choosing that address.
4. Add the listener rule, admission before TLS, the server count and tests on mixed listeners.
5. Agree on the site account. Prove the socket walk and peer check on Linux with two accounts.
6. Separate the three destinations in tests. Exercise both HTTP clients with a checked Unix stream and no reuse.
7. Add the socket setting, the server probe and the tests for a restart and a change of owner.
