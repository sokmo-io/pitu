# Pitu architecture

Pitu will sit between the internet and the Laravel sites on one Sokmo server.
Each site runs its own application server. The Sokmo agent assigns ports,
starts releases and tells Pitu where to send requests.

```mermaid
flowchart LR
    client[Client] -->|HTTPS| pitu["Pitu<br/>TLS · routing · metrics"]
    pitu -->|HTTP| app["Laravel site<br/>127.0.0.1:port"]
    agent[Sokmo agent] -->|Configuration and release API| pitu
```

Today, [pitu-config](../crates/pitu-config/src/lib.rs) defines and validates
the schema. [pitu](../crates/pitu/src/lib.rs) provides a configuration checker,
a router, loopback address selection and in-memory metrics. The rest of this
document describes the intended server. Phase 0 will choose the engine
(Pingora or hyper with rustls) and add the first network listeners.

## Request lifecycle

1. **Accept the connection.** Pitu selects a certificate using the TLS server
   name. The certificate manager will obtain certificates for configured names,
   including redirects, via ACME HTTP-01 or TLS-ALPN-01. It will use each
   certificate's lifetime to schedule renewal, including for short-lived
   [six-day certificates](features.md#tls-and-certificates).
2. **Resolve the site.** For each request, read the HTTP/1.1 `Host` header
   or the HTTP/2 or HTTP/3 `:authority`. The [router](../crates/pitu/src/routing.rs)
   ignores ASCII case, an optional final dot and a valid port. An unknown
   host never falls through to the first site. The HTTP layer will reject
   malformed or conflicting authorities before forwarding.
3. **Redirect or proxy.** For an enabled `www` redirect, use the configured
   primary name and retain the path and query. An alias serves the site
   directly. Apply the site's size limits and timeouts, then forward to
   `127.0.0.1` on the active release's port. Derive the client address and
   scheme from the connection and replace untrusted forwarding headers.
   Accept forwarded details only from the site's trusted proxies. For
   Cloudflare, check the peer against the current built-in ranges before
   accepting `CF-Connecting-IP`.
4. **Finish the request.** Stream the response, account for the status,
   bytes and elapsed time, and write an access log entry. A request keeps
   its chosen upstream even if the agent switches releases mid-response.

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
The first entry enables a redirect and adds an alias.

```toml
[[sites]]
host = "example.com"
aliases = ["example.org"]
redirect_www = true
port = 8001
```

`example.com` and `example.org` both select port 8001. Only
`www.example.com` redirects. Omitting `aliases` and `redirect_www` gives an
empty list and `false`. The schema accepts a port between 1 and 65535.
It has no field for a remote address.

Run `cargo run -p pitu -- --check examples/pitu.toml` to validate the
complete file. The checker rejects unknown fields, empty site lists,
invalid DNS names and name collisions, including generated redirect names.
It does not contact upstreams, check DNS or request certificates.

For a reload, the agent will write a complete TOML revision to a temporary
file, validate it and rename it into place. Pitu will independently parse the
revision and build a replacement routing table before publishing it. If any
site fails, the previous revision stays active and the agent receives the
error. Existing requests finish using the revision they started with.
The agent must persist a successful release's port so a restart uses the
same upstream.

## Metrics

Each [`SiteMetrics`](../crates/pitu/src/metrics.rs) instance covers one site
for one observation period. The primary name identifies the site. Aliases
and redirects share its counters. Unknown hosts must never create a new
series based on a client-supplied name.

The current types count completed requests, responses by status code and
response body bytes. The latency histogram records one observation per
response in disjoint buckets with inclusive limits from 100 µs to 1 s and
a final overflow bucket.

The planned local endpoint will aggregate worker counts over the last
minute and hour. To estimate p50, p95 and p99, sum corresponding buckets
across workers and time intervals, then find the bucket containing each
rank. Averaging worker percentiles would give quiet workers the same
weight as busy ones.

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
  must verify port ownership before requesting a switch. Keep certificate
  keys out of site directories and logs.
- **Rust code.** Both crates inherit `unsafe_code = "forbid"`. This covers
  Pitu's own code. Dependencies need separate review and advisory checks.

See [RFC 0001](rfcs/0001-pitu.md) for the alternatives, rollout criteria
and unresolved details.
