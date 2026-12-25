# Pitu documentation

Pitu is in early development. Pages marked **plan** describe what it will do. Everything else describes what it does today.

## Use it

| Page | What it covers |
| --- | --- |
| [Getting started](getting-started.md) | Build Pitu, serve a site on your own machine and reload it |
| [Configuration](configuration.md) | Every setting that works today, the errors, and the command line |

## Follow it

| Page | What it covers |
| --- | --- |
| [Status and targets](status.md) | What works today, what Pitu must do before Sokmo recommends it, and a comparison with other servers |
| [Roadmap](roadmap.md) | The phases, what is done, and the issue for each piece of work |
| [Phase 1 plan](plans/phase-1.md) | The work before Pitu can do Caddy's job on a Sokmo server, slice by slice |
| [Feature inventory](features.md) · plan | Every feature with its priority and phase |
| [Benchmarks](benchmarks.md) | What is measured, how, and the targets |
| [Changelog](../CHANGELOG.md) | What changed |

## Understand it

| Page | What it covers |
| --- | --- |
| [Architecture](architecture.md) | How a request, a reload and a release switch work |
| [RFC 0001](rfcs/0001-pitu.md) | Why Pitu exists, and the alternatives |
| [RFC 0002](rfcs/0002-engine.md) | Why it is built on hyper |
| [RFC 0003](rfcs/0003-pitu-http.md) | How an engine of our own takes over, one part at a time |
| [RFC 0004](rfcs/0004-site-settings.md) · plan | The settings of a site |
| [RFC 0005](rfcs/0005-http2-for-visitors.md) · draft | HTTP/2 for visitors in our own engine: memory, fairness and limits |
| [RFC 0006](rfcs/0006-http3.md) · draft | HTTP/3: the library for QUIC, our own layer above it, and the limits |
| [RFC 0007](rfcs/0007-http1-for-visitors.md) · draft | HTTP/1.1 for visitors: what a request may look like, and where the engine ends and Pitu begins |
| [Existing servers](research/existing-servers.md) | What twelve other servers do, with sources |
| [Engine prototypes](research/engine-prototypes.md) | The evidence behind RFC 0002 |

## Work on it

Start with the [contributing guide](../CONTRIBUTING.md). Coding agents also read [AGENTS.md](../AGENTS.md). Report vulnerabilities [privately](../SECURITY.md).
