# Engine prototypes: hyper and Pingora

**Evidence for [RFC 0002](../rfcs/0002-engine.md), which chooses hyper.** The decision was made on the findings here and on [interim figures](#interim-figures-behind-the-decision). A [clean local run](#clean-results) and a [run on the Linux test bed](#linux-results) followed the same day. On Linux, hyper is well ahead of Pingora in speed, behind nginx, and has a memory problem to fix.

Phase 0 asked whether Pitu should build on Cloudflare's Pingora or on hyper with rustls. Two small prototypes serve the same data path, one on each engine. This page records how they compare, what each engine leaves to Pitu and what remains uncertain. The code is in [`bench/`](../../bench/README.md) and is never published.

## Summary

- Both engines can do what this slice needs. Both pass the same 13 scenarios over HTTP/1.1 and HTTP/2, including a release switch under load with no failed requests.
- Neither engine has HTTP/3 or ACME. Pitu has to add both whichever it uses.
- Pingora brings more proxy behaviour that Pitu would otherwise write and maintain. It also brings about three times as many dependencies, a C build and a rustls back end that its authors call experimental.
- On Linux, hyper answered 65% more HTTP/1.1 and 46% more HTTP/2 requests per second than Pingora, with a lower p99 in every scenario.
- nginx is faster than both. hyper reached 83% of its throughput over HTTP/1.1 and 78% over HTTP/2, which misses the 90% target. It accepted 67% more new TLS connections than nginx.
- With 1,000 busy HTTP/2 connections the hyper prototype used 414 MiB. Pingora used 140 and the target is 50 MB. [The cause is known](#memory-grows-with-busy-http2-connections).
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
| nginx, for reference, only on Linux | 1.30.9 with OpenSSL 3.5.5 |
| Rust | 1.100.1. The code also checks on 1.85. |
| Local machine | Apple M5 Pro, 18 cores, 48 GB, macOS 27.3 |
| Linux server | 2 dedicated virtual processors (Xeon Platinum 8280, 2.70 GHz), 4 GB, Ubuntu 26.04.1, kernel 7.0.0 |
| Linux load generator | 8 of the same processors, 16 GB, 0.4 ms away on a private network |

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

**The system certificate store.** Pingora loads the system's trusted certificates when it starts, even if every upstream is plain HTTP on loopback. On macOS this goes through the keychain and dominates its start time. With a trust store of one certificate the difference from hyper disappeared, and Pingora's idle memory fell from about 15.5 to 10 MiB. `ca_file` in Pingora's server settings avoids the load. On Linux, where the store is a file, Pingora starts in 16 ms with it.

**nginx and Caddy during a reload.** Both close client connections when they reload. Most clients reconnect without noticing, but a request sent at the same moment can fail. On Linux that happened to 16 of 180,000 requests with nginx and 30 with Caddy, over 24 reloads each. A client that retries would hide it. A reload includes no health check, so it is not equivalent to a release switch.

## Benchmark method

This section describes both runs. On Linux, load comes from a second machine and each run is longer, as the [documented method](../benchmarks.md#test-bed) asks.

The [runner](../../bench/README.md#benchmarks) starts each server with two worker threads, for a server with two CPUs. The application returns 1 KB of JSON from memory in a separate process. Servers take turns within a run, and every case runs three times, except cold start with 20 starts. HTTP/1.1 uses 64 connections. HTTP/2 uses 8 connections with 8 streams each. Access logs are off, which differs from the documented method.

At a fixed rate, latency counts from the scheduled time if an earlier response held a request back. Lateness of the load generator's own timer is not counted.

**The first run is discarded as a result.** Its harness was unfair to Caddy. Caddy kept its default of 32 idle connections to the application while the prototypes were allowed 1,024, and 64 requests ran at once. Caddy therefore opened connections constantly, which used up the machine's local ports, failed some requests and stopped several cases. This was a mistake in the harness and says nothing about Caddy. Other builds were also running, which affected every server. All proxies now have the same limit, and a throughput, latency or memory run with a failed request is marked invalid.

## Linux results

Measured on 22 December 2026 on the [documented test bed](../benchmarks.md#test-bed) with load from a second machine. The [raw output](../../bench/results/2026-12-22-linux) has every run, the settings of each machine and the versions. Values are medians of three runs of 60 seconds with the full range in brackets, except cold start with 20 starts. No request failed outside the release switches, where nginx and Caddy lost some while reloading.

| Measure | hyper | Pingora | nginx | Caddy |
| --- | --- | --- | --- | --- |
| S1 throughput, HTTP/1.1 (req/s) | 19,389 (19,235–19,451) | 11,749 (11,614–11,807) | **23,488** (23,396–23,642) | 7,696 (7,684–7,730) |
| S1 throughput, HTTP/2 (req/s) | 21,015 (20,822–21,327) | 14,413 (14,353–14,653) | **26,788** (25,849–26,797) | 5,936 (5,924–6,000) |
| S1 p99 at 5,000 req/s, HTTP/1.1 (µs) | 997 (957–1,007) | 1,450 (1,378–1,664) | **925** (916–981) | 47,301 (29,475–117,986) |
| S1 p99 at 5,000 req/s, HTTP/2 (µs) | 1,249 (1,208–1,266) | 1,386 (1,365–1,477) | **1,089** (1,018–1,152) | 177,230 (110,186–270,736) |
| S1 p99.9 at 5,000 req/s, HTTP/1.1 (µs) | 2,408 (2,392–2,752) | 3,336 (3,259–5,297) | **2,273** (1,962–2,288) | 134,746 (94,785–220,401) |
| S1 p99.9 at 5,000 req/s, HTTP/2 (µs) | 2,790 (2,627–3,410) | 3,204 (3,051–6,082) | **2,667** (2,381–2,767) | 248,181 (186,526–361,355) |
| CPU per request at full load, HTTP/1.1 (µs) | 76.1 (75.9–76.8) | 135.6 (135.5–137.3) | **59.9** (58.9–60.1) | 217.1 (216.0–217.1) |
| CPU per request at full load, HTTP/2 (µs) | 69.3 (68.3–70.5) | 107.4 (106.1–108.6) | **50.5** (50.0–50.6) | 289.8 (288.2–290.8) |
| S2 new TLS connections a second | **3,111** (3,094–3,130) | 2,623 (2,618–2,627) | 1,865 (1,858–1,868) | 1,729 (1,698–1,731) |
| S3 p99, 1,000 HTTP/2 connections (µs) | 1,908 (1,907–1,966) | 2,246 (2,100–2,476) | **1,345** (1,233–1,593) | 4,115,747: could not keep up |
| S3 resident memory under that load (MiB) | 414 (403–417) | 140 (139–141) | **88** (88–89) | 197 (190–199) |
| S4 resident memory, 20 sites under load (MiB) | 36 (36–37) | **22** (22–22) | 59 (59–59) | 64 (63–64) |
| Resident memory, idle, 20 sites (MiB) | **7.0** (6.9–7.1) | 11.0 (10.9–11.2) | 51.8 (51.7–51.9) | 47.6 (46.8–48.9) |
| Resident memory, 1,000 quiet HTTP/1.1 connections (MiB) | **27** (27–27) | 113 (112–113) | 78 (78–78) | 85 (83–88) |
| Resident memory, 1,000 quiet HTTP/2 connections (MiB) | **39** (39–39) | 118 (117–120) | 83 (83–83) | 85 (84–86) |
| S5 failed requests, 180,000 requests, 24 switches | **0** | **0** | 16 (reloads) | 30 (reloads) |
| S7 cold start (ms) | **4.8** (4.5–5.0) | 16.2 (15.0–17.7) | 33.7 (32.7–36.6) | 72.9 (68.7–97.8) |

Resident memory counts pages that nginx's processes share more than once. Without that, nginx uses 25 MiB when idle and 57 MiB in S3. The application answered 83,867 requests a second when called directly over plain HTTP/1.1, so it did not set the limit. Its p99 at 5,000 requests a second was 469 µs.

### Against the targets

The [targets](../benchmarks.md#targets) are for Pitu. A small prototype can show that one is out of reach today, but it cannot meet one on Pitu's behalf.

| Target | hyper prototype | Result |
| --- | --- | --- |
| Throughput at least 90% of nginx | 83% over HTTP/1.1, 78% over HTTP/2 | **Missed** |
| Throughput at least 130% of Caddy | 252% and 354% | Within |
| Added p99 no more than nginx + 0.3 ms | nginx + 0.07 ms and + 0.16 ms | Within |
| TLS handshakes at least 90% of nginx | 167%, but 43% with the default groups of rustls | Within, if P-384 is not offered |
| 50 MB or less with 20 sites and 1,000 connections, and lower than Caddy | 27 to 39 MiB while quiet, 414 MiB under load over HTTP/2 | **Missed** |
| No failed requests during a release switch | 0 of 180,000 | Within |
| Configuration reload in 100 ms | The prototypes cannot reload | Not measured |
| Cold start in 50 ms | 4.8 ms | Within |

### Where hyper loses to nginx

Throughput, p50 and p99 at a fixed rate, CPU time per request, and memory with 1,000 busy HTTP/2 connections. The throughput ranges do not overlap for either protocol. The p99 ranges overlap over HTTP/1.1 and not over HTTP/2. hyper wins in new TLS connections, quiet and idle memory, cold start and release switches.

### Where the processor time goes

A profile of each server under full HTTP/1.1 load, with the CPU time per request split by layer. The [raw listings](../../bench/results/2026-12-22-linux-variants/profile) also cover HTTP/2. "Faster hyper" is the variant `percore+lean+lto` from the next section.

| Layer (µs per request) | nginx | hyper | Faster hyper |
| --- | --- | --- | --- |
| Kernel: network, sockets, waking up | 36.4 | 39.1 | 30.8 |
| Server code: nginx, or hyper, `http` and `bytes` | 11.2 | 14.7 | 9.1 |
| tokio | – | 6.3 | 3.7 |
| TLS | 8.4 | 4.9 | 2.6 |
| C library: copies, clock | 3.4 | 4.9 | 3.8 |
| Allocator | 0.6 | 2.0 | 0.6 |
| Prototype's own code | – | 1.6 | 1.1 |
| Other Rust code | – | 4.6 | 2.2 |
| **Total** | **60.0** | **77.9** | **53.8** |

- The plain prototype loses its time in user code: hyper, tokio and small helpers take 27 µs where nginx's own code takes 11. It makes about three times as many allocations as nginx. Its TLS is cheaper than nginx's.
- System calls are not the cause. hyper makes about 4 for each request and nginx about 6.
- The firewall from the setup script costs 7% to 9% of the machine for every server.
- The split is approximate. Link-time optimisation merges functions across layers.

**What limits a proxied 1 KB response.** On this server each request also costs about 24 µs outside the proxy, mostly in the application. The faster hyper spends 31 µs in the kernel and at least 3 µs on encryption. If everything else were free, this server would reach about 34,600 requests a second, which is 1.5 times nginx. That is a ceiling for this design and not a forecast. Going past it needs less work in the kernel for each request.

### Faster variants of hyper

An experiment for [issue 9](https://github.com/sokmo-io/pitu/issues/9) changes the hyper prototype. Its code is not in this repository yet. The same two machines ran it in shorter runs: 10 seconds of warm-up, 30 seconds, three times. The [raw output](../../bench/results/2026-12-22-linux-variants) is separate, and nginx ran again beside the variants.

| Change | Meaning |
| --- | --- |
| `lto` | Link-time optimisation of the whole program |
| `percore` | One single-threaded runtime, listener and set of upstream connections for each processor |
| `lean` | Fewer allocations while checking and changing a request |
| `inline` | The request drives its upstream connection itself, without a second task |
| `mimalloc` | Another memory allocator |

| Server | Throughput h1 (req/s) | Throughput h2 (req/s) | p99 h1 (µs) | p99 h2 (µs) |
| --- | --- | --- | --- | --- |
| nginx | 23,526 (22,675–23,626) | 26,513 (26,217–26,824) | 922 (917–1,137) | 1,084 (904–1,187) |
| hyper | 18,880 (18,665–19,201) | 20,550 (20,494–20,650) | 971 (888–1,170) | 1,036 (1,030–1,249) |
| percore+lean+lto | **25,572** (25,513–26,183) | 26,483 (25,162–26,622) | 890 (778–956) | 1,090 (1,032–1,131) |
| percore+inline+lean+lto | 24,715 (24,642–24,969) | 27,202 (26,163–27,238) | 854 (770–965) | 979 (920–1,057) |
| percore+inline+lean+lto+mimalloc | 24,323 (24,131–24,765) | **27,888** (27,719–28,479) | **792** (734–853) | **923** (922–1,055) |

p99 is at 5,000 requests a second. No request failed.

- **Over HTTP/1.1 all three variants answered more requests than nginx**, by 3% to 9%, and the ranges do not overlap.
- **Over HTTP/2 only the variant with mimalloc is clearly ahead**, by 5%. The other two are level with nginx.
- **Tail latency is not clearly better.** Only mimalloc over HTTP/1.1 has a range below that of nginx.
- `inline` costs 3% over HTTP/1.1. Its gain over HTTP/2 is within the spread.
- mimalloc doubles the prototype's memory, from 10 to 20 MiB over HTTP/1.1.

An [earlier run](../../bench/results/2026-12-22-linux-variants/throughput-h1-single-changes.txt) measured some changes alone over HTTP/1.1: `lto` gained 14% and `percore` 18% over plain hyper. Adding `inline` to `percore` lost 5%. A monitoring loop took a little processor time from every server in that run.

Not measured: `lean` alone, mimalloc without `inline`, new TLS connections, and memory with 1,000 connections. The variants still have the memory growth and the P-384 problem below, so they do not pass nginx in new TLS connections as they are.

### One runtime for each core

After the experiment, Pitu itself got [one runtime for each core](../architecture.md#cores) and link-time optimisation ([issue 50](https://github.com/sokmo-io/pitu/issues/50)). This run compares it with Pitu before that change. It is not comparable with the tables above: **Pitu has no TLS yet, so everything here is plain HTTP/1.1.** It used another pair of machines, with Ubuntu 24.04, two processors for the server and four for the load, and `oha` with 64 connections. The runs were short: 7 to 9 seconds, twice. The [raw output](../../bench/results/2026-12-22-linux-cores) has both.

| Server | 1 KB (req/s) | New connections per second | p99 at 5,000 req/s (µs) | CPU per request (µs) |
| --- | --- | --- | --- | --- |
| nginx | **29,075** | **12,726** | 855 | 67.8 |
| nginx with an access log | 26,325 | 11,985 | 883 | 74.5 |
| Pitu before | 21,901 | 9,300 | 939 | 90.6 |
| Pitu now | 27,659 | 10,755 | 891 | 71.0 |

No request failed. Each value is the middle of two runs, which differ by at most 4%.

- **Pitu answers 26% more requests than before** and takes 16% more new connections.
- **nginx is still ahead**, by 5% in requests and 18% in new connections. Pitu has no access log yet, so nginx without one is the fair comparison.
- With responses of 100 KB every server reached the limit of the network, about 2,350 a second.

Two other ways to spread connections ran beside it, in the same build: a listener for each core with `SO_REUSEPORT`, and such listeners that give connections away when they have too many.

| Way to spread | 1 KB (req/s) | New connections per second | Difference between two cores with 8 busy connections |
| --- | --- | --- | --- |
| One thread accepts (Pitu) | 27,659 | 10,755 | 0% to 5% |
| `SO_REUSEPORT` | 27,514 | 10,094 | 27% to 75% |
| `SO_REUSEPORT`, giving away | 27,532 | 11,323 | 1% to 2% |
| nginx | 29,075 | 12,726 | 58% to 100% |

The difference is in processor time over three runs of 3 seconds. The goal is below 15%. With 200 open event streams Pitu held 100 on each core.

### Memory grows with busy HTTP/2 connections

hyper's 414 MiB is not a constant cost of a connection. Memory rose in a straight line for about 70 seconds and then stayed at 380 MiB in a separate run. A heap profile at 60 seconds found 304 MB in the buffers that hyper's client reads application responses into. Nothing else held more than 17 MB.

The cause is one header. hyper hands out header values as slices of the read buffer. The HTTP/2 encoder keeps recent values in a table for each connection, and `Date` has a new value every second. A table holds about 63 of them, and each one keeps a whole read buffer alive.

An experiment confirmed this. A build that copies each response header value before passing it on stayed at 61 MiB (59–62) in the same scenario, and used slightly less CPU time per request. The prototype in this repository does not have the change, so the table shows what was measured. Even 61 MiB is above the 50 MB target, so more work is needed. The [memory over time](../../bench/results/2026-12-22-linux-variants/memory) of both builds is with the raw output.

Pingora stayed at 140 MiB. By the letter of [RFC 0002](../rfcs/0002-engine.md#how-to-verify), a clear lead for Pingora in memory reopens the decision, so this belongs in front of its owner together with the cause.

### P-384 makes rustls handshakes slow

A rustls 0.23 server picks the key exchange by its own ranking and puts P-384 above X25519, in whatever order the application lists them. Browsers support P-384 but send a key for X25519 first, so each full handshake costs an extra round trip and a slow calculation. With the default groups hyper reached 794 (794–797) new connections a second and Pingora 767 (767–771), against 1,865 for nginx.

For the main run both prototypes offer only X25519 and P-256, and nginx and Caddy offer the same two. Pitu should do this too, or use a provider with post-quantum key exchange, which rustls ranks first.

### Trust in these numbers

- The load generator was at most 36% busy. The host took at most 0.3% of processor time from either machine.
- `oha` measured throughput within 4% of the harness for every server and protocol, with the same order. It ran once for each case. Its p99 over HTTP/1.1 put hyper slightly ahead of nginx (0.90 against 1.02 ms), so treat the two as close there.
- The harness runs `ps` to sample memory, once for each process of a server. That and the profiler's own process search took about 1.8% of the machine while nginx ran and 1.2% while hyper did, so nginx may be up to 1% better than the tables say.
- The processors are dedicated, but the machines are virtual. This is one pair of machines on one day.
- The application shares the server's two processors, as it does in a real installation. It takes the same time from every proxy, which narrows the differences between them.
- Caddy's high p99 at 5,000 requests a second is real for this server. `oha` saw it too. The rate takes 68% to 84% of the machine, which leaves the garbage collector little room.
- Go chose AES-128 for Caddy. The others used AES-256.
- The memory of quiet connections and cold start were measured with a client on the server.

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

These come from one Mac. The [Linux results](#linux-results) replace them wherever they differ.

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

What the numbers showed on this machine:

- hyper answered 29% more HTTP/1.1 requests per second than Pingora and 19% more over HTTP/2. The ranges do not overlap.
- hyper used 17% to 22% less CPU time per request at full load.
- hyper needed 54% less memory than Pingora for 1,000 HTTP/1.1 connections and 39% less for HTTP/2.
- Neither engine lost a request during a release switch.

What they do not show:

- **A clear latency difference for users.** hyper's median p99 was 60 to 73 µs lower. The HTTP/1.1 ranges overlap slightly. The HTTP/2 ranges do not, but the gap is a fraction of a millisecond. p99.9 varies too much to rank the two.
- **An advantage in cold start.** The whole gap is Pingora loading the system certificates through the macOS keychain. With one trusted certificate both start in 6 ms.
- **That hyper meets the memory target.** Its 59 MiB with 1,000 HTTP/2 connections is above the 50 MB target. The Linux run confirmed the problem.

## Limits

- **The macOS numbers did not carry over.** hyper's lead over Pingora is much larger on Linux, 65% against 29% over HTTP/1.1. Use the local runner to find problems and not to rank servers.
- The prototypes are small. A finished server does more per request, so Pitu starts from a slower place than these numbers.
- One application, one response of 1 KB, and one size of server. Large bodies, uploads, compression and slow clients are not measured.
- WebSockets, HTTP/3 and configuration reload are not measured, because the prototypes lack them.
- Apache and Traefik, which the [full comparison](../benchmarks.md#servers-compared) includes, are not measured.
- The tests cover well-behaved clients. They do not cover slow clients, malformed requests, request smuggling or resource exhaustion.

## Next steps

1. Fix the memory growth with busy HTTP/2 connections and measure S3 again.
2. Close the gap to nginx, then pass it ([issue 9](https://github.com/sokmo-io/pitu/issues/9)).
3. Add WebSocket passthrough and malformed-request tests on hyper.
4. Try one QUIC listener that shares certificates, routing and release state with the TCP listener.
