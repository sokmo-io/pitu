# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Added

- A Rust 2024 workspace with the `pitu` library and binary and the `pitu-config` crate.
- A typed TOML schema shared with the Sokmo agent and a `pitu --check` command to validate files.
- Host and alias routing, optional `www` redirects and loopback upstream selection.
- Per-site request, status and byte counters and a latency histogram.
- Experimental data path prototypes on hyper and Pingora in the unpublished `bench` crate, with shared integration tests and a [local benchmark runner](bench/README.md).

### Docs

- [RFC 0002](docs/rfcs/0002-engine.md) chooses hyper with rustls as the engine, with a [comparison of the two prototypes](docs/research/engine-prototypes.md) as evidence, including a preliminary benchmark on one Mac.
- A [survey of existing servers](docs/research/existing-servers.md) and a [feature inventory](docs/features.md) for Pitu.

## [0.0.1](https://crates.io/crates/pitu/0.0.1)

### Added

- A placeholder crate to reserve the `pitu` name on crates.io.
