# How much one HTTP/2 connection reads in a turn, 31 December 2026 (#213)

With 8 connections and 8 uploads of 100 KB on each, `pitu-http` had a higher p99 than hyper. A connection read at most 64 KiB before the other connections of the same core went first, so uploads on one connection waited for many turns.

**Decision: a turn now reads up to 256 KiB.** What it writes stays at 64 KiB. In a first comparison of sizes, 128 and 192 KiB brought the p99 down by only 8% and 11%, and 256 KiB by 28%.

## Uploads

Medians, each beside `pitu-http` as it was before. The range covers 95% of the bootstrapped medians.

| Case | Build | Requests a second | p99 | Memory |
| --- | --- | ---: | ---: | ---: |
| 8 connections, 8 uploads each | 256 KiB | **109%** (105–120) | **84%** (80–93) | 98%, 11.0 MiB |
| | hyper | 106% (97–117) | 69% (65–80) | 133%, 14.8 MiB |
| The same, without a length | 256 KiB | **113%** (108–116) | **80%** (78–85) | 98%, 11.0 MiB |
| | hyper | 104% (102–109) | 70% (65–75) | 123%, 13.8 MiB |
| 64 connections, 8 uploads each | 256 KiB | **134%** (129–136) | 93% (86–99) | 102%, 13.9 MiB |
| | hyper | 119% (114–125) | 92% (86–97) | 245%, 33.4 MiB |
| 64 connections, 1 upload each | 256 KiB | 97% (94–103) | 91% (90–101) | 99%, 8.8 MiB |
| | hyper | 89% (82–91) | 109% (100–111) | 182%, 15.7 MiB |

**hyper still has the lower p99 with 8 connections**: 22 ms against 26 ms. It serves fewer or as many uploads there and needs more memory.

## Other traffic

| Case | Requests a second | p99 | Memory |
| --- | ---: | ---: | ---: |
| HTTP/2, 1 KB, 16 connections, 16 requests each | 101% (97–106) | 102% (95–110) | 101% |
| HTTP/1.1, 1 KB, 64 connections | 102% (99–105) | 96% (94–106) | 100% |
| 1,000 quiet HTTP/2 connections | | | 100%, 14.9 MiB |

The change does not touch HTTP/1.1, so that row shows how much this comparison moves by itself.

## Other visitors on the same core

A longer turn could make others wait. So `neighbour.py` sent 400 small requests a second on connections of their own while the 8 × 8 uploads ran.

| Uploads | Build | p99 of the small requests | Beside the old build |
| --- | --- | ---: | ---: |
| As fast as they can | Before | 24.5 ms | |
| | 256 KiB | **19.1 ms** | 75% (66–77) |
| | hyper | 18.1 ms | 72% (56–80) |
| 2,000 a second | Before | 3.5 ms | |
| | 256 KiB | 4.6 ms | 123% (70–465), not decidable |
| | hyper | 2.9 ms | 89% (70–103), not decidable |

With 200 connections and 4 uploads each, one pass gave 18 MiB before, 20 MiB with 256 KiB and 70 MiB with hyper, and 2,982, 4,349 and 3,125 uploads a second. One pass is only a hint.

## How it was measured

One Ubuntu 24.04 server with 2 shared processors and 4 GB. The servers had one processor, the load and the application the other. 12 rounds for each case, 10 for the small requests, the builds in turns. 53 of 568 runs were disturbed by the host, repeated and left out, which left one case of the old build with 11 rounds. The files here have all of them.

Two things differ from the code of today. The sizes were compared with a first version of the change, which kept more memory. And the build of 256 KiB lacks one condition that was added later: control frames alone start no more rounds once a turn has written 64 KiB.

This server and its loopback device cannot show a slow network or a server with only one processor. Both belong to the [deciding run](https://github.com/sokmo-io/pitu/issues/213).

```sh
python3 duel.py sizes.jsonl 12 3 <builds> h2:1up100:8:8,h2:1up100:64:1,h2:1:16:16,h1:1:64:1
python3 duel.py uploads.jsonl 12 3 <builds> h2:1up100:8:8,h2:1chunk100:8:8,h2:1up100:64:8,h2:1up100:64:1,h2:1:16:16,h1:1:64:1
python3 neighbour.py neighbour.jsonl 10 <builds>
python3 memory.py memory.jsonl <builds> idle:h2:1000,full:h2:1up100:200:4
```

`neighbour.py` runs beside the scripts of [`bench/https`](../../https/).
