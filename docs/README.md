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
| [RFC 0004](rfcs/0004-site-settings.md) · plan | The settings of a site |
| [Existing servers](research/existing-servers.md) | What twelve other servers do, with sources |
| [Engine prototypes](research/engine-prototypes.md) | The evidence behind RFC 0002 |

RFC 0003, about the path that data takes through Pitu, is being written. It depends on the measurements in [#9](https://github.com/sokmo-io/pitu/issues/9).

## Work on it

Start with the [contributing guide](../CONTRIBUTING.md). Coding agents also read [AGENTS.md](../AGENTS.md). Report vulnerabilities [privately](../SECURITY.md).
