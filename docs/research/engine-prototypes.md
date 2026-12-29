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
- Pitu itself was compared [over HTTPS with nginx and Apache](#https-against-nginx-and-apache) a day later. It was ahead of nginx with few connections, and behind it with 1,000 busy HTTP/2 connections and in memory while many connections are busy.
- In the [common run](#four-servers-in-one-run) of 29 December 2026, with Apache and Caddy too, Pitu answers more requests than nginx at full load in every case on Ubuntu 26.04 and in six of eight on 24.04. With 1,000 connections nginx has the lower p99 in three of four cases on both.
- In the [second deciding run](#the-second-deciding-run), Pitu's own client for the application answered clearly more requests than hyper's in 10 of 14 cases at full load, was about level in four and used less memory in all 18. Four p99 results are undecided under the later rule.
- Pitu's own [engine for visitors](#the-engine-for-visitors-against-hyper) misses no limit against hyper over HTTP/1.1. It needs 40% less memory with 1,000 busy connections and is not faster there. For answers of 100 KB, two results for speed and one for p99 are undecided.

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

After the experiment, Pitu itself got [one runtime for each core](../architecture.md#cores) and link-time optimisation ([issue 50](https://github.com/sokmo-io/pitu/issues/50)). This run compares it with Pitu before that change. It is not comparable with the tables above: **Pitu had no TLS then, so everything here is plain HTTP/1.1.** [HTTPS](#https-against-nginx-and-apache) was measured later. It used another pair of machines, with Ubuntu 24.04, two processors for the server and four for the load, and `oha` with 64 connections. The runs were short: 7 to 9 seconds, twice. The [raw output](../../bench/results/2026-12-22-linux-cores) has both.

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

## HTTPS against nginx and Apache

This compares Pitu itself, not a prototype, with nginx 1.30.9 and Apache httpd 2.4.58 as an HTTPS proxy in front of one application. It was measured on 23 December 2026 for [issue 9](https://github.com/sokmo-io/pitu/issues/9) and is the first part of [issue 68](https://github.com/sokmo-io/pitu/issues/68). The [raw output](../../bench/results/2026-12-23-https) has every run, and [`bench/https`](../../bench/README.md#https-on-one-small-server) repeats it.

- **Over HTTP/1.1 with few connections, Pitu answers 24% to 42% more requests than nginx**, with a lower p99 and less memory.
- **Over HTTP/2 with few connections, Pitu was behind nginx for small answers and is now about 10% ahead.** It is ahead at 10 KB and level at 100 KB.
- **With 1,000 busy HTTP/2 connections nginx is ahead**, clearly so for small answers.
- **With many connections nginx needs much less memory.** A quiet connection cost Pitu about twice as much. A [second round](#quiet-connections-give-their-memory-back) brought it below nginx over HTTP/1.1, but not over HTTP/2.
- **A reload costs Pitu nothing that can be measured.** nginx closes its connections, and its p99 rises to between 54 and 121 ms.
- Apache is far behind both in speed and memory.

### Method

The server is small: two shared virtual processors and 4 GB. The web server has one processor to itself, and the application and the load share the other. So these numbers have no network in them and say nothing about more than one processor.

All three use TLS 1.3 with the same cipher, key exchange and certificate, and keep their connections to the application. **None writes an access log, because Pitu has none yet** ([issue 18](https://github.com/sokmo-io/pitu/issues/18)). In a separate run a log cost nginx less than the noise and Apache up to 15%. The [configurations](../../bench/servers) say why a setting differs from its default. Two of them help nginx: one worker, because it has one processor, and buffers that hold a whole answer of 100 KB.

The speed of a shared server changes from minute to minute. Runs of the same server usually differ by 10% to 40%. Three things make the comparison usable:

- Runs in which the host took processor time away are repeated.
- The tables compare each server with nginx in the same round and give the range of five rounds.
- Small differences between builds come from servers that take turns every two seconds, in random order. For those, the range holds the median in 95% of random samples.

### Speed

Requests per second, the middle of five runs. "Connections" says how many there are and, for HTTP/2, how many requests are open on each. Apache ran in an earlier session with its own nginx runs, and its percentage refers to those.

| Protocol | Answer | Connections | nginx | Pitu before | Pitu now | Pitu now, % of nginx | Apache | Apache, % of nginx |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 15,945 | 20,150 | **21,599** | 125 (110–141) | 4,981 | 32 (27–36) |
| HTTP/1.1 | 10 KB | 16 | 13,210 | 15,782 | **15,955** | 124 (108–130) | 3,783 | 33 (26–33) |
| HTTP/1.1 | 100 KB | 16 | 3,765 | 5,053 | **5,339** | 142 (124–146) | 1,636 | 47 (47–48) |
| HTTP/1.1 | 1 KB | 500 | 11,447 | 11,138 | 10,974 | 100 (88–124) | 4,178 | 39 (36–40) |
| HTTP/1.1 | 10 KB | 500 | **9,967** | 9,241 | 9,202 | 92 (74–99) | 3,500 | 38 (34–38) |
| HTTP/1.1 | 100 KB | 500 | 3,260 | 4,192 | **3,973** | 124 (115–131) | 1,454 | 47 (45–52) |
| HTTP/2 | 1 KB | 8 × 8 | 16,819 | 14,834 | 18,424 | 110 (98–114) | 3,184 | 20 (19–23) |
| HTTP/2 | 10 KB | 8 × 8 | 10,632 | 12,911 | **12,184** | 128 (103–134) | 2,723 | 28 (26–30) |
| HTTP/2 | 100 KB | 8 × 8 | 3,423 | 3,001 | 3,220 | 93 (86–107) | 1,080 | 35 (34–36) |
| HTTP/2 | 1 KB | 1,000 × 1 | 8,995 | 7,692 | 8,271 | 87 (79–108) | 2,357 | 25 (24–30) |
| HTTP/2 | 10 KB | 1,000 × 1 | 7,419 | 6,761 | 7,164 | 94 (89–106) | 2,044 | 31 (25–34) |
| HTTP/2 | 100 KB | 1,000 × 1 | 2,974 | 2,831 | 2,863 | 92 (86–102) | 783 | 29 (27–33) |

Bold is ahead of the other outside the range. No request failed. Over all cases Pitu reaches 108% of nginx, and 105% before the changes.

The servers that take turns show the change more clearly. Pitu before is 100%:

| Case | Pitu now | nginx |
| --- | --- | --- |
| HTTP/1.1, 1 KB, 16 | 105.2 (99.3–109.4) | 86.9 (81.3–91.6) |
| HTTP/1.1, 1 KB, 500 | 101.3 (84.9–109.9) | 95.3 (89.5–109.3) |
| HTTP/2, 1 KB, 8 × 8 | **126.6** (119.9–128.7) | 113.1 (97.8–122.7) |
| HTTP/2, 1 KB, 8 × 10 | **131.9** (124.1–145.8) | 113.2 (95.4–120.0) |
| HTTP/2, 10 KB, 8 × 8 | 106.8 (96.7–111.0) | 83.5 (73.4–90.0) |
| HTTP/2, 100 KB, 8 × 8 | 98.7 (90.1–116.8) | 101.3 (94.4–107.3) |
| HTTP/2, 1 KB, 1,000 × 1 | 99.5 (96.4–111.3) | **133.6** (125.7–135.5) |

**Only small answers on shared HTTP/2 connections became faster for certain.** That is a page with many small files or API calls. The other cases did not change outside the noise.

### Latency

At full load, in milliseconds. The p99 of Pitu before is within 1.3 ms of Pitu now with few connections.

| Case | nginx p50 / p99 / p99.9 | Pitu now p50 / p99 / p99.9 |
| --- | --- | --- |
| HTTP/1.1, 1 KB, 16 | 0.99 / 1.39 / 1.90 | 0.74 / 1.14 / 1.41 |
| HTTP/1.1, 100 KB, 16 | 4.16 / 5.95 / 6.72 | 2.94 / 4.48 / 5.50 |
| HTTP/1.1, 1 KB, 500 | 41 / 57 / 3,998 | 44 / 63 / 68 |
| HTTP/1.1, 100 KB, 500 | 78 / 127 / 7,012 | 127 / 145 / 150 |
| HTTP/2, 1 KB, 8 × 8 | 3.87 / 5.18 / 6.02 | 3.42 / 5.25 / 6.14 |
| HTTP/2, 1 KB, 1,000 × 1 | 51 / 69 / 79 | 119 / 152 / 154 |
| HTTP/2, 100 KB, 1,000 × 1 | 83 / 119 / 147 | 348 / 434 / 438 |

nginx serves some connections more often than others. Its median is therefore lower than the number of requests explains, and over HTTP/1.1 with 500 connections one request in a thousand waits for seconds. Pitu treats them alike, so all wait about the same. With 1,000 HTTP/2 connections nginx is better in every column, but the table leaves out requests that were still waiting at the end, and nginx has more of them. The [common run](#speed-in-the-common-run) shows how much that changes.

At a fixed 5,000 requests a second over 1,000 HTTP/2 connections, all versions have a p99 near 3 ms when they take turns. Single runs also gave Pitu 81 and 252 ms, which the shared server can explain but which is not proven. Apache does not reach that rate.

### Memory

All processes together in MiB, with shared pages counted once (PSS). These are single runs. Private memory is in the raw output.

| Case | nginx | Pitu before | Pitu now | Apache |
| --- | --- | --- | --- | --- |
| 1 site, no connection | 10.7 | 4.2 | **4.1** | 9.9 |
| 400 sites, no connection | 33.4 | 5.5 | **5.5** | 40.8 |
| 1,000 quiet HTTP/1.1 connections | **25.7** | 34.9 | 32.2 | 116.7 |
| 5,000 quiet HTTP/1.1 connections | **82.6** | 152.6 | 139.6 | 295.0 (closed 3,046) |
| 1,000 quiet HTTP/2 connections | **31.0** | 41.5 | 39.0 | 199.6 |
| 5,000 quiet HTTP/2 connections | **109.6** | 185.1 | 172.4 | 506.1 (closed 3,042) |
| 200 slow HTTP/1.1 clients | **28.1** | 48.3 | 52.8 | 39.5 |
| 200 slow HTTP/2 clients | **30.6** | 60.5 | 67.4 | 93.2 |
| HTTP/2, 1 KB, 1,000 × 1, at 5,000 requests a second | **36.4** | 64.2 | 70.0 | 276.5 |
| One minute later | **36.2** | 60.9 | 68.4 | 209.0 |
| HTTP/2, 1 KB, 1,000 × 1, full load | **49.5** | 84.1 | 73.2 | 245.1 |
| One minute later | **48.2** | 83.0 | 72.5 | 222.8 |
| HTTP/1.1, 1 KB, 500, full load | **21.9** | 39.2 | 37.2 | 113.8 |
| HTTP/1.1, 100 KB, 500, full load | **23.6** | 117.2 | 115.9 | 116.7 |
| One minute later | **21.4** | 65.8 | 54.1 | 113.3 |
| HTTP/2, 100 KB, 1,000 × 1, full load | **62.2** | 137.1 | 139.3 | 297.9 |
| One minute later | **32.8** | 100.9 | 123.1 | 260.6 |

A quiet connection costs this much, in KiB:

| | nginx | Pitu before | Pitu now | Apache |
| --- | --- | --- | --- | --- |
| HTTP/1.1, 5,000 connections | 14.7 | 30.4 | 27.7 | 58.4 |
| HTTP/2, 5,000 connections | 20.3 | 37.1 | 34.5 | 101.6 |

- **Quiet connections became 7% to 9% cheaper, and still cost about twice as much as in nginx.** Pitu keeps the read and write buffers of a connection while nothing happens. nginx gives most of them back.
- In the turns at full load with 1,000 HTTP/2 connections, Pitu now used 90 MiB and Pitu before 100. That is still above the target of 50 MB.
- Slow clients and the fixed rate look worse than before in this table, but the sessions differ. In the same session 200 slow HTTP/2 clients took 67.4 MiB now and 67.6 before, and 200 slow HTTP/1.1 clients 52.8 and 48.4. The fixed rate was not repeated with Pitu before, so a small increase there is possible.
- After slow or large answers the allocator does not always give memory back to the system. [Five waves](../../bench/results/2026-12-23-https/memory-waves.txt) of the same slow clients over HTTP/2 left 69 MiB with both versions. Over HTTP/1.1 it levels off at 57 MiB before and 65 now. It stops growing, so it is not a leak.

### Reload under load

100 connections at 2,000 requests a second, while the configuration changes ten times. Two runs for each protocol.

| | nginx | Pitu before | Pitu now | Apache |
| --- | --- | --- | --- | --- |
| p99 without a reload, HTTP/1.1 (ms) | 0.49 and 2.18 | 0.53 and 1.58 | 1.57 and 2.08 | 13.7 and 27.7 |
| p99 with ten reloads, HTTP/1.1 (ms) | 54 and 73 | 0.56 and 0.80 | **0.51 and 0.58** | 1,917 and 1,982 |
| p99 without a reload, HTTP/2 (ms) | 0.51 and 0.56 | 0.66 and 1.14 | 2.72 and 26.1 | 80 and 211 |
| p99 with ten reloads, HTTP/2 (ms) | 65 and 121 | 0.56 and 0.82 | **0.60 and 0.70** | 7,930 and 9,699 |
| Connections closed in a run | 1,000 | 0 | **0** | 1,051 to 2,399 |
| Requests sent again in a run | 115 to 174 | 0 | **0** | 195 to 477 |

No run recorded a failed request, because the client sends a request again when its connection closes before the answer. A client that may not do that, for example for an order form, sees an error. Requests that were never sent were not counted. In [another run](../benchmarks.md) Apache answered 139,639 of about 240,000 requests with reloads. The high values without a reload are noise of the shared server: runs with ten reloads came out better.

### What was tried

One change at a time. Speed is in percent of Pitu before the changes.

| Change | HTTP/2, 1 KB, 8 × 8 | HTTP/2, 1 KB, 1,000 × 1 | HTTP/1.1, 1 KB, 16 | Memory | Result |
| --- | --- | --- | --- | --- | --- |
| Smaller tasks for connections and requests | 102.3 (97.9–107.8) | 106.4 (98.5–109.7) | 101.9 (98.6–107.1) | About 10% less with 1,000 busy connections | **Kept** |
| Header names and values prepared at startup | 102.0 (95.1–107.2) | 101.9 (95.4–104.0) | 100.1 (98.1–106.2) | Same | Thrown away |
| Several small HTTP/2 answers in one write | **118.2** (112.5–124.2) | 96.5 (94.4–102.9) | 99.3 (96.2–112.4) | Same | **Kept** |
| mimalloc, on top of both | 107.0 (102.1–113.6) | 116.7 (100.2–128.6) | 105.6 (91.3–112.5) | 10.1 against 4.1 MiB at rest, 53 against 36 KiB for a quiet HTTP/2 connection | Not kept |
| mimalloc that gives memory back at once | 97.9 (92.1–107.0) | 99.9 (88.3–103.1) | 102.4 (84.4–111.3) | 9.9 MiB at rest, 51 KiB for a quiet HTTP/2 connection, 13 to 22 MiB when the clients are gone | Not kept |

The mimalloc rows compare with the version that has both changes.

- **Several answers in one write.** The HTTP/2 engine flushed each answer by itself, and each time cost a TLS record and a system call. Pitu now collects up to 16 KB, one TLS record, while it works through the open requests, and sends it right after that. It never waits for more. With ten requests open on a connection, a write for each read fell from 1.72 to 1.00. A limit of 48 KB was slower than 16 KB (112% against 118%). A slow client is still noticed: while the socket is full nothing more is collected, and the time limits still see when the client takes nothing.
- **Smaller tasks.** The task of a request held the request twice and shrank from 5.1 to about 2.7 KB. The state of the handshake no longer stays with the connection. The speed gain is close to the noise (102.3% over all cases, 100.6–104.7), so memory is the reason to keep it.
- **mimalloc is faster and needs more memory.** It gains most with many busy connections, but a quiet connection costs 26% more over HTTP/1.1 and 49% more over HTTP/2. That is the wrong direction for a small server.
- **One arena for the system allocator** changed nothing outside the noise: 105.0 (98.1–106.9), 100.3 and 101.2%.
- **Copied header values**, which Pitu had before, cost up to 5% of speed: 102.4 (99.6–105.5) and 105.1% (97.6–110.5) without them. They saved 8 to 11 MiB with 1,000 busy HTTP/2 connections and stop the [growth](#memory-grows-with-busy-http2-connections) of the prototype, so they stay.
- **A Unix socket to the application** is the largest gain left: 121.5% (111.6–124.6), 112.4% and 111.8%. It helps nginx as much, so it does not change who is ahead. It is planned as a feature in [issue 35](https://github.com/sokmo-io/pitu/issues/35).
- **Not built:** a coarser clock and a faster hash function. The profile gives them 0.5% to 1.4% and 0.3% of the time, which cannot be measured here.

In the profile the kernel takes about half of the time with its firewall. For HTTP/2 the rest is spread over the HTTP/2 engine (9%), the allocator (8% to 10%), copies (7% to 8%), the runtime (7% to 9%), Pitu (5% to 6%), hyper (4%) and TLS (3% to 5%). No single place explains the distance to nginx with 1,000 connections.

### Trust in this comparison

- One shared virtual machine on one day, without a network between client and server. The [first runs](#linux-results) with two machines had a spread of 1% to 4%, and single numbers here have 10% to 40%. The first table cannot show a difference below about 10%.
- One processor for each web server. How well they use several is not measured here.
- Each memory number is one run.
- New TLS connections, uploads, large files and compression are not measured.
- The load shares a processor with the application and used at most 98% of it. The web server was the busy side: over 93% in every run of the tables.

The memory numbers led to the next round, below: a quiet connection that gives its buffers back, and the cost of each request with 1,000 busy HTTP/2 connections, where nginx is a third faster.

### Quiet connections give their memory back

A second round on the same server, later on 23 December 2026. It had two aims: a quiet connection that costs no more than in nginx, and 1,000 busy HTTP/2 connections in 50 MB with half the distance in speed. **The first is reached over HTTP/1.1 and not over HTTP/2. The second is not reached with the published versions of hyper and h2.** A prototype shows what it would take. The [raw output](../../bench/results/2026-12-23-quiet) has every run. "Before" is "Pitu now" of the sections above.

A quiet connection, in KiB, with 5,000 of them:

| | nginx | Pitu before | Pitu now | Prototype |
| --- | --- | --- | --- | --- |
| HTTP/1.1 | 14.7 | 27.7 | 10.3 | **9.9** |
| HTTP/2 | **20.3** | 34.3 | 29.6 | 28.0 |

Bold is the least. All processes in MiB (PSS), single runs in one session:

| Case | nginx | Pitu before | Pitu now | Prototype |
| --- | --- | --- | --- | --- |
| 1 site, no connection | 10.6 | **4.1** | 4.3 | 4.2 |
| 400 sites, no connection | 33.2 | **5.5** | 5.8 | 5.8 |
| 1,000 quiet HTTP/1.1 connections | 25.5 | 32.2 | 22.4 | **20.8** |
| 5,000 quiet HTTP/1.1 connections | 82.5 | 139.3 | 54.4 | **52.4** |
| 1,000 quiet HTTP/2 connections | **30.9** | 38.9 | 34.4 | 32.3 |
| 5,000 quiet HTTP/2 connections | **109.6** | 171.9 | 149.0 | 141.3 |
| 200 slow HTTP/1.1 clients | 27.9 | 52.3 | 47.7 | **27.4** |
| 200 slow HTTP/2 clients | **30.3** | 67.2 | 64.3 | 52.7 |
| HTTP/2, 1 KB, 1,000 × 1, at 5,000 requests a second | 36.1 | 67.3 | 54.4 | **35.8** |
| HTTP/2, 1 KB, 1,000 × 1, full load | 49.8 | 73.8 | 69.1 | **41.6** |
| One minute later | 49.2 | 73.0 | 67.4 | **40.9** |
| HTTP/1.1, 1 KB, 500, full load | 21.8 | 35.9 | 35.4 | **16.5** |
| HTTP/1.1, 100 KB, 500, full load | 21.5 | 119.3 | 119.8 | **19.5** |
| One minute later | 21.5 | 63.9 | 59.6 | **17.9** |
| HTTP/2, 100 KB, 1,000 × 1, full load | **45.9** | 136.1 | 120.8 | 89.3 |
| One minute later | **32.8** | 82.8 | 118.7 | 89.0 |

"Prototype" is Pitu now with an HTTP/1.1 client of its own for the connections to the application. It is **not part of Pitu**.

#### Speed

Requests per second, the middle of five rounds in one session, and percent of nginx in the same round with the range.

| Protocol | Answer | Connections | nginx | Pitu before | Pitu now | Prototype | Before, % of nginx | Now, % of nginx | Prototype, % of nginx |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 16,186 | 18,470 | 18,944 | 18,411 | 116 (93–132) | 120 (98–130) | 100 (85–134) |
| HTTP/1.1 | 10 KB | 16 | 12,165 | 16,305 | 16,901 | 15,626 | 122 (111–153) | 134 (122–143) | 126 (112–168) |
| HTTP/1.1 | 100 KB | 16 | 3,658 | 4,510 | 4,825 | 5,216 | 124 (112–163) | 129 (126–161) | 149 (133–174) |
| HTTP/1.1 | 1 KB | 500 | 12,151 | 11,445 | 11,399 | 14,232 | 91 (82–116) | 96 (91–117) | 109 (94–151) |
| HTTP/1.1 | 10 KB | 500 | 9,160 | 8,728 | 8,923 | 10,943 | 94 (86–136) | 95 (85–146) | 121 (117–136) |
| HTTP/1.1 | 100 KB | 500 | 3,324 | 4,005 | 4,252 | 4,673 | 125 (106–139) | 121 (115–143) | 138 (127–157) |
| HTTP/2 | 1 KB | 8 × 8 | 16,395 | 19,964 | 19,024 | 24,480 | 128 (109–149) | 129 (102–142) | 163 (109–183) |
| HTTP/2 | 10 KB | 8 × 8 | 11,732 | 12,814 | 14,082 | 14,785 | 104 (91–129) | 122 (95–128) | 126 (122–144) |
| HTTP/2 | 100 KB | 8 × 8 | 3,488 | 3,450 | 3,178 | 2,929 | 94 (86–109) | 91 (88–102) | 85 (81–110) |
| HTTP/2 | 1 KB | 1,000 × 1 | 9,358 | 8,224 | 7,315 | 9,851 | 88 (75–91) | 86 (70–96) | 103 (98–119) |
| HTTP/2 | 10 KB | 1,000 × 1 | 6,982 | 6,895 | 7,129 | 8,451 | 100 (93–109) | 97 (92–102) | 120 (118–126) |
| HTTP/2 | 100 KB | 1,000 × 1 | 2,874 | 2,761 | 2,810 | 2,802 | 98 (90–103) | 92 (82–108) | 99 (96–99) |

No request failed. Over all cases Pitu reaches 108% of nginx, 106% before the changes, and the prototype 118%. Compared with Pitu before in the same round, the middle is between 95% and 108% and every range includes 100%, so the difference is noise. For small answers with 1,000 HTTP/2 connections nginx stays ahead. The prototype gains 16% to 25% with many connections and answers up to 10 KB. It gains nothing with 16 HTTP/1.1 connections and small answers (91%, 72–112) or with 100 KB over HTTP/2 (92% and 101%).

With 1,000 HTTP/2 connections and 1 KB, nginx has a p50 / p99 of 48 / 69 ms, Pitu before 122 / 158, Pitu now 135 / 158 and the prototype 99 / 128.

Servers that take turns every two seconds show small differences better. Pitu before is 100%. Fifteen rounds, and twelve for the last three rows. The range holds the median in 95% of random samples:

| Case | TLS without buffers | And rest after 1 s | Pitu now | Prototype | nginx |
| --- | --- | --- | --- | --- | --- |
| HTTP/2, 1 KB, 1,000 × 1 | 103.4 (92.9–106.8) | 105.6 (91.1–118.7) | 102.6 (97.9–110.2) | **129.0** (122.1–137.5) | **133.6** (128.7–136.5) |
| HTTP/2, 1 KB, 8 × 8 | 96.0 (90.4–112.2) | 98.8 (90.8–104.4) | 99.7 (93.0–110.3) | **138.6** (127.8–142.1) | 98.2 (83.0–104.6) |
| HTTP/1.1, 1 KB, 16 | 98.1 (90.7–107.6) | 104.5 (98.4–108.1) | 105.4 (94.9–109.2) | 95.2 (90.0–104.5) | 82.6 (74.5–86.7) |
| HTTP/1.1, 1 KB, 500 | 102.4 (81.5–112.6) | 99.6 (81.3–112.8) | 102.7 (93.6–110.1) | **112.1** (106.4–116.2) | 102.6 (92.7–109.3) |
| HTTP/1.1, 100 KB, 16 | | | 104.3 (96.2–108.8) | 107.0 (101.5–110.6) | |
| HTTP/2, 100 KB, 8 × 8 | | | 107.5 (100.2–113.7) | 97.1 (93.5–104.3) | |
| HTTP/2, 10 KB, 1,000 × 1 | | | 97.9 (92.3–106.9) | **127.6** (120.7–129.3) | |

**The changes that are in Pitu make nothing slower that can be measured here, and nothing faster for certain.** The one range above 100%, for 100 KB over HTTP/2, is not confirmed by the table before it (98%, 82–102). The first two columns come from another session than the others, in which nginx had 143.9% in the first row. In the first four rows, "Pitu now" still rested after 1 second.

#### What was tried

One change at a time, each on top of the one before. A dash means that this change was not measured there.

| Change | Quiet HTTP/1.1 | Quiet HTTP/2 | HTTP/2, 1 KB, 1,000 × 1, full load | Result |
| --- | --- | --- | --- | --- |
| Before | 27.6 KiB | 34.3 KiB | 75.3 MiB | |
| TLS with one set of buffers for each core | 24.0 | 30.6 | 70.9 | **Kept** |
| A quiet HTTP/1.1 connection rests after 1 second | 15.2 | 29.7 | 71.0 | **Kept**, with 250 ms |
| The last part of an answer is encrypted without a copy | 15.4 | – | – | Kept, because the code did not grow. No gain that can be measured. |
| Rest after 250 ms | **9.9** | 29.6 | 69.1 | **Kept** |
| Rest after 100 ms | 8.8 | – | – | Not kept |
| Prototype of an own client to the application | 9.9 | 28.1 | **41.5** | Not in Pitu |

- **TLS without buffers.** rustls can keep its buffers itself or use those of its caller. Pitu now lends it one set for each core. That saves the 4 KiB that each connection held.
- **Rest.** hyper allocates 8 KiB for reading and 8 KiB for writing for each HTTP/1.1 connection, and keeps them until the end. Pitu now starts hyper when bytes arrive and takes the socket back after 250 ms without a request. While it rests, a connection has a socket, its TLS keys and a small task.
- **Why 250 ms.** Clients that arrive within the same second all hold their buffers at once, and the allocator keeps the holes when they are gone. A shorter rest means fewer at once. The price is that a client with longer pauses starts hyper again for each request. With 1,000 connections that each ask five times a second, 250 ms took 101.4% (82.2–125.2) of the processor time before the change, which is noise. 100 ms took 106.5% (92.9–124.4), and more in the program itself: 115.3% (102.4–124.8). That is a loss for 1.1 KiB.
- **Rest has a price for clients that come back slowly.** With 1,000 connections at 2,000 requests a second, each connection rests before nearly every request. A request then costs 114.7% (101.1–125.0) of the processor time before, because hyper starts again. The p99 stays the same, 0.66 ms and 0.62 before, and the memory falls from 47 to 30 MiB. A connection can cause this at most four times a second, so it matters only on a server with much time left. With 100 connections at the same rate, no connection rests and nothing changes: 87.0% (72.5–118.9), with a p99 of 0.69 ms and 0.88 before.
- **Memory over time.** Five waves of 5,000 quiet HTTP/1.1 clients leave 57 MiB, 172 before the change and 83 in nginx. Five waves of 200 slow HTTP/1.1 clients leave 37 MiB, 66 before and 27 in nginx. Over HTTP/2 the slow clients leave 69 MiB as before, and 30 in nginx.
- **A reload** still closes no connection and no request is sent again.
- **A new connection** costs 395 µs of processor time with one request, and 391 before. nginx needs 760.

#### Why HTTP/2 stops here

These buffers belong to a quiet HTTP/2 connection, and no setting of the crates makes them smaller or gives them back. Pitu cannot take the connection apart as it does over HTTP/1.1, because both sides count on state that h2 does not hand out: the table of recent headers, the numbers of the streams and the windows.

| Bytes | What | Where |
| --- | --- | --- |
| 16,384 | Buffer for writing | h2 0.4.21, `src/codec/framed_write.rs`, lines 67 and 96 |
| 8,192 | Buffer for reading | tokio-util 0.7.20, `src/codec/framed_impl.rs`, lines 25 and 51 |
| 4,096 | Buffer of the header decoder | h2 0.4.21, `src/hpack/decoder.rs`, line 161 |

With 1,000 busy connections, the client side of hyper adds about 28 KB for each request on its way. The application gets HTTP/1.1, so each open request has a connection of its own there:

| Bytes | What | Where |
| --- | --- | --- |
| 11,000 | Buffer for reading | hyper 1.13.1, `src/proto/h1/io.rs`, line 15 |
| 8,200 | A block with room for 32 requests, although one connection has one | tokio, `src/sync/mpsc/mod.rs`, line 140, used by hyper, `src/client/dispatch.rs`, line 32 |
| 6,800 | Buffer for writing | hyper 1.13.1, `src/proto/h1/io.rs`, line 555 |
| 1,600 | The task of the connection and the way back for its answer | |

The 28.7 KB for a quiet connection could go with a change in h2 that allocates its buffers when they are used and frees them when they are empty. The best way is to offer it to that project. The other ways are a fork or HTTP/2 code of our own, and both mean that Pitu has to follow every security fix.

The memory of the client side needs no change in hyper, only another client. The prototype has about 500 lines. It reads into one buffer for each core, needs no task and no channel, and uses 41.5 MiB with 1,000 busy connections, less than nginx. In the profile, one request needs 4 system calls in both versions (nginx: 6), and the time in the program falls from 89 to 59 µs (nginx: 56). [RFC 0002](../rfcs/0002-engine.md) chose hyper for this side as well, so a client of its own is a decision for an RFC. Three things are missing in the prototype:

- An upload waits while the client does not read its answer. An application that answers during the upload can then block it.
- The parser for answers has no tests of its own, neither tables nor fuzzing. It reads what an application sends, which Pitu does not trust either.
- hyper reports a request that was not sent, so that Pitu can send it again. The prototype only checks before it sends whether the connection is still open.

#### Trust in this round

- The same small, shared server, on the same day, without a network. The limits [above](#trust-in-this-comparison) hold here too.
- Each memory number is one run. The numbers of the single changes come from three sessions. One value became worse: a minute after 100 KB answers over HTTP/2, Pitu holds 119 MiB, and 83 before. The [next round](#a-minute-after-large-answers) shows that this was chance between two single runs, and that the allocator holds the memory.
- The heap was measured on a Mac, so its sizes are those that the program asks for. Linux adds its own.
- Pitu now uses the interface of rustls without buffers, which fewer programs use. It panics when it gets fewer bytes than the time before, so Pitu always passes on what is unfinished. Tests send forged, cut and random records with valid keys. Since the [next round](#a-minute-after-large-answers) there are fuzz targets for the handshake and for the records after it.

### A minute after large answers

A third round, later on 23 December 2026, on another server of the same size with Ubuntu 26.04. The round before had one open question: a minute after 1,000 HTTP/2 clients that load 100 KB answers, Pitu held 119 MiB, and 83 before its last change. **The last change is not the cause, but the memory is real. The allocator of the system kept it, and with jemalloc it is gone.** The [raw output](../../bench/results/2026-12-23-memory) has every run.

Five rounds, all processes in MiB, the middle and the range:

| | nginx | Before a quiet connection gave its buffers back | After it |
| --- | --- | --- | --- |
| Under load | 54.1 (51.0–78.7) | 138.8 (134.5–149.5) | 134.7 (129.2–140.4) |
| One minute later | **49.2** (46.5–56.4) | 124.3 (121.6–131.7) | 112.3 (97.4–138.4) |

The same version ends anywhere between 97 and 138 MiB, so one run cannot compare two versions.

#### What holds it

Nothing of a connection is left after a minute. The clients are gone, and Pitu closes unused connections to the application after 30 seconds. glibc itself says what it holds then:

| | Resident | Heap | In use | Holes | Resident after a trim |
| --- | --- | --- | --- | --- | --- |
| Before a quiet connection gave its buffers back | 115.7 MiB | 131.7 | 0.5 | 131.2 | 7.0 |
| After it | 119.7 MiB | 134.6 | 0.6 | 134.0 | 7.3 |

So it is neither an object of Pitu nor a buffer in hyper, h2 or tokio-util. glibc gives memory back only from the end of its heap, and a few small blocks near the end are still in use. Many of them are in its cache of small blocks for each thread: without that cache 53 MiB stay.

#### What was tried

| Change | One minute later | Speed | Result |
| --- | --- | --- | --- |
| Blocks of 64 KB and more get memory of their own | 76 MiB | 12% less in one run | Not kept |
| The same from 16 KB | 58 MiB | 19% less in one run | Not kept |
| One arena | 127 MiB | – | Not kept |
| No cache of small blocks for each thread | 53 MiB | – | Not kept. It is a variable that has to be there before Pitu starts |
| `malloc_trim` | 7 MiB | – | Pitu has no `unsafe` code, and the only crate with a safe function for it needs Rust 1.95 and brings about 20 others |
| jemalloc that gives memory back after 10 seconds, its default | 11 MiB | As below | Not kept: 181 MiB under load in the same run |
| jemalloc that gives memory back after 1 second | **11 MiB** | As below | **Kept** |

The first six rows are one run each. Servers that take turns, 14 rounds. The version before is 100%, and the range holds the median in 95% of random samples:

| Case | Requests per second | Processor time for each request | MiB before | MiB now |
| --- | --- | --- | --- | --- |
| HTTP/2, 1 KB, 1,000 × 1 | **112.0** (107.2–123.4) | **89.8** (84.0–93.0) | 87.7 | 80.5 |
| HTTP/2, 100 KB, 1,000 × 1 | 102.4 (100.0–105.4) | 97.9 (95.7–100.0) | 146.6 | 131.0 |
| HTTP/2, 1 KB, 8 × 8 | 104.4 (100.6–108.4) | 95.7 (92.2–99.1) | 9.3 | 9.9 |
| HTTP/1.1, 1 KB, 16 | 99.4 (95.4–105.1) | 101.1 (94.7–104.5) | 6.7 | 7.0 |
| HTTP/1.1, 1 KB, 1,000 | 102.4 (99.0–110.3) | 96.0 (91.4–100.3) | 73.3 | 68.9 |
| HTTP/1.1, 100 KB, 16 | 102.1 (98.9–107.7) | 97.7 (94.7–98.9) | 9.6 | 11.1 |

Only the first row is a clear gain. No row is a clear loss. The other states of a server, one run each, in MiB:

| Case | Before | Now |
| --- | --- | --- |
| 1 site, no connection | **4.9** | 5.4 |
| 100 sites, no connection | **5.2** | 6.0 |
| 1,000 quiet HTTP/1.1 connections | 22.4 | **14.6** |
| Five seconds after they left | 22.4 | **8.4** |
| 1,000 quiet HTTP/2 connections | 35.2 | **31.6** |
| Five seconds after they left | 35.2 | **9.1** |
| HTTP/2, 1 KB, 1,000 × 1, full load | 71.7 | **67.4** |
| One minute later | 71.7 | **9.9** |

mimalloc was [not kept](#what-was-tried) in the first round, because a quiet connection became more expensive with it. With jemalloc it becomes cheaper, and that is the difference between the two.

#### Fuzzing the TLS records

Since the second round Pitu reads and writes TLS records itself, with the interface of rustls without buffers. Two fuzz targets now play the client. [`records`](../../fuzz/fuzz_targets/records.rs) finishes a handshake and then seals whatever it wants with the right keys: messages in parts, new keys, alerts, padding, records that are too long, and changed ones, while the network cuts them anywhere. [`handshake`](../../fuzz/fuzz_targets/handshake.rs) does the same before the handshake is over. They [check](../../crates/pitu/tests/invariants/records.rs) that Pitu never panics, never waits without a reason, never gives an application a byte that the client did not send, loses nothing in either direction, and never goes on after an error.

Five minutes for each, on a Mac: 3.1 million inputs for `handshake` and 255,000 for `records`, without a finding in the last run. Before that, three things came up, and each is a test now:

- **Pitu read on after its own goodbye.** An error in what came then made rustls send an alert after the goodbye, which it asserts not to do. No part of Pitu reads at that point, so no server was affected. A read there now gives the end.
- Two correct clients that the check itself refused: padding in TLS 1.3, and a goodbye that is marked as fatal.

#### Trust in the change of the allocator

- jemalloc is C code. It is the second library in C after AWS-LC, and the build now needs `make`. `tikv-jemallocator` is maintained and has 34 million downloads in 90 days.
- It is only used on Linux with glibc, and only by the program `pitu`. The library leaves the choice to its user.
- The time of one second is set when Pitu is built from its repository. `cargo install` does not read that file and gets 10 seconds, with more memory under load.
- jemalloc is built for the page size of the machine that builds it. A build for ARM servers with pages of 16 or 64 KB has to say so (`JEMALLOC_SYS_WITH_LG_PAGE`). This is not tested.

### Four servers in one run

nginx, Pitu, Apache httpd (event MPM) and Caddy as HTTPS proxies for the same small test application, one after the other in every round. Measured on 29 and 30 December 2026 with Pitu at commit 5b0efa0, on two servers with 2 shared processors and 4 GB of memory each: one with Ubuntu 26.04, one with 24.04. The [plan](../../bench/results/2026-12-29-common/plan.md) was written before the run, with the rule for a clear result and the promise to publish Ubuntu 26.04 first whatever it says. The [raw output](../../bench/results/2026-12-29-common) has every run, the [versions](../../bench/results/2026-12-29-common/ubuntu-26.04/machine.txt) and all tables of both servers. The [configurations](../../bench/README.md#https-on-one-small-server) say why a setting differs from its default.

**One server is better than another only when it is better in every round that counts.** Memory and reloads were not measured in turns, so there the ranges must not touch, and for reloads each server needs two runs that count. Bold in the tables means better than all others by this rule. Connections such as 8 × 8 are 8 connections with 8 requests at once on each.

- **Requests at full load:** on Ubuntu 26.04 Pitu answers more than nginx in all eight cases. On 24.04 it does in six, and two are not clear.
- **Waiting time at full load:** for one request in a hundred (p99), Pitu is quicker in two cases on 26.04 and nginx in three, all three with 1,000 connections. The other three are not clear.
- **Waiting time at a steady 1,000 requests a second:** no clear difference between nginx and Pitu.
- **Uploads:** an nginx that keeps them in memory answers more than Pitu over HTTP/2. Over HTTP/1.1 the difference is not clear.
- **Memory:** Pitu needs less than nginx in ten of the eleven measurements on 26.04 and in nine on 24.04. This is the highest memory of each run. While 1,000 HTTP/2 connections load 100 KB, nginx needs half of what Pitu does on 26.04 and a third on 24.04.
- **Reloads:** Pitu keeps all connections open, the others close them. No server loses a request, but Apache falls far behind.

At full load Apache and Caddy answer fewer requests than nginx and Pitu in every case.

#### Speed in the common run

Requests per second at full load on Ubuntu 26.04, the middle and the range. nginx and Pitu have five to seven rounds in common in each case, Apache and Caddy three to seven that count:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 13,175 (8,566–14,378) | **15,638** (14,790–16,387) | 4,122 (3,732–4,344) | 3,319 (3,279–3,696) |
| HTTP/1.1 | 1 KB | 1,000 | 9,352 (8,025–9,987) | **11,778** (9,815–12,285) | 3,448 (2,960–3,589) | 2,993 (2,754–3,202) |
| HTTP/1.1 | 100 KB | 16 | 2,938 (2,736–3,239) | **3,836** (3,588–4,015) | 1,486 (1,462–1,611) | 1,692 (1,678–1,822) |
| HTTP/1.1 | 100 KB | 1,000 | 2,771 (2,582–2,938) | **3,654** (3,183–3,784) | 1,184 (1,124–1,287) | 1,660 (1,605–1,796) |
| HTTP/2 | 1 KB | 8 × 8 | 13,376 (11,463–14,696) | **20,046** (19,677–20,930) | 3,038 (2,717–3,285) | 2,594 (2,486–2,764) |
| HTTP/2 | 1 KB | 1,000 × 1 | 8,265 (7,526–8,893) | **9,279** (8,812–9,665) | 2,138 (2,097–2,156) | 2,211 (2,094–2,341) |
| HTTP/2 | 100 KB | 8 × 8 | 2,088 (2,009–2,228) | **3,600** (3,360–3,878) | 1,044 (1,009–1,091) | 1,278 (1,217–1,323) |
| HTTP/2 | 100 KB | 1,000 × 1 | 2,477 (2,390–2,762) | **2,791** (2,651–2,952) | 657 (558–695) | 1,066 (832–1,083) |

Pitu in percent of nginx in the same round, on both servers. For requests more than 100 is better for Pitu, for p99 less than 100. Bold is clear in every round, for Pitu or for nginx:

| Protocol | Answer | Connections | Requests, 26.04 | Requests, 24.04 | p99, 26.04 | p99, 24.04 |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | **122** (103–173) | 118 (58–127) | 86 (63–112) | 97 (87–370) |
| HTTP/1.1 | 1 KB | 1,000 | **126** (103–149) | **124** (110–138) | 158 (97–191) | 143 (92–163) |
| HTTP/1.1 | 100 KB | 16 | **137** (113–140) | **144** (131–153) | 79 (65–163) | **73** (68–84) |
| HTTP/1.1 | 100 KB | 1,000 | **129** (114–142) | **133** (123–135) | **178** (134–210) | **203** (183–228) |
| HTTP/2 | 1 KB | 8 × 8 | **150** (137–172) | **150** (128–164) | **71** (44–86) | **72** (61–89) |
| HTTP/2 | 1 KB | 1,000 × 1 | **109** (103–117) | 113 (99–121) | **182** (125–267) | **179** (149–227) |
| HTTP/2 | 100 KB | 8 × 8 | **170** (161–184) | **123** (116–154) | **56** (50–88) | 97 (81–105) |
| HTTP/2 | 100 KB | 1,000 × 1 | **111** (102–120) | **116** (112–131) | **270** (178–306) | **279** (238–326) |

p50 / p99 in milliseconds at full load on 26.04, with the range of the p99:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 1.2 / 1.9 (1.7–5.1) | 1.0 / 1.7 (1.6–3.5) | 3.5 / 9.7 (8.7–11) | 4.0 / 15 (14–16) |
| HTTP/1.1 | 1 KB | 1,000 | 53 / 75 (67–96) | 82 / 106 (93–150) | 60 / 2,032 (184–2,982) | 322 / 455 (426–492) |
| HTTP/1.1 | 100 KB | 16 | 5.3 / 9.2 (7.8–10.0) | 4.0 / 7.3 (6.1–13) | 7.7 / 38 (36–43) | 8.6 / 22 (20–23) |
| HTTP/1.1 | 100 KB | 1,000 | 95 / **176** (162–236) | 274 / 315 (307–463) | 59 / 4,588 (3,244–6,881) | 610 / 745 (713–803) |
| HTTP/2 | 1 KB | 8 × 8 | 4.7 / 7.1 (5.9–12) | 3.1 / **5.0** (4.5–5.6) | 19 / 57 (50–63) | 22 / 48 (45–50) |
| HTTP/2 | 1 KB | 1,000 × 1 | 56 / **86** (75–119) | 104 / 143 (122–205) | 117 / 1,081 (705–1,245) | 451 / 614 (582–639) |
| HTTP/2 | 100 KB | 8 × 8 | 30 / 42 (38–58) | 18 / **26** (23–36) | 60 / 105 (98–119) | 49 / 86 (83–95) |
| HTTP/2 | 100 KB | 1,000 × 1 | 96 / **164** (141–223) | 352 / 401 (393–557) | 270 / 2,556 (1,458–3,965) | 918 / 1,130 (1,098–1,589) |

**With 1,000 connections, do not read this table alone.** The load tool counts a request when its answer is complete, so one that is still waiting at the end of the six seconds is missing. That flatters a server that lets some clients wait. The average follows from the connections and the requests per second, so it includes the clients that still wait:

| 1,000 connections | nginx p50 / p99.9 / average | Pitu p50 / p99.9 / average |
| --- | --- | --- |
| HTTP/1.1, 1 KB | 53 / 7,143 / 107 | 82 / 111 / 85 |
| HTTP/1.1, 100 KB | 95 / 7,799 / 361 | 274 / 336 / 274 |
| HTTP/2, 1 KB | 56 / 91 / 121 | 104 / 145 / 108 |
| HTTP/2, 100 KB | 96 / 182 / 404 | 352 / 408 / 358 |

nginx answers some connections again and again while others wait, over HTTP/1.1 for seconds. Pitu treats them alike, so its average and its median are close. For most visitors nginx is quicker then, and for the others much slower.

**A site is seldom at full load.** With 1,000 connections that ask for 1,000 requests a second together, nginx uses 18% of its processor and Pitu 21% over HTTP/1.1 and 23% over HTTP/2. For each request Pitu needs 122% and 127% of the time of nginx, in the middle of rounds that do not agree. At full load it needs less than nginx, in all eight cases and every round. p50 / p99 in milliseconds:

| Protocol | Answer | Connections | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 1,000 | 0.3 / 0.8 (0.7–1.3) | 0.3 / 0.8 (0.6–1.1) | 0.8 / 3,441 (1,950–4,522) | 0.6 / 3.8 (2.7–8.0) |
| HTTP/2 | 1 KB | 1,000 × 1 | 0.4 / 1.7 (1.0–2.2) | 0.4 / 2.4 (1.2–2.6) | 117 / 3,736 (2,949–4,784) | 0.8 / 33 (5.2–50) |

Caddy keeps up with the rate. Apache lets some clients wait for seconds.

**Uploads** of 100 KB, against three settings of nginx. The first is its default, which writes them to a file:

| Protocol | Answer | Connections | nginx | nginx, in memory | nginx, passed on | Pitu |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 1,856 (1,742–1,941) | 3,902 (3,411–4,112) | 2,504 (2,079–2,564) | 3,443 (3,362–3,838) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 1,930 (1,869–1,965) | **3,794** (3,262–3,955) | 3,101 (2,160–3,360) | 3,324 (2,963–3,697) |

The fair comparison is the one with nginx in memory. Pitu answers 90% of its requests over HTTP/1.1 (83 to 113 in the rounds) and 91% over HTTP/2 (83 to 97). On 24.04 it is 100% (83 to 110) and 93% (82 to 98). An [earlier run](#uploads-against-three-settings-of-nginx) with 16 rounds had nginx ahead over both protocols.

#### Memory in the common run

All processes in MiB (PSS) on 26.04, the highest value of a run and the value a minute later. One to three runs count for each number. A question mark means that no run counts, and then nothing in the row is bold:

| Case | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- |
| 1 site, no connection | 12.4 (12.2–12.4) | **6.2** (6.1–6.2) | 12.0 (11.8–12.1) | 44.7 (44.4–45.0) |
| 1,000 quiet HTTP/1.1 connections | 35.0 (34.8–35.5) | **14.2** (14.1–14.4) | 126.1 (125.8–126.3) | 85.4 (84.7–87.5) |
| 1,000 quiet HTTP/2 connections | 40.6 (40.5–40.6) | **31.3** (31.1–31.5) | 209.9 (209.3–210.3) | 93.0 (92.7–94.6) |
| HTTP/2, 1 KB, 1,000 × 1, full load | 59.0 (58.6–59.2) | 39.6 (39.5–39.7) | 228.5 (219.0–238.1) | ? |
| One minute later | 58.4 (57.5–58.4) | 10.7 (10.4–11.0) | 204.5 (179.1–229.9) | ? |
| HTTP/2, 100 KB, 1,000 × 1, full load | 54.3 (48.8–59.8) | 112.1 (98.2–117.9) | ? | 257.2 (254.6–262.7) |
| One minute later | 50.9 (45.7–56.0) | 11.7 (11.5–12.5) | ? | 257.2 (256.9–262.8) |
| HTTP/1.1, 1 KB, 1,000, full load | 41.2 (40.6–41.4) | **28.4** (27.6–29.6) | 181.8 (175.3–188.3) | 188.2 (188.2–188.2) |
| One minute later | 40.6 (40.4–41.4) | **9.6** (9.4–9.9) | 183.6 (165.9–201.4) | 160.3 (160.3–160.3) |
| HTTP/1.1, 100 KB, 1,000, full load | 41.2 (40.9–43.0) | **29.7** (29.3–31.0) | 214.2 (194.5–214.5) | 190.1 (188.3–190.2) |
| One minute later | 39.0 (35.0–39.2) | **10.1** (10.0–10.5) | 203.4 (186.8–207.7) | 186.9 (141.6–188.3) |

- On 24.04 nginx needs less memory than on 26.04, and there it also needs less than Pitu while 1,000 HTTP/1.1 connections load 100 KB: 24 MiB against 30. The likely reason is OpenSSL, 3.0.13 there and 3.5.5 here. That is not proven.
- At the end of the shorter speed runs on 24.04 nginx needs less than Pitu in three of eight cases, all with 1,000 connections. The third is 1 KB over HTTP/1.1, 25 MiB against 26.
- With 100 KB over HTTP/2 Pitu needs 98 to 118 MiB, nginx 49 to 60. On 24.04 it is 105 to 106 against 34 to 35.

#### Reload in the common run

100 connections at 2,000 requests a second for 20 seconds, while the configuration changes ten times. Every server gets the same change, a site that is added and taken away. Here is Ubuntu 24.04, because on 26.04 the host disturbed all runs of nginx over HTTP/1.1 with reloads, and all of Pitu without. With ten reloads the [tables of 26.04](../../bench/results/2026-12-29-common/ubuntu-26.04/tables.md) point the same way where both have a result.

| Ten reloads | nginx | Pitu | Apache | Caddy |
| --- | --- | --- | --- | --- |
| Requests lost, HTTP/1.1 | 0 (0–0) | 0 (0–0) | 0 (0–0) | 0 (0–0) |
| Requests lost, HTTP/2 | 0 (0–0) | 0 (0–0) | 0 (0–0) | 0 (0–0) |
| Requests sent again, HTTP/1.1 | 155 (131–179) | **0** (0–0) | 297 (151–469) | 288 (242–314) |
| Requests sent again, HTTP/2 | 210 (207–212) | 0 (0–0) | 607 (602–612) | 290 (286–321) |
| Connections closed, HTTP/1.1 | 1,000 (1,000–1,000) | **0** (0–0) | 1,214 (1,134–1,904) | 1,000 (1,000–1,000) |
| Connections closed, HTTP/2 | 1,000 (1,000–1,000) | 0 (0–0) | 1,258 (1,252–1,263) | 1,000 (1,000–1,000) |
| p99 without a reload in ms, HTTP/1.1 | 1.1 (0.8–1.4) | 0.8 (0.8–0.8) | 12 (2.1–22) | 12 (11–18) |
| p99 with ten reloads in ms, HTTP/1.1 | 71 (68–75) | **1.3** (0.8–1.4) | 3,899 (2,195–4,784) | 116 (105–123) |
| p99 without a reload in ms, HTTP/2 | **0.9** (0.9–0.9) | 2.8 (2.5–3.1) | 14 (13–15) | 86 (61–93) |
| p99 with ten reloads in ms, HTTP/2 | 78 (74–82) | 2.2 (2.2–2.2) | 10,420 (10,224–10,617) | 217 (182–291) |
| Answers of 40,000 requests, HTTP/1.1 | 40,001 (40,000–40,002) | 40,004 (40,002–40,004) | 39,999 (33,782–40,000) | 40,002 (40,001–40,006) |
| Answers of 40,000 requests, HTTP/2 | 40,001 (40,000–40,002) | 40,002 (40,002–40,002) | 21,244 (20,867–21,620) | 40,001 (39,992–40,009) |

A request is lost when the client gets no answer although it may send it again. The client sends a request again when its connection closes before the answer. One that may not do that, for example for an order form, sees an error. The last rows also count the answers to the first requests before the rate starts, so they can be above 40,000.

Two or three runs count for each number, and one for Pitu over HTTP/2 with reloads. Without a reload the two machines disagree over HTTP/2: Pitu waits less on 26.04 and nginx on 24.04. So nothing follows from those rows.

#### Trust in the common run

- This page belongs to Pitu, and we ran the test ourselves. Repeat it before you rely on it: the scripts and the plan are in the repository.
- Small, shared servers without a network between the machines, and one processor for each web server. How the four use several is not measured. Neither are PHP, static files and compression, which no server did.
- The hosts were busy. On 26.04, 397 speed runs were made and 204 do not count, on 24.04 324 and 108. A run does not count when other machines took more than 1.5% of the web server's processor or more than 3% of the load tool's. A disturbed run was repeated up to three times, and every one is in the raw output with a mark. Of the reload runs 110 of 136 do not count on 26.04 and 66 of 103 on 24.04, of the memory runs 85 of 157 and 56 of 131. Quiet connections were not checked for disturbance, because a busy processor changes little about memory at rest.
- For 100 KB over HTTP/1.1 the load tool used 91% to 100% of its own processor with Pitu, so Pitu may be able to do more there. For uploads over HTTP/1.1 it was at 85% or more with both Pitu and nginx in memory.
- Access logs are off everywhere, because Pitu has none yet.
- Each server has the settings of an administrator who wants 1,000 connections, not more: see the reasons in the configurations. nginx has 32 buffers of 8 KB for an answer, so that 100 KB fit in memory, and we did not try other sizes. In Pitu the two limits for one address are raised, because the whole load comes from one. Another choice can move Apache and Caddy too. Go's garbage collector, for example, has its default, which trades memory against speed.
- The script for the tables changed after the run. It stopped at a server without a run that counts. Now it prints a question mark and no bold in that row, and a reload result needs two runs of each server to be bold.
- The plan says that the configurations are those of the first common run. Three lines have changed since: nginx no longer writes a warning for each upload that goes to a file, and Pitu got the two limits for one address.

#### The run before it

The first common run was on 23 December 2026, on Ubuntu 26.04 ([raw output](../../bench/results/2026-12-23-common)). Pitu had another client for applications then. With 1,000 busy HTTP/2 connections and small answers its middle was 87% of nginx (72 to 107 in the rounds), and it needed 215 MiB for 1,000 HTTP/1.1 clients that load 100 KB. In its reload test Pitu and Caddy got new sites while nginx and Apache got only a changed comment. The new run gives every server the same change.

### pitu-http against hyper

Pitu's [own client](../rfcs/0003-pitu-http.md) for the application against hyper's, as step 5 of RFC 0003 asks. Both are the same program with another [`application_client`](../configuration.md#the-client-for-applications). 23 December 2026, on the same server with Ubuntu 26.04. The [raw output](../../bench/results/2026-12-23-pitu-http) has every run and the [plan](../../bench/results/2026-12-23-pitu-http/plan.md), which was written before the main run and after the trials.

The [5% margin for p99](../rfcs/0003-pitu-http.md#how-to-judge-p99) came after these runs. The p99 verdicts below use it for all four client comparisons and the engine for visitors.

**The first run missed the rule.** With 1,000 busy HTTP/2 connections `pitu-http` answers 27% more requests with 35% less memory, but an upload over HTTP/1.1 is 5% slower with a 15% higher p99, and the original plan allowed 3% and no higher p99. The upload is [corrected](#why-uploads-over-http11-were-slower) and all cases are [measured again](#the-clients-again-with-nginx).

`pitu-http` in percent of hyper, the middle of 16 rounds. The brackets hold the middle of 95% of random samples.

| Protocol | Case | Connections | hyper, requests/s | pitu-http, requests/s | Requests | p99 | Memory |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/2 | 1 KB | 1,000 × 1 | 9,660 | 12,162 | **126.9** (121.1–135.7) | 80.8 (75.4–83.0) | **65.1** (46.7–75.1) |
| HTTP/2 | 1 KB | 8 × 8 | 21,696 | 30,316 | 139.4 (133.2–146.0) | 81.0 (72.1–85.7) | 61.0 (60.5–61.8) |
| HTTP/2 | 100 KB | 8 × 8 | 3,698 | 3,893 | 104.0 (100.9–109.7) | 101.8 (97.7–104.7) | 83.2 (81.6–88.1) |
| HTTP/2 | 100 KB | 1,000 × 1 | 3,346 | 3,432 | 102.7 (100.1–103.9) | 98.8 (96.3–103.8) | 71.3 (63.8–75.8) |
| HTTP/1.1 | 1 KB | 16 | 24,248 | 25,155 | 103.3 (98.2–107.1) | 96.4 (94.5–98.8) | 82.6 (82.6–82.6) |
| HTTP/1.1 | 1 KB | 1,000 | 11,906 | 14,037 | 119.1 (113.6–123.4) | 80.0 (77.2–81.4) | 44.7 (41.2–49.5) |
| HTTP/1.1 | 100 KB | 16 | 6,030 | 6,348 | 103.5 (99.2–107.2) | 99.1 (96.5–109.2) | 52.0 (51.1–52.9) |
| HTTP/1.1 | 100 KB | 1,000 | 5,133 | 5,560 | 108.2 (103.3–112.8) | 94.1 (88.9–100.0) | 14.6 (13.8–15.1) |
| HTTP/1.1 | Upload of 100 KB | 16 | 4,783 | 4,582 | **95.0** (90.9–99.6) | **115.3** (106.4–121.3) | 89.8 (88.1–91.5) |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 4,680 | 5,104 | 109.1 (104.0–112.0) | 90.2 (85.6–92.4) | 79.2 (77.0–81.1) |
| HTTP/1.1 | The application closes each time | 16 | 7,672 | 7,792 | 102.1 (97.9–106.2) | 96.8 (93.6–101.1) | 93.0 (93.0–93.0) |
| HTTP/2 | The application closes each time | 8 × 8 | 7,282 | 8,316 | 113.8 (109.3–119.2) | 94.7 (86.7–95.9) | 68.2 (67.2–69.2) |

At a fixed rate, where p99 is the waiting time of a server that is not full:

| Protocol | Case | Connections | Requests/s | hyper, p99 | pitu-http, p99 | p99 | Memory |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 5,000 | 1.5 ms | 1.0 ms | 81.9 (57.9–95.7) | 93.2 (93.2–93.2) |
| HTTP/2 | 1 KB | 1,000 × 1 | 4,000 | 1.4 ms | 2.5 ms | 115.5 (89.4–193.0) | 98.4 (71.8–121.0) |
| HTTP/2 | 100 KB | 8 × 8 | 1,000 | 2.7 ms | 2.8 ms | 104.6 (55.5–105.9) | 105.1 (94.5–106.4) |
| HTTP/1.1 | Upload of 100 KB | 16 | 1,500 | 1.9 ms | 1.8 ms | 84.1 (70.2–120.2) | 94.1 (92.2–96.0) |

The HTTP/1.1 upload at full load and 1 KB over HTTP/2 at a fixed rate **missed** the p99 limit. Three results are **Not decidable**. At full load the range crosses the limit for 100 KB over HTTP/1.1 with 16 connections. At a fixed rate it crosses for 100 KB over HTTP/2 and for the upload.

At 1,000 requests a second, 100 KB over HTTP/2 is 0.1 points over the limit for memory. That is 0.2 MiB, and the range goes to both sides.

Memory of the whole process in MiB (PSS), one run for each number:

| Case | hyper | pitu-http | A minute later, hyper | A minute later, pitu-http |
| --- | --- | --- | --- | --- |
| 1 site, no connection | 5.1 | 5.2 | | |
| 1,000 quiet HTTP/1.1 connections | 14.7 | 14.5 | 8.2 | 7.6 |
| 1,000 quiet HTTP/2 connections | 31.2 | 30.5 | 8.8 | 8.3 |
| HTTP/2, 1 KB, 1,000 × 1, full load | 65.2 | **39.5** | 10.6 | 9.7 |
| HTTP/2, 100 KB, 1,000 × 1, full load | 131.6 | **109.2** | 11.2 | 10.2 |
| HTTP/1.1, 1 KB, 1,000, full load | 58.0 | **28.6** | 9.1 | 8.6 |
| HTTP/1.1, 100 KB, 1,000, full load | 224.7 | **32.4** | 10.7 | 8.6 |

**Reload under load.** 100 connections at 2,000 requests a second, with ten reloads and without, two runs each: no request was lost or sent again and no connection closed with either client. p99 was 0.6 to 1.2 ms over HTTP/1.1 and 2.4 to 2.5 ms over HTTP/2 with reloads, for both.

**Every byte.** `check.py` sends requests with a number of their own and compares each byte of the answers and uploads, while Pitu reloads each second and some clients leave early. The application answers with a length, in chunks, until it closes, without a body, after a 103, or before the upload is over. 0 of 460,105 answers were wrong, 229,536 of them through `pitu-http`.

#### What was changed for uploads

In a first trial `pitu-http` was 19% slower with uploads over HTTP/2. An upload arrives in parts of 16 KB, and it wrote each part with its own system call: [70,000 writes in three seconds](../../bench/results/2026-12-23-pitu-http/profile-uploads.txt), hyper 22,000. Parts that are there already now leave together, up to 64 KiB, and the first ones together with the head. No part waits for the next one.

That made uploads over HTTP/2 9% faster than hyper's. Over HTTP/1.1 it did not clearly help: 7% and 5% slower in two trials before, 5% after. There both clients make the same number of writes, and `pitu-http` reads less often, but more of its time goes into the kernel (63% against 59%). [The next section but one](#why-uploads-over-http11-were-slower) has the reason.

To let other requests go first before a request is written was tried too. It made small answers over HTTP/1.1 slower (97% of hyper in place of 101%), and was not kept.

#### Why uploads over HTTP/1.1 were slower

The same day, for [issue 95](https://github.com/sokmo-io/pitu/issues/95). The [raw output](../../bench/results/2026-12-23-pitu-http-uploads) has the traces and every run.

For one connection both clients made the same calls in the same order: read 16 KB from the visitor, write 16 KB to the application, six times for 100 KB, then one read and one write for the answer. So these ideas were wrong: the check for a closed connection costs no system call, and nobody reads the answer in vain or in larger steps.

With 16 connections one thing differed. Pitu's writes woke the application 2.0 to 2.3 times for each upload with `pitu-http`, and 1.4 times with hyper. Three changes were tried against each other, 10 rounds, in percent of hyper:

| Upload of 100 KB, HTTP/1.1, 16 connections | Writes for each upload | Requests | p99 |
| --- | --- | --- | --- |
| `pitu-http` as before | 6 | 100.3 (93.7–102.9) | 107.4 (103.3–114.5) |
| No empty slices in a write | 6 | 99.6 (94.8–102.5) | 105.9 (101.3–110.5) |
| Other requests have a turn before each write | 6 | 101.2 (97.2–104.3) | 107.3 (103.1–111.9) |
| **Parts leave together while each turn brings one** | **3** | **116.9** (107.8–125.9) | **87.2** (80.5–96.7) |

- **What helps is fewer writes.** Each takes about 15 µs and can wake the application. Over HTTP/1.1 only one part of 16 KB arrives in each turn of the task, so the first change, which joined parts that are there already, found nothing to join.
- The finished change makes 2.9 writes for each upload, and they wake the application 0.9 times.
- Now a part waits for one more turn, and for another one as long as each turn brings a part, up to 64 KiB. A turn without a new part ends that, so nothing waits for the visitor. The head and the first part leave at once.
- Why hyper wakes the application less often with the same number of writes was not known at this point. [Small answers](#small-answers-over-http11) showed the reason later.
- Before the change `pitu-http` had 95% of hyper's requests in one run and 100% in this one. The slower p99 was there in both.

#### The time limit of an upload

A visitor has 20 seconds in which nothing arrives, and time in which the application is slow to read should not count. It did count: `pitu-http` asks for more of the upload while it still holds bytes, and that started the clock. An application that read nothing for 20 seconds could cost a visitor the request. A test shows it, and the clock now stops while bytes wait for the application.

The client of hyper had the same mistake, shown with the same test. There Pitu does not see when bytes wait, because hyper owns the connection. So its socket now reports each write that the application did not take, and the clock stops in the same way ([#98](https://github.com/sokmo-io/pitu/issues/98)). One test runs both clients through the same five cases. A visitor who really sends nothing is still cut off after 20 seconds.

#### The clients again, with nginx

After that change, the same evening. All 16 cases with 10 rounds, in percent of hyper. nginx ran beside the two at full load. The [plan](../../bench/results/2026-12-23-pitu-http-uploads/plan.md) says what was added to it and when.

| Protocol | Case | Connections | Requests/s: hyper, pitu-http, nginx | Requests | p99 | Memory | nginx, requests |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Upload of 100 KB | 16 | 5,019 · 5,654 · 2,660 | **109.2** (106.2–123.0) | **90.8** (86.7–100.0) | 95.1 | 53 |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 5,201 · 5,466 · 2,757 | 103.5 (100.0–107.3) | 94.4 (91.0–98.5) | 78.4 | 53 |
| HTTP/2 | 1 KB | 1,000 × 1 | 10,108 · 13,235 · 12,068 | **130.8** (126.0–135.5) | 79.8 (75.7–83.0) | **50.6** | 125 |
| HTTP/2 | 1 KB | 8 × 8 | 23,440 · 32,798 · 21,207 | 137.5 (130.1–144.9) | 72.1 (70.8–79.4) | 65.3 | 90 |
| HTTP/2 | 100 KB | 8 × 8 | 4,044 · 4,210 · 2,990 | 102.6 (99.3–107.6) | 98.8 (95.7–104.3) | 83.7 | 72 |
| HTTP/2 | 100 KB | 1,000 × 1 | 3,559 · 3,638 · 3,191 | 103.5 (98.0–106.7) | 98.7 (92.9–102.5) | 69.5 | 90 |
| HTTP/1.1 | 1 KB | 16 | 25,346 · 24,815 · 22,944 | **96.4** (93.0–102.5) | 100.9 (96.8–106.2) | 83.7 | 95 |
| HTTP/1.1 | 1 KB | 1,000 | 12,666 · 15,002 · 13,610 | 118.9 (112.7–121.9) | 84.0 (83.0–86.4) | 44.3 | 107 |
| HTTP/1.1 | 100 KB | 16 | 6,486 · 6,712 · 4,755 | 100.2 (93.3–110.9) | 99.2 (94.2–109.3) | 51.1 | 68 |
| HTTP/1.1 | 100 KB | 1,000 | 5,454 · 5,752 · 3,616 | 106.6 (100.5–113.7) | 96.0 (91.7–104.0) | 13.8 | 67 |
| HTTP/1.1 | The application closes each time | 16 | 7,733 · 7,853 · 7,868 | 101.4 (98.3–110.6) | 96.8 (94.2–100.6) | 94.0 | 103 |
| HTTP/2 | The application closes each time | 8 × 8 | 7,500 · 8,526 · 7,453 | 114.7 (108.9–119.7) | 96.0 (91.2–101.1) | 68.7 | 102 |

- **The upload over HTTP/1.1 is within the limits.** A run of 16 rounds before this one had 113.6 (110.5–114.9), with a p99 of 91.8 (85.9–95.2).
- **One case missed the limit for speed.** With 1 KB over HTTP/1.1 and 16 connections the result was 96.4, and the limit is 97. Its range reaches from 93 to 102. So this one case was measured once more with 40 rounds, which was decided before the run: 101.1 (98.2–103.9), with a p99 of 97.7. The first comparison had 103.3. For a request without a body, the change for uploads adds no more than one comparison. All three numbers count, and the 96.4 is not taken back.
- At a fixed rate p99 was 90 (1 KB, HTTP/1.1), 89 (1 KB, HTTP/2, range 30–158), 90 (upload) and 106 (100 KB, HTTP/2, range 100.0–125.9). The last one **missed** the p99 limit. Memory there was 89 to 103.5.
- Three p99 results are **Not decidable**. The ranges cross the limit for 1 KB and 100 KB over HTTP/1.1 with 16 connections at full load and for 1 KB over HTTP/2 at a fixed rate.
- nginx answers fewer requests than `pitu-http` in eleven of the twelve cases, and about as many in the other. With 1,000 connections its p99 is lower in three of four cases, for the reason [above](#speed-in-the-common-run). It writes an upload of this size to a file first, which is its default and costs it much here. So the upload rows do not say how Pitu compares with an nginx that keeps an upload in memory. Such an nginx [is faster than Pitu](#uploads-against-three-settings-of-nginx).
- 0 of 462,077 answers were wrong, with a reload each second, 227,527 of them through `pitu-http`.

Memory in MiB at full load with 1,000 connections, the middle of three passes with all values:

| Case | hyper | pitu-http | A minute later, both |
| --- | --- | --- | --- |
| HTTP/2, 1 KB | 64.5 (64.1–64.8) | **38.9** (38.6–39.2) | 9.8, 9.1 |
| HTTP/2, 100 KB | 130.3 (127.4–130.7) | 116.1 (112.6–**144.2**) | 10.8, 10.8 |
| HTTP/1.1, 1 KB | 58.0 (57.8–58.9) | **28.1** (27.8–28.2) | 9.2, 8.8 |
| HTTP/1.1, 100 KB | 218.6 (212.7–222.9) | **32.2** (32.0–32.9) | 10.5, 9.2 |

One of the three passes with 100 KB over HTTP/2 took more than hyper. At rest both need the same.

22 of 716 runs do not count. What [limits the first comparison](#trust-in-the-comparison-of-the-clients) limits this one too, and 10 rounds are fewer than 16.

#### Small answers over HTTP/1.1

The case that missed the limit: 1 KB, HTTP/1.1, 16 connections. 24 December 2026, on the same server. The [raw output](../../bench/results/2026-12-24-pitu-http-default) has every run, and [`trials.txt`](../../bench/results/2026-12-24-pitu-http-default/trials.txt) says which file is which.

**It was not chance.** Two more duels of 40 rounds gave the code of that day 97.4% (94.3–99.5) and 95.9% (94.1–99.8) of hyper's requests. The 101.1% of the 40 rounds above was the lucky number, not the 96.4%.

Both clients make the same four system calls for a request: two reads, a write to the application and a write to the visitor. `pitu-http` needs 10% fewer instructions of its own (50,300 against 56,000 for each request). It lost that again in the kernel, because its writes woke the application more often. A wake-up is a signal from one processor to the other:

| For each request | hyper | `pitu-http` before | Turn before the request | Turn before the answer | Both turns |
| --- | --- | --- | --- | --- | --- |
| Signals to the processor of the application | 0.33 | 0.57 | 0.48 | 0.46 | **0.33** |
| Processor time in interrupts, µs | 9.7 | 11.2 | 10.8 | 10.6 | **9.6** |

hyper hands a request to a second task, and an answer back to the first. So it first prepares all requests that arrived together, and then writes them one right after the other. The application wakes up once and finds several. `pitu-http` read, prepared and wrote one request at a time, and the application fell asleep in between.

Now a request lets the others that are ready go first, once before it is written and once before it is answered. There is still no second task and no copy. With it, a request that is only a head leaves with a plain write and not with a list of buffers.

| 1 KB, HTTP/1.1, 16 connections, 40 rounds, in percent | Requests, to hyper | Requests, to `pitu-http` before | p99, to before |
| --- | --- | --- | --- |
| Plain write alone | 98.0 (96.1–101.4) | 102.4 (98.9–106.9) | 98.4 (94.5–100.0) |
| Both turns alone | 100.4 (97.3–104.8) | 103.9 (97.9–107.4) | 97.2 (94.7–100.0) |
| **Both together** | **105.5** (102.9–108.1) | **109.4** (104.4–113.0) | 95.4 (92.6–97.5) |
| Both together, again, at another place in the order | 103.1 (101.6–106.0) | 107.9 (103.2–110.4) | 98.8 (97.1–101.2) |

- Each of the two changes alone is not proven: the range contains 100%. Only together they are clearly better, and only that was kept.
- **With 1,000 connections the same turns cost a lot**: `pitu-http` had 86% (81.5–89.9) of its own requests without them over HTTP/2, and 87% (77.6–88.4) over HTTP/1.1. A request then waits behind hundreds of others, and what it needs has left the cache of the processor. The application has enough to do and does not sleep, so there is no signal to save.
- To let only 16 or 32 requests wait at a time was no way out. They wait while all others pass them: with 32, p99 over HTTP/1.1 rose from 79% of hyper's to 111% (105–119).
- Over HTTP/2 the requests of a connection arrive together anyway, and turns only cost: 140% of hyper's requests without, 122% to 132% with them (8 × 8).

So requests take turns only over HTTP/1.1, and only while there are at most 128 client connections for each core. These 12 rounds chose the number:

| 1 KB, HTTP/1.1, connections | 16 | 32 | 64 | 128 | 256 |
| --- | --- | --- | --- | --- | --- |
| Without turns, in percent of hyper | 103.2 | 105.0 | 108.8 | 112.6 | 113.5 |
| With turns | **106.1** | **110.0** | **113.8** | **118.7** | 109.7 |

A connection without a request counts too. A server with many quiet connections and a few busy ones therefore does not take turns, and works as before.

Four other ideas were not kept: a turn only before the request (97.2% of hyper, 96.0–103.9), one timer for each connection in place of one for each request (96.0%, 90.3–98.6), an answer that arrived whole as one piece (97.3%, 95.9–108.9), and turns with `yield_now` of tokio, which also asks the kernel for news (97.6%, 96.3–101.4, with a p99 of 108.0%, 104.0–114.0). The first three had 15 rounds, the last one 12. An earlier trial of a turn before the request was not kept either. It had only one of the two turns.

#### Uploads without a length

An upload without a length goes to the application in chunks. `pitu-http` wrote each part as a chunk of its own, while [parts of an upload with a length](#why-uploads-over-http11-were-slower) already left together. Now both follow one rule, and the parts that leave together are one chunk.

The first version collected 64 KiB. Over HTTP/1.1 that needed 105% to 107% of hyper's memory, because each further turn takes a part from the visitor that would not be in memory otherwise. To collect only 32 KiB helped there, and cost 5% to 7% over HTTP/2, where the parts are in memory already. So parts that are there leave together up to 64 KiB, and an upload waits for another turn only while it has less than 32 KiB:

| Upload of 100 KB, 14 rounds, in percent of hyper | Requests, up to 64 KiB | Requests, now | Memory, up to 64 KiB | Memory, now |
| --- | --- | --- | --- | --- |
| HTTP/1.1, no length | 153.6 (143.7–159.9) | 150.2 (144.5–157.3) | 106.1 | **95.0** |
| HTTP/1.1, with a length, 13 rounds | 117.2 (111.2–120.3) | 108.9 (98.6–116.7) | 98.1 | **83.0** |
| HTTP/2, no length | 104.4 (99.9–109.0) | 99.2 (94.4–104.5) | 74.2 | 74.8 |
| HTTP/2, with a length | 104.8 (94.7–108.7) | 107.1 (102.5–112.0) | 72.2 | 72.3 |

Less memory has a price here: an upload with a length over HTTP/1.1 may be somewhat slower than before, though the ranges overlap.

#### Fewer writes for an upload

Each write to the application or the visitor costs more than the bytes in it. Two changes of 26 December 2026 save some of them ([plan, rounds and scripts](../../bench/results/2026-12-26-fewer-writes)):

- **A. More at once to the application.** While at most 16 uploads run on a core, each looks for more until it has 128 KiB. With more uploads it is as before: another look only below 32 KiB, and up to 64 KiB of what is there at once. The last part goes along as a whole, so a write can have almost one part more. How many writes this saves depends on how the upload arrives. In a test that brings 100 KB in parts of 16 KiB, one in each turn, two writes replace four. A turn that brings nothing new still ends this, so nothing waits for the visitor.
- **B. Read first, then write.** The engine of our own for visitors over HTTP/2 worked and wrote after each TLS record of 16 KiB. In a trace of 100 KB uploads with 8 connections and 8 uploads on each, there were 2.49 `WINDOW_UPDATE` frames in 2.39 writes for each upload, so most of them left alone ([counts](../../bench/results/2026-12-26-fewer-writes/small.txt)). Now it first reads what arrived, up to 64 KiB and at most what two TLS records bring, and frames that come up together leave together where they can. In the same trace that is 1.35 frames in 1.25 writes. Another pattern of arrival gives other counts, and a turn can still have more than one write.

The program that went in was measured in all six cases, 16 rounds each. The plan for this run was written first, it ran once, and nothing was changed after it.

| Upload of 100 KB, in percent of the program before | Requests, hyper for visitors | Requests, own engine | Memory, hyper | Memory, own engine |
| --- | --- | --- | --- | --- |
| HTTP/1.1, 16 connections | **104.6** (101.1–106.7) | **105.9** (103.5–109.3) | **114.8** (113.2–116.7) | **101.5** (100.8–103.1) |
| HTTP/1.1, 16 connections, no length | 104.0 (98.7–107.9) | **103.2** (100.8–105.6) | **107.7** (105.8–109.1) | 101.5 (100.0–101.5) |
| HTTP/2, 8 connections with 8 each | 102.1 (96.0–106.9) | 105.8 (97.1–110.3) | 97.1 (92.3–106.8) | **102.1** (101.0–104.8) |
| HTTP/2, 8 with 8, no length | 99.6 (94.9–106.3) | 100.7 (97.2–112.9) | 98.4 (91.7–109.6) | **101.6** (101.1–102.2) |
| HTTP/1.1, 1,000 connections | 97.0 (95.8–112.3) | **105.8** (102.9–109.9) | 99.6 (98.2–101.1) | 100.0 (99.3–102.8) |
| HTTP/2, 1,000 connections | 102.9 (98.4–107.3) | **105.7** (102.2–112.4) | 99.0 (96.9–100.3) | 100.9 (100.0–104.2) |

- Only a bold number has a range without 100.
- With hyper, only uploads with a length over HTTP/1.1 from 16 connections are proven to be faster. That costs 15% more memory, about 1 MiB.
- With the own engine, four of the six cases are proven to be faster, by 3% to 6%. **Over HTTP/2 with 8 connections, the case that B was made for, no gain is proven.**
- With 1,000 connections, no higher memory is proven. Of the ranges for p99, none is worse.

**This is less than the deciding run showed.** That run chose the two changes, and it compared each one alone ([numbers](../../bench/results/2026-12-26-fewer-writes/judge.txt)). There the own engine with both had 110.3% (108.3–115.5) over HTTP/2 with 8 connections, and B alone had 107.6% (103.2–115.8). The review changed the program after that: an upload that failed does not count as a running one, one that is sent again does, and the last read of a turn has a fixed room. A turn ends its reads after 64 KiB, but one read can complete two TLS records, because the start of the first can be there already. So the last read has room for two, and a turn reads less than 96 KiB. Room for less cut records in two, was slower and stayed out. Whether the smaller gain comes from these repairs or from chance is not known: a direct comparison of the two programs in 24 rounds was noisy and showed no loss, 99.0% (91.0–108.0).

The first form of A gave the 128 KiB to 8 uploads of a core, however many ran. With 1,000 connections over HTTP/1.1 and hyper that needed 2.9% more memory (1.3–3.8), so it was not kept.

**nginx is still ahead over HTTP/2 with few connections** when it keeps uploads in memory. In the same run, with 8 connections and 8 uploads on each, our own engine reaches 82.7% of its requests (77.3–87.1) in place of 77.3%, and its p99 is 161.0% (130.6–174.4). With hyper it is 92.5% (83.4–98.2). Over HTTP/1.1 with 16 connections, the own engine is level (96.6%, 94.4–101.3) and hyper is behind (95.4%, 89.8–99.9). With 1,000 connections the own engine takes more uploads than nginx, 110.6% (107.3–114.5) over HTTP/1.1 and 105.3% (102.9–111.1) over HTTP/2, but its p99 is 165% and 212%. With hyper it takes fewer, 77.7% and 89.6%.

Two other ideas for the windows brought nothing that a trial of six rounds could show, and stayed out: to leave out frames that the rest of an upload does not need, and to hold all of them back until the end of a turn.

#### The first deciding run

24 December 2026, with everything above in it. The [plan](../../bench/results/2026-12-24-pitu-http-default/plan.md) was written first: 18 cases, 16 rounds, the limits of the RFC, and no case measured again afterwards. In percent of hyper:

| Protocol | Case | Connections | Requests/s: hyper, pitu-http, nginx | Requests | p99 | Memory | nginx, requests |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/2 | 1 KB | 1,000 × 1 | 9,058 · 12,434 · 10,872 | **134.8** (130.8–142.5) | 75.9 (71.3–79.5) | **55.9** | 121 |
| HTTP/2 | 1 KB | 8 × 8 | 22,134 · 30,510 · 20,181 | 136.3 (131.3–140.3) | 73.5 (72.7–77.9) | 65.3 | 90 |
| HTTP/2 | 100 KB | 8 × 8 | 3,840 · 3,998 · 2,842 | 105.8 (102.5–108.9) | 97.8 (94.4–101.2) | 79.7 | 74 |
| HTTP/2 | 100 KB | 1,000 × 1 | 3,161 · 3,283 · 3,062 | 105.9 (99.6–111.4) | 100.0 (93.3–103.5) | 66.6 | 96 |
| HTTP/1.1 | 1 KB | 16 | 20,542 · 21,626 · 18,818 | **105.4** (101.8–108.8) | 96.2 (94.7–102.1) | 95.3 | 91 |
| HTTP/1.1 | 1 KB | 1,000 | 10,234 · 13,216 · 12,310 | 128.0 (125.0–139.0) | 69.4 (67.8–73.0) | 43.8 | 123 |
| HTTP/1.1 | 100 KB | 16 | 5,491 · 5,666 · 4,269 | 105.2 (100.9–110.5) | 98.6 (92.6–110.6) | 63.3 | 81 |
| HTTP/1.1 | 100 KB | 1,000 | 4,434 · 4,976 · 3,399 | 111.9 (109.6–119.8) | 93.2 (81.2–98.3) | 13.9 | 76 |
| HTTP/1.1 | Upload of 100 KB | 16 | 4,134 · 4,412 · 2,102 | 110.3 (105.0–117.5) | 91.3 (88.9–101.1) | 80.0 | 51 |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 4,577 · 4,634 · 2,394 | 101.9 (100.6–106.8) | 94.7 (89.3–99.5) | 73.3 | 53 |
| HTTP/1.1 | Upload of 100 KB, no length | 16 | 2,848 · 4,468 · 2,225 | **153.0** (147.7–160.1) | 69.8 (68.0–73.1) | 96.4 | 72 |
| HTTP/2 | Upload of 100 KB, no length | 8 × 8 | 4,635 · 4,814 · 2,554 | 107.4 (102.4–112.3) | 96.0 (88.2–109.0) | 81.3 | 54 |
| HTTP/1.1 | The application closes each time | 16 | 6,782 · 7,662 · 7,063 | 113.2 (110.1–114.1) | 94.0 (91.3–97.3) | 95.2 | 105 |
| HTTP/2 | The application closes each time | 8 × 8 | 7,009 · 8,088 · 7,218 | 114.3 (110.3–118.0) | 97.9 (92.9–100.0) | 70.2 | 99 |

At a fixed rate:

| Protocol | Case | Connections | Requests/s | p99: hyper, pitu-http | p99 | Memory: hyper, pitu-http | Memory |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 5,000 | 0.9, 0.9 ms | 89.3 (83.5–100.0) | 4.5, 4.0 MiB | 88.9 (87.8–90.9) |
| HTTP/2 | 1 KB | 1,000 × 1 | 4,000 | 1.6, 0.9 ms | 64.8 (36.7–83.3) | 40.5, 32.8 MiB | 75.3 (62.4–100.0) |
| HTTP/2 | 100 KB | 8 × 8 | 1,000 | 1.4, 2.4 ms | 100.0 (97.7–169.2) | 4.5, 5.3 MiB | **117.4** (113.0–118.7) |
| HTTP/1.1 | Upload of 100 KB | 16 | 1,500 | 1.4, 1.3 ms | 90.7 (87.4–95.5) | 4.8, 4.5 MiB | 91.9 (89.8–93.8) |

- **One of 18 cases missed the memory limit.** 100 KB over HTTP/2 at 1,000 requests a second takes 17% more memory, and 5% is the limit. That is 0.8 MiB. **So hyper stays the default.**
- In all three runs `pitu-http` needs about the same there: 4.9 to 5.4 MiB. hyper moves between 4.1 and 5.7 MiB, also within one run, and was mostly low in this one. The two runs before had 105.1% and 103.1%.
- The p99 of the same case is **Not decidable**. Its middle ratio is exactly 100, but the range reaches to 169. At full load the p99 range also crosses the limit for the upload without a length over HTTP/2 and for 100 KB over HTTP/1.1 with 16 connections.
- 1 KB over HTTP/1.1 with 16 connections, which missed the limit before, is 5.4% faster than hyper.
- At full load `pitu-http` answers more requests than hyper in all 14 cases. Only with 100 KB to 1,000 connections over HTTP/2 does the range contain 100. nginx answers fewer than `pitu-http` in all 14.
- Three passes of `memory.py` with 1,000 connections at full load say the same about memory (hyper, `pitu-http`, middle of three): 63.9 and 38.4 MiB with 1 KB over HTTP/2, 130.0 and 109.2 MiB with 100 KB over HTTP/2, 57.8 and 28.7 MiB with 1 KB over HTTP/1.1, 220.8 and 31.5 MiB with 100 KB over HTTP/1.1. With 1,000 quiet connections, in one pass, both need about the same: 14.6 and 14.7 MiB over HTTP/1.1, 31.4 and 30.5 MiB over HTTP/2.
- 0 of 414,171 answers were wrong, with a reload each second, 207,232 of them through `pitu-http`. 27 of 827 runs do not count.
- The program did not have the [engine for visitors](../rfcs/0007-http1-for-visitors.md) yet, which joined Pitu on the same day behind a setting. The next run has it in the program, turned off. The two together are measured later.
- The server was slower that evening than the evening before, for all three. Only ratios of neighbours can be compared between the runs.

#### A few large answers over HTTP/2

Why `pitu-http` needed more memory with 100 KB over HTTP/2 at 1,000 requests a second, the case that missed the limit. 24 December 2026, on the same server. The [raw output](../../bench/results/2026-12-24-pitu-http-memory) has every run.

**Where the memory is.** Each program alone, started again for each of 6 rounds, in KiB, with the engine for visitors in the program and off:

| Under this load | hyper | `pitu-http` before | hyper now | `pitu-http` now |
| --- | --- | --- | --- | --- |
| Heap | 1,940 | 2,349 | 1,839 | **1,630** |
| Code and constants of the program | 5,340 | 5,384 | 5,290 | 5,328 |
| Stacks | 18 | 20 | 18 | 20 |
| Everything | 7,400 | 7,837 | 7,236 | **7,086** |

So it was the heap. Both clients read an answer in the same two parts, 65,536 and 37,265 bytes. The difference was behind them, on the way to the visitor:

- [`batch.rs`](../../crates/pitu/src/batch.rs) gathers the frames for one TLS record, and never holds more than 16 KiB. But it grew as every vector does, to twice its size. One that was nearly full became 28 to 32 KiB large for the last few bytes.
- With `pitu-http` that happened 3,750 times in 3,122 answers, with hyper never. That is counted. Why is likely, but not proven: hyper hands over the start of an answer in other sizes, and then no record is left nearly full.
- The allocator keeps freed pieces up to 32 KiB for the next request of that size. It held 448 KiB of this one size, against 64 KiB with hyper, and 352 KiB of freed pages that it had not given back yet, against 92 KiB.

**The change:** the batch still doubles, but not beyond the 16 KiB that it may hold. After it the allocator holds one piece of 32 KiB, as with hyper, and 168 KiB of freed pages. In percent of hyper, both with the same program and started again before each of 10 runs:

| Fixed rate | Memory before | Memory now | p99 now |
| --- | --- | --- | --- |
| HTTP/2, 100 KB, 8 × 8, 1,000 requests/s | 109.8 (107.3–113.3) | **94.7** (88.2–97.8) | 95.1 (41.2–111.1) |
| HTTP/2, 1 KB, 1,000 × 1, 4,000 requests/s | | 86.0 (81.6–92.6) | 75.0 (55.3–85.6) |
| HTTP/1.1, 1 KB, 16, 5,000 requests/s | | 93.3 (89.4–95.6) | 95.3 (83.3–103.6) |
| HTTP/1.1, upload of 100 KB, 16, 1,500 requests/s | | 92.9 (89.9–94.9) | 91.2 (85.6–102.8) |

It costs no speed. `pitu-http` now, in percent of `pitu-http` before, 24 rounds of three seconds:

| HTTP/2, 100 KB, full load | Requests | p99 | Requests, started again before each run |
| --- | --- | --- | --- |
| 8 × 8 | 104.4 (101.6–109.8) | 95.5 (90.7–98.7) | 110.3 (102.2–114.1) |
| 1,000 × 1 | 104.6 (100.7–108.5) | 92.8 (89.0–97.3) | 106.8 (101.1–109.9) |

- Six cases ran before that with 12 rounds of two seconds: both of these, 100 KB over HTTP/1.1 and 1 KB over HTTP/2. No case shows a loss (101.0 to 109.1), but the ranges reach from 90 to 118. HTTP/1.1 does not go through the batch, so its 101.2 (94.0–107.9) and 102.3 (94.6–107.6) show how much is chance.
- 0 of 182,306 answers were wrong, with a reload each second, 90,046 of them through `pitu-http`.
- The 117% of the first deciding run was the same cause. A part of its size came from the method: two processes went through all rounds of a case, and hyper's happened to be small for most of them. With a start before each run it is 110%, which is outside too.
- These are short duels to find a cause. They decide nothing. [The next section](#the-second-deciding-run) does.

#### The second deciding run

24 December 2026, after the change above. The first deciding run missed one of its 18 cases, so this is the second. Again the [plan](../../bench/results/2026-12-24-pitu-http-default-2/plan.md) was written first, with the same 18 cases, 16 rounds and limits, and no case was measured again afterwards. New is that every server starts again before each run. The program was built on the server. It has the [engine for visitors](../rfcs/0007-http1-for-visitors.md) in it, turned off. In percent of hyper:

| Protocol | Case | Connections | Requests/s: hyper, pitu-http, nginx | Requests | p99 | Memory | nginx, requests |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/2 | 1 KB | 1,000 × 1 | 9,102 · 12,052 · 11,728 | 131.7 (128.7–140.4) | 79.9 (73.1–84.4) | 58.0 (57.3–58.8) | 128 |
| HTTP/2 | 1 KB | 8 × 8 | 23,514 · 31,798 · 20,956 | 140.4 (131.7–143.4) | 72.7 (69.2–75.9) | 62.4 (61.8–64.0) | 89 |
| HTTP/2 | 100 KB | 8 × 8 | 3,804 · 4,088 · 2,686 | 105.6 (101.9–112.2) | 97.8 (91.9–102.2) | 81.3 (80.3–83.3) | 69 |
| HTTP/2 | 100 KB | 1,000 × 1 | 3,359 · 3,832 · 2,764 | 115.5 (112.6–119.9) | 86.8 (82.1–93.7) | 73.3 (70.8–78.1) | 83 |
| HTTP/1.1 | 1 KB | 16 | 22,708 · 23,647 · 22,052 | 106.9 (99.7–109.1) | 95.9 (90.0–100.0) | 93.5 (89.4–95.6) | 98 |
| HTTP/1.1 | 1 KB | 1,000 | 10,554 · 13,524 · 12,988 | 128.4 (119.1–135.7) | 71.6 (69.6–75.9) | 46.4 (45.7–46.8) | 122 |
| HTTP/1.1 | 100 KB | 16 | 5,877 · 5,853 · 4,520 | 99.1 (92.4–110.5) | 102.1 (98.5–108.1) | 60.7 (60.2–62.1) | 76 |
| HTTP/1.1 | 100 KB | 1,000 | 5,033 · 5,376 · 3,020 | 108.8 (105.8–111.3) | 99.6 (95.3–107.3) | 14.7 (14.4–14.8) | 61 |
| HTTP/1.1 | Upload of 100 KB | 16 | 4,348 · 4,928 · 2,316 | 110.6 (106.3–117.6) | 95.5 (88.1–97.2) | 83.6 (82.3–85.5) | 54 |
| HTTP/2 | Upload of 100 KB | 8 × 8 | 4,938 · 5,068 · 2,643 | 105.1 (99.6–110.2) | 92.2 (88.2–98.6) | 78.6 (75.9–80.0) | 54 |
| HTTP/1.1 | Upload of 100 KB, no length | 16 | 3,222 · 4,945 · 2,297 | 154.3 (145.8–173.6) | 69.5 (66.1–72.2) | 96.5 (93.2–98.2) | 72 |
| HTTP/2 | Upload of 100 KB, no length | 8 × 8 | 4,434 · 4,482 · 2,282 | 107.5 (98.9–112.7) | 94.2 (90.5–96.6) | 77.6 (68.2–82.6) | 53 |
| HTTP/1.1 | The application closes each time | 16 | 6,691 · 7,084 · 6,920 | 108.2 (102.6–110.4) | 97.5 (95.4–100.0) | 94.3 (92.1–95.3) | 103 |
| HTTP/2 | The application closes each time | 8 × 8 | 6,917 · 7,817 · 7,021 | 113.4 (106.9–116.8) | 93.4 (89.9–99.4) | 66.9 (65.2–68.1) | 103 |

At a fixed rate:

| Protocol | Case | Connections | Requests/s | p99: hyper, pitu-http | p99 | Memory: hyper, pitu-http | Memory |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | 5,000 | 0.9, 0.8 ms | 92.7 (85.8–101.0) | 4.4, 4.0 MiB | 91.0 (90.9–93.2) |
| HTTP/2 | 1 KB | 1,000 × 1 | 4,000 | 0.9, 0.8 ms | 90.5 (80.0–117.5) | 31.5, 29.9 MiB | 94.6 (92.1–96.4) |
| HTTP/2 | 100 KB | 8 × 8 | 1,000 | 2.1, 1.6 ms | 98.4 (59.4–161.5) | 4.6, 4.3 MiB | 95.5 (92.5–95.7) |
| HTTP/1.1 | Upload of 100 KB | 16 | 1,500 | 1.4, 1.3 ms | 91.9 (85.2–97.0) | 4.8, 4.5 MiB | 93.6 (91.7–93.8) |

- **All 18 cases met the limits of the original plan.** Under the [later rule](../rfcs/0003-pitu-http.md#how-to-judge-p99), p99 is **Not decidable** in four cases. These are both 100 KB answers over HTTP/1.1 at full load and both HTTP/2 cases at a fixed rate.
- The case that missed the limit in the first run needs less memory than hyper now: 95.5% (92.5–95.7).
- At full load `pitu-http` answers clearly more requests than hyper in 10 of 14 cases. In four the range contains 100, so they are about level: both uploads over HTTP/2, 1 KB over HTTP/1.1 with 16 connections, and 100 KB over HTTP/1.1 with 16 connections. The last one is the only one with a middle below 100: 99.1% (92.4–110.5), and its p99 is 102.1% (98.5–108.1).
- The p99 of 100 KB over HTTP/2 at 1,000 requests a second says little. The middle is 98.4%, and the range reaches from 59 to 162.
- nginx answers fewer requests than `pitu-http` in all 14 cases.
- Three passes of `memory.py` with 1,000 connections at full load (hyper and `pitu-http`, middle of three): 66.0 and 40.6 MiB with 1 KB over HTTP/2, 133.8 and 105.3 MiB with 100 KB over HTTP/2, 58.8 and 29.9 MiB with 1 KB over HTTP/1.1, 221.2 and 33.9 MiB with 100 KB over HTTP/1.1. With 1,000 quiet connections, in one pass: 16.5 and 16.2 MiB over HTTP/1.1, 32.9 and 31.9 MiB over HTTP/2.
- 0 of 435,274 answers were wrong, with a reload each second, 213,442 of them through `pitu-http`. 26 of 826 runs do not count, and each was repeated.

#### Trust in the comparison of the clients

- **The ranges of the memory are too narrow in all runs before the second deciding one.** Both programs ran through all rounds of a case without a restart. For speed the rounds are separate samples, for memory they are one pair of processes that is looked at 16 times. `duel.py` starts a server again before each run now.

- One small, shared server without a network between the machines, and one processor for Pitu. Several cores are not measured.
- 65 of the 603 runs do not count, because other machines took too much of a processor. Each was repeated, but four places in the runs at a fixed rate stayed without a good run.
- A run lasts three seconds. That shows a difference between neighbours well and rare waiting times badly. At a fixed rate a median can miss the p99 limit even when the range is too wide to show a clear difference.
- With 100 KB over HTTP/1.1 the load tool was busy for 96% to 100% of its own processor, so the difference there may be larger.
- The memory table has one run for each number. The memory in the first table comes from 16.
- nginx did not run in this comparison, to have the time for more rounds. The rule compares Pitu with itself.
- 16 cases, each with a limit on speed, memory and p99, will show some difference by chance. The upload is not one of those: it was slower in all four measurements.

#### The engine for visitors against hyper

24 December 2026, [RFC 0007](../rfcs/0007-http1-for-visitors.md), on another server than the runs before. Both sides are one program and differ in [`visitor_engine`](../configuration.md#the-engine-for-visitors) alone. The [plan](../../bench/results/2026-12-24-visitor-engine/plan.md) was written first: 40 rounds of two seconds at full load, 16 of four seconds at a fixed rate, and every server started again before each run. No case was measured again. Everything is HTTPS with HTTP/1.1. In percent of hyper:

| Case | Connections | Requests/s: hyper, pitu-http, nginx | Requests | p99 | Memory in MiB: hyper, pitu-http, nginx | Memory |
| --- | --- | --- | --- | --- | --- | --- |
| 1 KB | 1,000 | 13,128 · 13,128 · 11,849 | 100.8 (96.8–103.9) | 100.0 (98.7–101.2) | 26.3 · 15.8 · 19.2 | 60.0 (59.7–60.7) |
| 1 KB | 16 | 19,817 · 19,632 · 15,795 | 99.8 (98.6–101.6) | 100.0 (96.1–102.1) | 4.0 · 3.8 · 10.8 | 92.6 (92.4–95.0) |
| 100 KB | 16 | 5,991 · 5,774 · 4,066 | 100.9 (96.9–103.9) | 98.6 (95.9–102.4) | 5.2 · 5.0 · 11.1 | 96.2 (94.2–98.0) |
| 100 KB | 1,000 | 4,835 · 4,740 · 3,456 | 100.5 (95.5–102.9) | 96.6 (94.2–101.3) | 30.2 · 15.9 · 16.1 | 52.9 (52.3–53.5) |
| 1 MB | 16 | 718 · 719 · 523 | 101.8 (97.4–104.8) | 96.9 (94.1–99.0) | 4.8 · 4.6 · 11.2 | 94.8 (93.8–96.9) |
| Upload of 100 KB | 16 | 4,796 · 4,866 · 2,289 | 104.0 (98.0–105.9) | 90.5 (87.7–95.4) | 5.0 · 4.2 · 11.0 | 83.8 (82.4–84.3) |
| Upload of 100 KB | 1,000 | 3,608 · 5,102 · 2,252 | 138.4 (135.9–141.0) | 78.6 (73.6–81.8) | 57.9 · 15.7 · 16.0 | 27.1 (26.8–27.2) |
| Upload of 100 KB, no length | 16 | 4,522 · 5,101 · 2,279 | 111.8 (109.9–116.2) | 89.1 (85.6–91.5) | 5.3 · 4.3 · 11.0 | 79.6 (79.2–81.1) |
| The application closes each time | 16 | 7,746 · 7,918 · 7,541 | 101.6 (98.2–105.8) | 99.0 (95.9–102.1) | 4.0 · 3.8 · 10.8 | 92.7 (92.4–94.9) |
| Control: 1 KB over HTTP/2, hyper on both sides | 8 × 8 | 28,474 · 27,675 | 97.7 (93.2–100.4) | 102.5 (99.5–105.3) | 4.6 · 4.6 | 100.0 (98.9–102.2) |

At a fixed rate:

| Case | Connections | Requests/s | p99: hyper, pitu-http | p99 | Memory: hyper, pitu-http | Memory |
| --- | --- | --- | --- | --- | --- | --- |
| 1 KB | 16 | 5,000 | 0.7, 0.6 ms | 100.0 (94.9–104.8) | 4.0, 3.7 MiB | 92.5 (90.2–96.1) |
| 1 KB | 1,000 | 2,000 | 0.4, 0.4 ms | 96.2 (91.2–102.8) | 18.8, 12.7 MiB | 67.4 (66.5–67.7) |
| 100 KB | 16 | 1,000 | 0.8, 0.8 ms | 99.0 (93.9–111.2) | 4.3, 4.0 MiB | 95.3 (91.9–97.6) |
| Upload of 100 KB | 16 | 1,500 | 1.1, 1.1 ms | 96.4 (93.4–101.4) | 4.4, 3.9 MiB | 88.5 (85.6–89.8) |

Clients that wait or are slow, 9 passes of `memory.py`, 3 with nginx. KiB for each connection is the growth of the process:

| Case | hyper | pitu-http | nginx | Memory of the process |
| --- | --- | --- | --- | --- |
| 5,000 quiet connections | 52.3 MiB, 9.7 KiB each | 51.2 MiB, 9.5 KiB each | 81.8 MiB, 14.7 KiB each | 98.0 (97.5–98.6) |
| 200 clients that take 4 KB of 1 MB each second | 10.6 MiB, 28.6 KiB each | 9.9 MiB, 25.4 KiB each | 27.3 MiB, 89.1 KiB each | 94.0 (88.7–94.9) |

- **No limit is missed. Two cases are undecided for speed and one for p99.** With answers of 100 KB the middle is above 100, but the range reaches below 97: 96.9 with 16 connections and 95.5 with 1,000. The processor time for each request says the same: 97.9% (96.4–102.2) and 99.6% (97.0–104.0).
- **Small and large answers are not faster than with hyper.** The gain is in memory: 40% less with 1,000 busy connections and 1 KB, 47% less with 100 KB.
- **Uploads gain most.** With 1,000 connections 38% more requests with 73% less memory, and without a length 12% more. With 16 connections and a length the range contains 100.
- p99 is clearly lower in four cases: the three uploads at full load and 1 MB. For 100 KB at 1,000 requests a second the median is 99.0% but the range reaches 111.2%, so the [p99 result](../../bench/results/2026-12-24-visitor-engine/limits.txt) is **Not decidable**. The other 12 cases met the limit.
- `pitu-http` answers more requests than nginx in all nine cases, from 107% (102.4–109.9) when the application closes each time to 228% (221.3–231.8) for uploads with 1,000 connections. nginx writes those uploads to a file first, which is its default. One that keeps them in memory [is not slower](#uploads-against-three-settings-of-nginx).
- **With 1,000 busy connections the waiting times of nginx are lower:** a p99 of 43 ms against 82 with 1 KB. nginx serves [some connections more often than others](#latency), and the table leaves out requests that were still waiting at the end.
- With 1,000 busy connections `pitu-http` needs 18% less memory than nginx with 1 KB, and about the same with 100 KB. With hyper, Pitu needed more in each of the three.
- A new connection costs 363 µs of processor time (307–475), 380 with hyper (345–581) and 765 with nginx (741–872). Between the first two no difference shows.
- 0 of 228,978 answers were wrong, with a reload each second, 117,128 of them through `pitu-http`. No request failed at any point. 36 of 1,324 runs do not count, and each was repeated.

##### Slow clients held more memory

A trial before the plan had 200 clients that take a 1 MB answer slowly. Six passes gave 10.0 to 11.0 MiB with hyper and 15.3 to 16.4 with `pitu-http`. A [trace of the allocator](../../bench/results/2026-12-24-visitor-engine/trials/heap.txt) showed two kinds of memory that nobody needed any more:

| What | Held | Now |
| --- | --- | --- |
| The first bytes from the application, up to 64 KiB. The headers of the answer point into them, and the engine kept those headers until the answer ended | 1.0 MiB in 16 pieces | Dropped when the head is written |
| The last part of the body, 64 KiB. TLS had taken all of it, but the empty rest still pointed to it | 2.5 MiB in 40 pieces | Let go with its last byte |

The first change alone gave 13.3 and 13.5 MiB, and both together 9.5 and 9.8. [A test](../../crates/pitu-http/tests/visitor/connection.rs) fails without either of them. An idea before that, to ask for the next part only when TLS has sent the last one, did not help (15.4 and 15.9 MiB). It is not in the code.

##### Trust in the comparison of the engines

- **The control shows how much is chance.** With HTTP/2 hyper serves both sides, and the run still gave 97.7% (93.2–100.4) for requests and 102.5% (99.5–105.3) for p99. The control's p99 is **Not decidable** and does not count towards the 13 cases.
- With answers of 100 KB and 1 MB the load tool was busy for 97% to 100% of its own processor. A difference in requests per second would look smaller than it is. The processor time for each request does not have this problem.
- One small, shared server without a network between the machines, and one processor for Pitu. Several cores are not measured, and neither is HTTP without TLS.
- One run on one afternoon. The trials before it had the same cases, so the outcome was expected.
- At a fixed rate, the processor time for 100 KB was 107.0% with a range from 78.8 to 114.4. That is too wide to say anything.

#### Uploads against three settings of nginx

**An nginx that keeps an upload in memory is faster than Pitu.** It answers 7% to 26% more uploads of 100 KB, in all six cases. The runs before this one had only the default of nginx, which writes such an upload to a file. A lead over that is not a lead over nginx ([issue 159](https://github.com/sokmo-io/pitu/issues/159)).

26 December 2026, on the server of the section above, in one session. Pitu is main with its defaults, so hyper serves the visitors. `nginx-memory` has `client_body_buffer_size 128k`, and `nginx-stream` has `proxy_request_buffering off`. The [guide](../../bench/README.md#uploads) says why there are three, and that **the fair opponent is the faster one of those two**. That was `nginx-memory` each time. The [raw output](../../bench/results/2026-12-26-uploads) has every run and the [plan](../../bench/results/2026-12-26-uploads/plan.md), which was written before the run.

Requests per second in percent of Pitu, the middle of 16 rounds. The brackets hold the middle of 95% of random samples, and a bold number has a range without 100.

| Protocol | Upload | Connections | Pitu, requests/s | `nginx-memory` | `nginx-stream` | nginx, default | Pitu with its [own engine](#the-engine-for-visitors-against-hyper) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | Length | 16 | 4,423 | **112** (104–120) | **70** (65–76) | **50** (47–53) | **105** (103–109) |
| HTTP/2 | Length | 8 × 8 | 4,454 | **107** (103–116) | **92** (86–98) | **49** (47–49) | **86** (81–88) |
| HTTP/1.1 | No length | 16 | 4,019 | **108** (101–116) | **68** (65–73) | **51** (48–53) | **112** (104–118) |
| HTTP/2 | No length | 8 × 8 | 3,857 | **114** (110–122) | 98 (94–103) | **52** (49–53) | **87** (85–90) |
| HTTP/1.1 | Length | 1,000 | 3,317 | **126** (120–138) | **86** (78–89) | **62** (60–67) | **133** (124–142) |
| HTTP/2 | Length | 1,000 × 1 | 3,004 | **113** (106–119) | 96 (92–101) | **58** (56–60) | **111** (102–114) |

p99 in ms and memory in MiB, in the same runs:

| Protocol | Upload | Connections | p99: Pitu / `nginx-memory` / `nginx-stream` / default / own engine | Memory, in the same order |
| --- | --- | --- | --- | --- |
| HTTP/1.1 | Length | 16 | 5.9 / 6.3 / 10.9 / 46.1 / 5.2 | 5.1 / 11.8 / 10.3 / 10.4 / 4.3 |
| HTTP/2 | Length | 8 × 8 | 19.5 / 18.9 / 21.6 / 70.7 / 31.5 | 9.6 / 17.4 / 15.3 / 11.7 / 7.2 |
| HTTP/1.1 | No length | 16 | 5.9 / 5.2 / 11.8 / 47.1 / 5.2 | 5.5 / 12.2 / 10.3 / 10.3 / 4.3 |
| HTTP/2 | No length | 8 × 8 | 22.0 / 20.5 / 23.2 / 72.7 / 34.0 | 10.0 / 18.6 / 15.3 / 11.7 / 7.1 |
| HTTP/1.1 | Length | 1,000 | 344 / 141 / 98 / 182 / 276 | 53.5 / 51.0 / 16.8 / 16.9 / 11.9 |
| HTTP/2 | Length | 1,000 × 1 | 360 / 144 / 166 / 208 / 336 | 92.3 / 70.2 / 60.8 / 29.4 / 14.6 |

- **With 1,000 connections Pitu is behind in more than requests.** Its p99 is about two and a half times that of `nginx-memory`. Over HTTP/2 it also needs more memory than each of the three, and over HTTP/1.1 about as much as `nginx-memory` and three times as much as the other two.
- **`nginx-stream` does the same work as Pitu**, because both pass an upload on as it arrives. Pitu answers more in four cases, and in the other two no clear difference shows.
- `nginx-memory` gives something up for its speed. The application hears of an upload only when all of it is there, and one above 128 KB goes to a file again. Neither is measured here.
- With 16 and 64 requests at once Pitu needs about half the memory of `nginx-memory`.
- **The own engine helps, but not with 8 × 8 over HTTP/2.** Over HTTP/1.1 no clear difference to `nginx-memory` is left: 97% (89–103), 103% (97–108), and 104% (99–111) with 1,000 connections. The same is true of 1,000 connections over HTTP/2, with 98% (93–102). With 8 × 8 it is the slower engine, with a p99 of about 160% of hyper's. It is off by default.
- 0 of 413,672 answers were wrong through Pitu, with a reload each second. No request failed. 20 of 500 runs do not count, and each was repeated.

A [profile](../../bench/results/2026-12-26-uploads/where.txt) shows where the difference is. Reading costs both about the same, in seven calls for each upload. `nginx-memory` hands the upload to the application in one write, and Pitu in four over HTTP/1.1 and in two over HTTP/2.

What limits this run: one small, shared server without a network, one size of upload, and one processor for each server. The load tool was busy for 82% to 98% of its own processor beside Pitu and `nginx-memory`, so the real difference can be larger.

### PHP behind nginx and Apache

Laravel on PHP is what Sokmo is made for first. This is the first run with PHP, on the same server and day, with PHP-FPM 8.5 and a page without a framework. **Pitu is not in it, because it does not speak to PHP-FPM yet** ([issue 39](https://github.com/sokmo-io/pitu/issues/39)). The numbers are what it has to be measured against. Three or four rounds. PHP and the load share one processor, the web server has the other.

At full load, in requests per second:

| Protocol | Answer | Connections | nginx | Apache | p99 in ms, nginx / Apache | Web server's processor busy, nginx / Apache |
| --- | --- | --- | --- | --- | --- | --- |
| HTTP/1.1 | 1 KB | 16 | **3,925** (3,886–3,964) | 3,085 (2,982–3,149) | 8 / 10 | 66% / 98% |
| HTTP/1.1 | 100 KB | 16 | **2,024** (1,871–2,087) | 1,354 (1,322–1,387) | 15 / 32 | 82% / 100% |
| HTTP/2 | 1 KB | 8 × 8 | **4,006** (3,736–4,354) | 2,472 (2,425–2,546) | 23 / 40 | 66% / 99% |
| HTTP/2 | 100 KB | 8 × 8 | **1,819** (1,758–1,862) | 1,023 (1,002–1,072) | 46 / 78 | 90% / 100% |

**Behind nginx, PHP is the limit. Behind Apache, the web server is**, although this page does almost nothing. A Laravel page needs more time in PHP, which should bring the two closer together. That is not measured.

At 500 requests a second, which both answer easily, the web server's processor time for each request:

| Case | nginx (µs) | Apache (µs) | p99 in ms, nginx / Apache |
| --- | --- | --- | --- |
| HTTP/1.1, 1 KB, 16 | **300** (277–320) | 488 (460–540) | 1.3 / 1.6 |
| HTTP/2, 1 KB, 8 × 8 | **307** (287–320) | 773 (750–839) | 3.2 / 4.3 |

**The p99 of 4.3 ms for Apache is probably too high.** The load tool of that day could hold back a request behind a later one, which probably touched one of the four runs ([issue 133](https://github.com/sokmo-io/pitu/issues/133)). [Measured again](../../bench/results/2026-12-26-php) with the repaired tool on 26 December 2026, on another server and with 10 rounds: 1.0 ms (0.8–4.5) for nginx and 1.3 (1.2–3.3) for Apache. No clear difference shows between the two. Do not compare these numbers with the table, because the server is another one. Apache still needs more processor time for each request, 590 µs (560–687) against 250 (228–353).

Memory of the web server without PHP-FPM, in MiB, three rounds:

| Case | nginx | Apache |
| --- | --- | --- |
| 1 site, no connection | 11.2 (11.1–11.2) | 10.3 (10.2–10.4) |
| 1,000 quiet HTTP/1.1 connections | 33.6 (33.5–33.8) | 141.2 (140.5–141.3) |
| 1,000 quiet HTTP/2 connections | 39.0 (39.0–39.0) | 228.6 (227.8–228.6) |

Both open a connection to PHP-FPM for each request, which is their default. Apache got one setting that is not: since 2.4.59 it does not trust the length that PHP sends and answers in chunks over HTTP/1.1. The load tool does not read chunks, so the [configuration](../../bench/servers/httpd-php.conf) turns that trust on, and both send the same answer.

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
- WebSockets, HTTP/3 and configuration reload are not measured with the prototypes, because they lack them.
- Traefik, which the [full comparison](../benchmarks.md#servers-compared) includes, is not measured. Apache is, but [only with Pitu itself](#https-against-nginx-and-apache).
- The tests cover well-behaved clients. They do not cover slow clients, malformed requests, request smuggling or resource exhaustion.

## Next steps

1. Use less memory while many connections are busy. The growth with HTTP/2 is fixed in Pitu, but 1,000 connections still take more than the target, most of all with large answers over HTTP/1.1.
2. Pass nginx with many HTTP/2 connections too ([issue 9](https://github.com/sokmo-io/pitu/issues/9)).
3. Add WebSocket passthrough and malformed-request tests on hyper.
4. Try one QUIC listener that shares certificates, routing and release state with the TCP listener.
