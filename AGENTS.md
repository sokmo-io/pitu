# Working on Pitu

Pitu is a web server and reverse proxy for Laravel sites on Sokmo servers. It will face the internet, so correct and predictable comes before fast, and fast comes before many features.

## Layout

- `crates/pitu-config/`: the TOML schema, validation and errors with a location. The Sokmo agent uses it too.
- `crates/pitu/`: the server. `proxy.rs` decides about one request without any input or output. `server.rs` serves with hyper. `acme.rs` gets certificates on its own thread, and only its `http.rs` uses hyper there. `cores.rs` runs one thread for each CPU core. `files.rs` and `files/` find a file of the public folder ([RFC 0008](docs/rfcs/0008-public-files.md)), and only the threads of `disk.rs` touch the disk for it. `uploads.rs` keeps large bodies for PHP on the disk ([RFC 0009](docs/rfcs/0009-php-fpm.md#uploads)), with threads of its own. `turns.rs` is the [queue](docs/rfcs/0009-php-fpm.md#the-queue) of a PHP pool.
- `crates/pitu-http/`: the HTTP/1.1 client for the application ([RFC 0003](docs/rfcs/0003-pitu-http.md)). It is the default. For two releases, `application_client = "hyper"` goes back to hyper, so both have to pass every test. `src/request.rs` and `src/visitor/` read and answer visitors over HTTP/1.1 ([RFC 0007](docs/rfcs/0007-http1-for-visitors.md)). Pitu uses them with `visitor_engine = "pitu-http"`, through `crates/pitu/src/server/visitor.rs`, and hyper is the default. `src/http2/` ([RFC 0005](docs/rfcs/0005-http2-for-visitors.md)) has the whole connection of a visitor over HTTP/2, which Pitu uses with the same setting through `crates/pitu/src/server/visitor/http2.rs`. `src/http3/` ([RFC 0006](docs/rfcs/0006-http3.md)) has header compression and frames, and Pitu does not use them yet. HTTP/2 and HTTP/3 share `src/fields/`, so no type of either belongs there.
- `crates/pitu/tests/server/`: the server on real sockets. Four programs run these tests, one for each pair of `application_client` and `visitor_engine`. `support.rs` picks the pair by the name of the program.
- `crates/pitu/tests/invariants/`: rules that must hold for any input. Property tests and fuzz targets share them.
- `fuzz/`: fuzz targets, in their own workspace.
- `bench/`: unpublished prototypes and the benchmark runner. Not the server.
- `http3-proof/`: a proof for RFC 0006, in its own workspace. Not the server.
- `docs/`: start at `docs/README.md`.

## Commands

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo +1.85 check --locked --workspace --all-targets
cargo run --locked -p pitu -- --check examples/pitu.toml
crates/pitu/tests/acme/pebble.sh   # certificates from a real test issuer, needs Go
```

`--workspace` includes `bench`, which needs CMake. Use `-p pitu -p pitu-config` for the server alone.

## Rules

- No `unsafe`. No input from outside may cause a panic, an unbounded allocation or an unbounded wait.
- Decide in pure functions such as `proxy::decide`, and keep the engine out of them.
- A new decision about untrusted input needs a table test with hostile cases and an invariant.
- When a request can be read in two ways, refuse it. Do not repair it.
- A setting exists only when it works. Unknown keys stay errors.
- A new dependency needs a reason in the pull request. It must pass `cargo deny`.
- Do not state a speed or memory figure without a published run in `bench/results/`. Call it a target until then.
- Do not claim that another server lacks a feature without a source and a date.
- Comments explain why, not what.

## Code practice

The same in every Sokmo repository. SOLID, DRY, KISS and clean code, as far as they make the next change easier and no further.

**How code is written**

- **One responsibility.** A file, a component, a module and a function each have one reason to change. No god files and no god components.
- **One place for a rule.** One function decides, and everything else asks it. Code that only looks alike may stay apart.
- **Dependencies go one way.** What decides knows nothing of what shows it or sends it.
- **Wrong states cannot be written.** Types and enums instead of texts, positions in a list or several flags.
- **Derive, do not copy.** What follows from other state is calculated, and what one answer needs twice is read once.
- **An error is never a good answer.** What cannot be read is unknown. One failure does not stop unrelated work.
- **No layer without a need.** No wrapper, option or abstraction for a later day.
- **Look first.** Use the part that is there, and name and place a new one like its neighbours.

**How code is changed**

- Every change belongs to an issue, and a pull request has one topic. A bug gets its issue before its repair.
- A repair comes with a test that fails without it.
- Before you add to a part that is already large, split it first, in a change of its own. Split by responsibility, never to get under a number.
- Moving code changes no behaviour. The old tests pass unchanged, and what people see or measure is compared before and after.
- Run every check of CI before a push and look at its exit code. A warning is a failure.
- A second reader reviews the change before the merge. Each finding is checked in the code before it is repaired or refused.
- The documentation and the changelog change together with the code.

### In this repository

- A table of rules or of test cases may be long.
- A move in the path of a request is measured before and after, not only tested.

## Changes

- Every change belongs to an issue. A change to the schema, the release protocol or the scope starts with an RFC.
- Update `docs/configuration.md`, `examples/pitu.toml` and `CHANGELOG.md` together with the code.
- Tick the item in `docs/roadmap.md`, and in the plan of its phase, when an issue is done.
