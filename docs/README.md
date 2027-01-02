# Pitu documentation

Pitu is in early development. Pages marked **plan** describe what it will do. Everything else describes what it does today.

## Get started

| Page | What it covers |
| --- | --- |
| [Getting started](getting-started.md) | Build Pitu, serve a site on your own machine and reload it |
| [Run Pitu on a server](guides/server.md) | Install it as a service on a server for tests, with HTTPS |
| [Install the Debian package](guides/debian.md) | Build, install, upgrade and remove Pitu on Ubuntu |

## Guides

| Page | What it covers |
| --- | --- |
| [Sites and domains](guides/sites.md) | Add a site, use more than one domain, and move a site to a new one |
| [HTTPS certificates](guides/https.md) | Get certificates by themselves, use your own, and what to do when one does not come |
| [Files from the public folder](guides/files.md) | Let Pitu send styles, pictures and uploads, and what a deploy has to do |
| [PHP sites](guides/php.md) | Let Pitu talk to PHP-FPM, and what an upload that breaks off looks like |
| [Reload the settings](guides/reload.md) | Check, reload and undo a change while connections stay open |
| [Uploads and time limits](guides/limits.md) | Allow larger uploads, give a slow page more time, and size the server |
| [Behind Cloudflare or another proxy](guides/proxies.md) | Let the application see the visitor and not the proxy, and let nobody forge that |
| [Laravel behind Pitu](guides/laravel.md) | One line, so that Laravel knows the visitor and the scheme |
| [WebSockets and live streams](guides/websockets.md) | What works without a setting, and how long a quiet connection stays open |
| [When a site does not answer](guides/troubleshooting.md) | From the status in the browser to the reason and the repair |

## Reference

| Page | What it covers |
| --- | --- |
| [Configuration](configuration.md) | Every setting that works today, the command line, the statuses and the messages of the log |

## Project

| Page | What it covers |
| --- | --- |
| [Status and targets](status.md) | What works today, what Pitu must do before Sokmo recommends it, and a comparison with other servers |
| [Roadmap](roadmap.md) | The phases, what is done, and the issue for each piece of work |
| [Phase 1 plan](plans/phase-1.md) | The work before Pitu can do Caddy's job on a Sokmo server, slice by slice |
| [Feature inventory](features.md) · plan | Every planned feature with its priority and phase, from certificates and routing to Laravel maintenance pages and Reverb |
| [Benchmarks](benchmarks.md) | How Pitu is measured beside nginx, Caddy, Apache and Traefik, on which machines, and the targets it has to meet |
| [Release Pitu](releasing.md) | The steps of a release, from the version to the notes |
| [Changelog](../CHANGELOG.md) | What changed |

## Design

| Page | What it covers |
| --- | --- |
| [Architecture](architecture.md) | How a request, a reload and a release switch work |
| [RFC 0001: Why Pitu](rfcs/0001-pitu.md) | Why Sokmo needs a web server that knows which release answers, what it will not do, and the alternatives |
| [RFC 0002: The engine](rfcs/0002-engine.md) | Why Pitu was built on hyper with rustls and not on Pingora: dependencies, control over releases, and speed |
| [RFC 0003: Our own engine](rfcs/0003-pitu-http.md) | How an engine of our own takes over, one part at a time |
| [RFC 0004: Site settings](rfcs/0004-site-settings.md) · plan | How limits, trusted proxies, path rules and access rules fit in one file, and which rule wins |
| [RFC 0005: HTTP/2](rfcs/0005-http2-for-visitors.md) · draft | HTTP/2 for visitors in our own engine: memory, fairness and limits |
| [RFC 0006: HTTP/3](rfcs/0006-http3.md) · draft | HTTP/3: the library for QUIC, our own layer above it, and the limits |
| [RFC 0007: HTTP/1.1](rfcs/0007-http1-for-visitors.md) · draft | HTTP/1.1 for visitors: what a request may look like, and where the engine ends and Pitu begins |
| [RFC 0008: Public files](rfcs/0008-public-files.md) | How Pitu finds a file, what it never sends, and how the disk is kept away from requests |
| [RFC 0009: PHP-FPM](rfcs/0009-php-fpm.md) | Why each request gets its own connection, what PHP gets, and what is never sent twice |
| [RFC 0010: Help in the editor](rfcs/0010-editor-schema.md) · draft | How the editor gets the keys of `pitu.toml` for each release |
| [RFC 0011: Access logs](rfcs/0011-access-logs.md) · draft | One line for each request: what it says, what stays private, and what happens when the disk is full |
| [RFC 0012: Compressing answers](rfcs/0012-compression.md) · draft | Which answers leave as gzip or zstd, what changes in their headers, and how much memory that may take |
| [RFC 0013: Metrics](rfcs/0013-metrics.md) · draft | What Pitu hands to the connection, how answers end and what the agent can read over a private Unix socket |
| [RFC 0014: Connections](rfcs/0014-connections.md) · draft | Who may name a visitor, how to reach an application on a Unix socket and what to count for one site |
| [RFC 0015: The control socket](rfcs/0015-control-socket.md) · draft | How to switch a release, recover a lost answer and know when the old application can stop |
| [RFC 0016: Certificate alerts](rfcs/0016-certificate-alerts.md) · draft | When to tell the owner and how to try one site again after a repair |
| [Existing servers](research/existing-servers.md) | What nginx, Caddy, Apache, Traefik, HAProxy and seven others do when a site changes its release, with sources |
| [Engine prototypes](research/engine-prototypes.md) | Two prototypes on hyper and Pingora compared: speed, memory, dependencies and what each leaves to Pitu |
| [Idle connections](research/idle-close.md) | What happens when an application closes as the next request arrives |
| [HTTP semantics in Pitu](research/rfc9110.md) | How Pitu serves files and forwards requests, with tests and known differences from RFC 9110 |
| [HTTP/1.1 in Pitu](research/rfc9112.md) | Which tests cover the server and gateway rules in RFC 9112 |
| [HTTP/2 in Pitu](research/rfc9113.md) | Each server rule of RFC 9113 with the tests that cover it, and where Pitu is stricter than the standard |
| [HTTP/2 priorities in Pitu](research/rfc9218.md) | Which tests cover the server and gateway rules in RFC 9218 |

## Work on it

Start with the [contributing guide](../CONTRIBUTING.md). Coding agents also read [AGENTS.md](../AGENTS.md). Report vulnerabilities [privately](../SECURITY.md).
