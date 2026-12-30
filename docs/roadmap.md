# Roadmap

Sokmo will let you choose between Caddy, nginx and Pitu. It recommends Pitu only when it meets every [target](status.md#targets). The phases have no dates. Each one ends when its checks pass.

| Phase | Goal | Status |
| --- | --- | --- |
| [0. Research](#phase-0-research) | Prove the idea | Done |
| [1. Parity](#phase-1-parity) | Do what Sokmo needs from Caddy | In progress |
| [2. Sokmo integration](#phase-2-sokmo-integration) | Run behind the panel, with a way back | Planned |
| [3. Beyond Caddy](#phase-3-beyond-caddy) | Aim to pass nginx in speed, with numbers and controls for each site | Speed work has started |
| [4. Stable](#phase-4-stable) | A full choice beside Caddy and nginx | Planned |

This page gives the order. The issues hold the details and their current state, grouped by [milestone](https://github.com/sokmo-io/pitu/milestones?state=all).

## Phase 0: Research

- [x] [Survey](research/existing-servers.md) of twelve servers and the [feature inventory](features.md)
- [x] Prototypes on two engines, and the [choice of hyper](rfcs/0002-engine.md)
- [x] The first Linux benchmark ([#8](https://github.com/sokmo-io/pitu/issues/8))

## Phase 1: Parity

The [phase 1 plan](plans/phase-1.md) describes each slice.

- [x] Configuration, routing and request checks
  - [x] [Help in the editor](configuration.md#help-in-the-editor) for `pitu.toml` ([#225](https://github.com/sokmo-io/pitu/issues/225))
  - [x] [Say what kind of value an option takes](configuration.md#checking-a-file) ([#263](https://github.com/sokmo-io/pitu/issues/263))
  - [x] [Suggest the spelling or table for an unknown key](configuration.md#checking-a-file) ([#308](https://github.com/sokmo-io/pitu/issues/308))
- [x] HTTP/1.1 server with a streaming proxy and reload
  - [x] Help at the first start and when checking a file ([#200](https://github.com/sokmo-io/pitu/issues/200))
  - [x] [Check the server before the first start](configuration.md#checking-the-server) ([#215](https://github.com/sokmo-io/pitu/issues/215))
  - [x] [Preview a reload](configuration.md#previewing-a-reload) with `pitu plan` ([#137](https://github.com/sokmo-io/pitu/issues/137))
  - [x] [Show the plan as JSON for the panel](configuration.md#the-plan-as-json) ([#137](https://github.com/sokmo-io/pitu/issues/137))
  - [x] [Check expected routes](configuration.md#checking-expected-routes) before a reload ([#137](https://github.com/sokmo-io/pitu/issues/137))
  - [x] Test idle processor time and certificate renewals after a reload ([#216](https://github.com/sokmo-io/pitu/issues/216))
- [x] [Settings of a site](rfcs/0004-site-settings.md)
- [x] Limits ([#11](https://github.com/sokmo-io/pitu/issues/11))
- [x] One runtime for each CPU core ([#50](https://github.com/sokmo-io/pitu/issues/50))
- [x] TLS and HTTP/2 ([#12](https://github.com/sokmo-io/pitu/issues/12))
- [x] Automatic certificates over port 80 ([#13](https://github.com/sokmo-io/pitu/issues/13))
- [ ] Automatic certificates over port 443 ([#14](https://github.com/sokmo-io/pitu/issues/14))
- [ ] Release switches over [the control socket](rfcs/0015-control-socket.md) (draft, [#15](https://github.com/sokmo-io/pitu/issues/15))
- [x] Trusted proxies ([#16](https://github.com/sokmo-io/pitu/issues/16))
- [ ] Path routing and WebSockets ([#17](https://github.com/sokmo-io/pitu/issues/17))
  - [x] [A port, limits or a block for a path](configuration.md#path-rules). A test with a real Reverb server is left
- [ ] Access logs and metrics ([#18](https://github.com/sokmo-io/pitu/issues/18), [#19](https://github.com/sokmo-io/pitu/issues/19))
- [x] [Address rules and exact public paths](configuration.md#access-rules) ([#20](https://github.com/sokmo-io/pitu/issues/20), step 1)
- [x] Sensitive paths and rate limits ([#20](https://github.com/sokmo-io/pitu/issues/20), [#21](https://github.com/sokmo-io/pitu/issues/21))
  - [x] [Leave room for other rate limits](architecture.md#rate-limits) ([#291](https://github.com/sokmo-io/pitu/issues/291))
- [ ] Staging sign-in ([#20](https://github.com/sokmo-io/pitu/issues/20))
- [ ] Response rules ([#22](https://github.com/sokmo-io/pitu/issues/22))
  - [x] [Gzip and zstd](configuration.md#gzip-and-zstd) with a shared limit and cache validators
  - [x] [Reuse compressed public files](rfcs/0012-compression.md#files)
- [ ] Maintenance mode ([#23](https://github.com/sokmo-io/pitu/issues/23))
  - [x] [Serve a maintenance page](configuration.md#maintenance-mode) while the application is stopped
- [ ] Files from the public directory ([design](rfcs/0008-public-files.md), [#32](https://github.com/sokmo-io/pitu/issues/32))
  - [x] [Serve precompressed public files](configuration.md#precompressed-files)
  - [x] Keep the port and public folder together on reload ([#227](https://github.com/sokmo-io/pitu/issues/227))
- [ ] PHP sites through PHP-FPM, built in ([design](rfcs/0009-php-fpm.md), [#39](https://github.com/sokmo-io/pitu/issues/39)). Sites, large uploads and a queue in order [work](guides/php.md). [What nginx and Apache reach](research/engine-prototypes.md#php-behind-nginx-and-apache) is measured
- [ ] Every parity check on a test server ([#25](https://github.com/sokmo-io/pitu/issues/25))

## Phase 2: Sokmo integration

- [ ] A package and a hardened service ([#28](https://github.com/sokmo-io/pitu/issues/28))
  - [x] [Build and install a local Debian package](guides/debian.md) with the service
- [ ] The agent writes the configuration ([#29](https://github.com/sokmo-io/pitu/issues/29))
- [ ] Moving a server from Caddy to Pitu and back ([#30](https://github.com/sokmo-io/pitu/issues/30))
- [ ] Wildcard hosts, DNS-01 and uploaded certificates ([#31](https://github.com/sokmo-io/pitu/issues/31))
- [ ] HTTP/3 ([#24](https://github.com/sokmo-io/pitu/issues/24), [design](rfcs/0006-http3.md)). It moved here on 26 December 2026: most Laravel sites need PHP-FPM, and every browser that speaks HTTP/3 also speaks HTTP/2
- [ ] Active health checks and a status page ([#33](https://github.com/sokmo-io/pitu/issues/33))
- [ ] Custom redirects ([#34](https://github.com/sokmo-io/pitu/issues/34))
- [ ] Load balancers, Unix sockets and limits per site ([#35](https://github.com/sokmo-io/pitu/issues/35), [draft](rfcs/0014-connections.md))
- [ ] Protected dashboards and a server behind its CDN ([#36](https://github.com/sokmo-io/pitu/issues/36))
- [ ] Request IDs ([#37](https://github.com/sokmo-io/pitu/issues/37))
- [ ] Tell the agent when errors rise after a switch ([#52](https://github.com/sokmo-io/pitu/issues/52))
- [x] A website for Pitu ([#53](https://github.com/sokmo-io/pitu/issues/53))

## Phase 3: Beyond Caddy

- [ ] Faster than nginx at proxying ([#9](https://github.com/sokmo-io/pitu/issues/9)). [On 24 December 2026](research/engine-prototypes.md#the-second-deciding-run) Pitu answered more requests per second, also with 1,000 connections over HTTP/2. With 1,000 connections, the slowest answers of nginx were faster, and it needed less memory for large answers over HTTP/2. A quiet HTTP/1.1 connection [needs less memory](research/engine-prototypes.md#quiet-connections-give-their-memory-back) than in nginx
- [x] `pitu-http`, an engine of our own that takes over from hyper [one part at a time](rfcs/0003-pitu-http.md). First part: the client that talks to the application ([#71](https://github.com/sokmo-io/pitu/issues/71)). [Measured](rfcs/0003-pitu-http.md#result-for-part-1): less memory in all 18 cases, and clearly more requests in 10 of 14 at full load. It is the default, and hyper stays for two releases as a way back
- [ ] `pitu-http` for visitors over HTTP/1.1 ([#100](https://github.com/sokmo-io/pitu/issues/100)). It works with [a setting](configuration.md#the-engine-for-visitors) and passes every test of the server. [Measured](rfcs/0003-pitu-http.md#result-for-part-2): no limit missed, 40% less memory with 1,000 busy connections, about the same speed. A review from outside comes before it can be the default
- [ ] `pitu-http` for visitors over HTTP/2 ([#101](https://github.com/sokmo-io/pitu/issues/101)). It works with the same setting and passes every test of the server. Without WebSockets over HTTP/2, which hyper does not have in Pitu either. A review from outside comes before it can be the default
- [ ] Apache in the benchmarks, and a Benchmarks page on the website ([#68](https://github.com/sokmo-io/pitu/issues/68)). The [common run](research/engine-prototypes.md#four-servers-in-one-run) of nginx, Pitu, Apache and Caddy and the [page](https://pitu.sokmo.io/benchmarks/) are done. Files, PHP and more than one processor are not measured yet
- [x] Memory goes back to the system after a load ([#70](https://github.com/sokmo-io/pitu/issues/70))
- [x] Fuzz targets for TLS handshakes and records ([#73](https://github.com/sokmo-io/pitu/issues/73))
- [ ] What nginx cannot do, or charges for ([#27](https://github.com/sokmo-io/pitu/issues/27))
- [ ] Cached public responses, cleared by tag ([#51](https://github.com/sokmo-io/pitu/issues/51))
- [ ] Numbers and controls for each site ([#38](https://github.com/sokmo-io/pitu/issues/38))
- [ ] Retries and buffering ([#40](https://github.com/sokmo-io/pitu/issues/40))
- [ ] A second certificate issuer ([#41](https://github.com/sokmo-io/pitu/issues/41))
- [ ] Memory limits under any load ([#42](https://github.com/sokmo-io/pitu/issues/42))
- [ ] The reload benchmark with open WebSockets ([#43](https://github.com/sokmo-io/pitu/issues/43))
- [ ] Trying a new release with real requests ([#77](https://github.com/sokmo-io/pitu/issues/77))
- [ ] Tests from the security fixes of nginx ([#76](https://github.com/sokmo-io/pitu/issues/76))
- [ ] An outside review ([#44](https://github.com/sokmo-io/pitu/issues/44))

## Phase 4: Stable

- [ ] Pitu 1.0, recommended by Sokmo beside Caddy and nginx ([#45](https://github.com/sokmo-io/pitu/issues/45))
- [ ] Several applications behind one site ([#78](https://github.com/sokmo-io/pitu/issues/78))
- [ ] Sign-in before a staging site or a dashboard, still to be decided ([#79](https://github.com/sokmo-io/pitu/issues/79))
- [ ] Options that can come later ([#46](https://github.com/sokmo-io/pitu/issues/46))

## Suggest something

[Open an issue](https://github.com/sokmo-io/pitu/issues/new/choose) and describe the problem you have. A feature is easier to judge when we know what you need it for.
