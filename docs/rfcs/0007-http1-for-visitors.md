# RFC 0007 — HTTP/1.1 for visitors

**Draft**, 24 December 2026 · Part 2 of [RFC 0003](0003-pitu-http.md) · Issue: [#100](https://github.com/sokmo-io/pitu/issues/100) · Code: [`request`](../../crates/pitu-http/src/request.rs), [`visitor`](../../crates/pitu-http/src/visitor.rs), used by Pitu with [`visitor_engine`](../configuration.md#the-engine-for-visitors)

## Problem

hyper reads the requests of visitors and writes the answers. [RFC 0003](0003-pitu-http.md) replaces it one part at a time, and this is the part that faces the internet. Three things have to be clear before Pitu can use code of its own there:

1. what a request may look like, and what Pitu answers to every other one;
2. who owns the buffers, and what a connection keeps when it is quiet;
3. where the engine ends and the rest of Pitu begins, so that HTTP/2 (RFC 0005) and HTTP/3 (RFC 0006) can use the same border.

## The border between the engine and Pitu

An engine turns bytes into requests, and answers into bytes. Everything else is Pitu: which site, which limit, which application, what is counted and logged.

The border is **one call for each request**. It names no socket and no connection, because one HTTP/2 connection carries many requests at once, and HTTP/3 has no TCP socket and no single stream of bytes.

```rust
application(Request<Upload>) -> impl Future<Output = Response<B>>   // B: http_body::Body
```

| What crosses the border | Meaning | HTTP/1.1 | HTTP/2 | HTTP/3 |
| --- | --- | --- | --- | --- |
| **Request** | Method, target, version and headers as `http::Request` | The head | HEADERS | HEADERS |
| **Upload** | The body, read only when Pitu asks for the next part | Bytes after the head | DATA, and the window opens again when a part was taken | The same |
| **Dropping the upload** | Pitu wants no more of it | Skip what is there, or close | RST_STREAM with NO_ERROR after the answer | Stop reading the stream |
| **Answer** | Status, headers, and a body that the engine asks for part by part | One at a time | Frames, in turn with others | The same |
| **Dropping the call** | The visitor left. The work for this request stops, and no other | Connection closed | RST_STREAM or connection closed | Stream reset or connection closed |
| **Error of the answer's body** | The visitor must see that something is missing | Close without the last chunk | Reset the stream | Reset the stream |
| **Tunnel** | Two directions of bytes, for WebSockets | The stream after 101 | One stream, after extended CONNECT ([RFC 8441](https://www.rfc-editor.org/rfc/rfc8441)) | One stream ([RFC 9220](https://www.rfc-editor.org/rfc/rfc9220)) |
| **Goodbye** | Take no new request, finish the open ones | `Connection: close` | GOAWAY | GOAWAY |
| **Refusal** | A rule that the visitor broke, as a named value with a status | Answer and close | Reset the stream or end the connection | The same |

Four rules keep it small:

- **The engine has no clock and no limit on time.** It says what happened and Pitu decides what is late. See [time](#time).
- **The engine owns the framing.** Pitu gives an answer and its body. Whether that is a length, chunks or frames is up to the engine, and a wrong `Content-Length` or a `Transfer-Encoding` in an answer never reaches the visitor.
- **Facts about the visitor belong to the request.** The address, the names of the certificate and the scheme travel with each call. In HTTP/3 the address can change while the connection is open.
- **Trailers are dropped and interim answers other than 100 are not offered**, as today. Pitu has no use for them yet.

The border is a function and types from the crates `http` and `http-body`, which Pitu already uses with hyper. So `Gateway::answer` stays as it is, and either engine can stand in front of it. There is no trait with one method for each case until a second engine needs it.

### What is shared and what is only HTTP/1.1

| Shared by all versions | Only HTTP/1.1 |
| --- | --- |
| The call above, with `Upload` and the answer | The request line and header lines as text ([`request`](../../crates/pitu-http/src/request.rs), [`lines`](../../crates/pitu-http/src/lines.rs)) |
| Checks of the target, the host and the `Connection` header, routes and certificates ([`request::validate`](../../crates/pitu/src/request.rs), `proxy::decide`) | `Transfer-Encoding`, chunks, and a length together with them |
| Limits of a site: size and pace of an upload, time to answer | `Host` missing or there twice. HTTP/2 and HTTP/3 have `:authority` |
| Counters, logs, and the status of a refusal | `Connection`, `keep-alive`, requests that do not wait, one answer after the other |
| Removing hop-by-hop headers, setting the forwarding headers | `100 Continue` as text on the connection, 101 and `Upgrade` |
| When an answer has no body: HEAD, 204, 304 | An answer that ends with the connection (HTTP/1.0) |
| `Goodbye` and the events for [time](#time) | The wait at the end so that an answer arrives (RFC 9112, section 9.6) |
| Tunnel: two directions of bytes | Bytes behind the request that belong to the tunnel |

What RFC 0005 and RFC 0006 have to add on their side: fairness between streams, flow control, and the unpacking of headers with its limits. None of it crosses the border.

What both need from here, and where it is:

| Need | Where |
| --- | --- |
| An `Upload` that hides where its bytes come from, and tells how much was taken | [`visitor/upload.rs`](../../crates/pitu-http/src/visitor/upload.rs). It holds one part, and when the application asks for the next one, all of the last part was taken. That is the moment to open the window by its size. Parts that arrive earlier wait in a queue of the stream, which the window limits |
| The checks for lengths, and for the head of an answer, apart from the writing of lines | `stated_length` in [`request`](../../crates/pitu-http/src/request.rs) for requests, and [`visitor/form.rs`](../../crates/pitu-http/src/visitor/form.rs) for answers. Names and values are checked by the types of the crate `http`. That a name has no capital letters is a rule of HTTP/2 and HTTP/3 only |
| One type for errors, and the status of a refusal | `visitor::Error`, `Refusal`, and `request::status` |
| A goodbye that wakes a quiet connection | `visitor::Goodbye`. HTTP/1.1 closes, the others send GOAWAY |
| The application does not learn whether the connection stays open | It is not in the request or the call. A `Connection` header of the answer is only read for `close` |

Two things changed **in Pitu** with step 3. Each request comes with its facts, `Facts` in [`gateway.rs`](../../crates/pitu/src/server/gateway.rs): the address of the visitor, the names of the certificate, and whether the connection can have other requests open at the same time. That was "the version is HTTP/2" before, which would have been wrong for HTTP/3.

**Open for all three:** how the application's side of a tunnel gets the two directions. For HTTP/1.1 the connection itself becomes the tunnel, so [`into_tunnel`](../../crates/pitu-http/src/visitor.rs) returns it. For the others it is one stream of many. The proposal is that the answer brings a function that the engine calls with the two directions when the head has left. It is decided with the first of the two that needs it.

## The shape of a connection

**One task for each connection.** It reads the head, calls the application, moves the upload and writes the answer. No second task and no channel. The [client](0003-pitu-http.md#the-client) works in the same way.

```mermaid
flowchart LR
    head["Wait for a head"] --> call["Application works<br/>upload goes to it"] --> write["Answer goes out<br/>upload may go on"] --> next{"Clean end?"}
    next -->|yes| head
    next -->|no| close["Close, and wait<br/>for the visitor"]
    write -->|101| tunnel["Tunnel"]
```

The connection works over any `AsyncRead + AsyncWrite`: a socket, TLS, or a test. The upload and the connection share one place for one part, so another task may read the upload, as Pitu's client on hyper does.

### Buffers

| Buffer | Owner | Size | When it exists |
| --- | --- | --- | --- |
| Room to read into | The core, shared by all of its connections | 64 KiB | Always, once for each core |
| Unread bytes: a head that is not complete, or the next request | The connection | What arrived, at most `header_kib` + 64 KiB | Until they are read |
| Head of a request | The request. Its header values point into the piece of memory that was read with it | What was read at once, at most 64 KiB | As long as the request or its first part of an upload |
| One part of an upload | The place between connection and application | At most 64 KiB | Until the application takes it. The next one is read when the application asks for it. Only up to 4 KiB are read before that, to [notice a visitor who leaves](#what-happens-around-an-answer) |
| Answer: head and small parts | The call | 16 KiB + 4 KiB, and the head | Until they are written |
| Answer: a part above 4 KiB | Whoever made it. It is not copied | Its size | Until the stream has taken its last byte |
| Answer: headers of the application | The answer. They point into the memory that was read with them | What was read at once, at most 64 KiB | Until the head is written |

Head and body leave in one write when the body is there. A part of up to 4 KiB is copied behind the head, and a larger one goes out beside it in the same call (`writev`).

### A quiet connection

A quiet connection keeps **no buffer**. What is left is the stream, the limits, where the search for a head stands, and a flag for the goodbye. Today Pitu reaches this in another way: it [takes the socket back from hyper](../architecture.md#memory-of-a-quiet-connection) after 250 ms of silence. With this engine there is nothing to take back, and no 250 ms.

| | Measured | Target |
| --- | --- | --- |
| Pitu over TLS, 5,000 quiet HTTP/1.1 connections, Linux | [9.5 KiB](../research/engine-prototypes.md#the-engine-for-visitors-against-hyper) each. With hyper: 9.7 KiB, and 10.3 in an earlier run. nginx: 14.7 KiB | At most 10.3 KiB. **Met** |
| Share of the engine: `Connection` without its stream | 96 bytes, and one small allocation for the goodbye | At most 256 bytes. [A test](../../crates/pitu-http/tests/visitor/connection.rs) checks it |
| Whole process without TLS and limits, macOS, [first look](#first-look-at-speed-and-memory) | 1.4 KiB each. hyper alone: 19.6 KiB | At most 2 KiB |

Most of it is TLS and the task of the connection, so this part of the engine alone does not lower it much. The gain is during a request: hyper holds two buffers of 8 KiB each while it works. With 1,000 busy connections and 1 KB, Pitu needs 15.8 MiB in place of 26.3.

## What a request may look like

**A request with more than one reading is refused, never repaired.** The connection closes after a refusal, because nobody can say where the next request starts. Paragraphs are from RFC 9112 unless there is another number. "Tests" are in [`rules.rs`](../../crates/pitu-http/tests/visitor/rules.rs), where each request arrives whole, byte by byte, and cut at every place.

### First line

| Case | Answer | RFC | Test |
| --- | --- | --- | --- |
| One empty line (CR LF) before the request | Skipped | 2.2: at least one | `an_empty_line_before_the_request` |
| More empty lines | 400 | 2.2 | the same |
| Not exactly one space between the parts, a space at the start or end, a missing part (HTTP/0.9) | 400 | 3 | `the_request_line` |
| Something else than HTTP, such as a TLS handshake | 400 at the first wrong byte, without waiting for a line | 2.2, 3 | the same |
| A method above 32 characters | 501 | 3 | the same |
| Any other method that is a token, also in small letters | Goes on. The application knows its methods | 9110, 9.1 | the same |
| `HTTP/1.0`, `HTTP/1.1` | Goes on | 2.3 | the same |
| Another version, such as `HTTP/2.0` or `HTTP/1.2` | 505 | 9110, 15.6.6 | the same |
| Not a version, such as `http/1.1` | 400 | 2.3 | the same |
| The first bytes of HTTP/2 without TLS | Close without an answer, which an HTTP/2 client could not read | 9113, 3.4 | the same |
| A target that is too long for the head, or above 65,534 bytes | 414 | 3; 9110, 15.5.15 | `the_limits_of_a_head` |

### Target and host

| Case | Answer | RFC | Test |
| --- | --- | --- | --- |
| A path (origin form) | Goes on | 3.2.1 | `the_target` |
| A full URL (absolute form) | Goes on. The shared checks want `http` or `https` | 3.2.2 | the same |
| A full URL and a `Host` that differ | 400, by the shared checks. The RFC says that the URL wins. Pitu refuses, because a server in front could have looked at the other one | 3.2.2 | `refuses_a_missing_repeated_or_conflicting_host` |
| Host and port (authority form) with CONNECT | 501, by the shared checks. Bytes behind it are never read as a request | 3.2.3; 9110, 9.3.6 | `the_target` |
| Authority form with another method, or CONNECT with another form | 400 | 3.2.3 | the same |
| `*` with OPTIONS | Goes on | 3.2.4 | the same |
| `*` with another method | 400 | 3.2.4 | the same |
| A fragment (`#`) | 400 | 3.2; 9110, 4.2.5 | the same |
| A space, tab or control character | 400 | 3.2 | the same |
| Letters above ASCII, in UTF-8 | Goes on, as today. Scripts send them, and no program ends a line there | 3.2 | the same |
| No `Host` in HTTP/1.1, also with a full URL | 400 | 3.2 | `the_host` |
| More than one `Host`, also the same twice, also in HTTP/1.0 | 400 | 3.2 | the same |
| No `Host` in HTTP/1.0 | The reader goes on. The shared checks answer 400 if the target names no host either | 3.2 | the same, and `refuses_a_missing_…` |
| A `Host` that is empty or malformed | 400, by the shared checks | 3.2 | `refuses_a_missing_…` |

### Header lines

| Case | Answer | RFC | Test |
| --- | --- | --- | --- |
| A line that ends in LF alone | 400. The RFC allows to accept it | 2.2 | `the_ends_of_lines` |
| CR without LF | 400 | 2.2 | the same |
| A space or tab before the colon | 400 | 5.1 | `the_header_lines` |
| A line that starts with a space or tab: a folded header, or space after the first line | 400 | 2.2, 5.2 | the same |
| No colon, no name, a character in the name that is no token | 400 | 5; 9110, 5.1 | the same |
| NUL or another control character in a value, except tab | 400 | 9110, 5.5 | the same |
| Spaces and tabs around a value | Removed | 5.1 | the same |
| Bytes above ASCII in a value | Go on as they are | 9110, 5.5 | the same |
| More bytes than `header_kib`, or more than 100 headers | 431 | 9110, 5.4; [6585](https://www.rfc-editor.org/rfc/rfc6585), 5 | `the_limits_of_a_head` |

### Where the body ends

| Case | Answer | RFC | Test |
| --- | --- | --- | --- |
| Neither a length nor a coding | No body | 6.3, item 7 | `a_length` |
| One length, digits only | That many bytes | 6.3, item 6 | the same |
| Two lengths that differ | 400 | 6.3, item 5 | the same |
| The same number on several lines | Goes on. The application gets it once | 9110, 8.6 | the same, `a_repeated_length_is_passed_on_once` |
| A list in one line (`5, 5`), a sign, hexadecimal, nothing | 400 | 9110, 8.6 | `a_length` |
| A length above 2^63 - 1 | 400. Many programs count with a sign | 9110, 8.6 | the same |
| **A length together with `Transfer-Encoding`**, whatever they say | 400 | 6.1, 6.3 item 3 | `a_transfer_coding` |
| `chunked` alone, in any case | Chunks | 6.1 | the same |
| Another coding before `chunked` (`gzip, chunked`) | 501 | 6.1 | the same |
| `chunked` not last, twice, with parameters, or not there (`gzip`, `identity`) | 400 | 6.3 item 4, 7.1 | the same |
| Any `Transfer-Encoding` in HTTP/1.0 | 400 | 6.1 | the same |

### Chunks

The rules and the code are the same as for [answers](0003-pitu-http.md). Pitu decides about a broken chunk while the application may be working already, so its upload fails and the connection closes.

| Case | Answer | RFC | Test |
| --- | --- | --- | --- |
| A size that is not hexadecimal, is empty, or does not fit 64 bits | 400 | 7.1 | `the_chunks` |
| Spaces behind the size, up to 64 characters with it | Go on. nginx, HAProxy and hyper read it the same way | 7.1.1 | the same |
| An extension | Ignored, up to 8 KiB in one body | 7.1.1 | the same |
| A control character in an extension, also CR or LF alone | 400 | 7.1.1 | the same |
| Data that is longer than its size, or a line that ends in LF alone | 400 | 7.1 | the same |
| Trailers | Dropped, up to 100 lines and 8 KiB. A malformed one is 400 | 7.1.2 | the same |
| The connection ends before the last chunk or the full length | The upload fails, and never looks complete | 6.3, 8 | `the_work_stops_when_the_visitor_leaves` |

### What changes for visitors

Pitu on hyper answers some of these cases in another way today. The list of differences to hyper is in [`against_hyper.rs`](../../crates/pitu-http/tests/visitor/against_hyper.rs), one name and reason for each. **In no case does this reader accept what hyper refuses, or end a body at another byte.** The ones that a test of Pitu holds on to today:

| Request | Today | With this engine |
| --- | --- | --- |
| A length together with `Transfer-Encoding: chunked` | Read as chunks, answered, connection closed. The RFC allows it | 400. The RFC allows it too, and nginx does it |
| A visitor ends its side of the connection in the middle of a body, and still listens | 400 | The connection closes without an answer, as for a visitor who left |

RFC 0003 says that every test of Pitu passes without a change. For the first row that is not possible together with the rule that nothing unclear is accepted. **Decided on 24 December 2026: 400.** [Architecture](../architecture.md) already says so, and a program that sends both by accident has an error to fix. The five rows of [`raw.rs`](../../crates/pitu/tests/server/raw.rs) get another expectation for this engine in step 3, and hyper keeps the old one. The rest of that file expects what this table says.

The [paired tests of answers](../../crates/pitu-http/tests/visitor/against_hyper/answers.rs) also compare what happens on an open connection. They lower `header_kib` from 32 to 8 and send a request with a 9 KiB field. They take the socket back from hyper at the same point as Pitu would, without waiting on a clock.

| Case | hyper | pitu-http |
| --- | --- | --- |
| Reload while quiet | 200 while hyper still holds the socket, 431 once Pitu has taken it back | 431 in both cases |
| Reload partway through an answer | The whole answer, then 200 for the next request | The whole answer, then 431 |
| The engine gets an answer with an invalid `Content-Length` and no known body length | Closes without sending a byte | Returns the error before writing. Pitu can still send an empty 502 and close |

## What happens around an answer

Tests here are in [`connection.rs`](../../crates/pitu-http/tests/visitor/connection.rs).

| Case | Rule | RFC | Test |
| --- | --- | --- | --- |
| **Expect: 100-continue** | `100 Continue` leaves when Pitu asks for the first part of the upload. So a request that is refused or too large never asks for its body. Not in HTTP/1.0, and not when bytes of the body are there | 9110, 10.1.1 | `the_word_to_go_on_…` |
| The answer comes before that | It is the last one. Nobody knows whether the visitor sends the body | 9110, 10.1.1 | `the_word_to_go_on_is_left_out_…` |
| The answer comes first and the upload is read later | The word is left out, so it never stands inside an answer | 9110, 10.1.1 | `the_word_to_go_on_is_never_inside_an_answer` |
| Only a part of the word left before the answer comes | The rest of it leaves first | 9110, 15.2 | `an_answer_never_cuts_the_word_to_go_on` |
| Another expectation | Ignored, as today | 9110, 10.1.1: may be 417 | `continue_and_upgrades` |
| **Requests that do not wait** | Answered one after the other, in order. The next one is read when the answer before it has left | 9.3.2 | `requests_that_do_not_wait_…`, `generated_requests_get_one_answer_each` |
| **An answer before the upload ends** | It goes out at once, beside the upload | 9.3 | `upload_and_answer_can_go_on_…` |
| … and Pitu still reads the upload | It goes on after the answer until its end, or until Pitu drops it. The next request waits | 9.3 | `an_upload_goes_on_after_the_answer_…` |
| … and Pitu does not want the rest | Up to 64 KiB that arrived already are skipped, and the connection goes on. Otherwise it closes | 9.3 | `an_early_answer_…` |
| **Close** | Close the sending side, then read and forget until the visitor closes too. Otherwise the system can take the answer back. Pitu limits this to 5 seconds, as today | 9.6 | `a_visitor_who_is_still_sending_hears_the_answer` |
| **Upgrade** | 101 only if the request offered it in HTTP/1.1, and only after its last byte. Bytes behind the request go to the tunnel | 9110, 7.8 | `a_tunnel_needs_a_question_…` |
| **HEAD, 304** | No body. The length that GET would have may be there | 9110, 8.6, 9.3.2 | `the_answer_has_the_form_…` |
| **204**, and 2xx to CONNECT | No body and no length | 9110, 8.6 | the same |
| A body with a known length | `Content-Length` | 6.2 | the same |
| Pitu has given the last part of the body | The engine drops the body at once, so a slow visitor does not hold the connection to the application | | `the_body_is_dropped_before_…` |
| A body without a known length | Each chunk ends with CRLF before the next size leaves, even if the stream stops between the two bytes. In HTTP/1.0 the connection ends the body | 7.1, 6.3 | `the_answer_has_the_form_…`, [`a_chunked_answer_can_stop_at_every_byte`](../../crates/pitu-http/tests/visitor/connection/writing.rs) |
| `Content-Length` and the body differ | Known before: nothing of it leaves, and Pitu answers 502. Found on the way: never a byte too many, and the connection closes | 6.3 | `an_answer_with_two_readings_never_leaves` |
| Keeping the connection | HTTP/1.1 unless `close` is there. HTTP/1.0 only with `keep-alive`. `close` wins over everything | 9.3, 9.6 | `whether_another_request_follows` |
| The visitor closes its sending side while Pitu works | It left, and the work stops. This is what Pitu does today. The RFC says that it need not mean that | 9.6 | `the_work_stops_…` |
| The same while nobody reads the upload | The engine looks for the end by reading a little ahead, up to 4 KiB. If more than that is waiting, the end is behind it, and Pitu sees it when it reads on or a limit on time passes | | `a_visitor_who_leaves_is_noticed_…` |

Some answers need a `Date` header (RFC 9110, section 6.6.1). hyper adds it today when the application did not. That rule is the same for all versions, so it is in Pitu and not in this engine. For the answers that the engine gives itself, Pitu passes it a function that tells the date.

## Limits

| Limit | Value | Who watches | Test |
| --- | --- | --- | --- |
| Bytes of a head | `header_kib`, 32 KiB | Engine | `the_limits_of_a_head` |
| Headers | 100 | Engine | the same |
| Method, target | 32, and 65,534 bytes | Engine | `the_request_line`, `the_limits_of_a_head` |
| Size line, extensions, trailers | 64 bytes, 8 KiB, 8 KiB and 100 lines | Engine | `the_chunks` |
| Upload in memory | One part, 64 KiB, and up to 4 KiB of the next | Engine | `an_application_that_does_not_read_…` |
| Answer in memory | 20 KiB, or one part of the application | Engine | `a_visitor_who_does_not_read_…` |
| Upload that nobody wants | 64 KiB, only what is there | Engine | `an_early_answer_…` |
| Size and pace of an upload | Per site, 500 bytes a second | Pitu, in the body | Pitu's own tests, unchanged |
| Number of connections | `max_connections` | Pitu | Unchanged |

### Time

The engine has no clock. A caller can stop waiting for `head()` and ask again without losing a byte. If a refusal has started, `head()`, `refuse()` or `close()` finishes it once. The next `head()` reports the original reason, even if another request arrived in the meantime. A refusal from the caller keeps its first status too. See the [tests at every byte](../../crates/pitu-http/tests/visitor/connection/writing.rs).

Dropping `answer()` stops the application and drops the body. The connection keeps the bytes already on their way. A partial `100 Continue` ends before a refusal. Once a final answer has started, no refusal can follow it for that request. As soon as `arrival()` sees the next request, the caller can refuse that one.

`close()` reads and discards incoming bytes while it finishes pending writes. Otherwise a visitor who finishes sending before reading can leave both sides waiting. Bytes whose write or flush failed are not handed to the stream again. When the visitor can no longer be read, what is on its way still leaves.

Pitu needs to know what a connection or a stream waits for, and today it [learns that from the socket](../../crates/pitu/src/watch.rs). In HTTP/2 the socket says nothing about one stream, and in HTTP/3 there is none, so these events are part of the border:

| Event | HTTP/1.1 | HTTP/2 and HTTP/3 | Limit that it moves |
| --- | --- | --- | --- |
| The first byte of a head | First byte after the last answer | First byte of a frame with headers | `header_seconds`, 10 |
| A part of the upload arrived | Bytes from the socket | DATA for this stream | The pace of an upload |
| The visitor took a part of the answer | The socket took it | The stream was allowed to send it, and it left | `stream_idle_seconds` |
| Nothing is open | Answer done | No stream open | `idle_seconds`, 60 |
| The last answer left | Before the close | GOAWAY | 5 seconds for the visitor |

For HTTP/1.1 the wrapper around the socket stays, because it already does this. It becomes a set of events only when HTTP/2 moves.

### A clean end

A reload never closes a connection. The next request sees the new configuration, because it is a new call. When Pitu stops:

1. A quiet connection wakes and closes at once (`a_goodbye_wakes_a_quiet_connection`). A request that is on its way at this moment can be lost, and a browser sends it again if the method allows it (section 9.3.1). HTTP/1.1 has no way to avoid that.
2. A connection with a request says `Connection: close` in the next head it writes, and closes after that answer. If the head has left already, it closes after the body (`a_goodbye_is_in_the_next_head`).
3. What is still open after the limit for the stop is cut, as today.

## How others do it

Read for ideas, not for code. Versions and licences: hyper 1.13.1 and httparse 1.10.1 (MIT), nginx (BSD-2-Clause), HAProxy (GPL-2.0, headers LGPL-2.1), h2o (MIT), Pingora 0.9.1 (Apache-2.0).

| | Quiet connection | Reading a head | A length with chunks | At the end |
| --- | --- | --- | --- | --- |
| **hyper** | Keeps 8 KiB to read and 8 KiB to write | httparse, from the start with every read. LF alone is fine | Drops the length, closes after the answer | Closes. Pitu adds the wait for the visitor |
| **nginx** | Gives its buffers back when the wait for the next request begins | A state machine that goes on where it stopped. LF alone is fine | 400 | Reads on for a limited time if the visitor still sends |
| **HAProxy** | Gives its 16 KiB buffer back to a pool | A strict reader, with an option to accept more | Uses the chunks, closes after the answer | Has a time limit for the visitor's last word |
| **h2o** | Not checked | Reads it at once, and after a first try waits for the end before it reads again | Uses the chunks, closes after the answer | Closes. A note in its code asks for the wait |
| **Pingora** | New 4 KiB buffer for each request | httparse, up to 1 MiB and 256 headers | Drops the length, closes after the answer | Reads the rest of an upload, with an optional time limit |

What this design takes from them: the shared room for reading and no buffer when quiet (nginx goes furthest there), looking at every byte once while a head arrives (nginx, h2o), being strict by default (HAProxy), and the wait at the end (nginx). What it does not take: options to be less strict. Nobody asked for one.

## Evidence so far

**The same bytes elsewhere.** 60,000 generated connections, half of them damaged, went to this reader and to hyper, and 20,000 to it and nginx 1.30.7. Every difference has a name and a reason in [`against_hyper.rs`](../../crates/pitu-http/tests/visitor/against_hyper.rs) and [`against_nginx.rs`](../../crates/pitu-http/tests/visitor/against_nginx.rs), and an unknown one fails the test. A longer run with other random numbers and 1.2 million connections against hyper found no new one. The other way round, nginx refuses a few things that this reader accepts and the RFC allows: methods in small letters, `OPTIONS *`, the same length or `Expect` twice, and a tab beside a value. It also refuses CONNECT and a malformed `Host`, which Pitu does in its shared checks.

**Fuzzing.** The target `visitor` reads any bytes as a connection, whole and cut at any byte, and compares the result with a second reading that is simple on purpose. 19 million runs in seven minutes found nothing. That is a start and no proof. The CI runs it for a minute each time.

### First look at speed and memory

**Direction only.** One Mac with other work on it, both sides on the same machine, no TLS, no proxy, five rounds of three seconds. Nothing here decides anything. `cargo run --release -p pitu-bench --bin visitor` repeats it.

| Requests a second, middle of five rounds | hyper | pitu-http | Difference in each round |
| --- | --- | --- | --- |
| 1 KB answers, 64 connections | 126,304 | 143,264 | -3% -2% +13% -6% -6% |
| 1 KB answers, 1 connection | 48,594 | 52,262 | +10% -11% -7% +18% -7% |
| 1 KB answers, 16 requests at once | 241,001 | 215,697 | -13% -19% -10% -12% -10% |
| 100 KB answers | 60,198 | 57,264 | -2% -2% -5% -11% +3% |
| 100 KB uploads | 92,839 | 86,721 | 0% -5% -4% -16% -10% |

| Memory for each of 2,000 connections | hyper | pitu-http |
| --- | --- | --- |
| Quiet, after one request | 19.6 KiB | 1.4 KiB |
| In the middle of a small upload | 19.2 KiB | 3.2 KiB |

**No gain in speed shows, and there may be a small loss.** The same case moved by 20% from one round to the next: requests at once, measured alone a little later, gave -5% +20% +6% -6% -22%. Both servers spend most of their time in the system call that writes. Uploads were 15 to 25% slower at first, because each part was copied twice. That is fixed. RFC 0003 allows no case to be more than 3% slower, so [the measurement on Linux](#on-linux-inside-pitu) had to settle this.

**The memory is much lower**, but hyper stands here without the way in which Pitu takes its buffers back. For quiet connections, compare with the 10.3 KiB [above](#a-quiet-connection), which include TLS and Pitu's own part.

### On Linux, inside Pitu

[The full comparison](../research/engine-prototypes.md#the-engine-for-visitors-against-hyper) ran on 24 December 2026, over TLS and with nginx beside it. **No limit of RFC 0003 is missed.** Answers are about as fast as with hyper, uploads with 1,000 connections 38% faster, and every case needs less memory. For answers of 100 KB, the range of the speed is too wide to rule out a loss of more than 3%. At 1,000 requests a second the p99 range also reaches beyond the later 5% limit. [The table](0003-pitu-http.md#result-for-part-2) has each limit.

## Safety

RFC 0003 asks for all of this before the part ships, and nothing of it changes: no `unsafe`, fuzzing, the same bytes against hyper and nginx, every test of Pitu, a setting back to hyper for two releases, and **a review by somebody outside the project** before it is the default.

## Steps

1. This design and the reader with its tests. **Done.**
2. The connection over any stream, tested with visitors that break the rules, not used by Pitu. **Done.**
3. A setting [`visitor_engine`](../configuration.md#the-engine-for-visitors), hyper by default. The gateway calls either engine, and every test runs with both, and with both clients for applications. Three expectations differ: [the two above](#what-changes-for-visitors), and a visitor who leaves in the middle of an upload that nobody reads, which only this engine notices at once. **Done.**
4. The full comparison of [RFC 0003](0003-pitu-http.md#when-a-part-is-kept), on Linux with TLS and nginx beside it. **Done.** No limit missed. Two cases are undecided for speed and one for p99. See [the result](0003-pitu-http.md#result-for-part-2).
5. The review from outside, then the default.

## Alternatives

- **Keep hyper for HTTP/1.1 and only write HTTP/2.** Then two engines with two borders stay for good, and the rules above depend on what hyper decides.
- **httparse for the head.** It is fast and well tested. But it accepts a line that ends in LF alone, so each line would have to be checked again.
- **A trait with methods for each event**, as Pingora has. Good for programs that plug into a proxy. Pitu has one caller, and a function is easier to change.
- **A task for each direction.** Simpler to write, but two tasks and a channel for each connection are what the client got rid of.
