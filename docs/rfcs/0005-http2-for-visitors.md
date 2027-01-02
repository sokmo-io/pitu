# RFC 0005 — HTTP/2 for visitors

**Draft**, 23 December 2026 · Part 3 of [RFC 0003](0003-pitu-http.md) · [Issue 101](https://github.com/sokmo-io/pitu/issues/101), and [issue 83](https://github.com/sokmo-io/pitu/issues/83) for the attacks · Evidence: [engine prototypes](../research/engine-prototypes.md)

The whole connection is written and tested in `crates/pitu-http`: header compression, frames, streams, flow control, priorities, limits and the end. Pitu uses it with [`visitor_engine = "pitu-http"`](../configuration.md#the-engine-for-visitors), and **hyper is the default**. It is not measured on Linux yet, and WebSockets over HTTP/2 are not written. [What the code changed in this design](#what-the-code-changed-in-this-design) has a list.

## Problem

Most visitors come over HTTP/2, and 1,000 busy HTTP/2 connections are the case that Pitu has to win, in speed and in memory. With hyper on the side of the visitors, one part of the cost cannot go away.

| What | Number | Source |
| --- | --- | --- |
| Memory with 1,000 busy connections, 1 KB answers | 38.9 MiB (38.6–39.2) with our client, 64.5 with hyper's | [The clients again](../research/engine-prototypes.md#the-clients-again-with-nginx) |
| Requests a second in the same run | 13,235 with our client, 12,068 in nginx | The same |
| A quiet HTTP/2 connection | 29.6 KiB, 20.3 in nginx | [Quiet connections](../research/engine-prototypes.md#quiet-connections-give-their-memory-back) |
| A quiet HTTP/1.1 connection | 10.3 KiB | The same |
| Buffers that each HTTP/2 connection keeps until its end | 28.7 KB: 16,384 to write, 8,192 to read, 4,096 for headers | [Why HTTP/2 stops here](../research/engine-prototypes.md#why-http2-stops-here) |
| Task of each request | About 2.7 KB | [What was tried](../research/engine-prototypes.md#what-was-tried) |

So with 1,000 connections, about 27 of the 38.9 MiB are buffers that stay whether somebody uses them or not.

The time is spread out. In the [profile](../research/engine-prototypes.md#what-was-tried) half of it belongs to the kernel. Of the rest, the HTTP/2 engine takes 9% of the whole, the allocator 8% to 10%, copies 7% to 8%, the runtime 7% to 9% and hyper 4%. This design works on those five, 35% to 40% together.

## Goal

These are **targets**. No run has shown them.

| Case | Today | Target | How it is reached |
| --- | --- | --- | --- |
| 1,000 busy connections, 1 KB, memory | 38.9 MiB | 28 MiB or less | A connection rests at 10.3 KiB and not 29.6. That alone is 18.8 MiB for 1,000. The target leaves 8 MiB for what this sum forgets. |
| The same, requests a second | 13,235 | 10% more | One task and not two, no buffer for each connection, fewer allocations. To get 10%, about a quarter of the 35% to 40% above has to go. |
| A quiet connection | 29.6 KiB | 12 KiB or less | HTTP/1.1 needs 10.3, and the table of headers comes on top |

The memory follows from things that can be counted. **The speed is less certain**, because half of the time is outside of this code. [The rule of RFC 0003](0003-pitu-http.md#when-a-part-is-kept) asks for one of the two, and it does not change.

## What others do

Read in the source on 23 December 2026. Only ideas were taken, and no code.

| Program | Version, licence | What is worth knowing |
| --- | --- | --- |
| h2, which Pitu uses | 0.4.21, MIT | Three buffers for each connection. A body part of 256 bytes or more ends what it writes together, so small answers leave one by one. Pitu's [batch](../research/engine-prototypes.md#what-was-tried) repairs that from outside. Counts resets by both sides. |
| nginx | commit `3ffd2f67bf`, BSD-2-Clause | One buffer of 256 KiB for reading in each process, and 16 bytes in each connection. Frames of all streams wait in one queue and leave together. When no stream is open, it frees the memory of the connection. Packs answers without a table of its own. |
| h2o | commit `52a3476132`, MIT | Stops reading when 512 KiB wait to be written. One credit for resets, which a mistake of the visitor uses up as well. On slow lines it keeps little in the kernel, so that an urgent answer can overtake. Its [documentation](https://h2o.examp1e.net/configure/http2_directives.html) reports a gain of one round trip on average for that. |
| nghttp2 | commit `9abd276f53`, MIT | Limits by rate: 33 resets a second after the first 1,000, and 330 mistakes a second after the first 10,000. At most 8 `CONTINUATION` frames. |
| HAProxy | commit `6d095afbbf`, GPL-2.0 and LGPL-2.1 | The header table is one block of memory with small descriptions. Buffers come from a pool when they are needed. Counts small mistakes of each connection and can close it for them. |
| Pingora | crate 0.9.1, Apache-2.0 | Built on h2. 100 streams, and 64 KiB of headers. |

Three ideas are common to the fast ones, and this design follows them: buffers belong to the core and not to the connection, all streams write through one place, and one counter covers everything that a visitor gets for nothing.

## One connection

**One task for each connection.** It reads, unpacks headers, runs the requests, and writes. A request is a future in a list of this task and not a task of its own. That has four effects:

- No lock and no channel between a request and its connection. An upload has a small lock, because an application may read it in another task. It is the one of [`visitor`](0007-http1-for-visitors.md).
- A request that ends, for whatever reason, is dropped in the same turn, with its connection to the application. No work goes on for a visitor who gave up.
- When an application wakes a request, the task polls that request only and not all 100.
- One connection uses one core. That is so today as well, because each core has a runtime of its own.

**One turn** of the task:

1. Read into the buffer of the core and handle every frame, until nothing more is there, 256 KiB were read, or there were 16 reads. TLS gives one record of up to 16 KiB at a time, and one read can complete two, because the start of the first can be there already. The last read has room for both, so a turn reads less than 288 KiB. If the start of a frame is left over, the connection keeps that part, at most 9 + 16,384 bytes.
2. Start the requests.
3. Poll the requests that have news, and put what they give into the batch in the [order of their priority](#priorities).
4. Encrypt the batch and give it to the socket in one system call.
5. If more is to do, start again, or let other connections go first.

No turn reads after 256 KiB, and it reads less than 288 KiB with the last read. A turn read 64 KiB at first, and several uploads on one connection then [waited too long](../../bench/results/2026-12-31-http2-uploads/README.md). After the reads there is still time for the work they brought. None starts another batch after it wrote 64 KiB, so a fast visitor cannot keep the others on its core waiting.

**The windows of a burst open together.** If a turn ends because it read all it may, and nothing but `WINDOW_UPDATE` could leave, these frames wait for the next turn. Otherwise the uploads at the start of a burst would go on a turn earlier than those at its end, and the last ones would fall further behind with each window. The frames leave with any other frame, when nothing more is there to read, after a turn without bytes of an upload, or when the visitor has room for only one more upload in the window of the connection. This took [a fifth off the p99](../../bench/results/2026-12-31-http2-windows/README.md) of 8 uploads on each of 8 connections.

**A quiet connection** has a socket, its TLS keys, a small task and the tables of headers as far as they were used. Everything else belongs to the core. HTTP/1.1 connections rest in the same way today.

## The most memory of one connection

With the default `header_kib = 32`:

| What | Most | KiB |
| --- | --- | --- |
| Socket, TLS and task, measured with HTTP/1.1 | | 11 |
| A frame that has not arrived completely | 9 + 16,384 bytes | 17 |
| A header block in several frames, still packed | 2 × `header_kib` | 64 |
| Two tables of headers | 2 × (4,096 bytes of text + 1,024 for the list) | 10 |
| State of the streams | 100 × 1 KiB. The part of the connection is below 400 bytes for each, and a test holds it below 512 | 100 |
| Heads of requests that the application did not get yet | [2 MiB together](#limits) | 2,048 |
| Bodies of requests | The window of the connection, 1 MiB, and up to 4 KiB for each stream, because memory grows in steps | 1,424 |
| Answers that arrived from the application and wait | 100 × 32 KiB. An answer waits with the 16 KiB that may come with its head, and one that begins before the end of its request with a second part | 3,200 |
| Requests in the client for applications | 100 × 3 KiB | 300 |
| Frames for control that wait | 4 KiB, and what one read of 64 KiB can add, in a list that doubles its room | 136 |
| A batch that TLS did not take | 64 KiB, one more frame, and the control frames in it | 149 |
| Encrypted bytes that the socket did not take | 4 records of 16 KiB, with 22 bytes more for each | 65 |
| **Together** | | **7,524, or 7.3 MiB** |

- `header_kib = 256`, the most that the configuration allows, adds 448 KiB.
- The two lines with 1 KiB and 3 KiB for each request are budgets.
- **What the connection itself keeps is 1,900 KiB of this**: the unfinished frame and block, the tables, the streams, the uploads, control and the batch. `Connection::memory` counts it, and the tests and the fuzz target `streams` hold it to that sum after every step. The worst case that the tests build on purpose has 1.2 MiB.
- **A window limits bytes and not frames.** 1 MiB in `DATA` frames of one byte would be a million entries in a list of parts, 32 bytes each, and a small part could keep the whole block alive that it was read with. So the bytes that wait for one stream are copied into one piece, whatever the frames looked like.
- The heads of answers are not in the sum. All 100 can wait while the socket takes nothing, and the limit for the head of an answer from the application holds for each.
- The buffers of the kernel are not in the sum. Linux limits them for the whole server.
- A tunnel is a stream like any other. Its two directions are in the lines for bodies and answers.
- The sum is for one connection. What all of them may use together belongs to [issue 42](https://github.com/sokmo-io/pitu/issues/42).
- The line for answers was 6,400 KiB, because the client for applications read 64 KiB for each stream. Now the connection tells each answer how much of it can leave: what both windows and the batch have room for, one turn if answers take [turns](#priorities), and at least 1 KiB. The answer reads no more than that. What is left is what comes together with a head, before anybody knows the room. With `application_client = "hyper"` nobody can tell the answers, so there it is still one part of 64 KiB for each stream.

A usual visitor is far below this. A browser with 20 open requests and answers that leave at once needs the first and the fourth line, and 4 KiB for each request.

## Writing

- **One record for many frames.** Frames of all streams go into one batch, up to four TLS records of 16 KiB. Pitu gathers one record today, and that brought 18.2% (112.5–124.2) more small answers with 8 connections. Batches of 48 KiB brought less.
- **At most four records in one system call**, 64 KiB, as today.
- **One record for a visitor who is behind.** What the socket does not take waits in Pitu, up to a whole batch. So a batch has one record until the socket took 256 KiB without a wait, and again after each wait. The first batch that has to wait can still have four. One record always would make large answers slower.
- **Small answers wait for each other only inside a turn.** What is ready in the same turn leaves together. Pitu never waits for time to pass and never for another application to answer. The head of an answer leaves without its body when the body is not there yet.
- **The date is written in full.** It is new every second. In the table of headers, a minute of dates would push out all that does repeat.
- **Large answers** use frames with 16,375 bytes at most. With the 9 bytes of its head such a frame is one record of 16,384, the largest one. A part that starts inside of a record is cut at its end, if at least 4 KiB fit or the batch has only this record. What this brings is not measured.
- **Nothing is prepared while the socket is full.** No request is polled for more of its answer until the socket took what is there. So at most four records wait, however many streams there are.
- **Control goes first.** Answers to `SETTINGS` and `PING`, resets and windows go to the front of the next batch. While 4 KiB of them wait, Pitu does not read, so a visitor who never takes the answers adds at most what one read brings.

**Small records at the start** would show the first bytes earlier on slow lines, because a record can only be opened when all of it is there. h2o does that. It costs more records. The first version keeps 16 KiB, and a run over a slow line decides. The same run decides about keeping less in the kernel (`TCP_NOTSENT_LOWAT`).

## Flow control

**To the visitor.** A part goes out when the window of its stream and the window of the connection both have room.

- A part with bytes waits for room. The others go on, so **a slow visitor holds back only the stream that it does not read**.
- Without a length, even the first part can be the end. Pitu asks for it with either window shut. If bytes come, at most one part waits in Pitu. If the answer ends, an empty `DATA` frame with `END_STREAM` leaves at once (RFC 9113, section 6.9.1). It takes no turn and starts no wait for the visitor.
- A window can go below zero when the visitor changes its settings. RFC 9113, section 6.9.2, asks for that. A window above 2³¹ − 1 is an error of the visitor.

**From the visitor.** The numbers are those of today: 64 KiB for each stream and 1 MiB for the connection.

- The window opens again when the application took the bytes, and not when they arrived. That makes the window the limit for memory.
- Pitu sends `WINDOW_UPDATE` when the application took at least as much as is still open. A large upload does not need one for each frame then. "Half of the window" would be wrong: a few slow uploads can keep more than half of the window of the connection, and all others would wait for them.
- A window never opens by less than 16 KiB, one frame. 16 slow uploads leave 16 bytes of the window of the connection. With those, the next upload would get on by 16 bytes for each round trip, and all others that wait would seem to be too slow.
- Bytes for a request that is over open the window of the connection at once, and so does padding.
- 16 slow uploads can use up the window of the connection, and a 17th then waits. A smaller window for each stream would make all uploads slow, and a larger one for the connection costs memory. 64 KiB for a stream allows 640 KB a second with a round trip of 100 ms. A window that grows for one fast upload is a later step with its own measurement.

## Priorities

[RFC 9218](https://www.rfc-editor.org/rfc/rfc9218) gives each request an urgency from 0 to 7, normally 3, and says whether parts of the answer are of use before the rest. Section 10 recommends the order. The older scheme in RFC 7540 is gone: Pitu says so in its first `SETTINGS`, and ignores what clients send for it.

**Until a visitor says something about priorities, its answers take turns.** RFC 9218 would send them one after another then, and a long download could hold up an event stream.

A turn is 32 KiB for a visitor who keeps up, and one frame for one who is behind. With one frame for everybody, many answers are under way at once and the end of each comes late. With 64 KiB, the others wait too long when 100 connections ask for ten answers each ([issue 213](https://github.com/sokmo-io/pitu/issues/213)). A turn ends with a record, and earlier when the answer has nothing ready or its window is shut. It uses its second record to the end, because a small rest would keep the end of an answer waiting for another round. No turn begins in the last 4 KiB of a batch. One bit for each connection remembers the first `priority` or `PRIORITY_UPDATE`. From then on:

1. Read `priority` from the request, and `PRIORITY_UPDATE` for an open one. A value that cannot be read counts as not sent. An update that comes before its request only sets the bit. RFC 9218, section 7, says that a server should keep it, and the first version does not.
2. Lower urgency numbers go first.
3. Within an urgency, answers that are of no use in parts go first and one after another, in the order of the requests. Scripts and styles are of that kind.
4. The others take turns.
5. **Every eighth turn goes to the stream that waited longest**, whatever its urgency. So nothing starves, not even a tunnel. Turns while the window of the connection is shut are counted apart. Only heads can have those, so they do not use up the turn of a body that waits for the window. Section 11 asks to think of them.

In [one pass over at most 100 streams](../../bench/results/2026-12-31-http2-streams), Pitu keeps the place of the next answer and counts how many can send. A tie goes to the first in the list, which has the lowest stream number. The count tells Pitu when an answer can have the rest of the batch to itself because no other answer is ready. An application cannot change the priority with a header of its answer in the first version.

Priorities only decide about what is in Pitu. What is in the kernel already cannot be overtaken, which is why less there may be worth it.

## Limits

One line for each entry of [issue 83](https://github.com/sokmo-io/pitu/issues/83):

| Attack | What holds |
| --- | --- |
| Rapid Reset, 2023 | A credit of 200. Each request that ends early costs 1, and each complete answer of an application gives 1 back. An answer of Pitu itself gives nothing back. At 0 the connection closes with `ENHANCE_YOUR_CALM`. The work of a cancelled request stops in the same turn. |
| Endless headers, 2024 | A block has at most 2 × `header_kib` bytes, and one frame for each 16 KiB and 8 more. Both are checked in the first 9 bytes of a frame, before the rest is kept. The time limit `header_seconds` runs from the first frame. |
| MadeYouReset, 2025 | A reset by Pitu costs the same credit when the visitor caused it, and 2 of it when the request broke a rule. So 100 of those in a row are the most, as today. An answer that ends after `stream_idle_seconds` costs 1 if something of it waits for the visitor, or if the application waits for more of the upload. It costs nothing if the application is quiet. |
| Small headers that grow, 2026 | After unpacking: `header_kib`, where each header counts 32 bytes more than its text, **and** 300 headers, where each part of a cookie counts. Then at most 100 headers with the cookie as one. Over a limit nothing more is kept, and the visitor gets 431. |
| Zero window, 2026 | An answer that waits for the visitor must move at least 30,000 bytes, or all that is there, in 60 seconds. If not, the stream is reset. `PING`, `SETTINGS` and a window that opens by one byte do not count. An answer that waits for its application keeps `stream_idle_seconds`. |

> **Added on 26 December 2026, with trusted proxies.** On a connection from a proxy that a site trusts, resets by the visitor and answers that end late cost nothing of the credit, because the requests belong to many visitors. [Another count](../architecture.md#dropped-requests) for each visitor takes its place there, and answers 429. Requests that broke a rule still cost 2.

What else a visitor can make expensive, from RFC 9113, section 10.5, and RFC 7541, section 7:

| What | What holds |
| --- | --- |
| Many requests at once | 100 open streams. The next one gets `REFUSED_STREAM` and costs credit. A stream counts as open until its work ended. |
| Large heads while an application is away | 2 MiB for the heads whose answer did not begin, counted with the memory of their list. The next request gets `REFUSED_STREAM`, which tells the client that it is safe to ask again. |
| Frames that do nothing: `PING`, `SETTINGS`, `PRIORITY`, `PRIORITY_UPDATE`, empty `DATA`, `WINDOW_UPDATE`, unknown types, frames for a stream that is over | A second credit for 1,000 of them. A request gives 10 back, a `DATA` frame that Pitu sent 4, and each second 10, never above 1,000. At 0 the connection closes with `ENHANCE_YOUR_CALM`. `DATA` gives nothing back when the window left less than 256 bytes for it, or a visitor could pay with a window that opens by one byte. |
| Small `DATA` frames, below 256 bytes and not the last one | They cost 1/70 of a frame that does nothing, and **give it back when the application took the bytes**. So 70,000 can wait: one upload may fill its window with frames of one byte, and 16 that nobody reads may not. An empty frame after one with bytes is a common way to write, and counts as a small one. |
| Many settings in one frame | 32 |
| A large table of headers | 4,096 bytes in each direction, whatever the visitor offers. Its list may take 1,024 more. |
| Many changes of the size of the table | 2 in each block, and only at its start |
| The work for the headers of one request | 8 times `header_kib` |
| Numbers that never end | 9 bytes after the first |
| Slow uploads | 500 bytes a second, as today |
| A connection without requests | `idle_seconds`. `PING` does not count. |
| A socket that takes nothing | The same rule as for a zero window, with 180 seconds. On a line that suddenly became slow, what is already on its way needs that long. |

**Who the visitor holds up.** The 60 seconds run for a stream only while its own window is the reason and bytes wait for it. The application gave a part, or the head left with a length that promises more bytes. Without a length, the application may have called only to say that the answer is over. While its window is shut and Pitu cannot ask yet, the stream keeps the deadline that it already has, and none starts. If the application returns `Pending` or the answer ends, the wait ends too. An application that has nothing to say, as in an event stream, is not the fault of the visitor. While the window of the connection is the reason, they run for the whole connection, and any 30,000 bytes start them again. The socket has a time of its own, 180 seconds, and the time for the window of the connection stands still while the socket is full. An answer whose own window is open waits for its turn, and its time stands still: with 100 pictures on a slow phone, the last one may wait for minutes. If its own window is shut and others wait for the socket or for the window of the connection, its time runs at a tenth of its speed. So one that the visitor does not want gives its place back after 10 minutes, whatever else the visitor takes. In the same way, an upload is not too slow while Pitu gives it no window. Time that passed for one reason stays counted while another one holds.

**The numbers for normal traffic.** 200 small files on a page are two rounds of 100. A browser that leaves a page cancels 100 at most, half of the credit. 500 bytes a second is what an upload needs today, and 30,000 bytes in 60 seconds is the same. A long event stream waits for its application and not for the visitor, so that rule does not touch it. A download that somebody pauses ends after one to four minutes, and the client has to ask for the rest. Pitu has the same rule with hyper and over HTTP/1.1. If a site has less than a minute in `stream_idle_seconds`, that limit comes first. All of these are tests before the limits are in use, with a phone on a slow line and a large upload.

**Why 300 headers.** A browser may send each cookie as a header of its own. 100 headers and 200 parts of a cookie leave room for more cookies than a site should have.

**The limits of [today](../architecture.md#limits-over-http2) stay.** One of them has nothing left to do: 20 requests that were dropped before Pitu saw them. Here a request starts in the turn in which it arrives. One that is dropped before the end of the same reads never starts, and costs 1 of the 200 as every other one.

**Two numbers for each server**: connections that a limit closed, and which limit it was.

## Rules for messages

- **What a request must be** follows RFC 9113, section 8: names in small letters, the four pseudo-headers once and first, no header that belongs to one connection, `te` only with `trailers`, and a body as long as `content-length` says. Anything else resets the stream with `PROTOCOL_ERROR`. The checks that Pitu makes for every request come after that and stay as they are, and so does 421 for a host that does not belong to the connection.
- **Cookies** in several parts become one, joined with `; ` in their order, before anything else sees them. RFC 9113, section 8.2.3, asks for that.
- **HEAD, 204 and 304** have no body. The length in the head stays, and the head ends the stream.
- **1xx.** `100` goes out when the application starts to read a body whose sender asked for it. Others from the application are not passed on, as today.
- **Trailers** are read, checked, counted against the same limits and dropped, as today.
- **An early answer.** When an answer is complete before the upload, Pitu sends `RST_STREAM` with `NO_ERROR`, as section 8.1 allows. This costs the visitor no credit.
- **A mistake in a header block** ends the connection, because both tables would differ from then on. A block for a stream that is over is unpacked for that reason, and dropped.

**WebSockets** ([RFC 8441](https://www.rfc-editor.org/rfc/rfc8441)). Pitu offers `SETTINGS_ENABLE_CONNECT_PROTOCOL`. A `CONNECT` with `:protocol = websocket` becomes a `GET` with `Upgrade` to the application, with a key that Pitu makes and whose answer it checks. The visitor gets 200 and not 101. Then the stream carries the bytes, with flow control in both directions, and `END_STREAM` stands for the end of the TCP connection. The limits and the log are those of a tunnel over HTTP/1.1. Every other `CONNECT` gets 501, as today.

**The end of a connection.**

- **A reload** closes nothing, as today.
- **A stop** sends `GOAWAY` twice. The first one has the highest number, so that the visitor stops asking but nothing on its way is lost. A `PING` goes with it. When its answer is back, or after one second, the second one names the last request that Pitu took. Requests up to there are answered within the time to drain, and a client can repeat the others safely. RFC 9113, section 6.8, describes this.
- **A time that passed**, such as `idle_seconds`, does the same as a stop. A single `GOAWAY` would name a last request, and a client may send again what comes after it. If Pitu then answered a request on its way, it could run twice.
- **A credit at 0 or an error** sends one `GOAWAY` with the last request and the reason, and stops all work.
- **After the last frame** Pitu closes its side, and reads up to 5 seconds until the visitor closes the other one. Closing at once can take back what the visitor did not read yet.

## The interface to the rest of Pitu

The same as for HTTP/1.1 as far as it can be. The application is a function from `Request<Upload>` to a response, and does not know which protocol the visitor speaks. Two things have to differ:

- **HTTP/1.1 asks for a head and then for its answer. HTTP/2 has many at once**, so the connection takes the function and runs until it ends. It has no clock either: `poll` gets the time from the caller, and `deadline` says when to come back at the latest.
- **A tunnel** is the socket over HTTP/1.1 and one stream over HTTP/2. Both can be read and written, and Pitu's tunnel needs no more.

### What this needs from others

From HTTP/1.1 for visitors, whose RFC is written at the same time:

1. `Upload` hides where its bytes come from, and tells the connection how many were taken. HTTP/2 opens the window with that.
2. The checks for names, values, lengths and answer heads stand apart from the writing of lines, so that HTTP/2 uses the same ones.
3. The errors `Refused` and `Left`, and the status for each refusal, are the same type.
4. Saying goodbye wakes a quiet connection. HTTP/1.1 can just close it, and HTTP/2 has to send `GOAWAY`.
5. Whether a connection stays open and whether it can change its protocol are not part of what the application sees.

From the client for applications: a way to read at most as many bytes as the visitor can take now. `Exchange::limit_parts` is that way, and `Connection::telling` says the number.

And for Pitu's count of open requests: `Connection::keeping` keeps the body of an answer until the socket took its last byte, or until the stream or the connection ended. The body hears earlier that nobody asks it for more, and gives the connection to the application back then. It also hears when its stream ends because it gave nothing for too long, since that is no request that the visitor dropped.

### Shared with HTTP/3

QPACK, the header compression of HTTP/3 (RFC 9204), uses some parts of HPACK. They are in `src/fields`, without a type of HTTP/2 in them, and **are meant to be shared**:

| File | What |
| --- | --- |
| `fields/integer.rs` | Numbers with a prefix |
| `fields/huffman.rs` and `fields/huffman/code.rs` | The Huffman code |
| `fields/text.rs` | Names and values, plain or packed, with a prefix of any length |
| `fields/limits.rs` | The limits for size and number after unpacking |

The static tables differ, the dynamic tables work in another way, and frames have other rules. Each protocol keeps its own. What a list of headers has to be to make a request is nearly the same in both, and stands in `fields/request.rs`. HTTP/3 does not use that file yet.

## What exists now

- **HPACK** in `src/http2/hpack`. The decoder borrows from the block, and unpacks what is packed into a buffer that the caller lends. The table is one block of memory that is allocated when it is used. An answer gives the table only headers that are likely to come again. A cookie never goes into it.
- **Frames** in `src/http2/frame`. The reader keeps no bytes and checks what it can in the first 9. It passes on `DATA` in the parts in which it arrives. Each rule that a frame can break has a name, with the error code of the standard. The writer only has the frames that a server sends.
- **Streams and limits** in `src/http2/streams.rs`, `window.rs`, `credit.rs`, `time.rs` and `priority.rs`. They decide, without a socket, a clock or a future.
- **The connection** in `src/http2/connection.rs`, with what arrives and what leaves in two files below it.
- **Tests of the connection.** Each attack above, and beside it visitors that do nothing wrong and must never meet a limit: a page with many files, pages left early, a slow phone, two days of events, a large upload, and six hours of small messages. The h2 crate as a client. The same frames to hyper, with a list of the 17 places where the two differ and why. Any steps of a visitor against a plain model of the windows, which the fuzz target `streams` shares. And h2spec, a program by others with 145 tests: 138 pass, and `tests/http2/clients.rs` has the reasons for the other 7.
- **Tests of the parts.** All examples of RFC 7541, appendix C. A test for each rule about frames. Any input against a second, simpler implementation, which the fuzz targets `hpack` and `frames` share. And the same bytes to our code and to h2, through real connections.

**Where the frames differ from h2** 0.4.21. For most broken frames h2 closes with `PROTOCOL_ERROR`, and we use the code that the standard names. Where the standard ends one stream, h2 may end the connection. And some limits are ours. `tests/http2/against_h2.rs` lists each difference.

**A look at the speed**, on a Mac laptop with other work beside it. **It only shows the direction**, and `cargo bench -p pitu-http --bench http2` repeats it.

| What | Time | Memory for the table |
| --- | --- | --- |
| The first request of a browser, 652 bytes packed | 3.3 µs | 1,152 bytes |
| The same request again, 16 bytes packed | 47 ns | |
| Frames of a small answer, 27 bytes with its headers packed | 67 ns | 544 bytes |
| Reading a `WINDOW_UPDATE` and a `HEADERS` frame | 17 ns | |

One request takes about 59 µs in the program, so neither headers nor frames will decide the speed. The work around them will: tasks, buffers, copies and system calls.

## What the code changed in this design

Writing it showed where this document was wrong or silent. The text above is corrected.

| Before | Now | Why |
| --- | --- | --- |
| The windows limit the memory of uploads | They limit bytes. The parts are joined, and small frames cost credit until they are taken | A frame of one byte cost 32 bytes and more |
| Without a priority, one answer after another | In turns until the first signal | A long answer held up the others |
| A window opens after half of it was used | After as much was taken as is still open | Slow uploads could stop healthy ones |
| A window opens by any number of bytes | By 16 KiB at least | With 16 slow uploads on a connection, others got 408 although they could not send |
| One `GOAWAY` for an idle connection | Two, as for a stop | A request could run twice |
| At most 4 KiB of control frames | And what one read adds | The limit is checked before a read |
| Answers that wait: 16 KiB for each stream | The same, and 16 KiB more for an answer that begins before the end of its request | Such an answer has a task of its own, which reads one part ahead |
| `stream_idle_seconds` belongs to the application | The connection keeps it for each answer, with `Connection::limited` | An answer whose window is closed is not asked, so its own timer would never run |
| Too slow uploads are reset | Pitu turns that off and measures them itself | The visitor gets 408, as with hyper |
| 60 seconds start again when somebody else is the reason for a wait | They pause | A visitor could change the reason again and again |
| Silent | A value with a space at its start or end is refused | RFC 9113, section 8.2.1 |
| Silent | A frame for a stream that is over costs credit and has no effect, also `HEADERS` with an old number, for which section 5.1.1 wants an error of the connection | Pitu keeps no list of old streams, and cannot tell it from trailers that were on their way. It never reaches an application |

## Alternatives

- **Change h2 so that it frees its buffers.** That would bring most of the memory and is good for everybody, but not the single task, the batch and the interface. It depends on another project. Not excluded, and no reason to wait.
- **A task for each request**, as today. It is simpler to write. It costs about 2.7 KB and a trip through the runtime for each request, and a lock around everything that is shared.
- **A larger table of headers.** Some clients offer 64 KiB. It would hold more, and each connection would pay for it.
- **No table for answers**, as nginx does. That saves up to 5 KiB for a connection, and each answer is longer. A run with many connections can decide it later, because it is one line in the encoder.
- **Waiting a moment for more small answers.** It would make larger batches and every answer slower.

## Costs

- This is the largest part of the engine, and strangers talk to it. Problems that are found in HTTP/2 will be ours to fix, and quickly.
- Two implementations have to work for at least two releases.
- One task for a connection means that a slow step in one request holds up the others. Nothing in it may block.

## Open questions

- Is a minute right for a visitor who takes nothing? Shorter protects better, and longer is kinder to a paused download.
- Smaller records at the start, and less in the kernel: decided by a run over a slow line.
- Whether the table for answers is worth its memory with 1,000 connections.
- The choice of the next frame looks at every open stream. With 100 small answers at once that is about 20,000 looks for one batch. Whether it matters is not measured.

## Steps

1. Header compression and frames. **Done.**
2. Streams, flow control and the limits above as decisions without input or output, with tables of cases and a fuzz target for the order of frames. **Done.**
3. The connection: reading, writing, priorities and the end. The five attacks of issue 83 run against it from its first day, next to normal traffic. **Done.**
4. Pitu uses it with a setting, and hyper stays the default. **Done.** The same bytes to our code, hyper and nginx, with every difference explained. **hyper is done, nginx is not.**
5. WebSockets.
6. Measured as RFC 0003 asks, with quiet connections and a slow line. Then a review by somebody outside the project.
