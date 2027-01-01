# RFC 0004 — Settings for limits, trusted proxies, paths and access

**Accepted** on 22 December 2026 · [Pull request](https://github.com/sokmo-io/pitu/pull/26) · [Tracking issue](https://github.com/sokmo-io/pitu/issues/10) · Slice 3 of the [phase 1 plan](../plans/phase-1.md)

## Problem

A site today has a host, aliases, a `www` redirect and a port. Seven slices of phase 1 need more: limits, trusted proxies, path rules, access rules, rate limits, response rules and maintenance mode. If each slice invents its own shape, the file ends up with several ways to say the same thing, and nobody can tell which rule wins.

The rules also protect sites. A path rule that a client can avoid by spelling the path differently is worse than no rule, because the owner believes the page is closed.

## Principles

1. **A setting lives where Pitu first knows enough to use it.** Before the headers arrive, Pitu does not know the site. Limits on connections and headers therefore belong to the server. Everything else belongs to a site or a path.
2. **Protection adds up. Everything else is replaced.** Every block, access rule and rate limit that matches a request applies. Each other key is resolved on its own: the longest matching path that sets it, then the site, then the default.
3. **Safe without any settings.** A file with only a host and a port gets limits, security headers and the sensitive path list.
4. **No hidden lists and no "unlimited".** Address ranges are in the file. Every limit has a number, a lowest and a highest value.
5. **A key exists only when it works.** Each slice adds its own keys. Unknown keys stay errors, so an older Pitu refuses a newer file and keeps the last good one. It never ignores a rule it does not understand.

## The file

This example uses every table. Only `host` and `port` are required. The password hash is shortened here.

```toml
[server]
http = ["[::]:80"]
https = ["[::]:443"]
max_connections = 10000
max_connections_per_ip = 200
header_seconds = 10
header_kib = 32
idle_seconds = 60

[networks]
cloudflare = ["173.245.48.0/20", "2400:cb00::/32"]
office = ["203.0.113.0/24"]
blocked = ["198.51.100.0/24"]

[[sites]]
id = "shop"
host = "shop.example.com"
aliases = ["shop.example.org"]
redirect_from = ["www.shop.example.com", "old-shop.example.com"]
port = 8001
trusted_proxies = { from = ["cloudflare"], header = "cf-connecting-ip" }

[sites.limits]
body_mib = 64
connect_seconds = 5
response_seconds = 300
stream_idle_seconds = 3600
restart_wait_seconds = 10

[sites.access]
deny = ["blocked"]

[sites.rate]
requests = 600
per_seconds = 60
burst = 100

[sites.response]
hsts_seconds = 31536000
compress = true
immutable = ["/build/assets"]

[[sites.paths]]
prefix = "/app"
port = 8080

[[sites.paths]]
prefix = "/apps"
port = 8080
limits = { body_mib = 1 }

[[sites.paths]]
prefix = "/internal"
block = true

[[sites.paths]]
prefix = "/horizon"
access = { allow = ["office"], users = ["admin"] }

[[sites.paths]]
prefix = "/login"
rate = { requests = 10, per_seconds = 60, burst = 5 }

[[sites.paths]]
exact = "/up"
public = true

[[sites.users]]
name = "admin"
password = "$argon2id$v=19$…"

[sites.maintenance]
page = "/var/lib/pitu/pages/shop.html"
retry_after_seconds = 300
secret_sha256 = "…"
```

Names carry their unit, so no value needs a parser of its own and nobody has to guess between seconds and milliseconds.

## Server

| Key | Default | Range | Meaning |
| --- | --- | --- | --- |
| `http`, `https` | `[::]:80`, `[::]:443` | 1 to 16 addresses each | Where Pitu listens. `[::]` also accepts IPv4. |
| `max_connections` | 10,000 | 1 to 1,000,000 | Client connections in total, and also open requests in total. A request above it gets 503. |
| `max_connections_per_ip` | 200 | 1 to 1,000,000 | Client connections from one client address. An IPv6 client counts by its /64 network, here and in rate limits. |
| `header_seconds` | 10 | 1 to 60 | Time to finish the TLS handshake, and to send the request line and headers, counted from the first byte |
| `header_kib` | 32 | 8 to 256 | Size of the request line and headers together |
| `idle_seconds` | 60 | 1 to 600 | Time a connection stays open without a request |

**Open files.** One request can need two sockets, one to the client and one to the application, and a large upload to a PHP site a file too. At startup Pitu raises its own limit on open files as far as the system allows. If that is still too low for twice `max_connections`, or three times with a PHP site and the `processes` of each pool, Pitu lowers the default and logs it, but refuses a number that the file states. A reload repeats the check.

**HTTP/2.** One connection can carry many requests, so a cap on connections alone does not bound memory. Pitu allows 100 open requests per connection and buffers at most 64 KiB for each. hyper's own defaults, 200 requests with 400 KiB each, add up to 78 MiB for one client. These numbers are not settings.

**Timers.** hyper has one timer for HTTP/1.1 that covers both waiting for a request and reading its headers, and none for HTTP/2. Pitu therefore runs its own. An HTTP/2 connection without an open request closes after `idle_seconds`.

The `--listen` option stays for development and replaces `http`.

A reload applies every key except the addresses. A reload that changes an address is refused with a message that says to restart Pitu. Opening and closing listeners during a reload can fail halfway, and the panel never changes them.

**Connections from a trusted proxy do not count towards `max_connections_per_ip`.** A proxy opens many connections for many people. Pitu cannot know the site when it accepts a connection, so an address counts as a proxy when any site trusts it. The cap arrives in slice 9 together with trusted proxies. Before that, it would lock out the visitors of every site behind a proxy.

> **Added on 26 December 2026, with slice 9.** The cap leaves a gap: one visitor behind a trusted proxy could fill all of `max_connections`. A second key closes it, `max_requests_per_ip`, with a default of 1,000 and a range of 1 to 1,000,000. It counts the open requests of one visitor, whoever opened the connection, and answers 429. It counts visitors without a proxy too, because over HTTP/2 one of them can have 100 requests on each of 200 connections. A proxy that does not name the visitor counts as one visitor itself. It gets no exemption, because the published ranges of a CDN can have others in them than its own proxies.

## Networks

`[networks]` gives names to lists of address ranges. Sites refer to the names. A bare address such as `203.0.113.7` means that one address.

- IPv4 addresses that arrive as `::ffff:203.0.113.7` are compared as IPv4.
- A range with host bits set, such as `203.0.113.7/24`, is an error, because the writer may have meant one address.
- A range written in the mapped form, such as `::ffff:203.0.113.0/120`, is an error, because it would never match.
- A name that no list defines is an error. An empty list is an error too. A list that no site uses is fine.
- `0.0.0.0/0` and `::/0` are refused in `trusted_proxies`.

> **Changed on 26 December 2026, with slice 9.** In `trusted_proxies`, everything wider than `/8` for IPv4 and `/16` for IPv6 is refused, because `0.0.0.0/1` and `128.0.0.0/1` together are the whole internet too. Private ranges are allowed as a whole, also `fc00::/7`.

There is no built-in Cloudflare list. The agent downloads the published ranges and writes them into `[networks]`. This answers an open question in [RFC 0001](0001-pitu.md#open-questions): an update that fails validation is refused like any other revision, and the old ranges stay.

> **Added on 26 December 2026.** Without Sokmo there is no agent. A [script](../../examples/cloudflare-networks.py) compares the list in the file with the published one and reports the difference. It changes nothing, because whom a server trusts is a decision of its owner.

## Sites

`id` names the site in logs, metrics and the release API. It is optional and defaults to `host`. The agent sets it, so changing a domain does not start new metrics. It uses lower-case letters, digits, `-` and `.`, and must be unique after defaults are filled in.

`redirect_from` replaces `redirect_www`. It lists names that redirect to `host` with 308 and keep the path and query. It covers `www` to the bare name, the bare name to `www`, and an old domain. The names share one namespace with every `host` and alias.

### Trusted proxies

Without `trusted_proxies`, the client is the peer, and Pitu replaces every forwarding header. With it, a request whose peer is in `from` may state the client. The site names one header, and Pitu ignores the others.

**`x-forwarded-for`** is read from right to left. Repeated headers count as one list. The first address that is not trusted is the client, and nothing to its left is looked at, because the client may have written it.

- An entry may carry a port, as in `203.0.113.5:54321` or `[2001:db8::1]:443`. Some load balancers send it.
- An entry that is not an address ends the search. The client is then the last address accepted, or the peer when there was none. Junk that a client puts at the start of the list therefore changes nothing.
- If every entry is trusted, the client is the leftmost one.

**`cf-connecting-ip`** must hold exactly one address. Otherwise the peer is the client. List only Cloudflare's own ranges in `from`. When a load balancer stands between Cloudflare and Pitu, use `x-forwarded-for` and trust both, because anyone who can reach the load balancer directly could write `cf-connecting-ip`.

An `X-Forwarded-Proto` of `http` or `https` from a trusted peer sets the scheme, so a site behind a proxy that ends TLS does not redirect forever. `X-Forwarded-Port` then becomes 80 or 443 to match. Without that, a PHP application would build links such as `https://shop.example.com:80/`.

> **Made exact on 26 December 2026, with slice 9.**
>
> - The port is the one in `Host` if it has one, and only else 80 or 443. A visitor of `https://shop.example.com:8443/` keeps the port.
> - The redirect to HTTPS follows the stated scheme, and leads to port 443. Pitu's own port is one between the proxy and Pitu.
> - `X-Forwarded-Proto` counts when it is there once, with exactly `http` or `https`. A list has more than one reading.
> - The search in `X-Forwarded-For` ends after 32 addresses, so that a long list costs little.
> - A proxy that states `https` and asks over plain HTTP from a public address is accepted, and the log says once for each site that this way is not encrypted. Pitu cannot refuse it without closing sites that work today.

Access rules, rate limits, logs and the headers for the application all use this one client address.

### Limits

| Key | Default | Range | Meaning |
| --- | --- | --- | --- |
| `body_mib` | 64 | 1 to 10,240 | Request body. A larger `Content-Length` gets 413 before the application sees the request. A chunked body is cut off at the limit. |
| `connect_seconds` | 5 | 1 to 60 | Connecting to the application |
| `response_seconds` | 300 | 1 to 3,600 | Waiting for the response headers after the request was sent |
| `stream_idle_seconds` | 3600 | 1 to 86,400 | Time in which no byte moves in any direction while a body, an event stream or a WebSocket is open |
| `restart_wait_seconds` | 10 | 0 to 60 | See below |

Caddy has no limit on the response time or on idle streams, so these defaults are generous. A report that takes 90 seconds works today and must keep working. The [feature inventory](../features.md) suggested 60 seconds, which would break it.

An idle limit suits uploads, downloads and event streams better than a total time, which would cut off a large file on a slow line. It does not stop a client that sends one byte a minute, so slice 4 adds a fixed minimum body rate that is not a setting.

**Waiting for a restart.** A deploy without a release switch restarts the application on the same port, and for a few seconds nothing listens there. Caddy holds requests during that time for Sokmo today. Pitu does the same: when the connection is refused, it tries again every 250 ms for up to `restart_wait_seconds`, then answers 502. Such a request never reached the application, so waiting is safe for every method. At most 1,000 requests per site wait at once, and the rest get 502 immediately.

### Paths

Each entry has either `prefix` or `exact`.

- `/app` as a prefix matches `/app` and `/app/chat`, and not `/apple`.
- Each key is resolved on its own, also inside `limits`, and `exact` wins over `prefix`. With `port` on `/app` and only an access rule on `/app/private`, requests to `/app/private` still go to the port of `/app`.
- Two entries for the same path are an error.
- `port` sends the path to another local application, such as Reverb. WebSocket upgrades work on every path and need no setting.
- `block = true` answers 404 without asking the application. It is protection, so a longer entry below it does not open the path again.

**One spelling.** Clients can write one path in many ways, and rules only hold if Pitu and the application agree on it. Pitu matches rules against a normal form of the path:

1. Refuse a path with a broken percent escape, or with an escaped zero byte, with 400.
2. Decode percent escapes once. `%2F` becomes `/`, and `%5C` and `\` become `/` too.
3. Treat repeated slashes as one.
4. Refuse a path with a `.` or `..` segment with 400. Browsers resolve these themselves, so honest requests do not contain them.
5. Remove slashes at the end, except for `/` itself. Laravel and Laravel for Rust treat `/register/` as `/register`, so a rule must too.

The application still receives the path as the client wrote it. The normal form makes more requests match, so an odd spelling meets a rule and does not avoid it. A rule also applies to a path behind `/index.php`, and behind a host as in `//name/register`, because some applications read them that way. `public` works the other way round, because there a match removes protection. It therefore compares the path exactly as the client wrote it. Matching respects upper and lower case, as Laravel routes do.

### Access

An access rule sits on a site or a path. **Every rule that matches must allow the request.** A rule on `/horizon` still protects `/horizon/api` when that path has its own entry with other settings.

Inside one rule, `deny` is checked first, then `allow`, then `users`:

| Key | Meaning |
| --- | --- |
| `deny` | Networks that get 403 |
| `allow` | When set, only these networks continue. Others get 403. |
| `users` | When set, one of these users must sign in with basic authentication. Others get 401. |

A request carries one user name and password. If two rules that can match the same request share no user, nobody could pass both, so that is an error.

`public = true` is the only exception. It needs `exact`, cannot be combined with `access`, and lifts access rules and maintenance for that one path. Rate limits still apply. The panel uses it for `/up` on a staging site, so uptime checks work.

Pitu's own health probe goes straight to the application, so it needs no exemption.

`[[sites.users]]` holds names and password hashes. Pitu accepts Argon2id and bcrypt and refuses anything else, including a plain password, without repeating the value in the error. It also refuses a hash with a cost so high that checking it would stall the server. Checks run away from the network threads, a few at a time. A client address gets 10 failed sign-ins a minute, then 429, even on a site without rate limits. The file with the hashes is readable only by Pitu and the agent. The `Authorization` header that Pitu checked is not sent to the application.

### Sensitive paths

These answer 404 on every site:

- a path with a segment `.env`, `.git`, `.svn`, `.hg` or `.DS_Store`, or one that starts with `.env.`, at any depth
- `/storage/logs` and everything below it, `/composer.json` and `/composer.lock`
- files that end in `.php`, on sites without PHP, which today are all of them

`/vendor` is not on the list, although the feature inventory names it. Laravel for Rust serves the assets of packages from `/vendor/<package>/`, and the PHP rule already covers PHP files there. `/.well-known/` stays open.

`sensitive_paths = false` on a site turns the list off for an application that really uses one of these paths. The comparison uses the normal form and ignores case, because here a wrong match costs little.

### Rate limits

`rate` allows `requests` in `per_seconds`, plus `burst` extra at once. It counts per client address, and an IPv6 client counts by its /64 network. Every matching limit applies, so a site limit and a stricter one on `/login` work together. A refused request gets 429 with `Retry-After`. There is no limit unless one is set, because a safe number depends on the application. `requests` and `burst` go up to 1,000,000, and `per_seconds` from 1 to 3,600.

### Responses

| Key | Default | Meaning |
| --- | --- | --- |
| `hsts_seconds` | 31536000 | `Strict-Transport-Security`, only over HTTPS. Up to two years. 0 tells browsers to forget the policy. |
| `compress` | true | Compress text with zstd or gzip |
| `immutable` | `["/build/assets"]` | Prefixes of hashed files that browsers may keep for a year |

Pitu adds a header only when the application did not send it, and removes `Server`. HSTS is on by default because Sokmo's Caddy sites send it today. The [feature inventory](../features.md) planned it as an option for phase 2, which would silently drop it when a server moves to Pitu.

### Maintenance

`[sites.maintenance]` turns maintenance on by being there, so it survives a restart. Visitors get the page with 503 and `Retry-After`, from 1 second to one day. Slice 16 settles the bypass cookie. The page path must be absolute and inside Pitu's own directory, so the file cannot publish another file from the server.

## Order for one request

The first step that answers ends the request.

| # | Step | Answer | Why here |
| --- | --- | --- | --- |
| 1 | Request checks, host and the normal form | 400, 421 | Nothing else works on a request that Pitu cannot read in one way. |
| 2 | ACME challenge, only for a token that Pitu is waiting for | 200 | Any other challenge path follows the rules like a normal path. |
| 3 | `redirect_from` and the redirect to HTTPS | 308 | A password must never be asked for over plain HTTP. |
| 4 | `block` and sensitive paths | 404 | |
| 5 | `deny` and `allow` | 403 | Refused clients use no rate limit memory. |
| 6 | Rate limits | 429 | A flood of guesses costs no password checks. |
| 7 | `users` | 401 | |
| 8 | Maintenance | 503 | The bypass cookie opens only what the visitor may see anyway. |
| 9 | Body size, then the application | 413 | |

## Validation

The checker reports one error with file, line and column, in words the panel can show. New errors:

- a number outside its range, naming the range
- a network that is unknown, and a user or path that is repeated
- a user that is unknown, or that no rule uses, which usually means that a page the owner wanted to protect is open
- rules that overlap and share no user
- `public` with `access`, or without `exact`
- a path that is not in its normal form, such as `/app/` or `//app`
- a path entry with no other key
- a trusted proxy range that [strangers could be in](#networks)

The checker has no warnings. The agent reads one result: the file is valid or it is not.

## What changes for Sokmo

| Today with Caddy | With Pitu |
| --- | --- |
| No limit on uploads | 64 MiB unless the site sets another value. The agent must carry over a site's own upload limit before a server moves. |
| No limit on response time, idle streams or connections | 300 s, one hour and the caps above |
| Requests wait up to 10 s for a restart | The same |
| A repeated `GET` when the connection to the application breaks | If a reused connection closes or resets after Pitu finishes writing a bodyless `GET` or `HEAD` with no transfer coding or upgrade but before any response byte arrives, `pitu-http` may send it once more on a fresh connection within the original deadline, even though the application may already have processed it. Set `application_client = "hyper"` in `[server]` to turn this off. |
| HSTS and `Referrer-Policy` when absent, no `Server` | The same, plus `nosniff` and `SAMEORIGIN` when absent |

The rows on uploads, time limits and repeated `GET` requests go into the parity checks.

## Alternatives considered

- **The longest path entry wins as a whole.** An entry that adds one rate limit would then lose the port and limits of the entry above it.
- **Most specific access rule wins.** This is how nginx locations behave. Adding a harmless entry for `/horizon/api` would open that page. Rules that add up cannot be weakened by accident.
- **Sending the normal form to the application.** Pitu and the application would then agree by force, but signed URLs and routes with an escaped slash would break.
- **Refusing every odd path.** Simple, but `//` and `%2F` occur in real links.
- **Strings such as `"64MB"` and `"5s"`.** Nicer to write by hand. The agent writes this file, and units in the key names are just as clear.
- **Reading networks from separate files.** A reload would no longer be one revision that is valid or not.
- **Regular expressions for paths.** They make it hard to see which rule applies and can be slow on hostile input. Phase 2 plans them for redirects only.

## Order of work

| Slice | Adds |
| --- | --- |
| 4 Limits | `[server]` without `max_connections_per_ip`, `limits`, `restart_wait_seconds`, `redirect_from`, `id` |
| 6 ACME | `[acme]`: `email`, `directory`, `profile`, `storage`, and `directory_ca` for a test server. The table turns automatic certificates on. The [reference](../configuration.md#automatic-certificates) has the details. |
| 9 Trusted proxies | `max_connections_per_ip`, `max_requests_per_ip`, `[networks]`, `trusted_proxies` |
| 10 Paths | `paths` with `prefix`, `exact`, `port`, `limits` and `block`, and the normal form |
| 13 Access | `access`, `public`, `users`, `sensitive_paths` |
| 14 Rate limits | `rate` |
| 15 Responses | `response` |
| 16 Maintenance | `maintenance` |

`redirect_www` is removed in slice 4. No release uses the schema yet, so no migration is needed. Each slice adds its part of the example above to the [example file](../../examples/pitu.toml), which CI checks.

## Open questions

- A port in a reload and a release switch can both set a site's port. The release RFC for slice 8 decides which one wins.
- Caddy loads one file for the panel and one per site. Pitu has a single file, so only one program may write it. Who adds the panel's own site on the panel server, the installer or the agent, is settled when Sokmo starts to use Pitu.
- Should people from the office skip the password? Both checks apply today. An `any` option can be added later without changing existing files.
- Which number of waiting requests, connections per address and password checks at once suits a server with 1 GB of memory? The defaults above are estimates until slice 4 measures them.
