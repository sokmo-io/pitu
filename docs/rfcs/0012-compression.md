# RFC 0012 — Compressing answers

**Draft**, 29 December 2026 · [Issue 22](https://github.com/sokmo-io/pitu/issues/22) · Slice 15 of the [phase 1 plan](../plans/phase-1.md#slices)

[RFC 0004](0004-site-settings.md#responses) decided that a site has `compress`, on by default, with zstd and gzip. This document says which answers are compressed, how much memory that may take, and what it needs.

## Problem

Nginx and Caddy compress text for the sites of Sokmo today. A site that moves to Pitu sends a style sheet of 370 KB where Nginx sent about 84 KB. On a slow phone that is seconds.

Compression is also the easiest way to lose what Pitu is good at. **One gzip compressor takes about 370 KiB**, and a visitor who reads slowly keeps it until the end of the answer. A thousand of them would take 370 MiB. So the limit on memory comes first here, and the answer to "no compressor is free" is an answer without compression, never a wait or a refusal.

## What it costs

Measured on 29 December 2026 with real files: pages, scripts and styles of Sokmo. One thread of a development Mac, parts of 16 KiB, best of seven rounds. The memory and the sizes are exact. **The times only compare the rows with each other.** They are no figures of a server, and are measured again on one before a release. The program and its output are in [bench/results](../../bench/results/2026-12-29-compressors).

| Compressor | Memory each | 2 KB JSON | 64 KB page | 370 KB styles | 978 KB script | Time for the page |
| --- | --- | --- | --- | --- | --- | --- |
| gzip, level 1 | 371 KiB | 1.2 KB | 19.3 KB | 84 KB | 315 KB | 62 µs |
| **gzip, level 4** | 371 KiB | 0.9 KB | 14.1 KB | 56 KB | 212 KB | 120 µs |
| gzip, level 6 | 371 KiB | 0.8 KB | 13.9 KB | 53 KB | 205 KB | 148 µs |
| gzip, level 4, window of 8 KiB | 275 KiB | 0.9 KB | 15.5 KB | 61 KB | 231 KB | 139 µs |
| zstd, level 3, default window | 3,577 KiB | 0.9 KB | 12.9 KB | 57 KB | 218 KB | 53 µs |
| zstd, level 1, default window | 1,337 KiB | 0.9 KB | 13.9 KB | 60 KB | 237 KB | 38 µs |
| **zstd, level 1, window of 32 KiB** | 305 KiB | 0.9 KB | 16.6 KB | 68 KB | 267 KB | 47 µs |

- **gzip at level 4.** Level 1 saves half of the time or more, and sends about a third to a half more. Level 6 takes up to 68% longer for these files and saves 1 to 5%.
- **zstd at level 1 with a window of 32 KiB.** The three large files are 18 to 26% larger than those of gzip at level 4, and it takes about a third of the time. The usual settings give better sizes and take 1.3 to 3.5 MiB each, too much for this use.
- A smaller window for gzip saves a quarter of the memory and makes the large files about 10% larger. Not worth it.

## Which answers

All of these must be true. Everything else leaves as it is.

| Rule | Why |
| --- | --- |
| The site has `compress = true` | |
| The visitor speaks HTTP/1.1 or HTTP/2 | HTTP/1.0 has no way to end an answer of unknown length but to close the connection. |
| Exactly one `Content-Type`, and it is in the list | An image or a video is compressed already. |
| No `Content-Encoding` | The application did it itself. Its choice wins. |
| No `no-transform` in `Cache-Control` | RFC 9111 section 5.2.2.6 forbids it. |
| No `X-Accel-Buffering: no` | The application asks for each part to leave at once. |
| No `Content-Range`, and the status is not 1xx, 204, 205, 206 or 304 | A part of a file belongs to the file as it is. |
| No `Content-Digest`, `Repr-Digest`, `Content-MD5` or `Signature-Input` | They would be wrong for the new bytes or the new headers. |
| 512 bytes or more, or a length that nobody knows yet | Below that, compression can make an answer larger. The same limit as Sokmo has with Nginx. |

Such an answer is called **compressible** below. **The list of types** is the one that Sokmo gives to Nginx: HTML, plain text, CSS, XML, JavaScript, JSON, JSON-LD, web manifests, RSS, Atom, WebAssembly, SVG, TrueType and OpenType. It is a list and not `text/*`, so **`text/event-stream` is never compressed**. The rules are the same for files that Pitu serves, for PHP and for an application.

**What the request must say.**

- The visitor accepts gzip, zstd or, for a public file, br (RFC 9110 section 12.5.3). All lines of `Accept-Encoding` are one list, with `q`. A name counts before `*`, and `q=0` refuses. The highest `q` wins. Among formats Pitu makes, zstd wins a tie. `x-gzip` means gzip (section 8.4.1.3). Without the header, or with one that Pitu cannot read or that is longer than 1 KiB, nothing is compressed.
- There is no `Range`, `If-Range` or `If-Match`. Ranges count bytes of the file as it is, and `If-Match` needs a strong tag (sections 13.1.1, 13.1.5 and 14.1.2).
- A visitor who refuses even the plain form with `identity;q=0` can still get it, when no compressor is free. Section 12.4.1 allows that, and a refusal helps nobody.

## What changes in the answer

The headers depend on the answer and the request, **never on whether a compressor was free**. Otherwise two answers with the same tag could tell a cache different things.

| Header | On a compressible answer |
| --- | --- |
| `Vary` | Gets `Accept-Encoding`, also when the visitor accepts nothing. It is added to the names that are there. `Vary: *` stays. |
| `ETag` | For a visitor who accepts a coding for this answer, a strong tag becomes weak. `"abc"` becomes `W/"abc"`. The bytes can be others, and a strong tag promises equal bytes (RFC 9110 sections 8.8.1 and 8.8.3.3). |
| `Accept-Ranges` | Removed when the answer is compressed |
| `Content-Encoding` | `gzip`, `zstd` or `br` when the answer is compressed |
| `Content-Length` | The encoded length for a file on disk, a kept copy or an answer compressed at once. Omitted during streaming compression. |

**304.** It must have the `ETag` and the `Vary` of the 200 that it stands for (section 15.4.5).

- For a file, Pitu knows the type and the size, so it decides as for the 200.
- For an application it knows neither. The 304 gets `Vary: Accept-Encoding`. Its strong tag becomes weak only when `If-None-Match` has the weak form of that tag: then this visitor holds an answer that Pitu changed.

**`HEAD`** gets the same `Vary` and `ETag` as `GET`. For a visitor who accepts a coding for this answer it has neither `Content-Encoding` nor `Content-Length`. Pitu skips the lookup or compression, and section 9.3.2 lets a server leave such fields out. A wrong one could damage what a cache holds.

## Where it sits

The compressor is one more kind of body inside [`Reply`](../../crates/pitu/src/server/reply.rs), below it and not around it. `Reply` tells the watch that a part has left when the engine asks for the next one. Around it, a compressor that reads five parts to give one would report five.

What the engines may rely on:

| State | Length | End |
| --- | --- | --- |
| Compressed at once | Exact, of the new bytes | After the last byte |
| Compressed on the way | **Unknown**, never the length of the source | Only when the source ended well, the compressor is finished and its last byte was taken |
| Answer without a body | No compressor | As now |

Both engines read the length and the end from the body, and HTTP/2 can close a stream as soon as the body says that it is over. A length from the source would cut the answer or break it.

**The decision is final when the headers leave.** Pitu takes the compressor and its memory before. If that fails, the answer goes as it is. A later failure of the source or of the compressor cuts the connection, or resets the stream with HTTP/2. The compressed answer must not end properly, or a browser would take half a page for a whole one.

In one turn it reads at most 64 KiB from the source. Then it lets others work.

## Memory

- **At most 64 compressors for the whole server**, those that wait for work included, about 24 MiB. gzip and zstd count together. The number is in the code and not a setting, until somebody needs another one.
- **None is free: the answer leaves without compression.** It is larger, and nobody waits. A client that holds all 64 with slow downloads makes other answers larger and does nothing else.
- **An answer that is there as a whole is compressed at once**, up to 64 KiB. That is most pages and all short JSON. The compressor is back before the first byte leaves, so a slow visitor holds only the result. When the result is not smaller, the original leaves. So such an answer never holds more than it does today, except for the moment when both are there. What PHP counts for the original stays counted until the result is gone.
- **Every other answer holds one until its end**, and beside it one part of the source and one part of up to 16 KiB for the result.
- **A free compressor is used again.** Each core keeps at most two, and one of each format when both are in use. After ten seconds without use they go, so a server at rest takes no more memory than today.

## Files

**Copies supplied by the build.** On an eligible public GET, try a file on disk before a kept copy or a compressor at the same `q`. Ties on disk go to zstd (`.zst`), then Brotli (`.br`), then gzip (`.gz`). Skip any coding below the best weight of gzip and zstd. Pitu passes Brotli through without decoding it. Only a [smaller, nonempty file at least as new as the original](0008-public-files.md#precompressed-files) qualifies. A direct request for that name keeps its ordinary type. A Brotli offer alone weakens the tag of an eligible public file even on a miss. `HEAD` and a matching `If-None-Match` use the same weak tag and `Vary` without looking for a copy. Ranges use the original.

For `/build/assets/app-BkX3f9aZ.css` with `Accept-Encoding: *` and no copies, the [test](../../crates/pitu/src/server/gzip/copies/tests/siblings.rs) counts six opens on the disk thread, then three. The two folders and original are always opened. Pitu remembers for up to 1,024 originals which copies are missing or rejected. An entry is a 64-bit hash of the public folder, the path and the facts of the original, with one flag for each kind, so the table needs less than 64 KiB. The hash has a random key. Two originals with the same hash could only hide a copy, never send a wrong one. The five-second sweep empties the table, so a copy that was added or has settled is found at the next request after it. A full table leaves further misses uncached.

**Copies made by Pitu.** An eligible GET for a public file up to 1 MiB can ask one background thread for a copy. Eight different jobs fit, including the one running. Until a copy is ready, or when the queue is full, the usual rules apply immediately. Storage uploads never enter the queue.

The disk thread opens the file and uses its facts and the requested coding to look for a copy before reading the file’s contents. After taking a copy it releases the table lock, checks the open file’s facts again and reads the original in the same turn if they changed.

Two writes of the same length can fall in one tick of the disk clock. Pitu queues a job only if the file’s change time (`ctime`) is at least two seconds behind the server clock. A future change time also rules it out. After reading, the worker checks the same limit against the time it began reading. If either check fails, Pitu keeps nothing and the next request can try again.

The key is the file facts behind the tag (device, inode, length and change time), its write time and the coding. The worker opens the name under the same public folder before and after reading and checks the open file again. A change or an error discards the work.

A copy that saves at least 10% leaves with its own `Content-Length`. Otherwise Pitu remembers to send the original for that key. The streamed and stored forms decode to the same file, so they share the weak tag even when the compressed bytes differ. `Vary`, `HEAD` and 304 follow the rules above. A range always refers to the original.

All sites and both codings share a **16 MiB budget**. Allow 1 MiB for 1,024 slots, eight queued paths of at most 8 KiB each and the table of missing copies, 1 MiB for the worker's input and output, and 14 MiB for entries. Charge 1 KiB per entry, even for a plain decision, plus the allocation for the compressed bytes rounded up to a power of two. A slow reader keeps that charge until the last slice goes. Pitu counts what it can free, starting with the least recently used entries in a public folder if it would exceed half the slots or bytes, then across all folders. If that would still leave too little room, Pitu discards the new result and evicts nothing. Every five seconds Pitu drops entries and waiting jobs for removed sites and old releases. It also drops entries unused for ten minutes.

The worker takes one of the 64 places and leaves the last one for visitors. On a 1 GB server the budget for copies and compressors together is about 40 MiB (16 MiB + 64 × 371 KiB, excluding thread stacks). In the [compressor comparison](../../bench/results/2026-12-29-compressors/result.txt), gzip **6** took 371 KiB and 148 µs for the page against 120 µs at level 4. We pay that cost once per file and release while Pitu keeps the copy. Keep zstd **1** with a 32 KiB window (305 KiB, 47 µs). After each step of at most 16 KiB the worker rests for four times the step, between 1 and 10 ms. Shutdown drops waiting jobs and stops the worker between steps without waiting for a stalled disk. While a disk stalls, no site gets new copies. Visitors get the answers they would get without them.

## Answers that arrive slowly

A page can come in pieces: the head at once, and a list seconds later. The compressor keeps bytes back until it has a full block, and the visitor would see nothing. So Pitu flushes it, by these rules:

- Only for an application and PHP. A file is never flushed: its next part comes from the disk, and a wait there means nothing.
- The first time as soon as the source has nothing ready. After that at most every 100 milliseconds, however small the parts are.
- Each flush ends a block and costs compression. An answer that arrives without a pause has none.

An application that needs each part at once has event streams and `X-Accel-Buffering: no`.

## A known attack on compression over HTTPS

An attacker who can make a browser ask for a page, put text into that page and see the length of the answer can guess a secret in it, a letter at a time. It is known as BREACH and concerns every server that compresses pages, so also Nginx and Caddy with Sokmo today. Pitu changes nothing about that. A page that shows a long-lived secret beside text from a visitor can send `Cache-Control: no-transform`, and a site can set `compress = false`. The guide says so.

## Dependencies

| Crate | What it is | Licence |
| --- | --- | --- |
| `flate2` with `zlib-rs` | gzip, all of it in Rust | MIT or Apache-2.0, and Zlib |
| `zstd-safe` with `zstd-sys` | The C library of zstd. Pitu already builds C for TLS. Its memory comes from Pitu's allocator | BSD-3-Clause and BSD-2-Clause |

`flate2` has several compressors inside, and Cargo picks one for the whole workspace. The benchmark tools bring another one with them today, so a test must check that Pitu is built, tested and measured with `zlib-rs`. If that cannot be settled in the first step, Pitu uses `zlib-rs` without `flate2`. The first step does that.

For zstd the level and the window are set as parameters, and the memory is taken with the call that can fail.

Both contain `unsafe` code. Pitu's own code stays without. They see only bytes to compress and never decompress anything from outside, which is where such libraries have had most of their faults.

| Other ways | Why not |
| --- | --- |
| Brotli | Smaller files, but slower and with more memory. It is for files that are compressed once, see below. |
| `miniz_oxide` | gzip in Rust without `unsafe`, but slower. To be measured in the first step. |
| Compressed copies of files on the disk | The build can [supply these](#files) without using a compressor in Pitu. |

## Steps

1. **gzip**, with the setting, the rules, the headers and the limit on memory.
2. **zstd**, with the same tests.

Each step is done when:

- The property tests decompress each answer and find the bytes of the source, for every split of the input and every place where the source pauses.
- Tests over real sockets cover both visitor engines, HTTP/2, files, PHP and applications: a source that breaks off, a slow visitor, all 64 in use, small parts without end, and event streams that arrive without delay.
- The rules for `Vary`, tags, 304 and `HEAD` have a table of cases, with lists of tags, `*` and requests that have only a date.
- A fuzz target reads `Accept-Encoding`.
- A benchmark with `Accept-Encoding` compares Pitu with nginx at the same level, with memory. It [ran on 30 December 2026](../../bench/results/2026-12-30-compression/README.md) over HTTP/1.1 with three files. A page may say only what is clear there. The other published figures are without compression. Their load tool sends `Accept-Encoding`, so the benchmark must turn compression off or on for every server alike.
