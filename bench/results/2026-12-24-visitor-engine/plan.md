# Plan, written before the measurement

This run compares `visitor_engine = "pitu-http"` with `"hyper"` for visitors over HTTPS and HTTP/1.1, with nginx beside the two ([issue 100](https://github.com/sokmo-io/pitu/issues/100), step 4 of [RFC 0007](../../../docs/rfcs/0007-http1-for-visitors.md#steps)). **It does not change the default.** That also needs a review by somebody outside the project.

One program with both settings. `application_client` keeps its default, `"pitu-http"`, on both sides. The rule is the one of [RFC 0003](../../../docs/rfcs/0003-pitu-http.md#when-a-part-is-kept), read as in the [runs of the client](../2026-12-24-pitu-http-default-2/plan.md), and no limit has moved:

- **The case that this part was made for:** HTTP/1.1, 1 KB, 1,000 busy connections. It needs at least 10% more requests per second, or 20% less memory. RFC 0003 names no case for part 2. This one is the case of the client with HTTP/1.1 in place of HTTP/2, and RFC 0007 expects the gain there: hyper holds two buffers for each connection while it works.
- A number is the middle of the ratios of neighbouring runs, `pitu-http` to hyper. The range holds the middle of 95% of random samples.
- Slower: a ratio of requests per second below 97%. Larger: a ratio of memory above 105%.
- p99 higher: a ratio above 100% with a range that does not contain 100%. It is read at full load and at a fixed rate.
- A run does not count if the host took more than 1.5% of the server's processor or 3% of the other one. It is repeated up to four times.

New is a third word, because this server is less steady than the one before. For speed and memory:

| Word | Meaning |
| --- | --- |
| Met | The middle and the whole range are within the limit |
| Not decidable | The middle is within the limit, and the range reaches over it. The runs of the client called this met |
| Missed | The middle is outside, whatever the range is |

## What was seen before

Trials with the same cases came first, so the outcome is no surprise, and none of their numbers counts here. In them no case at full load was clearly slower and all needed less memory. One case was clearly worse: 200 slow clients that load 1 MB took 16 MiB, and 10 with hyper. The cause was found and removed before this plan (`slow-*.jsonl`, `heap.txt`). A run differed from its neighbour by 6% to 10%, so this run has 40 rounds of two seconds in place of 16 of three.

The program: SHA-256 `2828b27c4d6d6fdbf75cbede6f33409ba37f3d65392fd65b2611c4165d675649`, built on a Mac with `cargo zigbuild` for glibc 2.39.

## Cases

- **Full load, 40 rounds of two seconds,** every server started again before each run, in the order A B C C B A: 1 KB, 100 KB and 1 MB with 16 connections, 1 KB and 100 KB with 1,000, an upload of 100 KB with 16 and with 1,000, the same without a length, and an application that closes its connection after each answer.
- **A fixed rate, 16 rounds of four seconds,** without nginx: 1 KB with 16 connections at 5,000 requests a second and with 1,000 at 2,000, 100 KB at 1,000, and the upload at 1,500. With 1,000 connections at 2,000 a second each one rests between two requests.
- **Quiet and slow clients, 9 rounds:** 5,000 connections that wait after one answer, and 200 clients that take 4 KB of a 1 MB answer each second. Only the limit for memory applies. nginx has 3 rounds.
- **A control:** 1 KB over HTTP/2, 8 × 8. hyper serves it with both settings, so every difference there is chance. It decides nothing.
- Before that, every byte of answers and uploads with a reload each second. After it, the processor time of a new connection, without a limit.

## What follows

- No case is measured again, whatever its number is. If the run breaks off because of the machine or the scripts, the reason is written here and the whole run starts again.
- nginx is there to compare and decides nothing.
