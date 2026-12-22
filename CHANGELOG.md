# Changelog

This project follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## Unreleased

### Added

- A Rust 2024 workspace with the `pitu` library and binary and the `pitu-config` crate.
- A typed TOML schema shared with the Sokmo agent and a `pitu --check` command to validate files.
- Host and alias routing, redirects from other names with `redirect_from`, and loopback upstream selection.
- Configuration errors with the line and column to fix, and the other site when a name is used twice.
- Library code that replaces the configuration in one step and keeps the old one when a reload fails.
- Request checks that refuse malformed or conflicting hosts, body lengths with more than one reading, unsupported transfer codings and tunnels.
- Forwarding headers set from the connection. Values sent by the client are removed in every spelling.
- An experimental HTTP/1.1 server and streaming proxy, started with `pitu --serve <config>`. It reloads on `SIGHUP`, finishes open requests on `SIGTERM` and is not for production.
- Limits for each site: body size, time to connect, time to answer and time without a byte. A request body must arrive at 500 bytes per second or more.
- A `[server]` table with the addresses, the total number of connections, the time and size of headers and the time a connection may stay unused.
- Requests wait up to `restart_wait_seconds` while an application restarts, at most 1,000 for each site. A request that may have reached the application is never sent again.
- An `id` for each site that stays the same when its domain changes.
- Pitu raises its limit on open files at startup, and refuses a `max_connections` that does not fit.
- One single-threaded runtime for each CPU core. Each new connection goes to the core with the fewest, and every limit still holds for the whole server.
- Property tests and fuzz targets for requests and configurations, run in CI.
- Per-site request, status and byte counters and a latency histogram.
- Experimental data path prototypes on hyper and Pingora in the unpublished `bench` crate, with shared integration tests and a [local benchmark runner](bench/README.md).
- nginx, TLS handshakes, 1,000 connections and 20 sites in the benchmark runner, and [scripts](bench/README.md#two-machines) to run it on two Linux machines. The first [Linux results](docs/research/engine-prototypes.md#linux-results) put hyper ahead of Pingora and Caddy but behind nginx, and show a memory problem with busy HTTP/2 connections.

### Changed

- Fewer memory allocations for the headers of each request.
- Release builds optimize the whole program as one unit.

### Docs

- How [cores share the work](docs/architecture.md#cores), and why Pitu does not use `SO_REUSEPORT`.
- A [documentation index](docs/README.md), a [getting started guide](docs/getting-started.md), a [configuration reference](docs/configuration.md) and a [roadmap](docs/roadmap.md) with an issue for each piece of work.
- The README says what works today and how to try it.
- Rules for coding agents in [AGENTS.md](AGENTS.md).
- The comparison with nginx matches its releases up to 1.31.11.
- A [plan for phase 1](docs/plans/phase-1.md) in 17 slices.
- [RFC 0004](docs/rfcs/0004-site-settings.md) defines the settings for limits, trusted proxies, paths, access rules, rate limits, responses and maintenance.
- [RFC 0002](docs/rfcs/0002-engine.md) chooses hyper with rustls as the engine, with a [comparison of the two prototypes](docs/research/engine-prototypes.md) as evidence, including a preliminary benchmark on one Mac.
- A [survey of existing servers](docs/research/existing-servers.md) and a [feature inventory](docs/features.md) for Pitu.

## [0.0.1](https://crates.io/crates/pitu/0.0.1)

### Added

- A placeholder crate to reserve the `pitu` name on crates.io.
