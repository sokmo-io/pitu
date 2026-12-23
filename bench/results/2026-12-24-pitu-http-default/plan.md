# Plan, written before the measurement

This run decides whether `application_client = "pitu-http"` becomes the default. One program with `"hyper"` and `"pitu-http"`, and nginx beside the two at full load. The rule is the one of [RFC 0003](../../../docs/rfcs/0003-pitu-http.md#when-a-part-is-kept). It is read as in the [first plan](../2026-12-23-pitu-http/plan.md), and no limit has moved:

- The case that the client was made for: HTTP/2, 1 KB, 1,000 connections with one request each. It needs at least 10% more requests per second, or 20% less memory.
- A number is the middle of the ratios of neighbouring runs, `pitu-http` to hyper. The range holds the middle of 95% of random samples.
- Slower: a ratio of requests per second below 97%. Larger: a ratio of memory above 105%. The range does not excuse either.
- p99 higher: a ratio above 100% with a range that does not contain 100%. It is read at full load and at a fixed rate.
- 100 KB over HTTP/2: a ratio of requests per second below 100% with a range that does not contain 100% is slower.
- A run does not count if the host took more than 1.5% of the server's processor or 3% of the other one. It is repeated up to four times.

## What was tried before

The files `trial-*.jsonl` are the duels that led to the program of this run. They chose two numbers in it: up to how many connections requests let each other go first, and from how many bytes on an upload does not wait for more. They used some of the same cases, so they are no proof, and none of their numbers counts here. The program is fixed since then: its SHA-256 starts with `2d3fd03e1b4b374a`.

## Cases

The 16 cases of the last run, and two new ones: an upload of 100 KB without a length, over HTTP/1.1 with 16 connections and over HTTP/2 with 8 × 8 requests. The new ones have the same limits as all others.

16 rounds of three seconds in the order A B B A. Before that, every byte of the answers and uploads with a reload each second. After it, three passes of the memory with 1,000 connections, as before: they are reported and have no limit, because the rule reads the memory of the cases. `full.sh` has the order.

## What follows

- **This run decides, once.** No case is measured again afterwards, whatever its number is. If the run breaks off because of the machine or a mistake in the scripts, that is written down here with the reason, and the whole run starts again, not a part of it.
- Every case within its limits, and no wrong byte: `pitu-http` becomes the default, and hyper stays available for two releases.
- One case outside, by however little: hyper stays the default, and the numbers say why.
- nginx is there to compare and decides nothing.
