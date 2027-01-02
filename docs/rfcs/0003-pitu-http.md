# RFC 0003 — pitu-http, our own HTTP engine

**Accepted** on 23 December 2026 by the project owner, for all parts one after another until Pitu works [without hyper](https://github.com/sokmo-io/pitu/issues/102) · Drafts for the next parts: [HTTP/2](0005-http2-for-visitors.md), [HTTP/3](0006-http3.md) · Changes [RFC 0002](0002-engine.md) step by step · First part: [issue 71](https://github.com/sokmo-io/pitu/issues/71) · Evidence: [engine prototypes](../research/engine-prototypes.md)

## Problem

Pitu uses hyper for HTTP/1.1 and HTTP/2, on both sides: the visitor and the application. hyper is a good general library, and a proxy needs only part of what it does. With 1,000 busy HTTP/2 connections, half of Pitu's memory and a third of its time go into the client that talks to the application.

| 1,000 busy HTTP/2 connections, 1 KB | nginx | Pitu today | Prototype with our own client |
| --- | --- | --- | --- |
| Memory at full load | 49.8 MiB | 69.1 MiB | **41.6 MiB** |
| Requests a second | 9,358 | 7,315 | **9,851** |

Over all 12 cases Pitu reaches 108% of nginx and the prototype 118%. The prototype is behind nginx in one place that matters: 100 KB answers over HTTP/2 (85%).

## Proposal

Build an engine of our own in the crate `pitu-http`, and move one part at a time from hyper to it. After each part Pitu is measured, released and used before the next one starts.

| Part | What it does | When it starts |
| --- | --- | --- |
| 1. The client | HTTP/1.1 from Pitu to the application | Now (#71) |
| 2. HTTP/1.1 for visitors | Reads requests from the internet and writes the answers | Only after part 1 has been in use, and if the [rule](#when-a-part-is-kept) says it is worth it |
| 3. HTTP/2 for visitors | Frames, header compression and flow control | The same, after part 2 |

The client comes first for three reasons. It is where the most memory and time go. It helps visitors over every protocol. And it reads what the site's own application sends, and not what a stranger sends, so a mistake costs less.

**What stays a library**

- **rustls and aws-lc** for encryption. Writing our own would be a risk without a gain.
- **tokio** for sockets, timers and tasks. Pitu already runs one runtime for each core.
- **hyper** for every part that has not moved. HTTP/3 (#24) is a question of its own.

## The client

- Each core has its own list of open connections for each application. There is no lock, and the last one used goes first.
- The task of the request reads and writes the connection itself. No second task, and no channel between them.
- Buffers have a fixed size, are used again, and are given back when a connection goes quiet.
- Nothing is read on one side while the other side cannot take it.

**Rules it must keep**

| Case | Rule |
| --- | --- |
| Head of an answer | Limits for size, number of headers and time. A broken line, a space before the colon or a control character ends the connection. |
| Where a body ends | Two different lengths, a length together with `chunked`, or an unknown coding: refuse the answer and close. |
| Answers without a body | `HEAD`, 1xx, 204 and 304 |
| Chunked bodies | Limits for size lines and trailers, and a check against numbers that are too large |
| Early answers | An upload goes on or stops cleanly when the application answers first. It never blocks. |
| Using a connection again | Only after the whole request was sent and the whole answer was read, with no bytes left over |
| Sending a request again | When nothing left Pitu. After a write, only once on a new connection for a bodyless GET or HEAD without transfer coding or upgrade, if a previously used connection closed or reset before any answer byte, including interim answers. The original limits and deadline apply. |
| WebSockets | Bytes pass only after the application answered 101. The connection is never used again. |
| A visitor who leaves | The connection to the application is closed |

## Safety

Other proxies with their own HTTP code have had serious mistakes in exactly this place: where a body ends, and when an upgrade counts as accepted. Fixes in hyper reach Pitu today without work. For each part that moves, that work becomes ours.

A part ships only with all of these:

- No `unsafe` code. Limits, checks and logs stay as they are.
- Fuzz targets for heads, bodies and whole connections that are cut at any byte.
- The same bytes sent to our code, hyper and nginx. A case that only ours accepts, or where ours ends a body at another byte, stops the release until it is explained.
- Every test that Pitu has today, without changes to what it expects.
- A setting that goes back to hyper, for at least two releases.
- For parts 2 and 3: a review by somebody outside the project before it is the default.

## When a part is kept

The plan sets the limits before measuring. The decision for that run stands under its plan. Pitu before, Pitu after and nginx run in turn on the same machines, three times each.

- **Kept** when it gives at least 10% more requests a second, or 20% less memory at full load, over the case it was made for.
- **And** no other case loses more than 3% in speed or 5% in memory, and p99 rises by at most 5%.
- **Otherwise** hyper stays for that part. The numbers go into the research document either way.

For part 1 this also means that 100 KB answers over HTTP/2 may not be slower than today.

### How to judge p99

**This rule came after the runs of 23 and 24 December 2026** ([#220](https://github.com/sokmo-io/pitu/issues/220)). The plans counted a higher p99 only when the whole range was above 100%. The tables below judge the same rounds again with the 5% margin used for memory. Only the p99 verdicts change. The original plans and the decisions about defaults stand.

At full load and at a fixed rate, pair the two engines by case and round. Leave out pairs where either side has no undisturbed run. Divide the p99 of `pitu-http` by that of hyper in each pair and express it as a percentage. Use the median of those ratios and its 95% range, before rounding. The [calculation](../../bench/results/2026-12-24-visitor-engine/judge.py) uses the pairs in round order and a random seed of 1. It takes 2,000 samples with replacement, each as large as the set of pairs, and sorts their medians. The range runs from the 51st to the 1,950th.

| Word | When it applies |
| --- | --- |
| Met | The whole range is at or below 105%. |
| Not decidable | The median is at or below 105% and the range reaches above 105%. |
| Missed | The median is above 105%, whatever the range. |

## Result for part 1

Measured on 23 December 2026, the same program with each value of `application_client`. The [research document](../research/engine-prototypes.md#pitu-http-against-hyper) has every number and the method.

| What the rule asks | Measured | |
| --- | --- | --- |
| 10% more requests or 20% less memory with 1,000 busy HTTP/2 connections and 1 KB | 27% more requests, 35% less memory | Met |
| No other case more than 3% slower | An upload of 100 KB over HTTP/1.1 is **5.0% slower**. The middle of every other case is 2% to 39% faster | **Not met** |
| No other case with more than 5% more memory | 5.1% (0.2 MiB) with 100 KB at 1,000 requests a second, inside the noise. Every case at full load needs less | Not met, by 0.1 points |
| p99 at most 5% higher | 15% higher in the same upload at full load and 15.5% higher with 1 KB over HTTP/2 at 4,000 requests a second | **Missed** in 2, **Not decidable** in 3, Met in 11 |
| 100 KB over HTTP/2 not slower | 4.0% and 2.7% faster | Met |

**So the default did not change after this run.** One fix took uploads over HTTP/2 from 19% slower to 9% faster. Over HTTP/1.1 it did not clearly help: 7% and 5% slower in two trials before, 5% after. That was [#95](https://github.com/sokmo-io/pitu/issues/95).

**Measured again** the same evening, after [an upload was traced](../research/engine-prototypes.md#why-uploads-over-http11-were-slower). Both clients wrote each part of 16 KB on its own. Now `pitu-http` lets parts leave together, and [all cases ran once more](../research/engine-prototypes.md#the-clients-again-with-nginx), with nginx beside the two.

| What the rule asks | Measured again | |
| --- | --- | --- |
| 10% more requests or 20% less memory in the main case | 31% more requests, 49% less memory | Met |
| No other case more than 3% slower | 1 KB over HTTP/1.1 with 16 connections: 3.6% slower in 10 rounds, 1.1% faster in 40 rounds after that. The upload over HTTP/1.1 is 9% faster | **Not met in the run itself**, met in the longer one |
| No other case with more than 5% more memory | At most 3.5% more, at a fixed rate | Met |
| p99 at most 5% higher | 100 KB over HTTP/2 at a fixed rate was 6% higher, range 0% to 26% | **Missed** in 1, **Not decidable** in 3, Met in 12 |
| 100 KB over HTTP/2 not slower | 2.6% and 3.5% faster | Met |

**So hyper stays the default.** One case missed the limit for speed by 0.6 points in the run that was to decide. The 40 rounds after it made chance look likely, but a rule that is measured again until it fits is no rule. It was not chance: [two longer runs](../research/engine-prototypes.md#small-answers-over-http11) later gave the same code 97% and 96%. The next change of `pitu-http` that can make a request faster or slower brings the next full run, and that one decides.

**The first deciding run**, on 24 December 2026. [Small answers](../research/engine-prototypes.md#small-answers-over-http11) and [uploads without a length](../research/engine-prototypes.md#uploads-without-a-length) were improved before. The [plan](../../bench/results/2026-12-24-pitu-http-default/plan.md) said that this one run decides, and that no case is measured again. [All numbers](../research/engine-prototypes.md#the-first-deciding-run):

| What the rule asks | Measured | |
| --- | --- | --- |
| 10% more requests or 20% less memory in the main case | 35% more requests, 44% less memory | Met |
| No other case more than 3% slower | All 13 others at full load answer more, by 2% to 53%. At a fixed rate both answer the same number | Met |
| No other case with more than 5% more memory | 100 KB over HTTP/2 at 1,000 requests a second: **17% more**, 5.3 against 4.5 MiB. Every other case needs less | **Not met** |
| p99 at most 5% higher | The case above had a median of 100%, range 98% to 169%. Its p99 is **Not decidable** | **Not decidable** in 3, Met in 15 |
| 100 KB over HTTP/2 not slower | 5.8% and 5.9% faster | Met |

**So hyper stays the default.** One of 18 cases missed the memory limit. What is left to do is to need less memory when a few large answers are on their way. The next full run comes after that.

**The second deciding run**, later on the same day. The [cause](../research/engine-prototypes.md#a-few-large-answers-over-http2) was found and removed: a buffer on the way to the visitor grew to twice of what it may hold. The [plan](../../bench/results/2026-12-24-pitu-http-default-2/plan.md) has the same cases and limits, and every server starts again before each run. No case was measured again. [All numbers](../research/engine-prototypes.md#the-second-deciding-run):

| What the rule asks | Measured | |
| --- | --- | --- |
| 10% more requests or 20% less memory in the main case | 32% more requests, 42% less memory | Met |
| No other case more than 3% slower | 100 KB over HTTP/1.1 with 16 connections: 0.9% slower, range 7.6% slower to 10.5% faster. The other 12 at full load answer 5% to 54% more, three of them with a range that contains 100%. At a fixed rate both answer the same number | Met |
| No other case with more than 5% more memory | Every case needs less, by 3.5% to 85% | Met |
| p99 at most 5% higher | The highest median was 102.1% with a range of 98.5% to 108.1%, in the case above | **Not decidable** in 4, Met in 14 |
| 100 KB over HTTP/2 not slower | 5.6% and 15.5% faster | Met |

**`pitu-http` became the default under the original plan.** The later rule leaves p99 undecided for 100 KB over HTTP/1.1 at full load with 16 and 1,000 connections, and for both HTTP/2 cases at a fixed rate. hyper stays available for two releases.

In the first comparison nginx did not run beside the two, as the rule describes, because the time was used for more rounds. It does not change the decision, which compares Pitu with itself.

## Result for part 2

Measured on 24 December 2026 over HTTPS and HTTP/1.1, one program with each value of [`visitor_engine`](../configuration.md#the-engine-for-visitors), nginx beside the two. The [plan](../../bench/results/2026-12-24-visitor-engine/plan.md) was written before the run, and no case was measured again. The rule names no main case for this part. The plan chose 1 KB with 1,000 busy connections, the case of part 1 with HTTP/1.1. [All numbers](../research/engine-prototypes.md#the-engine-for-visitors-against-hyper):

| What the rule asks | Measured | |
| --- | --- | --- |
| 10% more requests or 20% less memory in the main case | 40% less memory, 15.8 against 26.3 MiB. **No more requests**: 100.8%, range 96.8% to 103.9% | Met, with the memory alone |
| No other case more than 3% slower | The lowest middle of the 8 others at full load is 99.8%. Six have their whole range above 97%, and an upload with 1,000 connections is 38% faster | Met in six |
| | 100 KB with 16 connections: 100.9%, range 96.9% to 103.9%. With 1,000: 100.5%, range 95.5% to 102.9% | **Not decidable** in two |
| No other case with more than 5% more memory | All 14 others need less, by 2% to 73% | Met |
| p99 at most 5% higher | 100 KB at 1,000 requests a second had a median of 99.0%, range 93.9% to 111.2% | **Not decidable** in 1, Met in 12 |

**No limit is missed.** Two cases are undecided for speed and one for p99. For speed the runs of part 1 used the middle alone. This server was less steady, so the plan also asked for the range.

The [results](../../bench/results/2026-12-24-visitor-engine/limits.txt) also show the HTTP/2 control. Its p99 is Not decidable, but the control does not count towards the 13 cases.

**hyper stays the default.** This part faces the internet, and the review by somebody outside the project is still to come.

Trials before the plan found one case that was clearly worse: slow clients took 16 MiB, and 10 with hyper. [The cause](../research/engine-prototypes.md#slow-clients-held-more-memory) is removed, and the run above has the change.

## The run about the default for visitors

On 1 and 2 January 2027 both protocols ran for 14 and 16 hours on two servers, and then on a server with 1 GB. The [plan](../../bench/results/2027-01-http2-deciding/plan.md) was merged before. [All results](../../bench/results/2027-01-http2-deciding/README.md):

| What the plan asks | Measured | |
| --- | --- | --- |
| 10% more requests or 20% less memory in both main cases | 23% to 25% more requests over HTTP/2, 36% and 37% less memory over HTTP/1.1 | Met |
| No case more than 3% slower | HTTP/1.1 with 16 connections on Ubuntu 26.04: 4.1% slower with 1 KB, 3.5% with 100 KB | **Missed** in 2 |
| p99 at most 5% higher | 100 KB over HTTP/2: 10.3% higher on Ubuntu 26.04 with 8 connections, 6.8% with 1,000 on the server with 1 GB | **Missed** in 2 |
| Memory at most 5% higher | At most 2% higher, with 400 sites | Met |

**So hyper stays the default.** With the usual limit of TCP on a server with 1 GB, `pitu-http` also answered 11% and 26% fewer requests. The next full run comes after the causes are found, with a new plan.

## Costs

- More code to look after for years, and every mistake in it is ours.
- Each part needs its tests before its speed work, so parts 2 and 3 take much longer than part 1.
- While a part has a way back to hyper, both paths have to pass every test.

## Alternatives

- **Stay with hyper and tune it.** This took Pitu from behind nginx to 108% over all 12 cases. What is left in the client comes from how the library is built: a task and a buffer of its own for each request.
- **Write everything at once.** Nothing could be compared or released until the end, and the part that faces the internet would be as new as the rest.
- **Change hyper itself.** Good for everybody, and small fixes will be offered there. A general library cannot drop what a proxy does not need.

## Steps for part 1

1. This RFC. **Done.**
2. The parser for answers, with its tests and fuzz targets, without using it in Pitu. **Done.**
3. The connection and the list of open connections, tested against an application that breaks the rules on purpose. **Done.**
4. Pitu can use it with the setting [`application_client`](../configuration.md#the-client-for-applications). **Done.**
5. The full comparison and the decision. **Done.** The first three runs missed a limit. The last met all the limits of its plan, with four p99 results undecided under the later rule. See [the result](#result-for-part-1).
6. The default changes. **Done.** hyper stays available for two releases, and then the setting and that code go away.
