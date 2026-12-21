# RFC 0002 — hyper as Pitu's engine

**Accepted** on 22 December 2026 by the project owner · [Tracking issue](https://github.com/sokmo-io/sokmo/issues/55) · [Evidence](../research/engine-prototypes.md) · Settles the engine question in [RFC 0001](0001-pitu.md#engine)

## Problem

Pitu needs an HTTP engine before it can serve traffic. RFC 0001 named two candidates: Cloudflare's Pingora, a proxy framework, and hyper with rustls, a pair of libraries. Later work on ACME, HTTP/3 and release switches depends on the choice.

## Decision

**Build Pitu on hyper with rustls.** Pingora is the alternative considered.

The owner decided after seeing two equivalent prototypes, the trade-offs below and interim HTTP/1.1 measurements. A clean run has not happened yet. It is there to confirm the decision, and a result that contradicts the reasons below reopens it.

## Reasons

- **Pitu adds the missing protocols either way.** Neither engine has HTTP/3 or ACME. Adding them is simpler when Pitu owns the listener and the rustls configuration.
- **Pingora's rustls back end is experimental**, according to its own documentation. Its other TLS back ends bring in C libraries.
- **Fewer dependencies.** The hyper prototype has 73 crates in its graph and the Pingora prototype 212. hyper needs no CMake and no exception to the current licence and advisory policy. Pingora with rustls needs two.
- **Control over releases.** Pingora offers no public way to close the idle connections of one release. With hyper, Pitu can keep one client per release. The prototype does not do this yet.
- **Interim speed.** hyper answered about 25% more HTTP/1.1 requests per second than Pingora, in two runs on a laptop that was also running other builds. See the [figures](../research/engine-prototypes.md#interim-figures-behind-the-decision). This is the weakest reason.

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

Routing, header rules and release state do not depend on the engine in the prototypes. Keeping that boundary limits the cost of changing the decision.

## How to verify

1. Run the [local benchmark](../../bench/README.md#benchmarks) on a quiet machine and record the results with the evidence.
2. Run both prototypes, nginx and Caddy on the documented Linux server. macOS results may not carry over.
3. Reopen this RFC if Pingora is clearly ahead in throughput, tail latency or memory, or if one of the risks above comes true.

Both prototypes stay in `bench/` so that anyone can repeat the comparison.
