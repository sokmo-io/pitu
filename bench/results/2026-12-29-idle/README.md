# Cleaning up unused connections on one core

Local measurement for [#141](https://github.com/sokmo-io/pitu/issues/141) on 29 December 2026. Pitu 0.0.2, macOS 27.3 on arm64, Rust 1.100.1 (20ddd0171), dependencies from the workspace lockfile.

Each line gives the median time for one check of the default application client over 31 fresh pools. The [test](../../../crates/pitu/src/server/exchange.rs) uses quiet in-memory streams, one per occupied port. It times the check and any closes, excluding configuration loading and pool setup. The first case keeps 20 connections as the site count grows. The others start with one connection per site and keep all or half. At 20 sites the first two cases coincide.

The baseline uses the main branch of that day with the cleanup body extracted for the test. It builds a set of owners on each check and searches every queue for each close. The repair uses the current revision’s index and keeps the oldest connection of each queue in a heap while trimming. Visitor p99 remains open for a run with real servers.

```sh
CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_OPT_LEVEL=2 CARGO_PROFILE_TEST_DEBUG=0 \
  cargo test --offline --locked -j 2 -p pitu --lib tidy_unused -- --include-ignored --nocapture --test-threads=1
```

## Before

```text
20 sites, 20 to 20 connections: 2.291µs
20 sites, 20 to 10 connections: 4.625µs
400 sites, 20 to 20 connections: 24µs
400 sites, 400 to 400 connections: 39.667µs
400 sites, 400 to 200 connections: 493.5µs
2000 sites, 20 to 20 connections: 148.25µs
2000 sites, 2000 to 2000 connections: 269.375µs
2000 sites, 2000 to 1000 connections: 10.215042ms
```

## After

```text
20 sites, 20 to 20 connections: 750ns
20 sites, 20 to 10 connections: 1.791µs
400 sites, 20 to 20 connections: 750ns
400 sites, 400 to 400 connections: 14.292µs
400 sites, 400 to 200 connections: 32.417µs
2000 sites, 20 to 20 connections: 708ns
2000 sites, 2000 to 2000 connections: 83.25µs
2000 sites, 2000 to 1000 connections: 192.375µs
```
