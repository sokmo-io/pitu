<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="design/banner/pitu-banner-dark.png">
    <img src="design/banner/pitu-banner-light.png" alt="Pitu, a web server and reverse proxy written in Rust, beside a configuration file with two sites" width="900">
  </picture>
</p>

# Pitu

[![CI](https://github.com/sokmo-io/pitu/actions/workflows/ci.yml/badge.svg)](https://github.com/sokmo-io/pitu/actions/workflows/ci.yml) [![MIT licence](https://img.shields.io/badge/licence-MIT-028779.svg)](LICENSE)

Pitu is a web server and reverse proxy written in Rust. It routes requests to local applications by hostname and manages TLS certificates automatically.

Pitu is developed for [Sokmo](https://github.com/sokmo-io/sokmo), a server panel for Laravel, and also runs on its own. The goal is a web server that switches a site to a new release, confirms that the release responds, and reports metrics for each site. These features are not implemented yet.

[Website](https://pitu.sokmo.io) · [Getting started](docs/getting-started.md) · [Configuration](docs/configuration.md) · [Documentation](docs/README.md) · [Roadmap](docs/roadmap.md) · [Changelog](CHANGELOG.md)

> [!WARNING]
> Pitu is experimental. Do not use it in production. The 0.0.1 release on crates.io is a placeholder.

## Features

- HTTP/1.1 and HTTP/2, with streaming requests and responses
- Automatic TLS certificates through ACME (HTTP-01), or certificates from disk
- [Files from the public folder](docs/guides/files.md), sent without the application
- [PHP sites](docs/guides/php.md) through PHP-FPM, with a queue when every process is busy
- [Gzip and zstd](docs/configuration.md#gzip-and-zstd) for public files, applications and PHP
- [WebSockets and event streams](docs/guides/websockets.md)
- [Paths](docs/configuration.md#path-rules) with an application and limits of their own, or blocked for every visitor
- Size limits and timeouts for each site, and limits for one visitor
- [Trusted proxies](docs/configuration.md#trusted-proxies) for each site, such as a CDN
- Configuration reloads that keep connections open, with [a preview of what changes](docs/configuration.md#previewing-a-reload)
- [A check of the server](docs/configuration.md#checking-the-server) before the first start covers ports, applications, PHP-FPM, folders and DNS for automatic certificates
- Connection retries while an application restarts, for up to 10 seconds by default

## Limitations

- HTTP/3, access logs and metrics are not supported yet.
- PHP-FPM is a first step, for applications with one `index.php` such as Laravel and Symfony.
- Applications must run on the same server. They accept HTTP/1.1 on `127.0.0.1`, or are PHP sites with a PHP-FPM socket.

See [Status and targets](docs/status.md) for details.

## Quick start

Pitu runs on Linux and macOS and requires Rust 1.85 or later. Linux builds also require a C compiler and `make`.

Start an application on port 8001, for example with Python:

```sh
mkdir public
echo 'Hello from the application' > public/index.html
python3 -m http.server 8001 --bind 127.0.0.1 --directory public
```

Build and start Pitu in another terminal:

```sh
git clone https://github.com/sokmo-io/pitu.git
cd pitu
cargo run --locked -p pitu -- --serve examples/pitu.toml --listen 127.0.0.1:8080
```

Send a request from a third terminal. `examples/pitu.toml` routes `example.com` to port 8001:

```sh
curl -H 'Host: example.com' http://127.0.0.1:8080/
```

The response is `Hello from the application`.

## Configuration

This configuration enables HTTPS for `example.com` and redirects `www.example.com` to it:

```toml
[server]
http = ["[::]:80"]
https = ["[::]:443"]

[acme]
email = "admin@example.com"
storage = "/var/lib/pitu/acme"

[[sites]]
host = "example.com"
redirect_from = ["www.example.com"]
port = 8001
```

Run `target/debug/pitu --check pitu.toml` to validate a file without starting the server. The [configuration reference](docs/configuration.md) describes every setting.

## Performance

Pitu and nginx 1.30 were compared on 29 December 2026 as HTTPS proxies for the same small test application, not PHP. Each had one processor of a small server with Ubuntu 26.04. Each cell shows Pitu / nginx, the middle of the rounds.

| Test | Requests per second | p99 latency (ms) | Memory (MiB) |
| --- | ---: | ---: | ---: |
| HTTP/1.1, 1 KB, 16 connections | 15,638 / 13,175 | 1.7 / 1.9 | 8 / 14 |
| HTTP/1.1, 1 KB, 1,000 connections | 11,778 / 9,352 | 106 / 75 | 26 / 30 |
| HTTP/2, 1 KB, 1,000 connections | 9,279 / 8,265 | 143 / 86 | 37 / 41 |
| HTTP/2, 100 KB, 1,000 connections | 2,791 / 2,477 | 401 / 164 | 85 / 32 |

Pitu answered more requests in every round of these four cases. On a second server with Ubuntu 24.04, two of eight cases were not clear. With 1,000 connections nginx has the lower p99 latency in three of four cases, and it needs less memory for large HTTP/2 responses. At a steady 1,000 requests a second there is no clear difference in latency. For uploads of 100 KB, an nginx that keeps them in memory [answered 7% to 26% more requests](docs/research/engine-prototypes.md#uploads-against-three-settings-of-nginx) than Pitu on 26 December 2026. The machines were shared and access logs were off. The memory was read at the end of each speed run of 6 seconds. The full results also have the highest value of longer runs. See the [method and all results](docs/research/engine-prototypes.md#four-servers-in-one-run).

## HTTP libraries

Pitu uses its own library, `pitu-http`, for connections to applications and [hyper](https://hyper.rs) for incoming connections. `pitu-http` can also handle incoming connections, but this is disabled by default until it has been reviewed externally. [RFC 0003](docs/rfcs/0003-pitu-http.md) describes the design.

Pitu's own crates contain no `unsafe` code. The parsers are fuzzed in CI.

## Contributing

Read the [contributing guide](CONTRIBUTING.md) before opening a pull request. [Architecture](docs/architecture.md) describes how Pitu works. Open an [issue](https://github.com/sokmo-io/pitu/issues) before starting a major change.

## Security

[Report a vulnerability privately](https://github.com/sokmo-io/pitu/security/advisories/new). See the [security policy](SECURITY.md).

## Licence

Pitu is released under the [MIT licence](LICENSE).
