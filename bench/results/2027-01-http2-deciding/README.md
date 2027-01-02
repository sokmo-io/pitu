# May pitu-http replace hyper? The deciding run, 1 and 2 January 2027 (#102, #213)

**No. hyper stays the default.** `pitu-http` missed 4 limits of the [plan](plan.md), and one is enough. 342 were met and 6 could not be decided.

The plan was written and merged before the run. Nothing in it changed afterwards, and no case was measured again because of its number.

## What pitu-http missed

A percentage compares `pitu-http` with hyper in the same round. The range covers 95% of the bootstrapped medians.

| Server | Case | Limit | Result |
| --- | --- | --- | --- |
| Ubuntu 26.04 | HTTP/2, 100 KB, 8 connections with 8 requests each | p99 at most 105% | **110.3%** (102.6–115.2) |
| Ubuntu 26.04 | HTTP/1.1, 1 KB, 16 connections | Requests at least 97% | **95.9%** (92.6–103.6) |
| Ubuntu 26.04 | HTTP/1.1, 100 KB, 16 connections | Requests at least 97% | **96.5%** (93.8–101.9) |
| 1 GB of memory | HTTP/2, 100 KB, 1,000 connections | p99 at most 105% | **106.8%** (91.1–116.8) |

Every one of these ranges also holds numbers that would have met the limit. The plan looks at the median, so they count as missed.

### With the usual limit of TCP on the small server

The result for 1 GB above was measured with twice the limit that Linux sets there for the memory of TCP, for every server program alike. **With the limit that Linux chooses, `pitu-http` is clearly worse.** The plan knew this before the run, so these numbers decide nothing:

| Case | Requests | p99 |
| --- | ---: | ---: |
| HTTP/2, 100 KB, 1,000 connections | **89%** (84–92) | **130%** (125–142) |
| HTTP/2, 100 KB, 100 connections with 10 requests each | **74%** (69–75) | **165%** (152–175) |

[Issue 365](https://github.com/sokmo-io/pitu/issues/365) has the cause.

### Not decided

Six ranges reach past a limit while their median meets it: p99 over HTTP/1.1 with 1,000 connections and 1 KB on 24.04, requests over HTTP/1.1 with 100 KB and 16 connections on 24.04, p99 over HTTP/1.1 with 16 connections on 26.04 (1 KB and 100 KB), and two p99 on the small server. The last two are also too wide for the plan, which alone would have stopped the change.

## What pitu-http does better

Both main cases met their goal on both larger servers.

| Case | Ubuntu 24.04 | Ubuntu 26.04 | 1 GB of memory |
| --- | ---: | ---: | ---: |
| HTTP/2, 1 KB, 1,000 connections: requests | 125% | 123% | 120% |
| The same: p99 | 77% | 75% | 92% |
| The same: memory | 38% | 38% | 46% |
| HTTP/2, 100 KB, 1,000 connections: requests | 132% | 136% | 102% |
| The same: memory | 18% | 17% | 21% |
| HTTP/1.1, 1 KB, 1,000 connections: requests | 101% | 104% | |
| The same: memory | 64% | 63% | |
| 200 slow visitors over HTTP/2: memory | 20% | 22% | |
| 1,000 quiet connections over HTTP/2: memory | 45% | 45% | |

It needed no more memory than the limit allows in any case. No request failed with either engine, also while the settings were loaded again.

## Beside nginx 1.30.9

nginx decides nothing here. These are medians of the whole run, not pairs. One setting of nginx for each kind of upload is not enough to rank the two.

**nginx is better** in these cases:

- **p99 with 1,000 busy connections and 100 KB.** On 24.04 it was 129 ms over HTTP/2, against 295 ms with `pitu-http` and 373 ms with hyper. Over HTTP/1.1 it was 139 ms against 299 and 305.
- **p99 with 1,000 busy connections and 1 KB**, on the two larger servers: 70 ms over HTTP/2 on 24.04, against 94 and 125.
- **Requests with most uploads at full load.** On 24.04 with 8 connections it took 4,159 uploads a second, against 3,947 and 3,635. Its p99 was lower there too.
- **Memory on the small server with the usual limit of TCP**, in two of three cases: 33 MiB against 43 and 101 over HTTP/2 with 1,000 connections.

`pitu-http` answered more requests than nginx in every download at full load on the two larger servers.

## How to read it again

`judge.txt` has every verdict. The raw results of each server are in its archive:

```sh
mkdir ubuntu-24.04 && tar xzf ubuntu-24.04.tgz -C ubuntu-24.04
PYTHONPATH=../../https python3 judge.py ubuntu-24.04
```

The host of the shared servers disturbed 1,691 of 10,014 runs. They are in the files with a mark, were repeated by the rule of the plan, and do not count.

## What follows

- `visitor_engine = "hyper"` stays the default, and `"pitu-http"` stays a setting to try.
- Each missed case gets its cause before another change. The next full run needs a new plan.
- The plan lists what this run cannot show: real networks, browsers, attacks, more than one processor for Pitu, and weeks of work.
