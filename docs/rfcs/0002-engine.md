# RFC 0002 — hyper as Pitu's engine

**Accepted** on 22 December 2026 by the project owner · [Tracking issue](https://github.com/sokmo-io/sokmo/issues/55) · [Evidence](../research/engine-prototypes.md) · Settles the engine question in [RFC 0001](0001-pitu.md#engine)

## Problem

Pitu needs an HTTP engine before it can serve traffic. RFC 0001 named two candidates: Cloudflare's Pingora, a proxy framework, and hyper with rustls, a pair of libraries. Later work on ACME, HTTP/3 and release switches depends on the choice.

## Decision

**Build Pitu on hyper with rustls.** Pingora is the alternative considered.

The owner decided after seeing two equivalent prototypes, the trade-offs below and interim HTTP/1.1 measurements. A clean run on the same laptop later that day [confirms it](../research/engine-prototypes.md#clean-results), as far as a laptop can. Linux measurements are still missing, and a result there that contradicts the reasons below reopens the decision.

## Reasons

- **Pitu adds the missing protocols either way.** Neither engine has HTTP/3 or ACME. Adding them is simpler when Pitu owns the listener and the rustls configuration.
- **Pingora's rustls back end is experimental**, according to its own documentation. Its other TLS back ends bring in C libraries.
- **Fewer dependencies.** The hyper prototype has 73 crates in its graph and the Pingora prototype 212. hyper needs no CMake and no exception to the current licence and advisory policy. Pingora with rustls needs two.
- **Control over releases.** Pingora offers no public way to close the idle connections of one release. With hyper, Pitu can keep one client per release. The prototype does not do this yet.
- **Speed and memory, on one Mac.** hyper answered 29% more HTTP/1.1 and 19% more HTTP/2 requests per second than Pingora. It used 54% and 39% less memory with 1,000 connections. The interim figures seen at the time showed about 25% for HTTP/1.1.

The last reason is still the weakest. The measurements come from a laptop over loopback, where client, server and application share one machine. They show no clear difference in tail latency, no failed request during a switch on either engine, and no real difference in cold start once Pingora stops loading the macOS certificate store. The first four reasons carry the decision.

## Costs

hyper is a library for building HTTP software and not a proxy. Pitu now owns code that Pingora would have provided, along with its bugs and security fixes:

- validating the request authority and removing hop-by-hop headers
- retry rules, including never repeating a write
- WebSocket passthrough
- backpressure, cancellation and time limits
- handing sockets to a new process, or systemd socket activation
- response compression

Pingora has run this kind of code in production at Cloudflare. Pitu's version starts with no such record. The prototype needed 169 lines for hyper and 110 for Pingora, and the gap will grow with the list above.

## Alternative considered

**Pingora 0.9.1.** It passed the same tests, refuses suspicious headers by default, forwards WebSockets and hands sockets to a new process on Linux. It would have been the safer choice for proxy correctness. It lost on its experimental rustls support, its dependencies and the limited control over connections and TLS. [RFC 0001](0001-pitu.md#alternatives-considered) covers existing servers such as Caddy and nginx.

## Failure cases

| Risk | Response |
| --- | --- |
| A mistake in Pitu's proxy code lets a request reach the wrong site or smuggles one past a check | Fuzz request parsing and routing in CI, as the [targets](../../README.md#performance-against-nginx-and-caddy) already require. Test malformed and hostile requests before phase 1 ends. |
| The proxy code takes much more work than expected | Compare the effort after WebSockets and retry rules are done, while little else depends on the engine. |
| hyper is slower than Pingora on Linux | Measure on the documented test bed before phase 0 ends. |
| Memory exceeds the 50 MB target. The prototype used 59 MiB with 1,000 HTTP/2 connections on macOS, before any other feature. Pingora used 97 MiB. | Measure on Linux and tune hyper's HTTP/2 buffers. |

Routing, header rules and release state do not depend on the engine in the prototypes. Keeping that boundary limits the cost of changing the decision.

## How to verify

The [local benchmark](../../bench/README.md#benchmarks) ran on a quiet Mac on 22 December 2026 and agrees with the decision. Two steps remain:

1. Run both prototypes, nginx and Caddy on the documented Linux server. macOS results may not carry over, and Pingora is developed for Linux first.
2. Reopen this RFC if Pingora is clearly ahead in throughput, tail latency or memory, or if one of the risks above comes true.

Both prototypes stay in `bench/` so that anyone can repeat the comparison.
