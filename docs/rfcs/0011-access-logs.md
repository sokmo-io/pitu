# RFC 0011 — Access logs

**Draft**, 29 December 2026 · [Issue 18](https://github.com/sokmo-io/pitu/issues/18) · Slice 11 of the [phase 1 plan](../plans/phase-1.md#slices)

## Problem

A shop gets a 502. The [failure log](../../crates/pitu/src/failures.rs) can say that nobody listened on its port. It cannot say which page the visitor asked for or how long the visitor waited. A burst of the same failure becomes a few lines and a count. [Pitu writes them to standard error](../../crates/pitu/src/main.rs). There is [no access log yet](../guides/server.md).

**Nothing reads such a log yet.** Issue 18 and the [plan](../plans/phase-1.md#slices) ask for “the fields that the Sokmo panel reads today”. Looked up on 29 December 2026: Sokmo turns the access log of nginx off and sets none up for Caddy. It reads two other things. The journal of the web server has its errors. A short log has only the requests that a limit of Sokmo refused, with the time, the site, the limit, the path and the address.

So there is no format to copy, and this draft proposes one. The [check of slice 11](../plans/phase-1.md#slices) becomes: the panel can read every line, and no header can forge one. A page of the panel that shows the lines comes first or together with the file. A log without a reader only fills the disk.

## Setting

The proposed setting in `pitu.toml` turns the log on for all sites.

```toml
[server]
access_log = true
```

**Off if absent or false.** A server that gets a new version should not begin keeping visitor addresses or filling a disk. Sokmo can turn it on when it sets up the reader. One boolean belongs on the server because even a request for an unknown host gets a line. A wrong type or a key on a site is an error with file, line and column. The [server table](../../crates/pitu-config/src/limits.rs) has no such key today. Add it only when it works, as in [RFC 0004](0004-site-settings.md#principles).

| Where | Why |
| --- | --- |
| **One file for the server**, `/var/log/pitu/access.jsonl` | One writer and one limit on the disk. A request without a site has a place too. The agent must give each site only its own lines. |
| One file for each site | Easier to give to a site owner. Each site added would need a share of the disk and a way to find its old files after removal. |
| Standard output for journald | No file to manage in Pitu. The limit and the way the panel gets the lines would depend on another program. |

## One line

The numbers in the example are for illustration. All new limits and waiting times in this draft are proposals.

```json
{"time":"2026-12-29T08:15:00Z","level":"info","site":"shop","method":"GET","path":"/up","status":200,"end":"complete","error":null,"duration_us":8200,"receive_us":300,"queue_us":0,"connect_us":400,"first_byte_us":6700,"send_us":600,"bytes_received":0,"bytes_sent":18,"visitor":"192.0.2.4","protocol":"HTTP/2","user_agent":"ExampleScanner"}
```

Every key occurs once. Text lengths below are in bytes before JSON escaping. A missing value is the JSON word `null`. Byte counts and durations are unsigned 64-bit integers, at most 20 digits. Stop adding at the maximum.

| Field | Value | Longest |
| --- | --- | --- |
| `time` | UTC when the request ends, to the second, in the form of [dates::utc](../../crates/pitu/src/dates.rs) | 20 |
| `level` | `error` for an incomplete answer or a status of 500 or more, otherwise `info` | 5 |
| `site` | The configured [id](../../crates/pitu-config/src/lib.rs), by default the main host in lower case. The same for aliases and redirects. Null until a site is known | [245](../configuration.md#rules) |
| `method` | The method as received. Null if longer | 32 |
| `path` | The path as received, without the query, by the rules below | 512 |
| `status` | The integer in the final head that left, or null | 3 digits |
| `end` | `complete`, `cut_off` or `no_answer` | 9 |
| `error` | A fixed cause for an error of Pitu, below. Otherwise null | 21 |
| `duration_us`, `receive_us`, `queue_us`, `connect_us`, `first_byte_us`, `send_us` | [Times](#where-the-time-went) in microseconds | 20 digits each |
| `bytes_received`, `bytes_sent` | Body bytes from and to the visitor | 20 digits each |
| `visitor` | IPv4 or IPv6 in plain text, without a port or brackets | 45 |
| `protocol` | The visitor's `HTTP/1.0`, `HTTP/1.1` or `HTTP/2` | 8 |
| `user_agent` | The first product name only, or null | 64 |

**Who asked.** [proxy::decide](../../crates/pitu/src/proxy.rs) gets the [client address](../../crates/pitu/src/client.rs) before it prepares the headers. Take that result once. Before the site can trust a proxy, take the peer. Carry the site through a refusal after lookup and through a challenge too. Today [neither result](../../crates/pitu/src/proxy.rs) carries it. Never take a site name or a file name from an unchecked host.

**What stays private.** Leave out the query, cookies, `Authorization`, the referrer, bodies and all other headers except the part of `User-Agent` above. Never log a redirect location. A reset link can have its secret in the path itself. A list of words such as `reset` would miss an invitation at a path of the site's own.

- Write the path up to the question mark. After 512 bytes write `…` and leave out the rest. For `OPTIONS *` write `*`.
- Replace a part that looks like a secret with `*`: 16 or more letters and digits in a row that have both, or a UUID. The reset link of Laravel, `/reset-password/` and 64 characters, becomes `/reset-password/*`. A name such as `/blog/deploy-laravel-in-2026` stays as it is. The number 16 is a proposal to try on the routes of real applications.
- No rule finds every secret. A short one stays in the file, so the log is off by default and only Pitu and the agent can read it.

| Paths | Why |
| --- | --- |
| **The path, with what looks like a secret left out** | A failed request is of use only with the page that failed. |
| A short list of known paths, and `/*` for all others | Nothing private can get in. It also hides which page failed, the question that this log is for. |
| The path as it is | What nginx and Caddy write. A reset link would then stand in the file until it is used or ends. |

- For one `User-Agent`, stop at the first slash, space or tab. Keep a nonempty name of ASCII letters, digits, dots, underscores and hyphens. Stop after 65 bytes at the latest. A repeated header, a name over 64 bytes or another byte in the name gives null. Leave out versions and comments. A scanner can give any name. This is no proof of who sent the request.
- Use one JSON string writer. Quote `"` and `\` as `\"` and `\\`. Write each byte outside printable ASCII as `\u00XX`, also for bad UTF-8. This records bytes and need not reproduce Unicode. Only the writer adds a line feed, once at the end. Allow at most 8 KiB including that byte, so that a path of 512 bytes fits even when each needs an escape: a visitor must not be able to stay out of the log. A line that cannot fit counts as lost. Never cut JSON in the middle.

## When a request ends

Count one request when the engine hands its head to [Gateway::answer](../../crates/pitu/src/server/gateway.rs), before the first limit there. Count refusals, redirects, challenges, [files](../../crates/pitu/src/server/files.rs), PHP and both clients for applications. A [connection refused before reading a request](../../crates/pitu/src/server.rs), a failed [handshake](../../crates/pitu/src/server/secured.rs) and a head [rejected by the reader](../../crates/pitu/src/server/visitor.rs) never make that call. Keep them out of the count. This is the [border of RFC 0007](0007-http1-for-visitors.md#the-border-between-the-engine-and-pitu).

Give the call one guard. Move it to the visitor's answer and on to a tunnel if there is one. It ends once, also when the call is cancelled. Finish when both the request body and the answer are over or abandoned. If the upload goes on, remember when the answer ended for `send_us`. Work at PHP [after the answer](../../crates/pitu/src/server/php.rs) gets no second line.

**A status belongs to the head that left.** [Reply::end](../../crates/pitu/src/server/reply.rs) can give the application its connection back while the visitor still waits. Even the answer can change to a [502 at the last moment](../../crates/pitu/src/server/visitor.rs). Neither making a reply nor dropping its body proves that anything went out.

| What the visitor's socket took | `status` | `end` |
| --- | --- | --- |
| Nothing, only an interim answer, or part of the final head | null | `no_answer` |
| All of a 200 head, then only part of the answer | 200 | `cut_off` |
| The whole answer, including a 502 or a head alone for `HEAD` | Its status | `complete` |

A reset, timeout or stop uses the same table. A 200 prepared for a visitor who left before the write must never appear as a 200. Count only body bytes in successful writes. Exclude heads, chunk sizes, frame headers, padding and TLS. A `HEAD`, 204 or 304 has zero bytes sent whatever its length says.

**The engine must say which bytes left.** Mark the end of the final head, the ranges of body bytes and the end of the answer as it frames them. Advance the marks by actual writes. Over TLS, credit a range only through the last whole record the socket took. [Records](../../crates/pitu/src/records.rs) can hold unsent data. A write into that buffer is too early. This measures what left Pitu. It cannot say what arrived at the browser.

**HTTP/2.** Keep the marks with the stream through a shared write. [hyper's path](../../crates/pitu/src/server/secured.rs) gathers writes in [Batch](../../crates/pitu/src/batch.rs). [Pitu's own engine](../../crates/pitu/src/server/visitor/http2.rs) uses `keeping` and `leaving`. [Part::advance](../../crates/pitu/src/parts.rs) can account for a body without proving that its head left. Neither a count for the socket nor the order of calls identifies a stream. Require the stream number at both ends. Keep marks only for buffered output. A reset ends that stream alone. First prove that hyper can tie a request to its frames. Do not ship the setting until both engines can do it. Guessing from the last active request would put one site's bytes on another site's line.

**Uploads.** Count each body byte the reader takes once, before forwarding, saving or throwing it away. Include bytes skipped after a refusal. [Upload](../../crates/pitu/src/server/upload.rs) sees only the way to the application. [The wait at close](../../crates/pitu/src/watch.rs) can read and forget bytes too. Count only bytes the engine can place in this body, never unframed noise or the next request. Never subtract from an announced length. A visitor who announces a body and sends nothing counts for zero.

**WebSockets.** A 101 that left hands the guard to the [tunnel](../../crates/pitu/src/server/tunnel.rs). Write once when it closes. Include bytes passed each way after the upgrade in the two counts. Include the open time in the total. A normal close is complete. A failed copy, idle limit or forced stop cuts it off. A refused upgrade is an ordinary answer. [HTTP/2 upgrades and upgrades through the hyper application client](../configuration.md#the-engine-for-visitors) are outside the first slice.

## Where the time went

Use the wall clock only for `time`. Measure intervals on a clock that never runs backwards. Take whole microseconds after adding the intervals of a step. Zero means no wait or less than a microsecond. Null means the step did not apply or its end was never seen.

| Field | From and until |
| --- | --- |
| `duration_us` | From the first byte of this head to the end of the guard. Leave out the handshake, idle time before the request and time in the log queue. |
| `receive_us` | From that same byte until the last byte of the request, or until Pitu stops reading it. For a request without a body, until the head is complete. |
| `queue_us` | Add each wait for a [PHP turn](../../crates/pitu/src/turns.rs) and each [pause before another attempt](../../crates/pitu/src/server/transfer.rs). Stop each at admission, wake or cancellation. Zero for an application with no wait. |
| `connect_us` | Add each attempt to open the TCP or PHP socket, until it connects, fails or is given up. Zero for a connection used again without a dial. |
| `first_byte_us` | From the first byte sent to the application until the first byte read of its answer. For PHP use the first byte of FastCGI standard output. Ignore diagnostic output. Null if no answer began. |
| `send_us` | From the first attempt to write the final head until the answer leaves or is cut off. For a tunnel stop at the end of the 101 head. Null if no write was tried. |

For a file, redirect or refusal without an application the three application times are null. Time the actual reads and writes in [exchange](../../crates/pitu/src/server/exchange.rs), [application](../../crates/pitu/src/server/application.rs) and [PHP](../../crates/pitu/src/server/php.rs). Waiting for a whole head would overstate the time to the first byte. A visitor may still be uploading when the application begins to answer. The times can overlap and need not add up to the total.

## Errors

**One failed request still has one JSON line**, with its site when known. Use the [reason](../../crates/pitu/src/failures.rs) behind [Pitu's own answer](../../crates/pitu/src/server/transfer.rs), before any grouping. Write `connection_refused` for `NotListening` and `http_response_timeout` for `NoAnswer`. For other 4xx and 5xx answers from Pitu write `refused`. An incomplete answer takes precedence and gives `no_answer` or `cut_off` as in `end`. A complete 502 from the application has `error: null`. Leave the human log alone. In particular, never copy [what PHP wrote](../../crates/pitu/src/failures.rs) into an access line.

**For programs making requests**, add `proxy_status = true` under `[server]` in a separate change. Off by default, independently of the log. It tells strangers something about the application. For the two named reasons above send [Proxy-Status](https://www.rfc-editor.org/rfc/rfc9209) with `Pitu; error=connection_refused` or `Pitu; error=http_response_timeout`. Use only a fixed mapping from the reason. Leave out unmapped reasons, details, addresses, ports and paths. Never add it to an application's answer or try to change a head that left. Test the distinction with the same status from both sides ([#138](https://github.com/sokmo-io/pitu/issues/138)).

## The writer

**Off.** Choose the path when the engine starts a head. With the log off the request does no work for it. No clock read, allocation, guard, header lookup, counters, marks, formatting or handoff. A server started this way opens no access file and starts no access writer. Checking only at the writer would still charge every visitor.

**On.** Keep only bounded fields and numbers while the request is open. Take the product name before [forwarding](../../crates/pitu/src/forwarding.rs) changes the headers. Copy no header map. Of the user agent keep only that short name, never the buffer it came in. Fill in time and level before formatting. Try once to put the finished record in a queue for the whole server. Allow 1,024 records to absorb a burst. The queue cannot grow with the length of a disk failure. If the queue is busy or full, count one loss and go on. No waiting for a lock, a file or room in the queue.

One thread takes a record and writes JSON in one pass into a reusable buffer. It alone opens, rotates and closes the file. Sharing the [failure writer](../../crates/pitu/src/failures.rs) would let a stalled access log silence the message about the stall. Using its ledger would also turn many requests into one line.

### Rotation

Use a private folder owned by Pitu, mode 0700, and plain files of its own, mode 0600. Check ownership and permissions on the open folder and files. Open from that folder. Refuse links, extra hard links and a second writer. A site cannot choose the folder. The agent needs permission to read for all sites. Never give the shared file to a site.

**Proposed limit of 64 MiB of file contents**, half for the current file and half for `access.jsonl.1`. This gives the reader one file of grace. A daily rotation alone has no bound on a busy day.

1. Before a line would take the current file over 32 MiB, close it. If the older file exists, truncate it first. A reader holding it open then keeps no old contents on disk.
2. Rename the current file to `access.jsonl.1`. Create a new `access.jsonl`. Never copy a file. The reader finishes the renamed one and opens the new one.
3. At start and on each reopen check both names and sizes. If only the old one remains, create the current one. If a step fails or a file exceeds its limit, stop writing and report it. Never append past the limit. Touch no other name.

Rotation can retire lines the panel has yet to read. That is the price of the bound. A written line counts once even after it ages out.

### When writing stops

Keep counts for the process, across reloads. [Load](../../crates/pitu/src/load.rs) counts what is open now. [SiteMetrics](../../crates/pitu/src/metrics.rs) describes completed responses. Neither says whether a line reached the file. Do not derive traffic from the lines that survived.

| Event | What happens |
| --- | --- |
| The line and its line feed were accepted | Add one to `access_written_total`. A power cut can still lose it. |
| No room, no writer or a line that does not fit | Add one to `access_lost_total` for each such request. Never retry it. |
| A short write | Continue from the first unwritten byte. A zero write or an error loses that line once. On reopen truncate any unfinished tail to the last line feed before appending. Readers take only complete lines. |
| Open, write or rotation fails, including a full or read-only disk | Mark the writer down. Count and discard waiting lines and new arrivals. Close and try to open again even without traffic. Wait one second, then double the pause up to a minute. Count each failed operation in `access_errors_total`. |
| A disk call does not return | A timer outside the writer marks it down after five seconds without progress on an outstanding call. Count the stall once in `access_errors_total`. Drop and count as above. Keep just the write in progress undecided. Never start a second writer. When the call returns, settle that write and reopen. |

**An open file can still be on a full disk.** Set `access_log_up` to zero on failure or stall. Count each successful reopen in `access_reopens_total` and accept records again. Only the first complete write sets the gauge back to one and resets the pause. Leave the gauge out when logging is off and drained.

Have the timer tell the [failure log](../../crates/pitu/src/failures.rs) when writing stops. For example, “Access log stopped. The disk is full. Free space in /var/log/pitu.” Report losses at most once a minute, also when only the queue was full. Report the recovery and total lost even if the failure was short. Never report a log error through the access queue. Count losses even if standard error fails too. [write_now](../../crates/pitu/src/main.rs) ignores a failed write there. No visitor value becomes a label.

### Reload and stop

Read the switch with the first byte of each head. Keep it through a reload, including on an open stream. The next request on the same connection takes the new value. Take the site from the [revision](../../crates/pitu/src/live.rs) used by the [gateway](../../crates/pitu/src/server/gateway.rs). A refused reload changes neither. Turning the log off lets old requests and queued records finish. Then close the file. Turning it on again uses the same queue and at most one writer. Never wait for the disk to publish a revision.

[The server](../../crates/pitu/src/server.rs) stops taking connections and [the command](../../crates/pitu/src/main.rs) gives them 30 seconds. Finish the guards of those cut off too. Then close the queue. Give the access writer at most one more second, proposed to match the [failure writer](../../crates/pitu/src/failures.rs). Count unsent records as lost and report before finishing the failure log. Never join a thread stuck on disk. Report a write still in the system as unknown separately. It may have succeeded. A forced exit cannot promise an exact count.

## What a line costs

Measure before the change, then with the same new binary off and on. Use the [benchmark method](../benchmarks.md#test-bed) and its small in-memory answer. Run plain HTTP/1.1 with keep-alive as well as [S1 and S3](../benchmarks.md#scenarios). Keep the machine, engines, connections, traffic, disk and reader the same. Alternate the order. Include the writer's work and let the queue empty.

Publish the raw runs and the differences in [bench/results](../../bench/results/). Give instructions and processor time per request, allocations, resident memory, requests per second, p99 at fixed load, bytes written and losses. Compare off with before, and on with off. Divide the extra processor time at equal request counts by the lines written in a run without loss. Profile the off run for work that slipped through. Measure a stalled writer separately. Reject a comparison that gains speed by losing lines.

## Tests

- Follow [what done means for every slice](../plans/phase-1.md#what-done-means-for-every-slice). Check the default, both booleans, wrong types, wrong tables and unknown keys. Read the example and the failures with the reader of the panel.
- Table tests for quotes, backslashes, CR, LF, zero, bad UTF-8, repeated headers and lengths just below, at and above each bound. Include escaped separators, reset links, UUIDs, names of pages with numbers, queries, cookies and credentials. In the [shared checks](../../crates/pitu/tests/invariants/mod.rs), for any bytes, get one bounded JSON object and exactly one final line feed. With the same outcome and times, changing only a query, a cookie or a token of 16 or more characters must give the same line. Run it with generated inputs and in fuzzing.
- With a clock the test moves, check time and level before formatting, queue waits across retries, reused connections, an early answer and a wall clock going backwards. Check that turning the log off never calls the clock or formatter for it. Test accepted and refused reloads and both changes of the switch on a live connection.
- Over real sockets with [all four pairs](../../crates/pitu/tests/server/support.rs), check aliases, a forged and a trusted address, an unknown site, a redirect, a refusal, a file, PHP, a streamed answer, a cancelled call and a stop. Count a discarded fixed or chunked body once, also across a limit, with no negative size. Cut writes before the head, inside it and in the body, also over TLS. Reset one of two interleaved HTTP/2 streams. With the [client that supports it](../configuration.md#the-client-for-applications), end a WebSocket after a reload and count one line. With the other client check the ordinary answer.
- With a disk the test controls, hold a write, fill the queue and serve another request before releasing it. Try a read-only folder, partial writes and a restart between each step of rotation. Check the cap, warning, retry without traffic, recovery and bounded stop.
- **One run through rotation, a full disk and a reload.** Keep a copy of each complete line as it leaves, including lines later retired. Restore the disk and wait for the queue to empty. Give each request a distinct test user agent. Check for duplicate lines and compare the actual count with `access_written_total`. **Lines plus counted losses must equal requests that began with logging on.**

## Order of work

1. **First change.** Agree on the fields with a drawing of the page in Sokmo that shows them. Write the examples as tests. Build only the rules for the fields and the writer of one line into memory. No setting yet.
2. **To finish slice 11.** Prove the byte counts with both engines. Add the file writer with rotation and loss reports. Connect the two behind one switch and publish the comparison. No choice of formats or destinations.
3. **Later in #18.** The separate response header above. JSON for the [grouped failure log](../configuration.md#when-a-request-fails) too, with time, level, site or null, fixed reason and count. Add the request ID with [#37](https://github.com/sokmo-io/pitu/issues/37) to individual lines only. A count can stand for many requests.
4. Export the writer's numbers with [#19](https://github.com/sokmo-io/pitu/issues/19). Look again at the host beside the site and the TLS version from the [inventory](../features.md#operations-and-observability) with the panel. HTTP/3 follows [RFC 0006](0006-http3.md#the-interface-to-the-rest-of-pitu).
