# Working on Pitu

Pitu is a web server and reverse proxy for Laravel sites on Sokmo servers. It will face the internet, so correct and predictable comes before fast, and fast comes before many features.

## Layout

- `crates/pitu-config/`: the TOML schema, validation and errors with a location. The Sokmo agent uses it too.
- `crates/pitu/`: the server. `proxy.rs` decides about one request without any input or output. `server.rs` opens the addresses, accepts connections and stops. `server/gateway.rs` finds the site of a request and the way to answer it. `server/reply.rs` is the answer on its way to the visitor. `server/transfer.rs` knows how long an exchange may take and which side is late. `server/upload.rs` measures the body of a request on its way to the app. `server/application.rs` opens, lends and keeps the connections to an app through hyper. `acme.rs` gets certificates on its own thread, and only its `http.rs` talks to the issuer, through `pitu-http`. `cores.rs` runs one thread for each CPU core, or fewer when few open files are allowed. `files.rs` and `files/` find a file of the public folder ([RFC 0008](docs/rfcs/0008-public-files.md)), and the threads of `disk.rs` read it for visitors. One thread in `server/gzip/copies.rs` also reads public files to make [compressed copies](docs/rfcs/0012-compression.md#files). `uploads.rs` keeps large bodies for PHP on the disk ([RFC 0009](docs/rfcs/0009-php-fpm.md#uploads)), with threads of its own. `turns.rs` is the [queue](docs/rfcs/0009-php-fpm.md#the-queue) of a PHP pool.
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
- **Few ways through one part.** When a function has many branches, its decisions move into small functions with a name. A plain table of cases may be long.
- **Look first.** Use the part that is there, and name and place a new one like its neighbours.

**How code is changed**

- The steps and their order, from the issue to the merge, are in [How a change gets into main](https://github.com/sokmo-io/.github/blob/main/WORKFLOW.md).
- Every change belongs to an issue, and a pull request has one topic. A bug gets its issue before its repair.
- A repair comes with a test that fails without it.
- Before you add to a part that is already large, split it first, in a change of its own. Split by responsibility, never to get under a number.
- Moving code changes no behaviour. The old tests pass unchanged, and what people see or measure is compared before and after.
- Run every check of CI before a push and look at its exit code. A warning is a failure.
- An exception from a check says why, beside it, and is as narrow as it can be. A rule that is off for everything says why too.
- A second reader reviews the change before the merge. Each finding is checked in the code before it is repaired or refused.
- The documentation and the changelog change together with the code.

**What is tested**

- Tests check what the program does for the person or program that uses it, not how it is built inside.
- Input from outside is tested with wrong, very large and hostile values. It never causes a crash or a wait without end.
- A test does not depend on the clock, on the order of tests or on another service. One that fails now and then is a bug with its own issue.
- No test is removed, skipped or loosened to get a change through. When behaviour goes away, its test goes with it, and the pull request says so.

**What stays safe**

- No password, key, token, customer data, private project or real server address in code, tests, pictures, issues or logs. Examples use `example.com` and the addresses reserved for documentation.
- Every action checks on the server who may do it. Hiding a button is not a check.
- Input never becomes part of a command, a query, a path or a page without the safe way that the framework or the language offers.
- A change gives no program more rights than it needs. A weakness is reported privately, never in an issue.
- A step that can stop in the middle can run again without harm. What cannot be undone is asked first and says what will be lost.
- A new dependency needs a reason in the pull request, a licence that fits MIT, and care from its owners. A few lines of our own are often better.

**What people see**

- Every screen has the same look and uses the shared components. It works on a phone and a desktop, with the keyboard, in light and dark, and with long names and long lists.
- A message says what happened, then one thing to do.
- Text is plain, exact and true today. A number names its measure and can be checked.

**How CI stays fast**

- No test and no check is left out to save time. What is done twice is taken away.
- One build serves every job that needs the same program. A job whose setup takes longer than its work is joined with others.
- Measure the last runs before and after a change of CI: the wait, the machine minutes and the job that ends last. What is not faster is taken out again.
- A list of tests comes from the folder, so a new test runs by itself. A run counts only when every part says that it finished.
- Small changes that belong together share a pull request, because each one pays for a whole run.

### In this repository

- A file has at most 1,000 lines and a function 100, without the tests beside it. What was larger before stands in
  `crates/pitu/tests/size/large-parts.txt`, which only gets shorter: `PITU_SIZE=write cargo test -p pitu --test size`.
- A table of rules or of test cases may be long.
- A move in the path of a request is measured before and after, not only tested.

## Changes

- Follow the [release steps](docs/releasing.md) for each version of Pitu and `pitu-http`.
- Every change belongs to an issue. A change to the schema, the release protocol or the scope starts with an RFC.
- Update `docs/configuration.md`, `examples/pitu.toml` and `CHANGELOG.md` together with the code.
- Tick the item in `docs/roadmap.md`, and in the plan of its phase, when an issue is done.
