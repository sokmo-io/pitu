# Kept copies of public files, 30 December 2026

What a compressed public file costs the web server now that Pitu [keeps the compressed copy](../../../docs/architecture.md), on Ubuntu 26.04 and 24.04. Measured by the Pitu project. The figures are in [tables.md](tables.md), the raw rows in one folder per system.

**A result counts only when every round agrees.** Everything else is "no clear difference".

## What came out

Processor time of one answer with gzip, as a middle value:

| File | Pitu | nginx, compresses each answer | nginx, prepared files |
| --- | ---: | ---: | ---: |
| 26.04, `data.json`, 17 KB | 99 µs | 350 µs | **68 µs** |
| 26.04, `page.html`, 117 KB | 138 µs | 2,356 µs | 105 µs, not clear |
| 26.04, `app.css`, 370 KB | 162 µs | 6,034 µs | 167 µs, not clear |
| 24.04, `data.json`, 17 KB | 118 µs | 411 µs | **84 µs** |
| 24.04, `page.html`, 117 KB | 169 µs | 2,576 µs | **125 µs** |
| 24.04, `app.css`, 370 KB | 213 µs | 6,760 µs | 187 µs, not clear |

- **Against nginx that compresses each answer:** Pitu needed 3 to 30% of its time, in every round.
- **Against nginx with files that were compressed beforehand:** nginx needed less for `data.json` on both systems and for `page.html` on 24.04. Pitu took about 1.4 times as long there. Otherwise there is no clear difference.
- **Without compression, nginx is better with the small file:** Pitu needed about 1.2 times as long for `data.json` on both systems. For the two larger files there is no clear difference.
- **Against Pitu before this change:** 3 to 29% of the time with gzip, 10 to 58% with zstd.
- **Memory with 16 connections:** Pitu needed less than nginx for all three files with gzip, 9.3 to 10.1 MiB against 10.2 to 11.5 MiB.
- **Memory in a wave of 256 connections:** Pitu before this change needed 53 to 57 MiB at the peak and left 12 to 30% of the gzip answers as they were. Now it needs 14 to 25 MiB and compresses all of them. There is no clear difference from nginx that compresses each answer, 14 to 17 MiB. With prepared files on 24.04, nginx needed about 1 MiB less than Pitu. Fifteen seconds later Pitu held 9 to 10 MiB and nginx 14 to 17 MiB, with all connections open.

## Read this first

- **The two ways of nginx are different work.** By default it compresses each answer again. With `gzip_static` it sends a `.gz` file that somebody has to make at every deployment. Pitu makes its copies itself, so the fair comparison depends on whether you prepare your files.
- **The levels differ.** nginx compresses at level 4 while it sends, its prepared files have level 9 and Pitu's copies level 6. A lower level costs nginx less: its default is 1.
- **Only public files gain.** Pages from an application are compressed for each answer as before. The [run about that](../2026-12-30-compression/README.md) has the figures.
- **The first requests are not in the figures.** They leave while the copy is still being made, and the warm-up covers them.
- **Two shared processors.** The web server had one of them alone. The client had the other. Another customer of the same machine can slow a round, which is why the ranges are wide.
- **Three files over HTTP/1.1.** Nothing here says how it looks over HTTP/2, or with more files than the 16 MiB for copies can hold.

## How it was measured

| | |
| --- | --- |
| Files | The three of the [run on compression](../2026-12-30-compression/README.md#how-it-was-measured): `page.html`, `app.css` and `data.json` |
| Order | 12 rounds. In each, every combination of server, file and coding once, starting at another place. The server starts again before each |
| Load | 16 connections over TLS that ask again and again, after a warm-up of one fifth |
| Processor time | From the control group of the web server, divided by the answers |
| Check | The first answer of each connection is decoded and compared with the file |
| Wave | 5 rounds, 256 connections, four requests each, then 15 seconds of rest |

To repeat it, copy the files named in the [benchmark guide](../../README.md#https-on-one-small-server) to a server, unpack the `.gz` files of the earlier run there, and run as root:

```sh
export PUBLIC=1
python3 compression.py speed.jsonl 12 nginx,nginx-prepared,pitu-old,pitu-copies data.json:6000 page.html:3200 app.css:1600
python3 compression.py wave.jsonl 5 nginx,nginx-prepared,pitu-old,pitu-copies app.css:2048:256:15
```

`pitu-old` is commit df4d055. `pitu-copies` has the same source as commit 78565d3, the next one.
