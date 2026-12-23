# Plan, written before the measurement

**This is the second deciding run.** It decides whether `application_client = "pitu-http"` becomes the default. The [first one](../2026-12-24-pitu-http-default/plan.md), earlier the same day, missed one of 18 cases: 17% more memory with 100 KB over HTTP/2 at 1,000 requests a second. The [cause](../../../docs/research/engine-prototypes.md#a-few-large-answers-over-http2) was found and removed since then.

The rule is the one of [RFC 0003](../../../docs/rfcs/0003-pitu-http.md#when-a-part-is-kept), read as in the last plan. No limit has moved:

- The case that the client was made for: HTTP/2, 1 KB, 1,000 connections with one request each. It needs at least 10% more requests per second, or 20% less memory.
- A number is the middle of the ratios of neighbouring runs, `pitu-http` to hyper. The range holds the middle of 95% of random samples.
- Slower: a ratio of requests per second below 97%. Larger: a ratio of memory above 105%. The range does not excuse either.
- p99 higher: a ratio above 100% with a range that does not contain 100%. It is read at full load and at a fixed rate.
- 100 KB over HTTP/2: a ratio of requests per second below 100% with a range that does not contain 100% is slower.
- A run does not count if the host took more than 1.5% of the server's processor or 3% of the other one. It is repeated up to four times.

## What is new in the method

**Both programs, and nginx, start again before each run.** Every case has a limit for memory, so this holds for every case. In the last run two processes went through all 16 rounds of a case. The memory of a round then depended on the rounds before it, and the 16 numbers were not separate samples.

The memory is still the PSS at the end of a run while the others are running too. The program's code is shared, and each process counts its part of it. A process alone would count all of it, and the same difference would look smaller in percent. So the stricter of the two ways stays.

## What was tried before

The files in [`2026-12-24-pitu-http-memory`](../2026-12-24-pitu-http-memory) are the duels that led to the program of this run. They use some of the same cases, so none of their numbers counts here.

The program: SHA-256 `8314ccd7025fc8e8c897035620256b8ec094b1e20956b0e697d72a04d8033502`. It was built on the server itself, with Rust 1.100.1 and gcc 15.2, from exactly the tree that holds this plan. Only this checksum was added after the build. The programs of the last run and of the duels came from a build on another machine for the same system.

The [engine for visitors](../../../docs/rfcs/0007-http1-for-visitors.md) is in the program and turned off (`visitor_engine` keeps its default). The two together are measured later.

The load tool is the one of the last run, because its source did not change.

## Cases

The 18 cases of the last run. 16 rounds of three seconds in the order A B B A. Before that, every byte of the answers and uploads with a reload each second. After it, three passes of the memory with 1,000 connections: they are reported and have no limit. `full.sh` has the order.

## What follows

- **This run decides, once.** No case is measured again afterwards, whatever its number is. If the run breaks off because of the machine or a mistake in the scripts, that is written down here with the reason, and the whole run starts again, not a part of it.
- Every case within its limits, and no wrong byte: `pitu-http` becomes the default, and hyper stays available for two releases.
- One case outside, by however little: hyper stays the default, and the numbers say why.
- nginx is there to compare and decides nothing.
