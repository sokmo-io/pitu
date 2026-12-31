# When the windows of a burst open, 31 December 2026 (#213)

After [the longer turn](../2026-12-31-http2-uploads/), `pitu-http` still had a higher p99 than hyper with 8 connections and 8 uploads of 100 KB on each. The turns were unfair: one ended after 256 KiB, and the uploads at the start of a burst got their next window a turn earlier than those at its end. The last ones fell further behind with each window.

**Decision: these `WINDOW_UPDATE` frames now wait for the next turn**, so the windows of a burst open together. [RFC 0005](../../../docs/rfcs/0005-http2-for-visitors.md) has the conditions.

## Uploads

Medians, each beside `pitu-http` as it was before, and beside hyper. The range covers 95% of the bootstrapped medians.

| Case | Beside | Requests a second | p99 | Memory |
| --- | --- | ---: | ---: | ---: |
| 8 connections, 8 uploads each | Before | 105% (102–107) | **80%** (72–87) | 98%, 10.8 MiB |
| | hyper | 109% (104–112) | 93% (86–111) | 82% |
| The same, without a length | Before | 104% (100–111) | **80%** (69–99) | 100%, 10.9 MiB |
| | hyper | 107% (105–113) | 98% (82–128) | 78% |
| 64 connections, 8 uploads each | Before | 102% (97–109) | 89% (77–98) | 99%, 13.9 MiB |
| | hyper | 116% (109–123) | 92% (84–101) | 38% |

The p99 of `pitu-http` and hyper is now about the same in these cases: each range contains 100%.

## Uploads over a slow line

10 ms each way, on the same server.

| Case | Beside | Requests a second | p99 | Memory |
| --- | --- | ---: | ---: | ---: |
| 8 connections, 8 uploads each | Before | 99% (99–100) | 101% (88–105) | 103%, 9.8 MiB |
| | hyper | 101% (100–102) | 93% (84–100) | 87% |
| The same with 1 MB each | Before | 99% (97–101) | 101% (79–118) | 101%, 8.9 MiB |
| | hyper | 100% (98–101) | 105% (99–116) | 81% |
| 64 connections, 8 uploads each | Before | 103% (101–106) | 87% (85–92) | 99%, 13.7 MiB |
| | hyper | 108% (102–113) | **120%** (116–132) | 38% |

**hyper still has the lower p99 with 64 connections over this line**: 397 ms against 487 ms. It needs 36 MiB there.

## Other traffic

| Case | Requests a second | p99 | Memory |
| --- | ---: | ---: | ---: |
| HTTP/2, 100 KB down, 8 connections, 8 requests each | 99% (88–111) | 103% (88–130) | 100% |
| HTTP/2, 1 KB, 16 connections, 16 requests each, 16 rounds | 98% (96–101) | 108% (97–134) | 100% |
| The same again, 48 rounds | 101% (99–103) | 96% (86–98) | 99% |
| HTTP/1.1, 1 KB, 64 connections | 105% (95–107) | 99% (88–112) | 100% |

The first comparison of small requests could not rule out a loss, so it ran again with more rounds. An equal copy of the old build ran beside both: it had 99% (96–104) and 102% (92–116) in the longer one. The p99 of the first and fourth row can hide a difference of a tenth or more.

With 200 connections and 4 uploads each, three passes gave 18.0, 18.4 and 18.9 MiB before and 20.2, 19.7 and 18.5 MiB after.

## How it was measured

One Ubuntu 24.04 server with 2 shared processors and 4 GB. The servers had one processor, the load and the application the other. 12 rounds for the uploads and the 100 KB, 10 over the slow line, 16 for the small requests and HTTP/1.1, the builds in turns. Runs that the host disturbed were repeated and left out. The files here have all of them.

This shows neither a real network nor a server with only one processor. Both belong to the [deciding run](https://github.com/sokmo-io/pitu/issues/213).

```sh
python3 duel.py uploads.jsonl 12 3 <builds> h2:1up100:8:8,h2:1chunk100:8:8,h2:1up100:64:8,h2:100:8:8
python3 duel.py requests.jsonl 16 3 <builds> h2:1:16:16,h1:1:64:1
python3 duel.py requests-longer.jsonl 48 3 <builds> h2:1:16:16
python3 duel.py slow-line.jsonl 10 3 <builds> h2:1up100:8:8,h2:1up1024:8:8,h2:1up100:64:8
python3 memory.py memory.jsonl <builds> full:h2:1up100:200:4
```

For the slow line, `tc` added 10 ms each way with `netem` on the loopback device, only for the ports of the servers.
