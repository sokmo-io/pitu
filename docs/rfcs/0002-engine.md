# RFC 0002 — hyper as Pitu's engine

**Accepted** on 22 December 2026 by the project owner · [Tracking issue](https://github.com/sokmo-io/sokmo/issues/55) · [Evidence](../research/engine-prototypes.md) · Settles the engine question in [RFC 0001](0001-pitu.md#engine) · [RFC 0003](0003-pitu-http.md) replaces hyper one part at a time

## Problem

Pitu needs an HTTP engine before it can serve traffic. RFC 0001 named two candidates: Cloudflare's Pingora, a proxy framework, and hyper with rustls, a pair of libraries. Later work on ACME, HTTP/3 and release switches depends on the choice.

## Decision

**Build Pitu on hyper with rustls.** Pingora is the alternative considered.

The owner decided after seeing two equivalent prototypes, the trade-offs below and interim HTTP/1.1 measurements. A clean run on the same laptop later that day [confirms it](../research/engine-prototypes.md#clean-results), as far as a laptop can. The [Linux run](../research/engine-prototypes.md#linux-results) the same day supports it on speed and contradicts it on memory in one scenario. [How to verify](#how-to-verify) says what that means.

## Reasons

- **Pitu adds the missing protocols either way.** Neither engine has HTTP/3 or ACME. Adding them is simpler when Pitu owns the listener and the rustls configuration.
- **Pingora's rustls back end is experimental**, according to its own documentation. Its other TLS back ends bring in C libraries.
- **Fewer dependencies.** The hyper prototype has 73 crates in its graph and the Pingora prototype 212. hyper needs no CMake and no exception to the current licence and advisory policy. Pingora with rustls needs two.
- **Control over releases.** Pingora offers no public way to close the idle connections of one release. With hyper, Pitu can keep one client per release. The prototype does not do this yet.
- **Speed.** The interim figures seen at the time, from one Mac, showed hyper about 25% ahead for HTTP/1.1. On the Linux test bed it answered 65% more HTTP/1.1 and 46% more HTTP/2 requests per second than Pingora, with a lower p99 in every scenario and 19% more new TLS connections.

Neither engine lost a request during a release switch. The first four reasons carried the decision, because no Linux result existed yet.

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
| hyper is slower than Pingora on Linux | Did not happen. hyper was faster in every speed measurement on 22 December 2026. |
| Pitu stays slower than nginx. The prototype reached 83% of nginx over HTTP/1.1 and 78% over HTTP/2. The target is 90%. | Profile and tune the data path ([issue 9](https://github.com/sokmo-io/pitu/issues/9)). Pingora would not help: it reached 50% and 54%. |
| TLS handshakes become slow. rustls prefers P-384 to X25519, which cost the prototype three quarters of its handshake rate. | Do not offer P-384. Check the negotiated group in a test. |
| Memory exceeds the 50 MB target. **This happened.** The prototype used 414 MiB with 1,000 busy HTTP/2 connections on Linux. Pingora used 140 MiB and nginx 88. | The [cause](../research/engine-prototypes.md#memory-grows-with-busy-http2-connections) is known: header values that keep whole read buffers alive. Copying the values brought it down to 61 MiB in an experiment. That is still above the target, so tune the HTTP/2 buffers too. |

Routing, header rules and release state do not depend on the engine in the prototypes. Keeping that boundary limits the cost of changing the decision.

## How to verify

Both prototypes, nginx and Caddy ran on the documented Linux server on 22 December 2026. This RFC is to be reopened if Pingora is clearly ahead in throughput, tail latency or memory, or if one of the risks above comes true.

| Condition | Result on Linux |
| --- | --- |
| Pingora clearly ahead in throughput | No. hyper leads by 65% and 46%. |
| Pingora clearly ahead in tail latency | No. hyper has the lower p99 in every scenario. |
| Pingora clearly ahead in memory | **Yes, with busy HTTP/2 connections**: 140 against 414 MiB, and 22 against 36 MiB with 20 sites. No in every other case: with 1,000 quiet connections hyper needs 27 to 39 MiB and Pingora 113 to 118. |
| A risk above came true | **Yes**, the memory target. |

So the condition is met in one scenario, and the owner decides whether to reopen. The decision stands until then. One fact speaks for keeping it: with a small change in how the prototype passes headers on, hyper needed less than half of Pingora's memory in the same scenario.

Both prototypes stay in `bench/` so that anyone can repeat the comparison.
