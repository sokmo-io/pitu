# RFC 0016 — Certificate alerts

**Draft**, 30 December 2026 · [Issue 222](https://github.com/sokmo-io/pitu/issues/222)

The shop's DNS record points to the wrong server. The old certificate still works. Tell the owner while there is time to fix the record and let them try again straight away. Both proposals should work without the Sokmo panel.

## Today

[RFC 0001](0001-pitu.md) calls for warning in time even for a six-day certificate. [RFC 0004](0004-site-settings.md#order-of-work) lists the [automatic certificate settings](../../crates/pitu-config/src/acme.rs). The email address belongs to the account with the issuer.

The [certificate thread](../../crates/pitu/src/acme.rs) works on up to four sites at once. [schedule.rs](../../crates/pitu/src/acme/schedule.rs) uses the issuer's window but brings a late date forward to leave a sixth of the lifetime. Without a window it aims for a third left or a little more. The usual pause after failure doubles from ten minutes to six hours, plus up to a quarter.

The [HTTPS guide](../guides/https.md#renewal) gives this example of what [Job::settle and message](../../crates/pitu/src/acme/order.rs) send to the [log](../../crates/pitu/src/main.rs).

```text
Site shop: the certificate was not renewed (3 failures in a row): shop.example.com: 203.0.113.7: Connection refused. It expires in 46 hours. Next attempt in 44 minutes. Please check this site.
```

[Rounds::write_status](../../crates/pitu/src/acme.rs) replaces [status.json](../configuration.md#automatic-certificates) when the rows change. [pitu certs](../../crates/pitu/src/certificates/report.rs) reads the files and the saved state. Neither tells an absent owner.

## When to tell the owner

Use the result of [Status::of](../../crates/pitu/src/acme/status.rs) each round, even if writing the file fails. Time alone can change it. The log's last sentence checks only [needs_help](../../crates/pitu/src/acme/schedule.rs) for the current certificate. Status also sees missing names and [earlier certificates](../../crates/pitu/src/tls.rs) still serving a name.

| What makes the site `failing` today | When |
| --- | --- |
| The current certificate has expired | Even without a failed attempt |
| Three failures in a row | Even while getting the first certificate |
| A failure with a certificate in use | A wanted name has none, or any certificate in use has less than a quarter of its lifetime left, capped at 21 days |

Remember one thing per site. Are we waiting for it to recover?

- If no, the first `failing` starts the wait and makes one message. Ten failures in a row still make one, even if the reason changes.
- If yes, only `valid` ends the wait and makes one recovery message. All wanted names have a certificate and the error has cleared.
- Otherwise say nothing. In particular, [an order for only some names](../../crates/pitu/src/acme/order.rs) can clear the count and leave an error. Neither `retrying` nor `waiting` means the repair worked.

## One address

```toml
[acme]
notify = "https://alerts.example.com/certificates"
```

Leave `notify` out to send nothing. One receiver for all automatic sites can find the owner by site id. Use a separate domain so the same DNS mistake need not silence it.

- Check the file without DNS. Allow one absolute HTTPS address up to 2,048 bytes with a dotted DNS name and an optional path on port 443. Refuse plain HTTP, user names or passwords, fragments, queries, IP literals, local names such as `localhost`, `*.localhost` and `*.local`, and ambiguous spellings.
- Resolve afresh on each attempt. Require public addresses throughout, even for a private issuer. Apply the [public address check](../../crates/pitu/src/acme/http.rs) to every answer, including mapped IPv4. Refuse a mixed answer. Connect to the checked address directly and verify the original name with the system authorities. Never use `directory_ca` or follow a redirect. A name can change where it leads.
- POST only these fields as `application/json`, at most 512 bytes. Give the change a random 128-bit id. `at` is when Pitu saw the change. `expires_at` is the earliest end in the status row or `null` without a certificate. Both times count seconds since 1970.

```json
{"version":1,"event_id":"783ae89b5aa8406d92d2c513a727f034","site":"shop","state":"failing","at":1797931800,"expires_at":1798097400}
```

Build the message from that list. The [site id](../../crates/pitu-config/src/lib.rs) defaults to the host in lower case. Leave out the list of names, raw errors, paths, certificates, keys and all account data. An issuer can put anything in an error. Never print the address or the answer, even in diagnostics or a plan.

HTTPS proves the receiver's identity to Pitu. Version 1 gives the receiver no proof of who sent the message. Use it to ask a person to check the site, never to authorize a retry. This avoids giving both ends another secret to keep and replace.

## If nobody answers

Give the sender its own thread. Neither a visitor nor a certificate ever waits for it. The certificate thread puts initial states and changes in health in a queue of 64 without waiting. If full, keep the latest state per affected site and try again next round. A brief change can be lost during overload. Warn at most once an hour.

Only the sender reads or writes `alerts.json` in `storage`. Save the sites awaiting recovery and up to 64 pending messages together before sending. Use the same [private file and atomic replacement](../../crates/pitu/src/acme/store.rs) as for status. Stop taking work while full. On a bad file or failed write, warn and suspend delivery until the file can be read or saved.

Load that file before comparing states on restart. Keep history across reloads for the same site id, sorted wanted names, issuer directory and receiver in that folder. Store fingerprints of the addresses. Check against the running configuration before each send. Discard obsolete work without announcing recovery or forwarding old messages to a new receiver. On first use report an existing `failing` site once.

Send one at a time, in order for each site. Let other sites go first during a retry pause. Allow two seconds to connect and five in all including DNS, TLS and response headers. Limit headers to 16 KiB and close without reading the body. Any 2xx ends delivery. On failure or any other status try again after ten seconds and once more a minute later. Then drop the message and warn. Keep the remembered state so another failure cannot start three more attempts.

Save each attempt number and next time before sending. Resume pending work with the same id and remaining allowance after a restart. A lost answer can mean two copies reached the receiver. Have it remember the id and act once. A crash before saving or during the last attempt can lose a message. Never wait for delivery on shutdown.

## Try the shop again

```sh
sudo -u pitu pitu retry-cert /etc/pitu/pitu.toml shop
```

[SIGHUP](../guides/reload.md) carries no site id and [reloads the whole file](../../crates/pitu/src/main.rs). After a [successful reload](../../crates/pitu/src/live.rs), [Rounds::reloaded](../../crates/pitu/src/acme.rs) can shorten each site's pause if its last attempt was at least 15 minutes ago. A file naming the shop would still need a wake-up and could survive a stop.

Choose a command with a reply. The [control socket](0015-control-socket.md) is still a draft. Have the command read `storage` from the file and contact the running certificate thread at `storage/run/retry.sock`, even without `notify`. Use a private Unix stream socket owned by the service user, directory mode 0700 and socket mode 0600. Refuse links, wrong owners and a live socket. If binding fails, warn and carry on renewing.

Read one site id and a newline, at most 246 bytes, with one caller at a time and one second for the exchange. Handle it asynchronously alongside orders. Check the id against the running sites. Refuse unknown sites, supplied files and sites outside `retrying` or `failing`. Return `busy` for a job already running. Never start a second order or let the command edit [saved state](../../crates/pitu/src/acme/store.rs).

For that site alone set [next_try](../../crates/pitu/src/acme/order.rs) as on reload, skipping the 15-minute check. Run the next round immediately. Keep the failure count, open order, minimum renewal age, latest `wait_until` including refused names, and the [shared hold and four places](../../crates/pitu/src/acme.rs).

[client.rs](../../crates/pitu/src/acme/client.rs) takes `Retry-After` on 429 and 503. [http.rs](../../crates/pitu/src/acme/http.rs) caps it at a day. Keep that rule. A repair here says nothing about when the issuer can take another order.

Answer `queued` or `waiting` with the earliest allowed time. Both mean accepted, with exit code zero. A refusal or no answer exits unsuccessfully. Check `pitu certs` for the result. Leave ordinary reloads alone.

## Sokmo and the cost

Keep [status.json version 1](../../crates/pitu/src/acme/status.rs) unchanged. Let the agent read it after a restart or a missed message, match the site and names, and show the error, end and next attempt. Missing or unreadable status means unknown. Use one route to alert the owner. Leave `notify` unset if the panel does that. Offer the same command after an authorized repair, without giving site users access to keys.

The command costs one listener and one small caller buffer with automatic certificates. It needs no extra thread or polling. Alerts add one sender thread, at most one DNS helper thread, one record per site and the two queues. Allow 32 KiB for pending JSON besides bookkeeping, TLS and thread stacks. Sleep until work arrives or a retry is due. No extra periodic wake-up or work on a visitor's path.

Leave out email, reminders, multiple receivers, a public retry route and alerts for supplied files. [certificates.rs](../../crates/pitu/src/certificates.rs) already warns in the last third of their life and Pitu cannot renew them.

## Steps and tests

One pull request per step. Use a clock the test moves and the [test issuer](../../crates/pitu/tests/acme/main.rs).

1. Test the decision as a table at each boundary, including expiry without a job, a missing name and a partial order. For every sequence, failure and recovery must alternate, starting with failure.
2. Save the decision and pending messages. Fail ten times across reload and restart, recover twice and fail again. Expect one failure, one recovery and one new failure. Interrupt each save, lose an answer, change the receiver and fill the disk.
3. Test the address and JSON with hostile tables and [invariants](../../crates/pitu/tests/invariants/mod.rs). Refuse HTTP, passwords and private addresses. Change DNS to a local address between attempts. No connection may go there. Put distinctive values in test keys, account fields and errors. Check the exact fields and bytes sent and the diagnostics.
4. Add delivery, then expose the setting with its documentation. Stall DNS, TLS and headers, refuse a connection, redirect, return 400 and 503 and fill both queues. Hold the receiver still while a visitor gets an answer and another site renews. Check deadlines, attempts, memory bounds and shutdown.
5. Add the command. Test permissions, long and unknown ids, a busy site and two sites failing together. Retry one inside 15 minutes. Check the other schedule and [issuer waits across a restart](../../crates/pitu/tests/acme/retry.rs).
6. Break the shop's DNS in the test issuer, receive the alert, repair DNS and run the command. Verify a new certificate on a fresh handshake, one recovery and the agent's row, without reading the log. Put those steps in the guide.

## Decisions for the owner

1. When does Pitu tell the owner? Proposal: when a site becomes `failing`, not at the first failure, because the usual second try often works.
2. May a message come without a signature? Proposal: yes, as long as it only asks a person to look.
3. Does `retry-cert` get a socket of its own? Proposal: no, if the [control socket](0015-control-socket.md) is accepted first. Two sockets with the same owner and rules would be one too many. This part then becomes one more request on that socket.
