# Contributing to Pitu

Start with [Sokmo's contributing guide](https://github.com/sokmo-io/.github/blob/main/CONTRIBUTING.md)
and [code of conduct](https://github.com/sokmo-io/.github/blob/main/CODE_OF_CONDUCT.md).
Use [private reporting](SECURITY.md) for security issues.

## Build and test

Use stable Rust with rustfmt and Clippy. The minimum supported Rust version
is 1.85. On Linux, the build also needs a C compiler and `make` for jemalloc.
The `--workspace` commands also build the experimental
[bench crate](bench/README.md), which needs CMake for Pingora. From the
repository root, run

```sh
cargo build --locked --workspace
cargo run --locked -p pitu -- --check examples/pitu.toml
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
```

A pull request runs these on Linux. On macOS they run once a day on `main` (`.github/workflows/macos.yml`), so run them
yourself before you send a change that behaves differently there.

With the toolchain and dependencies cached, set `CARGO_NET_OFFLINE=true`
to run these checks offline. The separate dependency policy job needs
cargo-deny and a current advisory database. It runs `cargo deny check` for
the shipped crates and `cargo deny --config bench/deny.toml check` for the
whole workspace. The fuzz targets and the HTTP/3 proof have their own
policies in `fuzz/deny.toml` and `http3-proof/deny.toml`.

One test gets certificates from [Pebble](https://github.com/letsencrypt/pebble), the
test server of Let's Encrypt. It needs Go, so `cargo test` skips it. Run it with
`crates/pitu/tests/acme/pebble.sh`.

In certificate tests, moving the clock changes when an order is due. A
pending challenge still makes Pitu wait in real time. For tests of the
renewal schedule, set `eager: true` on the test issuer so it checks each
name as soon as Pitu asks for the result.

To test sharing between files and unused connections, hold the application
replies until every request has arrived. For quiet connections, compare
resident memory after it settles for each wave. Freeing a buffer can leave
its pages in the process for the next wave.

The tests include a seeded generator for hostile requests and configurations.
For a longer search, install a nightly toolchain and cargo-fuzz, then run

```sh
mkdir -p fuzz/corpus/request
cargo +nightly fuzz run request fuzz/corpus/request fuzz/seeds/request -- -max_total_time=60
```

The other targets are `path`, `file`, `config`, `certificate`, `records` and `handshake`. The
last two are TLS clients that seal whatever they want with the right keys. All
of them use the checks in `crates/pitu/tests/invariants`. `answer`, `chunked` and
`exchange` test `pitu-http`, with the checks in
`crates/pitu-http/tests/client/invariants.rs`. `visitor` tests how it reads requests over
HTTP/1.1, with those in `crates/pitu-http/tests/visitor/invariants.rs`. `hpack` and
`frames` test its HTTP/2 parts, with `crates/pitu-http/tests/http2/invariants.rs`, and
`streams` tests a whole HTTP/2 connection, with `whole.rs` beside it.
`http3_request`, `http3_one_way` and `qpack` test its HTTP/3 parts, with
`crates/pitu-http/tests/http3/invariants.rs`.
When fuzzing finds a problem, add the input as a test case with the fix.

One test sends the same requests to nginx. It needs the program, so `cargo test`
skips it. Run it with
`PITU_NGINX=/usr/sbin/nginx cargo test -p pitu-http --test visitor -- --ignored nginx`.
Another one runs [h2spec](https://github.com/summerwind/h2spec) against the HTTP/2
connection of `pitu-http`, with
`PITU_H2SPEC=h2spec cargo test -p pitu-http --test http2 -- --ignored h2spec`.

CI also runs h2spec v2.6.0 against Pitu with both visitor engines. It checks all
146 tests against the [known differences](tests/conformance/h2spec.toml).
With Python 3.11 or later and OpenSSL, add `127.0.0.1 h2spec.test` to
`/etc/hosts`. After building Pitu, run
`python3 tests/conformance/h2spec.py target/debug/pitu /path/to/h2spec`.

For HTTP/1.1, CI runs the 261 tests of
[Http11Probe at 3aec4fa](https://github.com/http-arena/Http11Probe/tree/3aec4fa002941f09ef474753d9300f7717a5a8a5)
against both engines, with a list of the [known warnings](tests/conformance/http11probe.toml).
It needs .NET 10. After `dotnet publish src/Http11Probe.Cli -c Release -o probe` in the
folder of the suite, run
`python3 tests/conformance/http11probe.py target/debug/pitu /path/to/probe/Http11Probe.Cli.dll`.

To test the comparisons alone, run `python3 -m unittest discover -s tests/conformance`.

## Propose a change

For a bug, [open an issue](https://github.com/sokmo-io/pitu/issues) with a
reproducer. Keep pull requests focused and add a test for the behaviour you
change. If you change the schema, update the example, the
[configuration reference](docs/configuration.md) and the architecture notes.
The [roadmap](docs/roadmap.md) shows what is open.

Use a `toml` fence for a configuration example in the README, `docs/` or
`docs/guides/`. The tests read it as a complete file. Place
`<!-- pitu: with-site -->` on the line before the fence to supply a site,
`<!-- pitu: with-previous -->` to include the preceding TOML block on that page,
or `<!-- pitu: invalid -->` for a file that Pitu must refuse.

After changing a setting or the workspace version, generate the
[editor schema](docs/rfcs/0010-editor-schema.md) from the repository root.

```sh
PITU_SCHEMA=write cargo test --locked -p pitu-config --lib schema::release_schema
```

Check in `docs/schema/<version>/pitu.json`. Update the first line of
`examples/pitu.toml`, the getting started guide and the configuration
reference together. For a release, copy `docs/schema/` to `/schema/` on
`https://pitu.sokmo.io` and check that the address in the example serves
the same file. Keep every released version at its original address.

For a change to the configuration contract, release protocol or project
scope, discuss the problem in an issue first. Open a pull request adding
`docs/rfcs/NNNN-short-title.md` with the next available number. Follow
[RFC 0001](docs/rfcs/0001-pitu.md) and explain the trade-offs, failure cases
and how to verify the result. Link the issue so the decision is easy to find.
