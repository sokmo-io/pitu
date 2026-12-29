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

Pitu and nginx 1.30 were compared on 24 December 2026 as HTTPS proxies for the same application, each on one virtual CPU. Each cell shows Pitu / nginx.

| Test | Requests per second | p99 latency (ms) | Memory (MiB) |
| --- | ---: | ---: | ---: |
| HTTP/1.1, 1 KB, 16 connections | 23,647 / 22,052 | 1.1 / 1.1 | 4 / 12 |
| HTTP/1.1, 1 KB, 1,000 connections | 13,524 / 12,988 | 83 / 51 | 26 / 26 |
| HTTP/2, 1 KB, 1,000 connections | 12,052 / 11,728 | 100 / 52 | 35 / 36 |
| HTTP/2, 100 KB, 1,000 connections | 3,832 / 2,764 | 307 / 117 | 89 / 35 |

At 1,000 connections, nginx had lower p99 latency and used less memory for large HTTP/2 responses. For uploads of 100 KB, an nginx that keeps them in memory [answered 7% to 26% more requests](docs/research/engine-prototypes.md#uploads-against-three-settings-of-nginx) than Pitu on 26 December 2026. The tests ran on a shared machine with access logs disabled. See the [methodology and full results](docs/research/engine-prototypes.md#the-second-deciding-run).

## HTTP libraries

Pitu uses its own library, `pitu-http`, for connections to applications and [hyper](https://hyper.rs) for incoming connections. `pitu-http` can also handle incoming connections, but this is disabled by default until it has been reviewed externally. [RFC 0003](docs/rfcs/0003-pitu-http.md) describes the design.

Pitu's own crates contain no `unsafe` code. The parsers are fuzzed in CI.

## Contributing

Read the [contributing guide](CONTRIBUTING.md) before opening a pull request. [Architecture](docs/architecture.md) describes how Pitu works. Open an [issue](https://github.com/sokmo-io/pitu/issues) before starting a major change.

## Security

[Report a vulnerability privately](https://github.com/sokmo-io/pitu/security/advisories/new). See the [security policy](SECURITY.md).

## Licence

Pitu is released under the [MIT licence](LICENSE).
