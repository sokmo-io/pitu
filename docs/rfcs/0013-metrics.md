# RFC 0013 — Metrics

**Draft**, 30 December 2026 · [Issue 19](https://github.com/sokmo-io/pitu/issues/19) · Slice 12 of the [phase 1 plan](../plans/phase-1.md#slices)

A shop's application gives Pitu a 200 and half a download. Then it closes. The agent should see both the 200 and the broken answer.

**Count what Pitu hands to the visitor engine.** Both engines expose this today. An answer handed over in full counts as `complete` even if none of it arrives. The byte count can run ahead of socket writes by as much as the buffers hold. It tells us nothing about what the browser read.

The agent reads totals since startup or the site's first appearance. It can take differences between reads. Pitu keeps no history. All sizes below are design bounds or estimates.

## One request

Start a guard and a monotonic clock in [Gateway::answer](../../crates/pitu/src/server/gateway.rs), before taking a place. In `Gateway::receiver`, take the site from `proxy::decide_with_headers` before any early return after lookup. Aliases, redirects, challenges and refusals belong to that site. A retry keeps the same guard.

Move the guard from the future to `Reply`. Record the end once, even on cancellation. Stop the clock when Pitu knows the end or loses the body. Count the HTTP exchange only. A 101 ends at the empty answer. [Tunnel::run](../../crates/pitu/src/server/tunnel.rs) discards the copy results.

| Where Pitu can see it | What to record |
| --- | --- |
| [Gateway::answer](../../crates/pitu/src/server/gateway.rs) after `fit` and `compress` | The status of the returned `Response<Reply>`. Ignore interim heads. Keep that status even if [Gateway::requests](../../crates/pitu/src/server/visitor.rs) or [Connection::poll_answer](../../crates/pitu-http/src/http2/connection.rs) later substitutes a 502. |
| HTTP/1.1 | `Gateway::hyper` gives hyper the reply directly. [Connection::write](../../crates/pitu-http/src/visitor.rs) in pitu-http polls it and can drop it before writing. |
| HTTP/2 | `Gateway::http2` wraps the reply for hyper. [Counted::poll_frame](../../crates/pitu/src/server/secured.rs) passes each data part on. [Gateway::visitor_http2](../../crates/pitu/src/server/visitor/http2.rs) gives pitu-http the reply itself. [Outgoing::poll](../../crates/pitu-http/src/http2/work.rs) takes a part that the engine may split across frames. |
| [Reply::poll_frame](../../crates/pitu/src/server/reply.rs), all four paths | Add the length of each successful data frame once, after compression. Exclude headers, trailers and framing. Record errors before the one-turn delay. |
| [Arriving::poll_frame](../../crates/pitu/src/server/visitor.rs) | Count request data returned to Pitu. Bytes the engine discards are invisible here. Stop counting at the answer's end, even if an upload continues. |

## How an answer ended

Use one pure decision for both engines. A proven end wins. Otherwise use a single proven cause. Conflicting evidence gives `unknown`, and so does a proven cause beside a failure nobody can attribute.

| End | Evidence |
| --- | --- |
| `complete` | The engine took the last part. Use clean EOF, or `is_end_stream()` with the last successful part, as in [Reply::end](../../crates/pitu/src/server/reply.rs). Check for an empty body at handoff too. HEAD, 204 and 304 have zero body bytes. A whole 408, 502 or 504 counts here. |
| `application` | An HTTP or PHP source broke the answer. Look for a read error in [Own::poll_frame](../../crates/pitu/src/server/exchange.rs), `Answer::Incoming` or [FromPhp::poll_frame](../../crates/pitu/src/server/php.rs). A short application body qualifies. A PHP upload storage error (`Error::Upload`) gives `unknown`. |
| `limit` | Pitu stopped the answer. Check [Transfer::cut](../../crates/pitu/src/server/transfer.rs) for a [size or pace limit](../../crates/pitu/src/server/upload.rs) that caused the break. `Unreadable` proves neither. Record an expired deadline before cancellation, only for the affected request. |
| `left` | [Reply::drop](../../crates/pitu/src/server/reply.rs) or `Reply::end` abandons a still open body for another reason. This says nothing about who closed the connection. |
| `unknown` | No answer yet when cancelled without a known cause, a local file or encoder error, an ambiguous failure, or no reliable end. |

For HTTP/1.1 use the alarms in `Gateway::hyper` and `Gateway::visitor`. Hyper's `End::Cut` also covers connection errors. For HTTP/2 use hyper's [Task::poll](../../crates/pitu/src/server/secured.rs) before `give_up`, or pitu-http's [Connection::end_what_is_late](../../crates/pitu-http/src/http2/connection.rs) before closing a stream. A connection alarm alone cannot name a stream. Use `unknown` where attribution is lost.

Never infer success from `Why::Read`. [Outgoing::finish](../../crates/pitu-http/src/http2/work.rs) calls it even on error. Check `Reading::Broken` before trusting an exhausted body. A pending read proves the body is open until the next part arrives. If the engine stops polling and Pitu cannot tell whether the last part was final, use `unknown`.

When the server stops after the drain, count a cancelled request as `left` for a known open answer and `unknown` before the head or after a possibly final part.

If a visitor leaves during an HTTP/1.1 upload, hyper can take a complete 400 answer (`complete`) while pitu-http can cancel before the head (`unknown`).

Exclude upload errors before blaming the application. [both_ways](../../crates/pitu/src/server/exchange.rs) can pass them through `EarlyAnswer`. [Error::Cut](../../crates/pitu-http/src/error.rs) identifies a broken answer. `Upload` and `UploadLength` describe the request. [Stream::part](../../crates/pitu/src/server/gzip.rs) can return either a source or an encoder error. Where the origin is lost today, use `unknown`.

## Series

Only `site` comes from configuration. Use [Site::id](../../crates/pitu-config/src/lib.rs), at most 245 lowercase ASCII letters, digits, dots or hyphens. Never use request text. All other labels have fixed values. Keep status and end separate. Names ending in `_total` are counters. Duration is a histogram. Certificate dates and open connections are gauges.

| Series | Labels | Meaning |
| --- | --- | --- |
| `pitu_requests_total` | `site` | Requests ended, including cancellations |
| `pitu_responses_total` | `site,code` | Status handed to the connection |
| `pitu_answers_total` | `site,end` | How the answer ended |
| `pitu_received_bytes_total` | `site` | Request body bytes Pitu read by the end of the answer |
| `pitu_response_body_bytes_total` | `site` | Response body bytes handed to the connection |
| `pitu_request_duration_seconds_bucket` | `site,le` | Requests within each inclusive bound |
| `pitu_request_duration_seconds_sum` | `site` | Total elapsed seconds |
| `pitu_request_duration_seconds_count` | `site` | Same count as requests |
| `pitu_certificate_expiry_seconds` | `site` | Earliest expiry among certificates in use, in Unix seconds |
| `pitu_certificate_last_failure_seconds` | `site` | Last failed automatic issuance or renewal, in Unix seconds |

Give 101, 200, 201, 204, 206, 301, 302, 304, 308, 400, 403, 404, 429, 500, 502, 503 and 504 their own slots. Use `other_1xx`, `other_2xx`, `other_3xx`, `other_4xx` and `other_5xx` for the rest of each class. Use `none` when no standard class applies, including cancellation before a head and [codes above 599](../../crates/pitu-http/src/answer.rs). Omit zero code slots.

Use [BOUNDS_US](../../crates/pitu/src/metrics.rs) in seconds for `le`.

```text
0.0001  0.00025  0.0005  0.001  0.002  0.005  0.01  0.025  0.05  0.1  0.5  1  +Inf
```

At publication keep the dates of the leaves selected for new handshakes, including supplied files and earlier certificates still serving a name. Read the first certificate of each chain as in [Current::of](../../crates/pitu/src/acme.rs). [Certificate::end](../../crates/pitu/src/tls.rs) is a separate, inclusive cutoff for serving a fallback. At the time of the read, skip a certificate only if its cutoff has passed. A current leaf can still be offered past expiry. Omit expiry if none serves or any serving leaf has an unknown date.

At [Job::settle](../../crates/pitu/src/acme/order.rs) use the time of the attempt's end. An error counts, as does a partial refusal whether Pitu installed a new certificate or kept the old one. A job that ends with a mistake in Pitu counts too. A check of the renewal window alone never settles an order. An error before any job starts, such as an unusable `directory_ca`, belongs to no single site and is only in the log. Omit the date until a failure. Keep it through success, and while the operator supplies files for the same names: it says when the last failure was, not that something is wrong now. A job takes the site's failure gauge from the same publication as its configuration. Share it only across consecutive appearances of that id with the same issuer directory, storage and sorted names requested from the issuer. Restart or a change starts fresh, even if an old job finishes after the names return. Ignore results for names now supplied by the operator.

## Server totals

| Series | Labels | Where and why |
| --- | --- | --- |
| `pitu_refused_without_site_total` | — | `Gateway::receiver` refused before finding a site, including a full server. Exclude handshakes, reader errors and cancellations without a decision. |
| `pitu_http2_stream_limit_total` | — | [Connection::headers](../../crates/pitu-http/src/http2/connection/incoming.rs) got `TooMany` at 100 open streams. `pitu-http` only. |
| `pitu_http2_header_limit_total` | — | `Connection::begin` would exceed 2 MiB of outstanding heads. Equality fits. `pitu-http` only. |
| `pitu_failure_messages_lost_total` | — | [Failures::say and quote](../../crates/pitu/src/failures.rs) lost messages at 1,000 or nonempty lines at 500. Include skipped lines. Grouped events still count as recorded. |
| `pitu_rate_table_full_total` | — | [State::notice](../../crates/pitu/src/rate.rs) counts shortages, including shared allowances. A second with half the table free rearms it. |
| `pitu_core_stalls_total` | — | [Core progress](../../crates/pitu/src/cores/progress.rs) counts each core once at the five-second warning, even if the log is full. A new signal rearms the count. |
| `pitu_reloads_total` | `result` | [reload](../../crates/pitu/src/main.rs) attempts. Publication gives `success` even with warnings. Errors and failed tasks give `failure`. Exclude renewals. |
| `pitu_connections` | `side` | Open `visitor` and `application` places from [Load.connections and upstreams](../../crates/pitu/src/load.rs), including idle sockets and PHP work. |

### Where a count changes

- [`Gateway::receiver`](../../crates/pitu/src/server/gateway.rs) returns immediately if there is no place. Otherwise it checks the owner from [the proxy decision](../../crates/pitu/src/proxy.rs) once, before the rate and per-address returns. Every successful action has an owner. A refusal with an owner goes to that site alone. Retries happen after this decision. A connection refused at accept never gets here.
- HTTP/2 counts refused requests, and only `pitu-http` reports them. Hyper, the default for visitors, has its own limit of 100 streams and reports nothing, so both counts stay 0 there. That does not mean that nothing was refused. A browser can retry. Both a single block and the last continuation reach `headers` once. After successful decoding, `TooMany` goes straight to `turn_away`. Only a new request can reach `begin`, where the sum of the outstanding head sizes must exceed the bound. This gives the stream limit priority. The two calls to `turn_away` report one cause before spending reset credit, even on the last reset. Neither calls the gateway. Other resets, trailers and late streams give neither count. An individual head error alone counts for neither limit.
- [`Failures`](../../crates/pitu/src/failures.rs) counts a rejected server message once. For a quotation the first line that cannot fit and the remaining nonempty lines count once each. The queue checks room again under its lock before insertion. Quoted lines bypass `say`, so the two limits cannot charge the same line. Truncation and events grouped in the ledger lose no message.
- [`Table::take`](../../crates/pitu/src/rate.rs) passes at most one shortage to `State::notice` across all matched rules. Only a ready warning counts. Ordinary rate refusals and further shortages before recovery add nothing.
- [`reload_attempt`](../../crates/pitu/src/main.rs) counts one result per joined reload task, before reporting warnings. Only a published configuration is a success. A load error or a task error is one failure. Startup, file checks and [certificate replacement](../../crates/pitu/src/live.rs) never take that path.
- [`Entrance::new`](../../crates/pitu/src/server.rs) takes a visitor place and [`Gateway::reach`](../../crates/pitu/src/server/application.rs) takes an application place before dialing, including for PHP. Read the two existing gauges directly. Reuse transfers a place, and dropping its guard returns it on failure, cancellation or stop. Do not add the per-core counts or subtract PHP work kept after the visitor leaves.

The server reads these totals from atomic cells without taking the routing, admission or log locks. They belong to the running server across changes of either engine.

Compressor use can wait for tuning. A busy pool alone says nothing about failed requests. [ACME status](../../crates/pitu/src/acme/status.rs) gives the current error, so omit the renewal flag. The five [access log counts](0011-access-logs.md#when-writing-stops) can wait for their writer.

## Space and reloads

Give each [worker](../../crates/pitu/src/cores.rs) its own row per site. Align rows like [Gauge](../../crates/pitu/src/load.rs) so workers never write the same cache line. Only the owner updates its row. Use relaxed atomic reads and writes. Saturate at the largest unsigned 64-bit value, including when adding workers.

| Bound | Arithmetic |
| --- | --- |
| One row | (23 codes + 5 ends + 2 byte counts + 13 buckets + 1 microsecond sum) × 8 = 352 bytes, padded to 384 at 128-byte alignment |
| Counters for 400 sites on eight workers | 400 × 8 × 384 = 1,228,800 bytes before ownership, ids and gauges |
| Series per site | 1 + 23 + 5 + 2 + 15 + 2 = 48 |
| Series for 400 sites | 400 × 48 + 6 + 2 results + 2 sides = 19,210 |
| Text including HELP and TYPE | 19,210 × 352 + 16,384 = 6,778,304 bytes at most |

Read each cell once. Sum disjoint buckets across workers before forming cumulative counts. Derive requests, count and `+Inf` from the same sum. Other totals can disagree briefly during traffic.

Publish the index alongside the routing revision in [Live::publish](../../crates/pitu/src/live.rs). Keep it separate from the settings that requests hold across waits. Reuse rows by id from the immediately preceding revision only. A refused reload leaves the index untouched and adds one failed attempt to the server totals. Server totals survive reloads. Restart clears counters.

At lookup retain only the worker's row. Release the index before waiting. Apart from the current index, one being prepared and one reader, each retired row needs a request in flight. Thus at most one extra row per such request survives. No retired list. Removal hides the site on the next read. Returning ids start fresh even if old requests finish later.

## The socket

Propose `metrics = true` under `[server]`. Off by default. Reject a change on reload. Off opens no socket and adds no request accounting.

The [service](../guides/server.md#4-add-the-service) runs as `User=pitu`. Its private `StateDirectory=pitu` holds certificates and uploads. The unit sets no runtime directory. Add `RuntimeDirectory=pitu` and `RuntimeDirectoryMode=0700` to the unit when enabling metrics. Bind `/run/pitu/metrics.sock` as `pitu`, mode 0600.

The guide specifies no agent account. This proposal assumes the reader already runs as `pitu` or root. Those accounts can connect without a new group. Site accounts cannot enter the directory. Keep the state directory private. Give no agent root or the service account just to read counts.

Check owner and modes. Refuse links, an occupied name or unsafe rights at startup. Remove only our socket on stop. Never fall back to TCP. Use a separate handler. Public `/metrics` stays with the site regardless of Host or SNI.

One dedicated thread accepts one HTTP/1.1 `GET /metrics` per connection. Require one valid Host. Reject bodies, ambiguous framing, queries and upgrades. Allow 8 KiB and one second for headers, three seconds overall. Admit one reader and one start per five seconds. Close excess connections.

Take one numeric snapshot and release the index before writing. Publish rate and loss totals atomically so reads take no admission or log lock. Use Prometheus text 0.0.4 with HELP and TYPE per family. Allow 352 bytes per sample including id, decimal value and newline. Cap all HELP and TYPE lines together at 16 KiB. Check length before headers. Above 8 MiB return 503. Stream with exact Content-Length through a 16 KiB buffer. Check deadlines throughout.

## Steps

Each step can merge alone. Until the last step only tests and benchmarks enable the index. Without it, requests and streams do no metrics accounting, read no extra clock and allocate nothing for metrics. The log still counts lost messages and the rate table still counts shortages. Admission already counts connection places.

1. Add the pure status mapping and end decision. Table-test every code, conflicting evidence and drops. Check that arbitrary inputs select only fixed slots.
2. Add rows, guards and reloads. Test [all four engine pairs](../../crates/pitu/tests/server/support.rs) with empty, compressed, broken and dropped bodies, alarms, retries and interleaved streams. After draining, requests equal both sums by code and by end. Hold requests across removal and return.
3. Add server and certificate counts. Test both HTTP/2 boundaries together, queue loss, rate recovery, failed reloads and partial renewals.
4. Add the socket, text and setting. Test rights, public isolation, hostile heads, slow reads and stop. Check that arbitrary hosts create no series. Parse an answer for 400 maximum-length ids with all slots. Verify bounds.

[Measure](../benchmarks.md#test-bed) before and after each request path change. Publish runs with metrics off, on and under slow reads in [bench/results](../../bench/results/).

## Later

Share exact socket accounting with [RFC 0011](0011-access-logs.md#when-a-request-ends). Carry head, body and end marks per stream through framing and [TLS records](../../crates/pitu/src/records.rs). Advance on writes, crediting only whole encrypted records. Once both engines can prove the mapping, add separate delivery series. Keep every handoff name and meaning.
