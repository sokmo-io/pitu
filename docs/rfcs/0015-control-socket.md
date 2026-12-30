# RFC 0015 — The control socket

**Draft**, 30 December 2026 · [Issue 15](https://github.com/sokmo-io/pitu/issues/15) · Slice 8 of the [phase 1 plan](../plans/phase-1.md#slices)

The shop moves from port 8001 to 8101. The agent loses the answer. Can it ask again? Can it stop 8001? A download that began before the switch may still need it.

**Remember the answer with the release. Count separately what still needs the old one.** A person with a shell gets the same answers as the agent.

Nothing of this is built. [release.rs](../../crates/pitu/src/release.rs) sketches the [sequence](../architecture.md#switching-releases). This draft answers the [open questions about releases](0001-pitu.md#open-questions). The limits below are proposals.

## Who can ask

Leave control off by default. With `control = true` under `[server]`, open a Unix stream socket before accepting visitors. Changing this setting needs a restart. Without Sokmo, keep using the [file and SIGHUP](../guides/reload.md), or enable control for a deploy script.

The [service file](../guides/server.md#4-add-the-service) runs as `pitu`. Keep `StateDirectory=pitu` at 0700. Add `RuntimeDirectory=pitu-control` and `RuntimeDirectoryMode=0700`. Bind `/run/pitu-control/control.sock` as `pitu`, mode 0600. Run the script as `pitu`.

For a separate agent, put just Pitu and the agent in a control group. Have Pitu set that group on the directory and socket, with modes 0710 and 0660 respectively. The agent can connect but cannot replace the socket or enter `/var/lib/pitu`. Keep site accounts out. Every caller can deploy every enabled site.

Check owners, types and modes without following links. Take a nonblocking exclusive lock on `/var/lib/pitu/control.lock` (0600). Never unlink the lock file. Hold it until exit. A second Pitu with control enabled fails before touching the socket or release records.

Under the lock, remove a leftover socket only if the owner and rights match and a connection is refused within one second. Fail startup on a live listener, timeout, other file or doubt. Bind privately before granting group access. On stop remove only the name still pointing to our socket. A test connection alone leaves a race between two starts.

Keep [RFC 0013's metrics socket](0013-metrics.md#the-socket) separate. That way a slow `GET /metrics` uses no place meant for a deploy. One socket would need another permission check to grant access to counts alone. Neither socket has a TCP fallback or a route on a public listener.

## One question

Send one UTF-8 JSON object and a newline. Read one the same way. Pitu closes. Pipe the first line below to `nc -U /run/pitu-control/control.sock` or write it to a Rust `UnixStream`.

```json
{"v":1,"op":"switch","site":"shop","id":"6-12","expect":"6-8","port":8101,"folder":"42"}
```

```json
{"v":1,"id":"6-12","result":"switched","release":"6-9","active":"6-9","port":8101,"folder":"42","retiring":"6-8","requests":2,"streams":1,"drained":false}
```

Allow 8 KiB each way including the newline, one second to read, one to write and 15 seconds overall. Limit nesting to two levels and open callers to eight. Close excess connections. Process only the first line. A short answer or timeout leaves the result unknown. Losing the reader never cancels an admitted switch.

Return `{"v":1,"error":"version"}` for another version, `field` for an unknown or repeated key, `operation` for an unknown operation and `invalid` for missing, malformed or oversized input. Change nothing. Close if an error cannot be sent. HTTP would add a second set of rules for finding the end of one question.

- `{"v":1,"op":"release","site":"shop"}` gives the active target, release, next id, any switch in progress and the drain. Ask first to get `expect` and `id`. Poll after a switch.
- Later, [issue 223](https://github.com/sokmo-io/pitu/issues/223) adds `pitu status` and `pitu reload`. Send `{"v":1,"op":"status"}` for version, uptime, connections, file status and last reload. Add `site` for the release, health and certificate dates. Keep [status.json](../../crates/pitu/src/acme/status.rs) in [ACME storage](../../crates/pitu/src/acme/store.rs) for certificate news even when Pitu is stopped.
- `{"v":1,"op":"reload"}` reads the startup path. Answer for that attempt with `applied`, `applied_with_warnings` or `refused`, the first reason and a count of any others. Give file, line and column when known. Exit unsuccessfully on refusal or no complete answer. A signal alone cannot tell the sender which load succeeded.

## What moves

Require control, an explicit [site id](../../crates/pitu-config/src/lib.rs) and a `[sites.switch]` table. For HTTP list the allowed loopback `ports`, including the starting port. For files give a fixed `root` such as `/srv/shop/releases`. The [agent](../architecture.md#security-model) or operator checks port ownership before deploying. A successful connection proves too little.

| Site | What the caller gives |
| --- | --- |
| HTTP application | A listed `port`. With files, omitting `folder` keeps the same open folder. |
| HTTP application with files | A `folder` alone keeps the current application. Give both to move both together. Never stop an unchanged application. |
| PHP-FPM | A `folder` only. Keep the configured pool and queue. Change the real `DOCUMENT_ROOT` and `SCRIPT_FILENAME` ending in `/index.php` together, as in [server/php.rs](../../crates/pitu/src/server/php.rs). |

Require a change. For `folder` accept one name of 1 to 64 ASCII letters, digits, hyphens or underscores. Open `root/name/public` without links. Use immutable release directories, including the starting `public`. Check the folder, program and socket as in [files/folder.rs](../../crates/pitu/src/files/folder.rs). Refuse any fallback. Keep shared `storage` outside the switch. Following a moving `current` link at startup could select untested files.

Paths that inherit the site port follow it. An explicit [path port](../../crates/pitu-config/src/rules.rs) stays put, including for paths below it. [Files still come first](../../crates/pitu/src/server/gateway.rs). Reserve switch ports exclusively. Check listeners, every site's ports, path overrides and draining releases. Otherwise stopping 8001 could take down a second application.

## The file and the running site

**The file wins when its target changes.** Without the table, ignore saved switches. With it, remember the file's starting target beside the active one. Compare the parsed port, public path and PHP socket. Editing the warm list changes no target. Recheck the saved target against the allowed ports and root. This settles [RFC 0004's port question](0004-site-settings.md#open-questions).

| File at the next successful reload or start | Result after switching 8001 to 8101 |
| --- | --- |
| Still 8001, even with new limits or a renewed certificate | Keep 8101 and its folder. Show both configured and serving values. |
| Edited to 8201, or the starting folder changed | Take the whole target from the file. Forget the override and advance the release. Returning the file to 8001 later gives 8001. |
| The owner wants exactly the original 8001 | Remove the table and reload. Retire the saved record. Re-enabling starts a fresh sequence. |

Apply the same rule on restart, after recovering any interrupted switch. Check the effective target, even if the original folder in TOML has since gone. Refuse an unusable managed target on reload and keep the last revision. At startup fail with the site and reason. Ordinary sites keep [Folders::use_ports](../../crates/pitu/src/files/folder.rs), which can pair a previous port with its previous folder.

Never save a refused edit. When a reload moves a managed site, drain the old release too. Refuse another move or reassignment there until it ends. Before disabling control, reload without the switch tables to retire the records. A file-only site needs no record or socket.

Serialize switches and both kinds of reload with [Live::reload](../../crates/pitu/src/live.rs). Give another writer `busy`. Keep one pending SIGHUP and read the file when its turn comes. Use [reload_attempt](../../crates/pitu/src/main.rs) for either reload. A switch uses the last accepted file. A subsequent reload sees the saved switch.

[server.rs](../../crates/pitu/src/server.rs) starts [Live::watch_config](../../crates/pitu/src/live/changes.rs). It checks once a minute and warns about edits without applying them. A switch leaves the watcher's copy of the file hash alone. `Current` means the file matched at the last check, even while 8101 serves.

Keep [pitu --check](../../crates/pitu/src/check.rs) checking the file and local resources and [pitu plan](../../crates/pitu/src/plan.rs) comparing files or answering route questions. Label switchable targets as file values. Neither needs the socket. Rewriting TOML on every deploy would race the person editing it and require write access to the configuration.

## One switch

Keep both releases alive. Allow ten seconds for all checks together, two seconds and 1 MiB of body per GET. Require a complete 200. Never follow a redirect.

1. Record the attempt as below. Build the candidate without publishing it. Retire idle connections to the old application on every core. Keep serving it and allow fresh connections while checking.
2. Ask the candidate directly for `health` (default `/up`) with the site's primary Host. Use FastCGI for PHP. Then fetch the site's `warm` list in order through the candidate routes, at most four safe pages. Use fixed, unambiguous local paths from the table, no query, credentials or other host. Reject a path to another application. Any failure before publication gives `rejected` with the failed step and restores ordinary pooling.
3. Put the new router and open folders in one [Live::publish](../../crates/pitu/src/live.rs). Keep the latest certificates under the publication lock. Release that lock before waiting. New requests, even on old connections, take the new release.
4. GET the health path again through the live [public routing decision](../../crates/pitu/src/proxy.rs) and [gateway](../../crates/pitu/src/server/gateway.rs) with the public host and scheme. Require the candidate application to answer. A file, redirect or another route fails. Exempt only the internal health call from authentication and rate limits. No header grants this. This tests routing inside Pitu. A second direct probe would miss a wrong route.
5. On failure publish the old pair again with the latest certificates. Save `rolled_back` with the reason and drain the candidate. On success save `switched` and drain the old release. Answer after saving. Going back later takes another checked switch with a new id.

## When the answer is lost

Use two counters per site. In `6-12`, 6 identifies this appearance of the site and 12 the operation. In `6-8`, 8 counts changes of release. Allocate a fresh appearance on addition. Use unsigned 64-bit numbers and refuse overflow. [Certificate replacement](../../crates/pitu/src/live.rs) and unrelated reloads change neither. Comparing just the port fails when 8001 returns.

Save the question before sending it. Retry it unchanged. Pitu looks up the id before comparing `expect`.

| Question | Answer without switching |
| --- | --- |
| Same id and fields, even after another deploy | Recorded `result` and `release`, with `active` and drain counts read afresh. While deciding, `pending`. |
| Same id with different fields | `id_conflict` |
| Wrong appearance, out of order or wrong `expect` | `conflict` with the active release, target and next id |

After the switch above, `6-13` expecting `6-8` fails. Pitu answers with `6-9` active. Repeating `6-12` still gives `switched`. Only `6-13` expecting `6-9` can move the shop next.

Keep up to 64 results per site. On a new switch the caller may give `through`, the last consecutive id whose answer it has saved. Forget those answers when saving the attempt. Refuse a switch that would exceed the limit. A forgotten id returns `expired` and never runs again. Keeping only the last result would lose an unanswered deploy.

## What survives a stop

Keep one record per managed site in `/var/lib/pitu/releases.json`, with a file version and next appearance number. Store the file target, active port and real folder, pool identity, release, last id, retained questions and results and any pending question. For managed sites this replaces the [single TOML proposal](../features.md#operations-and-observability). Pitu takes responsibility for saving the active release.

Install an empty versioned file once when enabling switches. Refuse missing, malformed, unsafe or unknown state at startup. Cap the file at 16 MiB. Reserve room for either outcome before starting. For a reload that changes records, save all changes together after validation and before publication. A restart applies the file rule again.

Write twice. First save the pending question with the old target before probing. Then replace it with the result and the chosen target together. Saving only at the end could repeat a switch that visitors already saw.

Each time create a new 0600 file beside the old one, write in full, sync the file, rename over the old one and sync the directory, as in [acme/store.rs](../../crates/pitu/src/acme/store.rs). Ignore temporary files on recovery. Finish recovery before taking traffic.

| Where Pitu stops | What the next start finds, with the same TOML |
| --- | --- |
| Before saving the attempt, or during the temporary write or file sync | Old release and no new id. Retrying can start it. No probe or switch ran. |
| During either rename or before its directory sync | Either complete record can survive. For the first write that means absent attempt or pending. For the second it means pending or final. Follow the surviving record. |
| After syncing the pending question, during checks, after publishing, or during verification | Pending still names the old release as active. Restore it, consume the id and save `interrupted` before serving. Some visitors may have reached the candidate. |
| After going back, or during the final temporary write or file sync | Same recovery from pending. Never repeat a check on recovery. |
| After the final directory sync, even before the answer arrives | The saved target and answer stand. Success keeps 8101. Rejection or rollback keeps 8001. A retry only reads. |

Give the trial a fresh release number. Keep it on success. If trial `6-9` rolls back or is interrupted, 8001 returns as `6-10`. Its earlier requests still count against it. A rejection before publication leaves the number alone.

On a write error before rename keep the last durable choice. Undo any trial and record `interrupted` if pending. After rename a failed directory sync leaves the choice uncertain. While unresolved return `unknown`, keep both releases and block changes until recovery. As for [shutdown during reload](../../crates/pitu/src/main.rs), never let a stuck disk worker hold up shutdown or extend a caller's deadline.

## When the old application can stop

Count a request at lookup, before any wait. Close admission to the old release at publication. A worker holding a stale [View](../../crates/pitu/src/live.rs) must retry lookup before taking a place. Carry the place through uploads, [Reply](../../crates/pitu/src/server/reply.rs), work [kept for PHP](../../crates/pitu/src/server/php.rs) and tunnels. Retire idle entries in both [application](../../crates/pitu/src/server/application.rs) and [exchange](../../crates/pitu/src/server/exchange.rs) pools and refuse late returns.

Keep the [restart wait](../../crates/pitu/src/server/transfer.rs) and [staggered retries](../../crates/pitu/src/limits.rs) for unsent requests on their original application. [Gateway::program](../../crates/pitu/src/server/php.rs) can choose newer settings after a failed attempt. Pin the program too for managed requests. Never replay a write across a switch.

Count only work that still needs the retiring target. Leave unchanged path applications alone. Move an event answer (`text/event-stream`) or accepted WebSocket from `requests` to `streams` without a gap. A reload or renewal that leaves the release alone starts no drain.

- Give ordinary requests 30 seconds before reporting `still_busy`. Let them finish under their own limits. This is a reporting deadline. Only [server shutdown](../../crates/pitu/src/main.rs) has a separate hard stop.
- Spread stream closes evenly over 60 seconds from the saved decision, in order of admission. Give late upgrades the remaining time. End event streams between events. On HTTP/2 end only the affected stream.
- [Tunnel::run](../../crates/pitu/src/server/tunnel.rs) copies bytes blindly. Track frame lengths and fragments both ways before enabling switches. Finish the message, send Close 1001 between messages, masked towards the application and unmasked towards the visitor. Allow five seconds for the handshake. Report stalled messages or handshakes as `still_busy` and keep counting them. Never cut a message to meet the timer. Closing all at once brings all the reconnects at once.

Answer without waiting for the drain. Refuse a second switch on this site until it ends. Poll until the retiring release has zero in both counts and `drained:true`. A timeout never authorizes a stop. Save `retiring` with the result. Recompute counts for that release on each retry, zero after restart. [PHP work after the answer](../guides/php.md) is invisible to Pitu.

Only the caller stops a process or removes a folder. The agent and any script that can change routes must agree on one deploy lock. Hold it across the final read and stop. Check that the active release still matches the result and that no route shares the resource.

## Outside the first version

Leave general status and reload replies to issue 223 and metrics to RFC 0013. No remote administration, process control, switching path ports or changing PHP pools.

Add passive health separately for issue 15. After three consecutive connection failures or timeouts for one release, serve 503 for its application. Count once after the restart wait, never for a visitor error. Try one health GET every five seconds until a complete 200. Ignore late results from older releases. Sending every visitor to try a down application would fill the waiting places.

## Steps

Each step can merge alone. Keep the setting out of the schema until it works.

1. Test the message and release decisions with hostile tables and [invariants](../../crates/pitu/tests/invariants/mod.rs). Deliver two deploys out of order. Reuse a port and an id.
2. Add the store. Cut power at every row above, lose the answer, restart and retry. Test full disks, manual edits, removal and return.
3. Add the private listener. Test rights, stale names, simultaneous starts, slow callers and public isolation.
4. Count old requests. Test restart waits, queued PHP and slow uploads with [all four engine pairs](../../crates/pitu/tests/server/support.rs).
5. Add stream closing. Test fragmented messages, a thousand reconnects and unrelated reloads.
6. Add candidate checks, then publication and rollback. Race SIGHUP and renewal. Test a failed warm page, a file hiding `/up` and a restart after success. Enable control and document setup.
7. Add passive health and recovery. Then add status and reload one at a time.

**Nothing measurable for a site without switches** is a target. Give it no extra counter, timer, allocation or lock per request. [Measure](../benchmarks.md#test-bed) before and after each request path change, with control off and with a neighbour switching. Compare throughput, tail latency, CPU and resident memory against repeated runs of the unchanged build. Publish the spread and raw runs in [bench/results](../../bench/results/). For S5 at 500 requests per second require zero losses, resets or wrong releases.

## Decisions for the owner

1. Keep control and metrics on separate sockets?
2. Let an edit of the file target replace a saved switch on opted-in sites?
3. Save a pending attempt first and go back on an interrupted check?
4. Spread closes over a minute and keep reporting unfinished messages as busy?
