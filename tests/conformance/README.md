# HTTP conformance

The Conformance job runs each suite against Pitu with both visitor engines,
and in parallel against [pitu-http alone](../../crates/pitu-http/examples/conformance/main.rs).
Each server chooses a free loopback port. The example reads HTTP/1.1 or
starts HTTP/2 with the client preface, without TLS or an upgrade.
It needs no site, certificate, hosts file entry or upstream process.

Use Python 3.11 or later. With h2spec v2.6.0 and the .NET 10 build of
Http11Probe at `3aec4fa002941f09ef474753d9300f7717a5a8a5` in the
[CI locations](../../.github/workflows/ci.yml), run from the repository root

```sh
cargo build --locked -p pitu-http --example conformance
h2spec="$(find "$RUNNER_TEMP/h2spec" -type f -name h2spec)"
python3 tests/conformance/h2spec.py --bare target/debug/examples/conformance "$h2spec"
python3 tests/conformance/http11probe.py --bare target/debug/examples/conformance "$RUNNER_TEMP/probe/Http11Probe.Cli.dll"
```

[Contributing](../../CONTRIBUTING.md) describes the Pitu runs. To check the
runners and example without sockets, run

```sh
python3 -m unittest discover -s tests/conformance
cargo test --locked -p pitu-http --example conformance
```

## Reading the results

The runners check all 146 h2spec cases and all 261 probe results, including
unscored ones. A new difference, a missing case or a known difference that
now passes fails the run.

* The seven [HTTP/2 differences](h2spec.toml) belong to the stream handling
  in pitu-http. Both runs of that engine use the same entries.
* [HTTP/1.1 groups](http11probe.toml) marked `bare` cover the same reader
  behaviour and example replies.
* [http11probe-bare.toml](http11probe-bare.toml) has what only the example does not do:
  it does not read the name in Host, and it gives pitu-http no date. In Pitu
  the program around the engine does both.
* Check each unexpected result against the request and reply before you add it,
  with the ID, verdict and reason. Follow [the private reporting
  instructions](../../SECURITY.md) for anything that could harm users.

The example echoes headers at `/echo`, cookies at `/cookie` and POST bodies
elsewhere. Some probe checks need a web application with more behaviour.

* `COMP-405-ALLOW` and `COMP-NO-CL-IN-204` need 405 and 204 replies.
  TRACE gets 501 and OPTIONS gets 200 with Allow.
* `COMP-304-CONTENT-LENGTH`, `CAP-ETAG-*`, `CAP-LAST-MODIFIED-304`,
  `CAP-INM-*` and `CAP-IMS-FUTURE` need validators or conditional replies.
  The example sends no validators and never returns 304 or 412.
* `MAL-RANGE-OVERLAPPING` and `CAP-IF-RANGE-MISMATCH` need range support.
  `WS-UPGRADE-INVALID-VER` needs a WebSocket handshake. The example
  returns the whole response and never upgrades.

## Compare HTTP/2 replies (#101)

Run from the root with Python 3.11 or later and the same OpenSSL command as
h2spec. No hosts file change is needed. It takes about 12 seconds for all
three servers after building, and runs outside CI. The lists were made on
Ubuntu 26.04 with nginx 1.30.9.

```sh
CARGO_INCREMENTAL=0 cargo build --offline --locked -j 2 -p pitu
python3 tests/conformance/h2compare.py target/debug/pitu
python3 tests/conformance/h2compare.py target/debug/pitu --nginx "$(command -v nginx)"
```

Each [case](h2cases.py) gets a fresh loopback TLS connection with ALPN `h2`.
Both Pitu engines and the optional nginx proxy share one application. The
reader allows three seconds per exchange and checks for a close for 80 ms
after the last stream. It compares status, framing and representation fields,
trailers, body length and SHA-256, PING replies, stream endings and GOAWAY.
Chunk sizes, stream order, dates, server names, site policy headers, settings
and window updates do not count.

Hyper is the reference. For each unexpected pair, check the case against the
code and the RFC before adding a `[[difference]]` to
[h2compare-pitu-http.toml](h2compare-pitu-http.toml) or
[h2compare-nginx.toml](h2compare-nginx.toml). Use the engine, case name,
printed `hyper` and `result` lines, and explain `what` and `why` as in the first
file. Leave possible bugs failing. Repeat the same command with nginx.
Missing cases, changed answers in a listed pair and entries that now agree
also fail.

For a trace of the bare example, use cleartext prior knowledge. Its application
has different replies and no graceful stop, so this prints results without
comparing them and leaves out the goodbye case.

```sh
CARGO_INCREMENTAL=0 cargo build --offline --locked -j 2 -p pitu-http --example conformance
python3 tests/conformance/h2compare.py --bare target/debug/examples/conformance
```
