# Compression, 30 December 2026

What compression costs the web server, on Ubuntu 26.04 and 24.04. Measured by the Pitu project. The figures are in [tables.md](tables.md), the raw rows in one folder per system.

**A result counts only when every round agrees.** Everything else is "no clear difference".

## What came out

- **Gzip, processor time:** Pitu needed less for `app.css` on both systems, about three quarters of nginx's time. For `page.html` that is clear on 26.04 only, and for `data.json` on 24.04 only.
- **Zstd, processor time:** For the page and the styles Pitu needed about 30% of the time that nginx takes for gzip. Its answers are 12 to 23% larger than its own gzip answers. nginx has no zstd without another module.
- **Size:** At the same level Pitu's gzip answers are 2 to 4% smaller.
- **Memory with 16 connections:** nginx needed less for `app.css` with gzip on 24.04, 11.1 against 13.9 MiB. On 26.04 Pitu needed less, 14.1 against 18.1 MiB. For `page.html` with gzip there is no clear difference. In the other cases Pitu needed less.
- **Memory after a wave of 256 connections:** Pitu returned to below 10 MiB within 15 seconds, with all connections open.

## Read this first

- **Pitu does not compress every answer of a wave.** At most 64 are compressed at once and the others leave as they are. With 256 connections that was 39 to 51% of the answers with gzip. nginx compressed them all, so the processor time and the peak memory of the two are **not comparable** in that table.
- **nginx has larger buffers than usual here.** With `proxy_buffers 128 8k` it keeps each file in memory and writes none to the disk. This raises its memory with many connections.
- **Two shared processors.** The web server had one of them alone. The application and the client had the other. Another customer of the same machine can slow a round, which is why the ranges are wide.
- **Three files, one level, HTTP/1.1.** Nothing here says how it looks with other files or levels, or over HTTP/2.

## How it was measured

| | |
| --- | --- |
| Files | `page.html`, a page of Pitu's website, 117 KB. `app.css`, the styles of the Sokmo panel, 370 KB. `data.json`, Pitu's schema, 17 KB. All three are in [files](files) |
| Order | 12 rounds. In each, every combination of server, file and coding once, starting at another place. The server starts again before each |
| Load | 16 connections over TLS that ask again and again, after a warm-up of one fifth |
| Processor time | From the control group of the web server, divided by the answers |
| Check | The first answer of each connection is decoded and compared with the file |
| Wave | 5 rounds, 256 connections, four requests each, then 15 seconds of rest |

To repeat it, copy the files named in the [benchmark guide](../../README.md#https-on-one-small-server) to a server, unpack `files/*.gz` there, and run as root:

```sh
python3 compression.py speed.jsonl 12 nginx,pitu-main data.json:4000 page.html:1600 app.css:480
python3 compression.py wave.jsonl 5 nginx,pitu-main app.css:1024:256:15
```

`speed.jsonl` comes from an earlier form of the [script](../../https/compression.py). It measured the same, but stopped at the first answer without compression instead of counting it, and did not write the number of connections.
