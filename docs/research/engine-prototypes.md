# Engine prototypes: hyper and Pingora

**Evidence for [RFC 0002](../rfcs/0002-engine.md), which chooses hyper.** The decision was made on the findings here and on [interim figures](#interim-figures-behind-the-decision). A [clean local run](#clean-results) later the same day supports it. No Linux measurement exists yet.

Phase 0 asked whether Pitu should build on Cloudflare's Pingora or on hyper with rustls. Two small prototypes serve the same data path, one on each engine. This page records how they compare, what each engine leaves to Pitu and what remains uncertain. The code is in [`bench/`](../../bench/README.md) and is never published.

## Summary

- Both engines can do what this slice needs. Both pass the same 13 scenarios over HTTP/1.1 and HTTP/2, including a release switch under load with no failed requests.
- Neither engine has HTTP/3 or ACME. Pitu has to add both whichever it uses.
- Pingora brings more proxy behaviour that Pitu would otherwise write and maintain. It also brings about three times as many dependencies, a C build and a rustls back end that its authors call experimental.
- On one Mac, hyper was faster and used less memory than Pingora. Tail latency and cold start do not separate them clearly.
- With hyper, Pitu writes more proxy code itself and answers for its security.

## What was built

Each prototype provides

- HTTP/1.1 and HTTP/2 over TLS, with a self-signed certificate chosen by server name
- host and alias routing through Pitu's router, the `www` redirect, and 421 for an unknown host
- a streaming proxy to a port on `127.0.0.1`
- forwarding headers derived from the connection, replacing whatever the client sent
- the [release switch](../architecture.md#switching-releases): check `/up` on the candidate, publish the port in one step, check `/up` through the public listener, then drain or roll back

The prototypes share the configuration, certificates, routing decisions, header rules and release state. Only the engine file differs, so a difference in results comes from the engine or from how that file uses it.

Left out: ACME, HTTP/3, WebSockets, compression, access logs, trusted proxies, request limits and configuration reload.

The switch differs from the architecture in one way. The design retires idle connections to the old release when draining starts. Both prototypes leave them open for up to 30 seconds. No new request uses them once the candidate is active.

## Versions and machine

| Part | Version |
| --- | --- |
| Pingora (`pingora-core`, `pingora-proxy`) | 0.9.1, rustls back end |
| hyper, hyper-util | 1.13.1, 0.1.22 |
| rustls, with the ring provider | 0.23.49 |
| tokio | 1.55.0 |
| Caddy, for reference | 2.11.9 |
| Rust | 1.100.1. The code also checks on 1.85. |
| Machine | Apple M5 Pro, 18 cores, 48 GB, macOS 27.3 |

nginx was not installed, so it is missing from this comparison. The [targets](../benchmarks.md#targets) refer to nginx, so these runs cannot answer them.

## Features each engine leaves to Pitu

Checked in the released source and the projects' own documentation on 22 December 2026. "Not tested" means the prototypes do not use the feature.

| Feature | Pingora 0.9.1 | hyper 1.13 with hyper-util |
| --- | --- | --- |
| HTTP/3 | None. [Issue 95](https://github.com/cloudflare/pingora/issues/95) is open, and two QUIC pull requests ([514](https://github.com/cloudflare/pingora/pull/514), [524](https://github.com/cloudflare/pingora/pull/524)) were closed in September 2026. | None. The separate [`h3`](https://github.com/hyperium/h3) crate calls itself very experimental. |
| ACME | None | None |
| rustls | Supported, but the [README](https://github.com/cloudflare/pingora#readme) marks it experimental. | hyper is independent of TLS. Pitu passes streams from `tokio-rustls` and owns the whole rustls configuration. |
| Joining split HTTP/2 cookies | Not done. The prototype adds it. | Not done. The prototype adds it. |
| Hop-by-hop request headers | Removed by default. Suspicious `Connection` headers are refused. | Pitu's code |
| One consistent request authority | Checked for HTTP/1.1 and HTTP/2 | Pitu's code |
| WebSockets | Forwarded by default (not tested) | Pitu connects the two upgraded streams (not tested) |
| Retries | Built in, with a hook to decide | Only for a request that a reused connection never sent |
| Response compression | Module included (not tested) | Separate crate |
| Handing sockets to a new process | Built in, on Linux (not tested) | Pitu's code, or systemd socket activation |
| Closing a release's idle connections | No public way to do it. Connections expire. | Possible with one client per release (not tested) |
| After an error response from the engine | Closes the client's HTTP/1.1 connection. The source marks this as something to fix. | Keeps the connection |
| macOS | Best effort. Linux is the first tier. | Supported |

Post-quantum key exchange is a rustls provider question. Both prototypes use ring, which lacks it, because Pingora's rustls back end installs ring unless the application installed another provider first.

## Cost of each engine

| Measure | Pingora | hyper |
| --- | --- | --- |
| Lines in the engine file, without comments and blanks | 110 | 169 |
| Crates in the dependency graph, Linux x86-64 | 212 | 73 |
| Stripped release binary, macOS arm64 | 9.9 MB | 4.3 MB |
| C code compiled | ring, zlib-ng, zstd | ring |
| Build tools beyond Rust and a C compiler | CMake | None |
| Rust version required | 1.85, moving with a six-month policy | 1.85 through hyper-util and tokio |

The crate counts include build dependencies and Pitu's own two crates. They leave out what only the test certificates and the load generator need.

A finished server would widen the gap in lines. The hyper file already contains the code to rewrite the request, hold a release until the response ends and handle accept errors. WebSockets, retries, limits and process upgrades would add more to hyper than to Pingora. There is no measurement of that extra effort.

## Licences and advisories

The shipped crates still pass the original dependency policy unchanged. [`deny.toml`](../../deny.toml) leaves out the bench crate, and [`bench/deny.toml`](../../bench/deny.toml) covers the whole workspace with two exceptions. CI runs both.

| Exception | Comes from | What it means for each engine |
| --- | --- | --- |
| [RUSTSEC-2026-0009](https://rustsec.org/advisories/RUSTSEC-2026-0009) in `time` 0.3.45, a denial of service when parsing RFC 2822 dates | Pingora with rustls, through `x509-parser`. Also `rcgen`, which only creates test certificates. | The fix needs Rust 1.88 and Pitu supports 1.85. Pingora would make Pitu raise its minimum version or carry the exception. hyper does not depend on `time`. |
| CC0-1.0 licence of `tiny-keccak` | Pingora, through `ahash` at compile time | Pingora would need this exception. hyper does not. |

Adding `rcgen` or `pingora-core` to the shipped crate was tried in a copy, and the main policy rejected both.

## Findings about behaviour

**Connection reuse.** Both engines reuse connections to the application. After the warm-up, neither opened more than one new connection in any throughput or latency case. In the switch test Pingora opened about 258 connections a run and hyper about 105. That comes from the prototypes: Pingora's pool is keyed by release and hyper's by port, and the test switches back and forth between the same two ports. A real deployment moves to a new port each time.

**The system certificate store.** Pingora loads the system's trusted certificates when it starts, even if every upstream is plain HTTP on loopback. On macOS this goes through the keychain and dominates its start time. With a trust store of one certificate the difference from hyper disappeared, and Pingora's idle memory fell from about 15.5 to 10 MiB. `ca_file` in Pingora's server settings avoids the load. The cost on Linux, where the store is a file, is unknown.

**Caddy during a reload.** Caddy closes client connections when it reloads. Most clients reconnect without noticing, but a request sent at the same moment can fail. That happened to 8 of 18,000 requests over 24 reloads. A client that retries would hide it. Caddy's reload includes no health check, so it is not equivalent to a release switch.

## Benchmark method

The [runner](../../bench/README.md#benchmarks) starts each server with two worker threads, to resemble a server with two CPUs. The application returns 1 KB of JSON from memory in a separate process. Servers take turns within a run, and every case runs three times, except cold start with 20 starts. HTTP/1.1 uses 64 connections. HTTP/2 uses 8 connections with 8 streams each. Access logs are off, which differs from the documented method.

At a fixed rate, latency counts from the scheduled time if an earlier response held a request back. Lateness of the load generator's own timer is not counted.

**The first run is discarded as a result.** Its harness was unfair to Caddy. Caddy kept its default of 32 idle connections to the application while the prototypes were allowed 1,024, and 64 requests ran at once. Caddy therefore opened connections constantly, which used up the machine's local ports, failed some requests and stopped several cases. This was a mistake in the harness and says nothing about Caddy. Other builds were also running, which affected every server. All proxies now have the same limit, and a throughput, latency or memory run with a failed request is marked invalid.

## Interim figures behind the decision

The owner saw these HTTP/1.1 figures from the discarded run when choosing hyper. They are kept here for that reason only. The Caddy mistake did not change how the two prototypes were set up, but other builds were running on the machine. Each value is the median of three cases.

| Measure | hyper, run 1 and 2 | Pingora, run 1 and 2 |
| --- | --- | --- |
| Throughput (req/s) | 97,984 and 95,798 | 77,227 and 77,099 |
| p50 at 5,000 req/s (µs) | 148 and 150 | 159 and 161 |
| p99 at 5,000 req/s (µs) | 297 and 312 | 322 and 326 |
| CPU time per request at 5,000 req/s (µs) | 39 and 37 | 50 and 52 |

The throughput ranges did not overlap: 95,309 to 99,324 for hyper and 62,974 to 80,836 for Pingora. The p99 ranges did overlap, so these figures show no clear difference in tail latency.

## Clean results

Measured on 22 December 2026 with the code at commit `1b485df`. The [raw output](../../bench/results/2026-12-22-macos) has every case. Values are medians with the full range in brackets.

| Measure | hyper | Pingora | Caddy | Application directly |
| --- | --- | --- | --- | --- |
| S1 throughput, HTTP/1.1 (req/s) | 103,406 (99,746–105,488) | 80,231 (79,397–83,397) | 52,896 (52,393–54,007) | 178,368 (177,402–179,927) |
| S1 throughput, HTTP/2 (req/s) | 98,329 (96,786–100,966) | 82,748 (80,922–85,897) | 37,939 (37,556–38,878) | – |
| S1 p50 at 5,000 req/s, HTTP/1.1 (µs) | 169 (130–179) | 198 (183–203) | 217 (190–224) | 83 (76–87) |
| S1 p99 at 5,000 req/s, HTTP/1.1 (µs) | 313 (250–355) | 386 (344–499) | 784 (646–871) | 167 (159–200) |
| S1 p99.9 at 5,000 req/s, HTTP/1.1 (µs) | 721 (583–2,213) | 756 (600–2,726) | 1,164 (902–2,240) | 431 (306–1,700) |
| S1 p50 at 5,000 req/s, HTTP/2 (µs) | 226 (172–227) | 236 (221–252) | 318 (307–324) | – |
| S1 p99 at 5,000 req/s, HTTP/2 (µs) | 370 (353–380) | 430 (407–491) | 1,193 (1,172–1,340) | – |
| S1 p99.9 at 5,000 req/s, HTTP/2 (µs) | 707 (534–1,020) | 1,873 (693–2,631) | 2,093 (1,859–2,847) | – |
| CPU per request at full load, HTTP/1.1 (µs) | 18.6 (18.1–19.1) | 23.9 (23.1–24.2) | 36.9 (36.1–37.2) | – |
| CPU per request at full load, HTTP/2 (µs) | 18.9 (18.5–19.2) | 22.8 (22.0–23.3) | 50.9 (49.9–51.4) | – |
| S5 failed requests of 18,000, 24 switches | 0 | 0 | 8 (reloads) | – |
| S7 cold start, system trust store (ms) | 5.9 (5.7–6.3) | 153.3 (150.4–154.6) | 40.3 (39.7–41.1) | – |
| S7 cold start, one trusted certificate (ms) | 6.0 (5.6–6.3) | 5.9 (5.5–6.7) | 39.7 (38.4–40.5) | – |
| Resident memory, idle, 20 sites (MiB) | 7.1 (6.9–7.3) | 15.4 (15.1–15.6) | 42.5 (41.8–42.9) | – |
| Resident memory, 1,000 HTTP/1.1 connections (MiB) | 36.3 (36.3–36.3) | 78.2 (78.0–78.2) | 83.5 (83.0–84.9) | – |
| Resident memory, 1,000 HTTP/2 connections (MiB) | 59.3 (59.2–59.4) | 96.8 (96.8–96.9) | 78.8 (78.6–82.7) | – |

Throughput and latency come from six cases each, in two separate runs. Switches, connected memory and idle memory come from three cases for each protocol, and cold start from 20 starts. The direct column uses plain HTTP/1.1. Its HTTP/2 runs repeat the same measurement and are only in the raw output.

**Conditions.** No builds ran. The load average was 3.1 before the start and between 3.6 and 9.2 after each scenario, including the benchmark's own load. A local development web server on another port was up with little traffic, and a virtual machine used about half of one of the 18 cores. No run was marked invalid. No throughput, latency, memory or cold start case had a failed request.

What the numbers show on this machine:

- hyper answered 29% more HTTP/1.1 requests per second than Pingora and 19% more over HTTP/2. The ranges do not overlap.
- hyper used 17% to 22% less CPU time per request at full load.
- hyper needed 54% less memory than Pingora for 1,000 HTTP/1.1 connections and 39% less for HTTP/2.
- Neither engine lost a request during a release switch.

What they do not show:

- **A clear latency difference for users.** hyper's median p99 was 60 to 73 µs lower. The HTTP/1.1 ranges overlap slightly. The HTTP/2 ranges do not, but the gap is a fraction of a millisecond. p99.9 varies too much to rank the two.
- **An advantage in cold start.** The whole gap is Pingora loading the system certificates through the macOS keychain. With one trusted certificate both start in 6 ms.
- **That hyper meets the memory target.** Its 59 MiB with 1,000 HTTP/2 connections is above the 50 MB target. The target applies to the Linux test bed, so this is a warning and not a result.

## Limits

- **macOS loopback may not match Linux.** The scheduler, network stack, memory accounting and certificate store all differ. Pingora is developed and tuned for Linux, so its result may change most. The ranking could change too.
- The client, server and application share one machine and compete for it.
- Two worker threads on an 18-core laptop are not a server with two CPUs.
- The prototypes are small. A finished server does more per request, which narrows relative differences.
- Nothing here meets or misses a [published target](../benchmarks.md#targets). Those need the documented test bed.
- The tests cover well-behaved clients. They do not cover slow clients, malformed requests, request smuggling or resource exhaustion.

## Next steps

1. Run both prototypes, nginx and Caddy on the documented Linux server.
2. Find out what hyper's HTTP/2 connections use memory for, and whether smaller buffers help.
3. Add WebSocket passthrough and malformed-request tests on hyper.
4. Try one QUIC listener that shares certificates, routing and release state with the TCP listener.
